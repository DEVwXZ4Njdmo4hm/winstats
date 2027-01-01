//! Performance-counter based metrics: disk throughput and GPU utilisation
//! (the same "GPU Engine" counters Task Manager reads).

use super::gpu::Engine;
use crate::util::{pcwstr, wide};
use std::collections::HashMap;
use windows::Win32::System::Performance::*;

pub struct Pdh {
    query: PDH_HQUERY,
    disk_read: PDH_HCOUNTER,
    disk_write: PDH_HCOUNTER,
    gpu: Option<PDH_HCOUNTER>,
    /// "GPU Adapter Memory(*)\Dedicated Usage": a handful of instances, cheap every tick
    gpu_mem: Option<PDH_HCOUNTER>,
    /// "GPU Adapter Memory(*)\Shared Usage": what an NPU works in
    gpu_shared_mem: Option<PDH_HCOUNTER>,
    /// per-instance "PhysicalDisk(*)" counters for the popup
    disk_read_all: Option<PDH_HCOUNTER>,
    disk_write_all: Option<PDH_HCOUNTER>,
    /// "Processor Information(*)": current performance in % of the base clock, and the base clock
    cpu_perf: Option<PDH_HCOUNTER>,
    cpu_base: Option<PDH_HCOUNTER>,
    pub disk_read_bps: f64,
    pub disk_write_bps: f64,
    /// Per adapter LUID: the busiest engine type in 0..1; empty when the GPU counters are
    /// unavailable (VMs, old drivers).
    pub gpu_loads: HashMap<u64, f32>,
    /// Seen engine kinds stay at zero when no process has that engine open.
    pub gpu_engines: HashMap<(u64, Engine), f32>,
    /// Per adapter LUID: dedicated memory in use, bytes. A sleeping laptop GPU holds none, and
    /// reading the counter does not wake it.
    pub gpu_dedicated: HashMap<u64, u64>,
    /// Per adapter LUID: shared (system) memory in use, bytes.
    pub gpu_shared: HashMap<u64, u64>,
}

impl Pdh {
    pub fn new() -> Option<Self> {
        unsafe {
            let mut query = PDH_HQUERY::default();
            if PdhOpenQueryW(None, 0, &mut query) != 0 {
                return None;
            }
            let add = |path: &str| -> Option<PDH_HCOUNTER> {
                let mut c = PDH_HCOUNTER::default();
                let p = wide(path);
                if PdhAddEnglishCounterW(query, pcwstr(&p), 0, &mut c) == 0 { Some(c) } else { None }
            };
            let (Some(disk_read), Some(disk_write)) = (
                add(r"\PhysicalDisk(_Total)\Disk Read Bytes/sec"),
                add(r"\PhysicalDisk(_Total)\Disk Write Bytes/sec"),
            ) else {
                PdhCloseQuery(query);
                return None;
            };
            let disk_read_all = add(r"\PhysicalDisk(*)\Disk Read Bytes/sec");
            let disk_write_all = add(r"\PhysicalDisk(*)\Disk Write Bytes/sec");
            let cpu_perf = add(r"\Processor Information(*)\% Processor Performance");
            let cpu_base = add(r"\Processor Information(*)\Processor Frequency");
            let gpu = add(r"\GPU Engine(*)\Utilization Percentage");
            if gpu.is_none() {
                crate::log!("GPU Engine counters unavailable; gpu widget will show --");
            }
            let gpu_mem = add(r"\GPU Adapter Memory(*)\Dedicated Usage");
            let gpu_shared_mem = add(r"\GPU Adapter Memory(*)\Shared Usage");
            let _ = PdhCollectQueryData(query);
            Some(Self {
                query, disk_read, disk_write, gpu, gpu_mem, gpu_shared_mem, disk_read_all, disk_write_all, cpu_perf, cpu_base,
                disk_read_bps: 0.0, disk_write_bps: 0.0, gpu_loads: HashMap::new(), gpu_engines: HashMap::new(),
                gpu_dedicated: HashMap::new(), gpu_shared: HashMap::new(),
            })
        }
    }

    pub fn gpu_available(&self) -> bool {
        self.gpu.is_some()
    }

    /// Formatted values of an instance array counter as (instance name, value).
    fn array(counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
        Self::try_array(counter).unwrap_or_default()
    }

    /// A failed read must not clear the last GPU sample. PDH places its UTF-16
    /// names after the items in the same buffer, sized in bytes.
    fn try_array(counter: PDH_HCOUNTER) -> Option<Vec<(String, f64)>> {
        let mut size = 0;
        let mut count = 0;
        let r = unsafe { PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, None) };
        if r != PDH_MORE_DATA || size == 0 {
            return None;
        }
        let slots = (size as usize).div_ceil(size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>());
        let mut buf = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); slots];
        // The typed allocation provides the alignment PDH requires, including on x64.
        let r = unsafe { PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(buf.as_mut_ptr())) };
        if r != 0 {
            return None;
        }
        let items = buf.get(..count as usize)?;
        Some(items.iter()
            .filter(|it| matches!(it.FmtValue.CStatus, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA) && !it.szName.is_null())
            // The buffer stays alive while we copy the names. PDH_FMT_DOUBLE selects doubleValue.
            .map(|it| unsafe { (it.szName.to_string().unwrap_or_default(), it.FmtValue.Anonymous.doubleValue) })
            .collect())
    }

    /// Per physical disk (PhysicalDriveN index) read and write bytes/s, from instances like "0 C:".
    pub fn per_disk(&self) -> Vec<(u32, f64, f64)> {
        let (Some(r), Some(w)) = (self.disk_read_all, self.disk_write_all) else { return Vec::new() };
        let index_of = |name: &str| -> Option<u32> { name.split_whitespace().next()?.parse().ok() };
        let mut out: Vec<(u32, f64, f64)> = Vec::new();
        for (name, v) in Self::array(r) {
            if let Some(i) = index_of(&name) {
                out.push((i, v, 0.0));
            }
        }
        for (name, v) in Self::array(w) {
            if let Some(i) = index_of(&name) {
                if let Some(e) = out.iter_mut().find(|e| e.0 == i) {
                    e.2 = v;
                } else {
                    out.push((i, 0.0, v));
                }
            }
        }
        out.sort_by_key(|e| e.0);
        out
    }

    /// Current clock per logical processor in MHz (base clock x performance), the way Task
    /// Manager computes it; instances are "group,index".
    pub fn core_freqs(&self) -> Vec<u32> {
        let (Some(p), Some(b)) = (self.cpu_perf, self.cpu_base) else { return Vec::new() };
        let index_of = |name: &str| -> Option<usize> {
            let (g, i) = name.split_once(',')?;
            let g: usize = g.parse().ok()?;
            let i: usize = i.parse().ok()?;
            Some(g * 64 + i)
        };
        let mut base: Vec<(usize, f64)> = Self::array(b).into_iter().filter_map(|(n, v)| index_of(&n).map(|i| (i, v))).collect();
        let perf: Vec<(usize, f64)> = Self::array(p).into_iter().filter_map(|(n, v)| index_of(&n).map(|i| (i, v))).collect();
        base.sort_by_key(|e| e.0);
        base.iter()
            .map(|(i, mhz)| {
                let pf = perf.iter().find(|e| e.0 == *i).map(|e| e.1).unwrap_or(100.0);
                (mhz * pf / 100.0).round().max(0.0) as u32
            })
            .collect()
    }

    fn value(counter: PDH_HCOUNTER) -> Option<f64> {
        let mut v = PDH_FMT_COUNTERVALUE::default();
        let r = unsafe { PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, None, &mut v) };
        if r == 0 { Some(unsafe { v.Anonymous.doubleValue }) } else { None }
    }

    /// GPU load per (process id, adapter LUID), Task Manager style: the busiest engine type of
    /// that process on that adapter. Uses the last collected sample, so it costs no extra query.
    pub fn gpu_by_pid(&self, samples: Option<&[(String, f64)]>) -> HashMap<(u32, u64), f32> {
        // Opening a popup between ticks is the only time there may be no sample to reuse.
        let fallback;
        let samples = match samples {
            Some(samples) => samples,
            None => {
                let Some(g) = self.gpu else { return HashMap::new() };
                fallback = Self::array(g);
                &fallback
            }
        };
        let mut per: HashMap<(u32, u64, &str), f64> = HashMap::new();
        for (name, v) in samples {
            let Some(pid) = pid_of(name) else { continue };
            *per.entry((pid, luid_of(name), engine_type(name))).or_default() += v;
        }
        let mut out: HashMap<(u32, u64), f32> = HashMap::new();
        for ((pid, luid, _), v) in per {
            let v = (v / 100.0).clamp(0.0, 1.0) as f32;
            let e = out.entry((pid, luid)).or_insert(0.0);
            *e = e.max(v);
        }
        out
    }

    /// Return the current GPU samples for the process list without retaining them across ticks.
    pub fn update(&mut self) -> Option<Vec<(String, f64)>> {
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
        }
        if let Some(v) = Self::value(self.disk_read) {
            self.disk_read_bps = v;
        }
        if let Some(v) = Self::value(self.disk_write) {
            self.disk_write_bps = v;
        }
        let gpu_samples = self.gpu.and_then(Self::try_array);
        if let Some(samples) = &gpu_samples {
            update_gpu_loads(&mut self.gpu_loads, &mut self.gpu_engines, samples);
        }
        if let Some(c) = self.gpu_mem {
            let mut m: HashMap<u64, u64> = HashMap::new();
            for (name, v) in Self::array(c) {
                *m.entry(luid_of(&name)).or_default() += v.max(0.0) as u64;
            }
            self.gpu_dedicated = m;
        }
        if let Some(c) = self.gpu_shared_mem {
            let mut m: HashMap<u64, u64> = HashMap::new();
            for (name, v) in Self::array(c) {
                *m.entry(luid_of(&name)).or_default() += v.max(0.0) as u64;
            }
            self.gpu_shared = m;
        }
        gpu_samples
    }
}

/// Borrow the suffix of e.g. "pid_1234_luid_0x00000000_0x0000D1C9_phys_0_eng_3_engtype_3D".
fn engine_type(name: &str) -> &str {
    name.rsplit_once("engtype_").map_or(name, |(_, ty)| ty)
}

/// Sum each driver-reported type across processes first. For both the adapter and each
/// engine kind, keep the busiest type (e.g. the higher load of Compute_0 and Compute_1).
fn update_gpu_loads(
    loads: &mut HashMap<u64, f32>,
    engines: &mut HashMap<(u64, Engine), f32>,
    samples: &[(String, f64)],
) {
    let mut types: HashMap<(u64, &str), f64> = HashMap::new();
    for (name, percent) in samples {
        *types.entry((luid_of(name), engine_type(name))).or_default() += percent;
    }
    loads.clear();
    engines.values_mut().for_each(|v| *v = 0.0);
    for ((luid, ty), percent) in types {
        let value = (percent / 100.0).clamp(0.0, 1.0) as f32;
        let load = loads.entry(luid).or_default();
        *load = load.max(value);
        let kind = engines.entry((luid, Engine::from_counter(ty))).or_default();
        *kind = kind.max(value);
    }
}

/// The process id in a GPU Engine / GPU Process Memory instance name ("pid_1234_luid_...").
fn pid_of(name: &str) -> Option<u32> {
    name.strip_prefix("pid_")?.split('_').next()?.parse().ok()
}

/// Counters only the popups show, in a query of their own that is created when a popup first
/// opens and collected only while one is open. Each counter is optional: a missing one (older
/// Windows, no GPU counters) leaves its values empty.
pub struct Details {
    query: PDH_HQUERY,
    ctx_switches: Option<PDH_HCOUNTER>,
    interrupts: Option<PDH_HCOUNTER>,
    dpc_time: Option<PDH_HCOUNTER>,
    interrupt_time: Option<PDH_HCOUNTER>,
    perf_limit: Option<PDH_HCOUNTER>,
    /// ACPI thermal zones: tenths of a kelvin (Windows 10+), whole kelvins (older)
    zone_temp_hp: Option<PDH_HCOUNTER>,
    zone_temp: Option<PDH_HCOUNTER>,
    disk_idle: Option<PDH_HCOUNTER>,
    disk_queue: Option<PDH_HCOUNTER>,
    disk_latency: Option<PDH_HCOUNTER>,
    disk_iops: Option<PDH_HCOUNTER>,
    gpu_proc_dedicated: Option<PDH_HCOUNTER>,
    gpu_proc_shared: Option<PDH_HCOUNTER>,
    gpu_adapter_dedicated: Option<PDH_HCOUNTER>,
    gpu_adapter_shared: Option<PDH_HCOUNTER>,
}

#[derive(Default)]
pub struct DetailSample {
    /// per second
    pub ctx_switches: Option<f64>,
    pub interrupts: Option<f64>,
    /// share of CPU time, 0..1
    pub dpc_time: Option<f32>,
    pub interrupt_time: Option<f32>,
    /// % Performance Limit: below 1 when the CPU is held back (thermal, power, firmware)
    pub perf_limit: Option<f32>,
    /// hottest ACPI thermal zone, °C; on most machines the zone follows the CPU package
    pub zone_temp: Option<f32>,
    /// per PhysicalDriveN index: (busy 0..1, queue length, ms per transfer, transfers/s)
    pub disks: Vec<(u32, f32, f32, f32, f32)>,
    /// per (process id, adapter LUID): (dedicated, shared) GPU memory in bytes
    pub gpu_proc_mem: HashMap<(u32, u64), (u64, u64)>,
    /// per adapter LUID: (dedicated, shared) GPU memory in use, bytes
    pub gpu_adapter_mem: HashMap<u64, (u64, u64)>,
}

impl Details {
    pub fn new() -> Option<Self> {
        unsafe {
            let mut query = PDH_HQUERY::default();
            if PdhOpenQueryW(None, 0, &mut query) != 0 {
                return None;
            }
            let add = |path: &str| -> Option<PDH_HCOUNTER> {
                let mut c = PDH_HCOUNTER::default();
                let p = wide(path);
                if PdhAddEnglishCounterW(query, pcwstr(&p), 0, &mut c) == 0 { Some(c) } else { None }
            };
            let d = Self {
                query,
                ctx_switches: add(r"\System\Context Switches/sec"),
                interrupts: add(r"\Processor(_Total)\Interrupts/sec"),
                dpc_time: add(r"\Processor(_Total)\% DPC Time"),
                interrupt_time: add(r"\Processor(_Total)\% Interrupt Time"),
                perf_limit: add(r"\Processor Information(_Total)\% Performance Limit"),
                zone_temp_hp: add(r"\Thermal Zone Information(*)\High Precision Temperature"),
                zone_temp: add(r"\Thermal Zone Information(*)\Temperature"),
                disk_idle: add(r"\PhysicalDisk(*)\% Idle Time"),
                disk_queue: add(r"\PhysicalDisk(*)\Current Disk Queue Length"),
                disk_latency: add(r"\PhysicalDisk(*)\Avg. Disk sec/Transfer"),
                disk_iops: add(r"\PhysicalDisk(*)\Disk Transfers/sec"),
                gpu_proc_dedicated: add(r"\GPU Process Memory(*)\Dedicated Usage"),
                gpu_proc_shared: add(r"\GPU Process Memory(*)\Shared Usage"),
                gpu_adapter_dedicated: add(r"\GPU Adapter Memory(*)\Dedicated Usage"),
                gpu_adapter_shared: add(r"\GPU Adapter Memory(*)\Shared Usage"),
            };
            let _ = PdhCollectQueryData(query);
            Some(d)
        }
    }

    pub fn update(&mut self) -> DetailSample {
        let mut s = DetailSample::default();
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return s;
        }
        let val = |c: Option<PDH_HCOUNTER>| c.and_then(Pdh::value);
        s.ctx_switches = val(self.ctx_switches);
        s.interrupts = val(self.interrupts);
        s.dpc_time = val(self.dpc_time).map(|v| (v / 100.0).clamp(0.0, 1.0) as f32);
        s.interrupt_time = val(self.interrupt_time).map(|v| (v / 100.0).clamp(0.0, 1.0) as f32);
        s.perf_limit = val(self.perf_limit).filter(|v| *v > 0.0).map(|v| (v / 100.0).clamp(0.0, 1.0) as f32);
        s.zone_temp = zone_temp(self.zone_temp_hp, 10.0).or_else(|| zone_temp(self.zone_temp, 1.0));

        // physical disks: instances are "0 C:", "1 D: E:" (and "_Total")
        let index_of = |name: &str| -> Option<u32> { name.split_whitespace().next()?.parse().ok() };
        let arr = |c: Option<PDH_HCOUNTER>| -> Vec<(u32, f64)> { c.map(Pdh::array).unwrap_or_default().into_iter().filter_map(|(n, v)| index_of(&n).map(|i| (i, v))).collect() };
        let (idle, queue, lat, iops) = (arr(self.disk_idle), arr(self.disk_queue), arr(self.disk_latency), arr(self.disk_iops));
        for (i, idle) in &idle {
            let find = |v: &Vec<(u32, f64)>| v.iter().find(|e| e.0 == *i).map(|e| e.1).unwrap_or(0.0);
            let busy = (1.0 - idle / 100.0).clamp(0.0, 1.0) as f32;
            s.disks.push((*i, busy, find(&queue) as f32, (find(&lat) * 1000.0) as f32, find(&iops) as f32));
        }

        let mut sum_pid = |c: Option<PDH_HCOUNTER>, dedicated: bool| {
            for (name, v) in c.map(Pdh::array).unwrap_or_default() {
                let Some(pid) = pid_of(&name) else { continue };
                let e = s.gpu_proc_mem.entry((pid, luid_of(&name))).or_default();
                if dedicated { e.0 += v.max(0.0) as u64 } else { e.1 += v.max(0.0) as u64 }
            }
        };
        sum_pid(self.gpu_proc_dedicated, true);
        sum_pid(self.gpu_proc_shared, false);
        for (c, dedicated) in [(self.gpu_adapter_dedicated, true), (self.gpu_adapter_shared, false)] {
            for (name, v) in c.map(Pdh::array).unwrap_or_default() {
                let e = s.gpu_adapter_mem.entry(luid_of(&name)).or_default();
                if dedicated { e.0 += v.max(0.0) as u64 } else { e.1 += v.max(0.0) as u64 }
            }
        }
        s
    }
}

/// The hottest plausible zone in °C. Zones stuck at the ACPI placeholder 27.8 °C (301 K,
/// firmware without a real sensor) and out-of-range readings are skipped.
fn zone_temp(counter: Option<PDH_HCOUNTER>, per_kelvin: f64) -> Option<f32> {
    counter
        .map(Pdh::array)
        .unwrap_or_default()
        .into_iter()
        .map(|(_, v)| v / per_kelvin - 273.15)
        .filter(|c| *c > 5.0 && *c < 125.0 && (*c - 27.85).abs() > 0.2)
        .fold(None, |m: Option<f64>, c| Some(m.map_or(c, |m| m.max(c))))
        .map(|c| c as f32)
}

impl Drop for Details {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

/// The adapter LUID in a GPU Engine instance name ("..._luid_0xHIGH_0xLOW_..."); 0 if absent.
fn luid_of(name: &str) -> u64 {
    let Some(rest) = name.split("luid_").nth(1) else { return 0 };
    let mut parts = rest.split('_');
    let hex = |p: Option<&str>| p.and_then(|p| u32::from_str_radix(p.trim_start_matches("0x"), 16).ok());
    match (hex(parts.next()), hex(parts.next())) {
        (Some(hi), Some(lo)) => (hi as u64) << 32 | lo as u64,
        _ => 0,
    }
}

impl Drop for Pdh {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_is_the_busiest_engine() {
        let sample = |pid, luid, ty, load| (format!("pid_{pid}_luid_0x0_0x{luid}_phys_0_eng_3_engtype_{ty}"), load);
        let samples = [
            sample(11, 1, "3D", 10.0), sample(12, 1, "3D", 30.0),
            sample(11, 1, "Compute_0", 20.0), sample(12, 1, "Compute_1", 65.0),
            sample(12, 2, "Copy", 130.0),
        ];
        let mut loads = HashMap::new();
        let mut engines = HashMap::new();
        update_gpu_loads(&mut loads, &mut engines, &samples);
        assert_eq!((loads[&1], loads[&2]), (0.65, 1.0));
        assert_eq!((engines[&(1, Engine::Graphics)], engines[&(1, Engine::Compute)], engines[&(2, Engine::Copy)]), (0.4, 0.65, 1.0));
        update_gpu_loads(&mut loads, &mut engines, &[sample(11, 1, "3D", 15.0)]);
        assert_eq!(loads[&1], 0.15);
        assert!(!loads.contains_key(&2));
        assert_eq!(engines[&(1, Engine::Compute)], 0.0);
    }
}
