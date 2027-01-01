//! Per-process CPU, memory and disk activity through NtQuerySystemInformation(SystemProcessInformation).
//! Only sampled while the popup is open.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
use windows::Win32::Foundation::{NTSTATUS, STATUS_INFO_LENGTH_MISMATCH, STATUS_SUCCESS};

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

impl UnicodeString {
    fn offset(&self, record: &[u8]) -> Option<usize> {
        if self.length > self.maximum_length || !self.length.is_multiple_of(2) || !self.buffer.is_aligned() {
            return None;
        }
        let start = self.buffer.addr().checked_sub(record.as_ptr().addr())?;
        record.get(start..)?.get(..usize::from(self.length))?;
        Some(start)
    }

    /// Process names point into the returned snapshot. Read only a complete,
    /// aligned UTF-16 string within it, never dereference the embedded pointer.
    fn decode(&self, snapshot: &[u8]) -> Option<String> {
        if self.length == 0 {
            return None;
        }
        let start = self.offset(snapshot)?;
        let bytes = snapshot.get(start..)?.get(..usize::from(self.length))?;
        // Every pair of initialized bytes is a valid u16.
        let (prefix, name, suffix) = unsafe { bytes.align_to::<u16>() };
        (prefix.is_empty() && suffix.is_empty()).then(|| String::from_utf16_lossy(name))
    }
}

/// Fixed header of SYSTEM_PROCESS_INFORMATION (x64 layout).
#[repr(C)]
struct SystemProcessInformation {
    next_entry_offset: u32,
    number_of_threads: u32,
    working_set_private_size: i64,
    hard_fault_count: u32,
    number_of_threads_high_watermark: u32,
    cycle_time: u64,
    create_time: i64,
    user_time: i64,
    kernel_time: i64,
    image_name: UnicodeString,
    base_priority: i32,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
    handle_count: u32,
    session_id: u32,
    unique_process_key: usize,
    peak_virtual_size: usize,
    virtual_size: usize,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_page_count: usize,
    read_operation_count: i64,
    write_operation_count: i64,
    other_operation_count: i64,
    read_transfer_count: i64,
    write_transfer_count: i64,
    other_transfer_count: i64,
}

// On native x64 the optional SYSTEM_PROCESS_INFORMATION_EXTENSION follows
// the fixed header and its array of SYSTEM_THREAD_INFORMATION records.
const _: () = assert!(size_of::<SystemProcessInformation>() == 256);
const THREAD_BYTES: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DiskCounters {
    read: u64,
    written: u64,
}

impl DiskCounters {
    fn delta(self, previous: Self) -> Option<u64> {
        let read = self.read.checked_sub(previous.read)?;
        let written = self.written.checked_sub(previous.written)?;
        read.checked_add(written)
    }
}

impl SystemProcessInformation {
    /// The extension starts with PROCESS_DISK_COUNTERS (two byte counts and
    /// three operation counts). Never treat a name or the next PID as counters.
    fn disk_counters(&self, record: &[u8]) -> Option<DiskCounters> {
        let threads = (self.number_of_threads as usize).checked_mul(THREAD_BYTES)?;
        let start = size_of::<Self>().checked_add(threads)?;
        let limit = if self.image_name.buffer.is_null() && self.image_name.length == 0 {
            record.len()
        } else {
            self.image_name.offset(record)?
        };
        let bytes = record.get(start..limit)?.first_chunk::<40>()?;
        let (values, _) = bytes.as_chunks::<8>();
        Some(DiskCounters { read: u64::from_le_bytes(values[0]), written: u64::from_le_bytes(values[1]) })
    }
}

struct Previous {
    cpu_time: i64,
    disk: Option<DiskCounters>,
}

#[derive(Clone, Debug, Default)]
pub struct ProcInfo {
    pub pid: u32,
    /// Creation time in Windows FILETIME ticks. Zero denotes an unknown identity.
    pub create_time: i64,
    pub name: String,
    /// 0..1 of the whole machine
    pub cpu: f32,
    /// private working set, bytes
    pub mem: u64,
    /// Disk read + write bytes/s charged to this process across all disks.
    pub io: f64,
    /// Network-only traffic in bytes per second, independent of file and pipe I/O.
    pub net_rx: f64,
    pub net_tx: f64,
    /// GPU process list only: busiest engine 0..1 and dedicated + shared GPU memory, bytes
    pub gpu: f32,
    pub vram: u64,
    /// run by the system (services, session 0, other accounts such as DWM) rather than the user
    pub system: bool,
}

impl ProcInfo {
    pub fn identity(&self) -> (u32, i64) {
        (self.pid, self.create_time)
    }
}

/// PID to image name, system flag and creation time from a single snapshot.
pub type ProcessNames = HashMap<u32, (String, bool, i64)>;

pub struct Processes {
    /// Per-instance baselines, independent of generic I/O (which includes sockets).
    prev: HashMap<(u32, i64), Previous>,
    prev_at: Option<Instant>,
    buf: Vec<u8>,
    cores: usize,
    /// rows per list
    pub top_n: usize,
    pub top_cpu: Vec<ProcInfo>,
    pub top_mem: Vec<ProcInfo>,
    pub top_io: Vec<ProcInfo>,
    /// sum of every process's private working set, bytes
    pub mem_total: u64,
    /// Shared with the last GPU reading so a later lookup cannot relabel a reused PID.
    pub names: Arc<ProcessNames>,
    /// which lists show system and user processes (the SYS / USER filter buttons)
    pub show_system: bool,
    pub show_user: bool,
    /// system flag per (pid, create time): the owner check opens the process, so once only
    owners: HashMap<(u32, i64), bool>,
    /// SID of the account winstats runs as
    my_sid: Vec<u8>,
}

#[derive(Debug, PartialEq)]
enum Snapshot {
    Ready(usize),
    Grow(usize),
    Failed,
}

/// Only a larger process snapshot justifies growing the buffer kept across refreshes.
fn snapshot_result(status: NTSTATUS, returned: u32, current: usize) -> Snapshot {
    let len = returned as usize;
    match status {
        STATUS_SUCCESS if (size_of::<SystemProcessInformation>()..=current).contains(&len) => Snapshot::Ready(len),
        // Leave room for processes and threads created before the next query.
        STATUS_INFO_LENGTH_MISMATCH if len > current => returned.checked_add(64 * 1024)
            .map_or(Snapshot::Failed, |size| Snapshot::Grow(size as usize)),
        _ => Snapshot::Failed,
    }
}

/// Each header is followed by thread records and the name. Never walk past the
/// returned snapshot or interpret a short offset as another process header.
fn process_headers(mut bytes: &[u8]) -> impl Iterator<Item = (SystemProcessInformation, &[u8])> {
    std::iter::from_fn(move || {
        let header = bytes.first_chunk::<{ size_of::<SystemProcessInformation>() }>()?;
        // The byte buffer need not be aligned. All header fields are scalars or raw pointers.
        let row = unsafe { header.as_ptr().cast::<SystemProcessInformation>().read_unaligned() };
        let next = row.next_entry_offset as usize;
        let (record, rest) = if next == 0 {
            (bytes, &[][..])
        } else if next >= header.len() && next <= bytes.len() && next.is_multiple_of(8) {
            bytes.split_at(next)
        } else {
            // A malformed offset cannot establish a safe extension boundary.
            (&bytes[..header.len()], &[][..])
        };
        bytes = rest;
        Some((row, record))
    })
}

impl Processes {
    pub fn new(cores: usize, top_n: usize) -> Self {
        Self {
            prev: HashMap::new(),
            prev_at: None,
            buf: vec![0; 512 * 1024],
            cores: cores.max(1),
            top_n: top_n.max(1),
            top_cpu: Vec::new(),
            top_mem: Vec::new(),
            top_io: Vec::new(),
            mem_total: 0,
            names: Arc::default(),
            show_system: true,
            show_user: true,
            owners: HashMap::new(),
            my_sid: current_sid().unwrap_or_default(),
        }
    }

    pub fn reset(&mut self) {
        self.prev.clear();
        self.prev_at = None;
    }

    fn query(&mut self) -> Option<usize> {
        for _ in 0..4 {
            let mut ret = 0u32;
            let status = unsafe {
                NtQuerySystemInformation(SystemProcessInformation, self.buf.as_mut_ptr().cast(), self.buf.len() as u32, &mut ret)
            };
            match snapshot_result(status, ret, self.buf.len()) {
                Snapshot::Ready(len) => return Some(len),
                Snapshot::Failed => return None,
                Snapshot::Grow(size) => {
                    self.buf.try_reserve_exact(size - self.buf.len()).ok()?;
                    self.buf.resize(size, 0);
                }
            }
        }
        None
    }

    /// Resolve just the PIDs with traffic. A PID used by a different process
    /// earlier in the accounting window must not inherit that traffic.
    pub(super) fn network_rows(&mut self, counts: &super::net_process::Counts, seconds: f64) -> Option<Vec<ProcInfo>> {
        if counts.is_empty() {
            return Some(Vec::new());
        }
        let len = self.query()?;
        let snapshot = &self.buf[..len];
        let mut rows = Vec::with_capacity(counts.len());
        // Keep cached owners while their exact process lives, including quiet
        // intervals. Only open a new process handle if it has traffic.
        let mut owners = HashMap::with_capacity(self.owners.len());
        for (p, record) in process_headers(snapshot) {
            let pid = p.unique_process_id as u32;
            let key = (pid, p.create_time);
            if let Some(&system) = self.owners.get(&key) {
                owners.insert(key, system);
            }
            let Some(c) = counts.get(&pid) else { continue };
            if p.create_time <= 0 || p.create_time > c.first {
                continue;
            }
            let name = p.image_name.decode(record).unwrap_or_else(|| format!("PID {pid}"));
            let system = *owners.entry(key).or_insert_with(|| is_system(pid, p.session_id, &self.my_sid));
            rows.push(ProcInfo {
                pid, name, create_time: p.create_time, system,
                net_rx: c.rx as f64 / seconds, net_tx: c.tx as f64 / seconds,
                ..Default::default()
            });
        }
        self.owners = owners;
        Some(rows)
    }

    /// Only a new snapshot can identify the processes in this tick's GPU counters.
    pub fn update(&mut self) -> bool {
        let len = self.query();
        self.apply_snapshot(len)
    }

    fn apply_snapshot(&mut self, len: Option<usize>) -> bool {
        let Some(snapshot) = len.and_then(|n| self.buf.get(..n)) else { return false };
        let now = Instant::now();
        let dt = self.prev_at.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.0);
        let mut cur = HashMap::with_capacity(self.prev.len());
        let mut all: Vec<ProcInfo> = Vec::new();
        for (p, record) in process_headers(snapshot) {
            let pid = p.unique_process_id as u32;
            let cpu_time = p.kernel_time.saturating_add(p.user_time);
            let disk = p.disk_counters(record);
            let key = (pid, p.create_time);
            let (cpu, io) = match (self.prev.get(&key), dt > 0.0) {
                (Some(prev), true) => (
                    (cpu_time.saturating_sub(prev.cpu_time) as f64 / 1e7 / dt / self.cores as f64).clamp(0.0, 1.0) as f32,
                    disk.and_then(|now| now.delta(prev.disk?)).unwrap_or_default() as f64 / dt,
                ),
                _ => (0.0, 0.0),
            };
            cur.insert(key, Previous { cpu_time, disk });
            if pid != 0 {
                let name = p.image_name.decode(record).unwrap_or_else(|| "System".to_owned());
                let system = match self.owners.get(&key) {
                    Some(v) => *v,
                    None => {
                        let v = is_system(pid, p.session_id, &self.my_sid);
                        self.owners.insert(key, v);
                        v
                    }
                };
                all.push(ProcInfo { pid, create_time: p.create_time, name, cpu, mem: p.working_set_private_size.max(0) as u64, io, system, ..Default::default() });
            }
        }
        // forget the owners of processes that are gone
        self.owners.retain(|k, _| cur.contains_key(k));
        self.prev = cur;
        self.prev_at = Some(now);

        self.mem_total = all.iter().map(|p| p.mem).sum();
        self.names = Arc::new(all.iter().map(|p| (p.pid, (p.name.clone(), p.system, p.create_time))).collect());
        let (show_system, show_user) = (self.show_system, self.show_user);
        all.retain(|p| if p.system { show_system } else { show_user });
        // merge same-name processes (browser tabs etc.) into one row per app
        let mut merged: HashMap<String, ProcInfo> = HashMap::new();
        for p in all {
            if let Some(e) = merged.get_mut(&p.name) {
                e.cpu += p.cpu;
                e.mem += p.mem;
                e.io += p.io;
            } else {
                merged.insert(p.name.clone(), p);
            }
        }
        let n = self.top_n;
        let mut v: Vec<ProcInfo> = merged.into_values().collect();
        v.sort_by(|a, b| b.cpu.partial_cmp(&a.cpu).unwrap_or(std::cmp::Ordering::Equal));
        self.top_cpu = v.iter().take(n).cloned().collect();
        v.sort_by_key(|p| std::cmp::Reverse(p.mem));
        self.top_mem = v.iter().take(n).cloned().collect();
        v.sort_by(|a, b| b.io.partial_cmp(&a.io).unwrap_or(std::cmp::Ordering::Equal));
        self.top_io = v.iter().filter(|p| p.io > 0.0).take(n).cloned().collect();
        true
    }
}

/// The GPU list of one adapter (`luid`; None: all of them): per-process load (busiest engine)
/// and GPU memory on it, merged by image name like the other lists, busiest first (or the most
/// video memory first, `by_vram`); processes without GPU work or memory there are left out.
pub fn top_gpu(load: &HashMap<(u32, u64), f32>, mem: &HashMap<(u32, u64), (u64, u64)>, names: &ProcessNames, filter: (bool, bool), n: usize, by_vram: bool, luid: Option<u64>) -> Vec<ProcInfo> {
    top_gpu_in(load, mem, names, filter, n, by_vram, |l| luid.is_none_or(|want| want == l))
}

/// `top_gpu` over the adapters `mine` picks (the NPUs).
pub fn top_gpu_in(load: &HashMap<(u32, u64), f32>, mem: &HashMap<(u32, u64), (u64, u64)>, names: &ProcessNames, filter: (bool, bool), n: usize, by_vram: bool, mine: impl Fn(u64) -> bool) -> Vec<ProcInfo> {
    let mut per_pid: HashMap<u32, (f32, u64)> = HashMap::new();
    for (&(pid, l), &g) in load {
        if mine(l) {
            let e = per_pid.entry(pid).or_default();
            e.0 = e.0.max(g);
        }
    }
    for (&(pid, l), m) in mem {
        if mine(l) {
            per_pid.entry(pid).or_default().1 += m.0 + m.1;
        }
    }
    let mut merged: HashMap<String, ProcInfo> = HashMap::new();
    for (pid, (g, v)) in per_pid {
        if g <= 0.0 && v == 0 {
            continue;
        }
        // a process that is not in the last snapshot counts as a system one
        let (name, system, create_time) = names.get(&pid).cloned().unwrap_or_else(|| (format!("pid {pid}"), true, 0));
        if !(if system { filter.0 } else { filter.1 }) {
            continue;
        }
        let e = merged.entry(name.clone()).or_insert(ProcInfo { pid, create_time, name, system, ..Default::default() });
        // engines are shared: the app's load is its busiest process, memory adds up
        e.gpu = e.gpu.max(g);
        e.vram += v;
    }
    let mut v: Vec<ProcInfo> = merged.into_values().collect();
    sort_gpu(&mut v, by_vram);
    v.truncate(n);
    v
}

/// Remembers which processes have a HIP runtime (ROCm on Windows) loaded: (has it, checked at).
#[derive(Default)]
pub struct HipCache(HashMap<u32, (bool, std::time::Instant)>);

impl HipCache {
    fn uses_hip(&mut self, pid: u32) -> bool {
        let now = std::time::Instant::now();
        match self.0.get(&pid) {
            // a script imports torch some time after it starts: look again now and then
            Some(&(has, at)) if has || now.duration_since(at).as_secs() < 30 => has,
            _ => {
                let has = loads_module(pid, "amdhip64");
                self.0.insert(pid, (has, now));
                has
            }
        }
    }
}

/// Whether `pid` has a DLL whose name starts with `prefix` (lower case) loaded.
fn loads_module(pid: u32, prefix: &str) -> bool {
    use windows::Win32::Foundation::{CloseHandle, HMODULE};
    use windows::Win32::System::ProcessStatus::{EnumProcessModulesEx, GetModuleBaseNameW, LIST_MODULES_ALL};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ};
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid) else { return false };
        let mut mods = vec![HMODULE::default(); 1024];
        let mut needed = 0u32;
        let size = |v: &Vec<HMODULE>| (v.len() * std::mem::size_of::<HMODULE>()) as u32;
        let mut ok = EnumProcessModulesEx(h, mods.as_mut_ptr(), size(&mods), &mut needed, LIST_MODULES_ALL).is_ok();
        if ok && needed > size(&mods) {
            mods.resize(needed as usize / std::mem::size_of::<HMODULE>() + 64, HMODULE::default());
            ok = EnumProcessModulesEx(h, mods.as_mut_ptr(), size(&mods), &mut needed, LIST_MODULES_ALL).is_ok();
        }
        let n = (needed as usize / std::mem::size_of::<HMODULE>()).min(mods.len());
        let mut buf = [0u16; 260];
        let found = ok
            && mods[..n].iter().any(|&m| {
                let len = GetModuleBaseNameW(h, Some(m), &mut buf) as usize;
                String::from_utf16_lossy(&buf[..len.min(buf.len())]).to_ascii_lowercase().starts_with(prefix)
            });
        let _ = CloseHandle(h);
        found
    }
}

/// Load the GPU Engine counters cannot see, put on the processes doing it. HIP (ROCm) queues
/// its compute straight to the hardware, past the Windows scheduler: the driver reports the
/// engine busy (`hw`: LUID, load 0..1) while every process reads 0 %. What the counters leave
/// unexplained goes to the processes with the HIP runtime loaded and video memory on that
/// adapter, shared by their memory when there are several (an estimate: Windows cannot tell).
pub fn add_hidden_gpu_load(load: &mut HashMap<(u32, u64), f32>, mem: &HashMap<(u32, u64), (u64, u64)>, hw: &[(u64, f32)], hip: &mut HipCache) {
    let live: std::collections::HashSet<u32> = mem.keys().map(|k| k.0).collect();
    hip.0.retain(|pid, _| live.contains(pid));
    for &(luid, busy) in hw {
        let seen = load.iter().filter(|(k, _)| k.1 == luid).map(|(_, &v)| v).fold(0.0, f32::max);
        let hidden = busy - seen;
        if hidden < 0.05 {
            continue;
        }
        let cand: Vec<(u32, u64)> = mem.iter().filter(|(k, m)| k.1 == luid && m.0 > 64 << 20).map(|(k, m)| (k.0, m.0)).filter(|&(pid, _)| hip.uses_hip(pid)).collect();
        let total: u64 = cand.iter().map(|c| c.1).sum();
        for (pid, vram) in cand {
            let share = hidden * vram as f32 / total.max(1) as f32;
            let e = load.entry((pid, luid)).or_insert(0.0);
            *e = e.max(share);
        }
    }
}

/// GPU list order: the busiest first, or the most video memory first; the other one breaks ties.
pub fn sort_gpu(v: &mut [ProcInfo], by_vram: bool) {
    let load = |a: &ProcInfo, b: &ProcInfo| b.gpu.partial_cmp(&a.gpu).unwrap_or(std::cmp::Ordering::Equal);
    if by_vram {
        v.sort_by(|a, b| b.vram.cmp(&a.vram).then(load(a, b)));
    } else {
        v.sort_by(|a, b| load(a, b).then(b.vram.cmp(&a.vram)));
    }
}

/// The account (SID bytes) of this process.
pub(crate) fn current_sid() -> Option<Vec<u8>> {
    use windows::Win32::System::Threading::GetCurrentProcess;
    unsafe { token_sid(GetCurrentProcess()) }
}

/// SID bytes of the account a process runs as.
/// The caller lends a valid process handle for the duration of this call.
unsafe fn token_sid(process: windows::Win32::Foundation::HANDLE) -> Option<Vec<u8>> {
    use windows::core::Owned;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Security::{GetLengthSid, GetTokenInformation, SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows::Win32::System::Threading::OpenProcessToken;

    // TOKEN_USER is pointer-aligned. Windows stores the SID in the same output buffer.
    #[repr(C)]
    struct TokenBuffer {
        user: TOKEN_USER,
        sid: [u8; SECURITY_MAX_SID_SIZE as usize],
    }
    let mut buf = TokenBuffer { user: TOKEN_USER::default(), sid: [0; SECURITY_MAX_SID_SIZE as usize] };
    let mut len = 0u32;
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        // Only the newly opened token belongs to us. Close it even on a failed query.
        let token = Owned::new(token);
        GetTokenInformation(*token, TokenUser, Some((&raw mut buf).cast()), size_of::<TokenBuffer>() as u32, &mut len).ok()?;
    }
    let sid = buf.user.User.Sid;
    if sid.is_invalid() {
        return None;
    }
    // A successful TokenUser query yields a valid SID until the buffer goes out of scope.
    let offset = sid.0.addr().checked_sub(buf.sid.as_ptr().addr())?;
    let n = unsafe { GetLengthSid(sid) } as usize;
    Some(buf.sid.get(offset..)?.get(..n)?.to_vec())
}

/// System process: session 0 (services, the kernel), or another account than ours (DWM, SYSTEM,
/// other users). One the user cannot even open is the system's too.
fn is_system(pid: u32, session: u32, mine: &[u8]) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    if pid <= 4 || session == 0 || mine.is_empty() {
        return true;
    }
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return true };
        let sid = token_sid(h);
        let _ = CloseHandle(h);
        sid.is_none_or(|s| s != mine)
    }
}

/// Verify that the handle still refers to the instance shown in the pinned row.
pub(crate) fn same_instance(process: windows::Win32::Foundation::HANDLE, create_time: i64) -> bool {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::GetProcessTimes;
    let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    if create_time <= 0 || unsafe { GetProcessTimes(process, &mut created, &mut exit, &mut kernel, &mut user) }.is_err() {
        return false;
    }
    let ticks = (i64::from(created.dwHighDateTime) << 32) | i64::from(created.dwLowDateTime);
    create_time == ticks
}

fn termination_handle(pid: u32, create_time: i64) -> Option<windows::core::Owned<windows::Win32::Foundation::HANDLE>> {
    use windows::core::Owned;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE};
    if pid == 0 || create_time <= 0 {
        return None;
    }
    unsafe {
        let h = Owned::new(OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        same_instance(*h, create_time).then_some(h)
    }
}

pub(crate) fn can_kill(pid: u32, create_time: i64) -> bool {
    termination_handle(pid, create_time).is_some()
}

/// Recheck the instance on click and keep that same handle through termination.
pub fn kill(pid: u32, create_time: i64) -> bool {
    use windows::Win32::System::Threading::TerminateProcess;
    termination_handle(pid, create_time).is_some_and(|h| unsafe { TerminateProcess(*h, 1).is_ok() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_counters_must_fit_after_threads_and_before_the_name() {
        const START: usize = size_of::<SystemProcessInformation>() + THREAD_BYTES;
        const END: usize = START + 40;
        let mut bytes = vec![0u8; END + 8];
        bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
        bytes[START..START + 8].copy_from_slice(&10u64.to_le_bytes());
        bytes[START + 8..START + 16].copy_from_slice(&20u64.to_le_bytes());
        let (mut row, record) = process_headers(&bytes).next().unwrap();
        let counters = Some(DiskCounters { read: 10, written: 20 });
        assert_eq!(row.disk_counters(&record[..END]), counters);
        assert_eq!(row.disk_counters(&record[..END - 1]), None);
        row.image_name = UnicodeString { length: 2, maximum_length: 2, buffer: bytes[END..].as_ptr().cast() };
        assert_eq!(row.disk_counters(record), counters);
        row.image_name.buffer = bytes[END - 2..].as_ptr().cast();
        assert_eq!(row.disk_counters(record), None);
        row.image_name.buffer = bytes[END + 8..].as_ptr().cast();
        assert_eq!(row.disk_counters(record), None);
        row.image_name.buffer = bytes[END..].as_ptr().cast();
        row.number_of_threads = u32::MAX;
        assert_eq!(row.disk_counters(record), None);
        // A short extension must not borrow the remaining bytes from the next row.
        bytes[..4].copy_from_slice(&((END - 8) as u32).to_le_bytes());
        bytes.resize(END - 8 + size_of::<SystemProcessInformation>(), 0);
        let (row, record) = process_headers(&bytes).next().unwrap();
        assert_eq!(row.disk_counters(record), None);
    }

    #[test]
    fn disk_deltas_reject_resets_and_overflow() {
        let prev = DiskCounters { read: 4, written: 8 };
        assert_eq!(DiskCounters { read: 6, written: 9 }.delta(prev), Some(3));
        assert_eq!(DiskCounters { read: 3, written: 20 }.delta(prev), None);
        assert_eq!(DiskCounters { read: 18, written: 7 }.delta(prev), None);
        assert_eq!(DiskCounters { read: u64::MAX, written: u64::MAX }.delta(prev), None);
    }

    #[test]
    fn disk_rankings_never_mix_generic_io_missing_samples_or_reused_pids() {
        let mut procs = Processes::new(1, 5);
        let header = size_of::<SystemProcessInformation>();
        let created = std::mem::offset_of!(SystemProcessInformation, create_time);
        let generic = std::mem::offset_of!(SystemProcessInformation, read_transfer_count);
        procs.buf[std::mem::offset_of!(SystemProcessInformation, unique_process_id)] = 4;
        let mut sample = |instance: u8, general: u8, disk: Option<u8>| {
            procs.buf[created] = instance;
            procs.buf[generic] = general;
            procs.buf[header] = disk.unwrap_or(0);
            procs.prev_at = Some(Instant::now() - std::time::Duration::from_secs(1));
            assert!(procs.apply_snapshot(Some(if disk.is_some() { header + 40 } else { header })));
            procs.top_io.len()
        };
        assert_eq!(sample(1, 1, Some(10)), 0);
        assert_eq!(sample(1, 200, Some(10)), 0);
        assert_eq!(sample(1, 200, Some(25)), 1);
        assert_eq!(sample(1, 250, None), 0);
        assert_eq!(sample(1, 255, Some(30)), 0);
        assert_eq!(sample(2, 255, Some(90)), 0);
    }

    #[test]
    #[ignore = "read-only check of the native process disk counters on this Windows build"]
    fn installed_process_disk_counters() {
        let mut procs = Processes::new(1, 5);
        assert!(procs.update());
        let total = procs.prev.len();
        let counters = procs.prev.values().filter_map(|row| row.disk);
        let available = counters.clone().count();
        let nonzero = counters.filter(|v| v.read != 0 || v.written != 0).count();
        std::thread::sleep(std::time::Duration::from_secs(1));
        assert!(procs.update());
        println!("Disk counters: {available}/{total} readable, {nonzero} nonzero, {} ranked", procs.top_io.len());
        assert!(nonzero > 0, "could not confirm disk accounting");
        assert!(procs.top_io.iter().all(|row| row.io.is_finite() && row.io > 0.0));
    }

    #[test]
    fn failed_refresh_does_not_publish_cached_identities_as_fresh() {
        let mut procs = Processes::new(1, 5);
        let len = size_of::<SystemProcessInformation>();
        let pid = std::mem::offset_of!(SystemProcessInformation, unique_process_id);
        let created = std::mem::offset_of!(SystemProcessInformation, create_time);
        // A session-zero row is classified without querying any process handles.
        procs.buf[pid] = 4;
        procs.buf[created] = 1;
        assert!(procs.apply_snapshot(Some(len)));
        let first = Arc::clone(&procs.names);
        let baseline = procs.prev_at;
        procs.buf[created] = 2;
        assert!(!procs.apply_snapshot(None));
        assert!(Arc::ptr_eq(&first, &procs.names));
        assert_eq!(procs.prev_at, baseline);
        assert!(procs.apply_snapshot(Some(len)));
        assert_eq!(first[&4].2, 1);
        assert_eq!(procs.names[&4].2, 2);
    }

    #[test]
    fn process_identity_requires_the_exact_creation_time() {
        use windows::Win32::System::Threading::GetCurrentProcess;
        let mut procs = Processes::new(1, 5);
        let len = procs.query().expect("process snapshot");
        let snapshot = &procs.buf[..len];
        let (own, record) = process_headers(snapshot).find(|(p, _)| p.unique_process_id == std::process::id() as usize).unwrap();
        assert!(own.image_name.decode(record).is_some_and(|s| !s.is_empty()));
        let handle = unsafe { GetCurrentProcess() };
        assert!(same_instance(handle, own.create_time));
        assert!(!same_instance(handle, own.create_time + 1));
        assert!(!same_instance(handle, 0));
    }

    #[test]
    fn gpu_rows_keep_their_representative_identity_and_reject_unknown_pids() {
        let names = HashMap::from([(1, ("app".into(), false, 100)), (2, ("app".into(), false, 200))]);
        let load = HashMap::from([((1, 7), 0.3), ((2, 7), 0.6), ((3, 7), 0.1)]);
        let rows = top_gpu(&load, &HashMap::new(), &names, (true, true), 5, false, Some(7));
        assert_eq!(rows.len(), 2);
        assert!(matches!(rows[0].identity(), (1, 100) | (2, 200)));
        assert_eq!(rows[1].identity(), (3, 0));
    }

    #[test]
    fn process_headers_stop_at_invalid_record_boundaries() {
        const SIZE: usize = size_of::<SystemProcessInformation>();
        let mut bytes = [0u8; SIZE * 2];
        bytes[..4].copy_from_slice(&(SIZE as u32).to_ne_bytes());
        assert_eq!(process_headers(&bytes).count(), 2);
        assert_eq!(process_headers(&bytes[..bytes.len() - 1]).count(), 1);
        for offset in [0u32, 1, SIZE as u32 - 1, u32::MAX] {
            bytes[..4].copy_from_slice(&offset.to_ne_bytes());
            assert_eq!(process_headers(&bytes).count(), 1);
        }
    }

    #[test]
    fn process_name_must_fit_the_snapshot() {
        #[repr(align(2))]
        struct Aligned([u8; 2]);
        let word = Aligned(u16::from(b'A').to_ne_bytes());
        let snapshot = &word.0;
        let mut name = UnicodeString { length: 2, maximum_length: 4, buffer: snapshot.as_ptr().cast() };
        assert_eq!(name.decode(snapshot).as_deref(), Some("A"));
        name.length = 4;
        assert_eq!(name.decode(snapshot), None);
        name.length = 1;
        assert_eq!(name.decode(snapshot), None);
        name.buffer = std::ptr::null();
        assert_eq!(name.decode(snapshot), None);
    }

    #[test]
    fn snapshot_errors_cannot_trigger_repeated_buffer_doubling() {
        use windows::Win32::Foundation::{STATUS_ACCESS_DENIED, STATUS_PENDING};
        assert_eq!(snapshot_result(STATUS_ACCESS_DENIED, 4096, 1024), Snapshot::Failed);
        assert_eq!(snapshot_result(STATUS_PENDING, 512, 1024), Snapshot::Failed);
        assert_eq!(snapshot_result(STATUS_INFO_LENGTH_MISMATCH, 0, 1024), Snapshot::Failed);
        assert_eq!(snapshot_result(STATUS_INFO_LENGTH_MISMATCH, u32::MAX, 1024), Snapshot::Failed);
        assert_eq!(snapshot_result(STATUS_INFO_LENGTH_MISMATCH, 4096, 1024), Snapshot::Grow(4096 + 64 * 1024));
        assert_eq!(snapshot_result(STATUS_SUCCESS, 0, 1024), Snapshot::Failed);
        assert_eq!(snapshot_result(STATUS_SUCCESS, 2048, 1024), Snapshot::Failed);
        assert_eq!(snapshot_result(STATUS_SUCCESS, 512, 1024), Snapshot::Ready(512));
    }

    #[test]
    fn own_process_matches_the_current_account() {
        let sid = current_sid().expect("current user SID");
        assert!(!sid.is_empty());
        let pid = std::process::id();
        assert!(!is_system(pid, 1, &sid));
        assert!(is_system(pid, 0, &sid));
        assert!(is_system(pid, 1, &[]));
    }

    #[test]
    fn hidden_gpu_load_goes_to_hip_processes_by_memory() {
        let gb = 1u64 << 30;
        let luid = 7;
        let mut hip = HipCache::default();
        let now = std::time::Instant::now();
        // 1 and 2 run HIP, 3 (the desktop compositor) does not
        hip.0.insert(1, (true, now));
        hip.0.insert(2, (true, now));
        hip.0.insert(3, (false, now));
        let mem: HashMap<(u32, u64), (u64, u64)> = [((1, luid), (6 * gb, 0)), ((2, luid), (2 * gb, 0)), ((3, luid), (4 * gb, 0))].into();
        let mut load: HashMap<(u32, u64), f32> = [((3, luid), 0.2)].into();
        add_hidden_gpu_load(&mut load, &mem, &[(luid, 1.0)], &mut hip);
        // 80 % unexplained, shared 3:1 by video memory
        assert!((load[&(1, luid)] - 0.6).abs() < 1e-4);
        assert!((load[&(2, luid)] - 0.2).abs() < 1e-4);
        assert_eq!(load[&(3, luid)], 0.2);
        // nothing hidden: nothing added
        let mut load: HashMap<(u32, u64), f32> = [((3, luid), 0.5)].into();
        add_hidden_gpu_load(&mut load, &mem, &[(luid, 0.52)], &mut hip);
        assert_eq!(load.len(), 1);
    }
}
