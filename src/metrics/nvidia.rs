//! NVIDIA extras from the libraries the driver installs: NVML (nvml.dll) for board power and its
//! limit, PCIe link, fan duty and speed, and temperature and clocks where D3DKMT has none,
//! NVAPI (nvapi64.dll) for the hot spot and fallback fan speeds. Both are loaded at run
//! time on the first GPU popup; a missing library, a missing entry point or a failing call only
//! leaves the values empty. NVML can wake a sleeping Optimus GPU, so it is asked only while the
//! GPU popup is open.

use super::{driver_symbol, gpuperf::Perf};
use crate::util::{load_driver_dll, system_file};
use windows::Win32::Foundation::HMODULE;
use windows::core::Owned;

type Device = *mut core::ffi::c_void;

/// nvmlPciInfo_t
#[repr(C)]
struct PciInfo {
    bus_id_legacy: [u8; 16],
    domain: u32,
    bus: u32,
    device: u32,
    pci_device_id: u32,
    pci_sub_system_id: u32,
    bus_id: [u8; 32],
}

type Fn0 = unsafe extern "C" fn() -> i32;
type FnCount = unsafe extern "C" fn(*mut u32) -> i32;
type FnHandle = unsafe extern "C" fn(u32, *mut Device) -> i32;
type FnPci = unsafe extern "C" fn(Device, *mut PciInfo) -> i32;
type FnU32 = unsafe extern "C" fn(Device, *mut u32) -> i32;
/// nvmlDeviceGetTemperature(device, sensor, value) / nvmlDeviceGetClockInfo(device, type, value)
type FnKindU32 = unsafe extern "C" fn(Device, u32, *mut u32) -> i32;

/// nvmlFanSpeedInfo_t, version 1
#[repr(C)]
struct FanSpeedInfo {
    version: u32,
    fan: u32,
    speed: u32,
}

type FnFanRpm = unsafe extern "C" fn(Device, *mut FanSpeedInfo) -> i32;

/// nvmlTemperatureSensors_t / nvmlClockType_t
const NVML_TEMPERATURE_GPU: u32 = 0;
const NVML_CLOCK_GRAPHICS: u32 = 0;
const NVML_CLOCK_MEM: u32 = 2;

/// NVML and NVAPI count initializations. A worker only releases its own
/// reference, even if a replacement worker has already started.
struct NvSession {
    shutdown: Fn0,
    _module: Owned<HMODULE>,
}

impl Drop for NvSession {
    fn drop(&mut self) {
        // Each successful init has one matching shutdown, before FreeLibrary.
        unsafe { (self.shutdown)() };
    }
}

struct Nvml {
    _session: NvSession,
    power: Option<FnU32>,
    limit: Option<FnU32>,
    pcie_gen: Option<FnU32>,
    width: Option<FnU32>,
    max_gen: Option<FnU32>,
    max_width: Option<FnU32>,
    fan: Option<FnU32>,
    fan_count: Option<FnU32>,
    fan_rpm: Option<FnFanRpm>,
    temp: Option<FnKindU32>,
    clock: Option<FnKindU32>,
    max_clock: Option<FnKindU32>,
    /// (PCI bus, device handle)
    devices: Vec<(u32, Device)>,
}

/// NvThermalSensors (undocumented NvAPI_GPU_GetThermalSensors), as LibreHardwareMonitor uses it
#[repr(C)]
struct ThermalSensors {
    version: u32,
    mask: u32,
    reserved: [i32; 8],
    temperatures: [i32; 32],
}

/// NvFanCoolersStatus (undocumented NvAPI_GPU_ClientFanCoolersGetStatus), laid out as
/// LibreHardwareMonitor has it.
#[repr(C)]
struct FanCoolers {
    version: u32,
    count: u32,
    reserved: [u64; 4],
    items: [FanCooler; 32],
}

#[repr(C)]
struct FanCooler {
    id: u32,
    rpm: u32,
    min_level: u32,
    max_level: u32,
    level: u32,
    reserved: [u32; 8],
}

type NvQuery = unsafe extern "C" fn(u32) -> *mut core::ffi::c_void;
type NvInit = unsafe extern "C" fn() -> i32;
type NvEnum = unsafe extern "C" fn(*mut [usize; 64], *mut u32) -> i32;
type NvBusId = unsafe extern "C" fn(usize, *mut u32) -> i32;
type NvSensors = unsafe extern "C" fn(usize, *mut ThermalSensors) -> i32;
type NvCoolers = unsafe extern "C" fn(usize, *mut FanCoolers) -> i32;
type NvTach = unsafe extern "C" fn(usize, *mut u32) -> i32;

struct NvApi {
    _session: NvSession,
    sensors: Option<NvSensors>,
    coolers: Option<NvCoolers>,
    tach: Option<NvTach>,
    /// (PCI bus, physical GPU handle, sensor mask, or zero when unavailable)
    gpus: Vec<(u32, usize, u32)>,
}

pub struct Nvidia {
    nvml: Option<Nvml>,
    nvapi: Option<NvApi>,
}

impl Nvml {
    /// Older drivers install NVML under the 64-bit Program Files known folder.
    fn legacy_module() -> Option<Owned<HMODULE>> {
        use std::os::windows::ffi::OsStringExt;
        use windows::Win32::System::Com::CoTaskMemFree;
        use windows::Win32::UI::Shell::{FOLDERID_ProgramFilesX64, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
        let dir = unsafe {
            let raw = SHGetKnownFolderPath(&FOLDERID_ProgramFilesX64, KF_FLAG_DEFAULT, None).ok()?;
            let dir = std::ffi::OsString::from_wide(raw.as_wide());
            CoTaskMemFree(Some(raw.0.cast()));
            std::path::PathBuf::from(dir)
        };
        load_driver_dll(&dir.join(r"NVIDIA Corporation\NVSMI\nvml.dll"))
    }

    fn new() -> Option<Self> {
        let module = load_driver_dll(&system_file("nvml.dll")?).or_else(Self::legacy_module)?;
        unsafe {
            let lib = *module;
            let init: Fn0 = driver_symbol(lib, c"nvmlInit_v2")?;
            let shutdown = driver_symbol(lib, c"nvmlShutdown")?;
            if init() != 0 {
                return None;
            }
            let session = NvSession { shutdown, _module: module };
            let count: FnCount = driver_symbol(lib, c"nvmlDeviceGetCount_v2")?;
            let handle: FnHandle = driver_symbol(lib, c"nvmlDeviceGetHandleByIndex_v2")?;
            let pci: FnPci = driver_symbol(lib, c"nvmlDeviceGetPciInfo_v3").or_else(|| driver_symbol(lib, c"nvmlDeviceGetPciInfo_v2"))?;
            let mut n = 0u32;
            if count(&mut n) != 0 {
                return None;
            }
            let mut devices = Vec::new();
            for i in 0..n.min(16) {
                let mut d: Device = std::ptr::null_mut();
                let mut info: PciInfo = std::mem::zeroed();
                if handle(i, &mut d) == 0 && pci(d, &mut info) == 0 {
                    devices.push((info.bus, d));
                }
            }
            Some(Self {
                _session: session,
                power: driver_symbol(lib, c"nvmlDeviceGetPowerUsage"),
                limit: driver_symbol(lib, c"nvmlDeviceGetEnforcedPowerLimit"),
                pcie_gen: driver_symbol(lib, c"nvmlDeviceGetCurrPcieLinkGeneration"),
                width: driver_symbol(lib, c"nvmlDeviceGetCurrPcieLinkWidth"),
                max_gen: driver_symbol(lib, c"nvmlDeviceGetMaxPcieLinkGeneration"),
                max_width: driver_symbol(lib, c"nvmlDeviceGetMaxPcieLinkWidth"),
                fan: driver_symbol(lib, c"nvmlDeviceGetFanSpeed"),
                fan_count: driver_symbol(lib, c"nvmlDeviceGetNumFans"),
                fan_rpm: driver_symbol(lib, c"nvmlDeviceGetFanSpeedRPM"),
                temp: driver_symbol(lib, c"nvmlDeviceGetTemperature"),
                clock: driver_symbol(lib, c"nvmlDeviceGetClockInfo"),
                max_clock: driver_symbol(lib, c"nvmlDeviceGetMaxClockInfo"),
                devices,
            })
        }
    }

    fn fill(&self, dev: Device, p: &mut Perf) {
        let get = |f: Option<FnU32>| -> Option<u32> {
            let f = f?;
            let mut v = 0u32;
            (unsafe { f(dev, &mut v) } == 0).then_some(v)
        };
        // the limit first: a card that just woke from D3 reports nonsense once (588 W in P8 on a
        // 4090 Laptop GPU limited to 80 W), and anything far above the enforced limit is that
        p.power_limit_w = get(self.limit).filter(|mw| *mw > 0 && *mw < 2_000_000).map(|mw| mw as f32 / 1000.0).or(p.power_limit_w);
        let cap_mw = p.power_limit_w.map_or(2_000_000, |w| (w * 1500.0) as u32);
        p.power_w = get(self.power).filter(|mw| *mw > 0 && *mw < 2_000_000 && *mw <= cap_mw).map(|mw| mw as f32 / 1000.0).or(p.power_w);
        p.pcie_gen = get(self.pcie_gen).filter(|g| (1..=7).contains(g)).or(p.pcie_gen);
        p.pcie_width = get(self.width).filter(|w| (1..=32).contains(w)).or(p.pcie_width);
        p.pcie_max_gen = get(self.max_gen).filter(|g| (1..=7).contains(g)).or(p.pcie_max_gen);
        p.pcie_max_width = get(self.max_width).filter(|w| (1..=32).contains(w)).or(p.pcie_max_width);
        p.fan_pct = get(self.fan).filter(|f| *f <= 100).or(p.fan_pct);
        if let Some(f) = self.fan_rpm {
            let n = get(self.fan_count).unwrap_or(1).min(super::gpuperf::Fans::MAX as u32);
            let rpm = (0..n).filter_map(|fan| {
                let mut info = FanSpeedInfo { version: size_of::<FanSpeedInfo>() as u32 | (1 << 24), fan, speed: 0 };
                (unsafe { f(dev, &mut info) } == 0).then_some(info.speed)
            });
            p.set_fans(rpm, false);
        }
        // only where D3DKMT left them empty: it agrees with Task Manager
        let kind = |f: Option<FnKindU32>, k: u32| -> Option<u32> {
            let f = f?;
            let mut v = 0u32;
            (unsafe { f(dev, k, &mut v) } == 0).then_some(v)
        };
        if p.temp.is_none() {
            p.temp = kind(self.temp, NVML_TEMPERATURE_GPU).filter(|c| *c > 0 && *c < 150).map(|c| c as f32);
        }
        let valid = |m: &u32| *m > 0 && *m < 50_000;
        if p.core_mhz.is_none() {
            p.core_mhz = kind(self.clock, NVML_CLOCK_GRAPHICS).filter(valid);
            p.core_max_mhz = kind(self.max_clock, NVML_CLOCK_GRAPHICS).filter(valid);
        }
        if p.mem_mhz.is_none() {
            p.mem_mhz = kind(self.clock, NVML_CLOCK_MEM).filter(valid);
            p.mem_max_mhz = kind(self.max_clock, NVML_CLOCK_MEM).filter(valid);
        }
    }
}

impl NvApi {
    fn new() -> Option<Self> {
        let module = load_driver_dll(&system_file("nvapi64.dll")?)?;
        unsafe {
            let lib = *module;
            let query: NvQuery = driver_symbol(lib, c"nvapi_QueryInterface")?;
            let get = |id: u32| -> Option<*mut core::ffi::c_void> {
                let p = query(id);
                (!p.is_null()).then_some(p)
            };
            let init: NvInit = std::mem::transmute(get(0x0150E828)?);
            let shutdown: Fn0 = std::mem::transmute(get(0xD22BDD7E)?); // NvAPI_Unload
            if init() != 0 {
                return None;
            }
            let session = NvSession { shutdown, _module: module };
            let enumerate: NvEnum = std::mem::transmute(get(0xE5AC921F)?);
            let bus_id: NvBusId = std::mem::transmute(get(0x1BE0B8E5)?);
            let sensors = get(0x65FE3AAD).map(|p| std::mem::transmute::<_, NvSensors>(p));
            let coolers = get(0x35AED5E8).map(|p| std::mem::transmute::<_, NvCoolers>(p));
            let tach = get(0x5F608315).map(|p| std::mem::transmute::<_, NvTach>(p));
            let mut handles = [0usize; 64];
            let mut n = 0u32;
            if enumerate(&mut handles, &mut n) != 0 {
                return None;
            }
            let mut gpus = Vec::new();
            for &h in handles.iter().take(n.min(64) as usize) {
                let mut bus = 0u32;
                if bus_id(h, &mut bus) != 0 {
                    continue;
                }
                // the highest sensor bit the GPU answers for, as LibreHardwareMonitor probes it
                let mut bits = 0u32;
                while let Some(sensors) = sensors && bits < 32 {
                    let mut s = new_sensors(1u32 << bits);
                    if sensors(h, &mut s) != 0 {
                        break;
                    }
                    bits += 1;
                }
                gpus.push((bus, h, if bits > 1 { ((1u64 << bits) - 1) as u32 } else { 0 }));
            }
            if gpus.is_empty() {
                return None;
            }
            Some(Self { _session: session, sensors, coolers, tach, gpus })
        }
    }

    /// Hot spot: sensor 1 on every generation LibreHardwareMonitor knows except the RTX 50
    /// series, which reports no hot spot there.
    fn hotspot(&self, bus: u32, name: &str) -> Option<f32> {
        if name.contains("RTX 50") {
            return None;
        }
        let sensors = self.sensors?;
        let &(_, h, mask) = self.gpus.iter().find(|g| g.0 == bus && g.2 != 0)?;
        let mut s = new_sensors(mask);
        if unsafe { sensors(h, &mut s) } != 0 {
            return None;
        }
        let c = s.temperatures[1] as f32 / 256.0;
        (c > 0.0 && c < 150.0).then_some(c)
    }

    /// Query the cooler list (Turing and newer), then the older single tachometer API.
    fn fill_fans(&self, bus: u32, p: &mut Perf) {
        let Some(&(_, h, _)) = self.gpus.iter().find(|g| g.0 == bus) else { return };
        Self::read_fans(h, self.coolers, self.tach, p);
    }

    fn read_fans(h: usize, coolers: Option<NvCoolers>, tach: Option<NvTach>, p: &mut Perf) {
        if let Some(f) = coolers {
            let mut s: FanCoolers = unsafe { std::mem::zeroed() };
            s.version = size_of::<FanCoolers>() as u32 | (1 << 16);
            if unsafe { f(h, &mut s) } == 0 && s.count > 0 {
                p.set_fans(s.items.iter().take(s.count as usize).map(|i| i.rpm), false);
                if !p.fans.as_slice().is_empty() {
                    return;
                }
            }
        }
        let mut rpm = 0u32;
        if let Some(f) = tach && unsafe { f(h, &mut rpm) } == 0 {
            p.set_fans([rpm], false);
        }
    }
}

fn new_sensors(mask: u32) -> ThermalSensors {
    let size = std::mem::size_of::<ThermalSensors>() as u32;
    ThermalSensors { version: size | (2 << 16), mask, reserved: [0; 8], temperatures: [0; 32] }
}

impl Nvidia {
    pub fn new() -> Self {
        Self { nvml: Nvml::new(), nvapi: NvApi::new() }
    }

    /// Add what the NVIDIA libraries know about the GPU on PCI `bus` (None: the only one).
    pub fn fill(&self, bus: Option<u32>, name: &str, p: &mut Perf) {
        // A single D3DKMT reading must not hide a multi-fan NVAPI reading.
        let fallback = std::mem::take(&mut p.fans);
        if let Some(n) = &self.nvml {
            let dev = match bus {
                Some(b) => n.devices.iter().find(|d| d.0 == b).map(|d| d.1),
                None if n.devices.len() == 1 => Some(n.devices[0].1),
                None => None,
            };
            if let Some(d) = dev {
                n.fill(d, p);
            }
        }
        if let Some(a) = &self.nvapi {
            let bus = bus.or_else(|| (a.gpus.len() == 1).then(|| a.gpus[0].0));
            if let Some(b) = bus {
                p.hotspot = a.hotspot(b, name).or(p.hotspot);
                if p.fans.as_slice().is_empty() {
                    a.fill_fans(b, p);
                }
            }
        }
        if p.fans.as_slice().is_empty() {
            p.fans = fallback;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_cooler_list_falls_back_to_the_tachometer() {
        unsafe extern "C" fn coolers(_: usize, status: *mut FanCoolers) -> i32 {
            unsafe {
                (*status).count = 2;
                (*status).items[0].rpm = 0;
                (*status).items[1].rpm = 65_535;
            }
            0
        }
        unsafe extern "C" fn tach(_: usize, rpm: *mut u32) -> i32 {
            unsafe { *rpm = 1234 };
            0
        }
        let mut p = Perf::default();
        NvApi::read_fans(0, Some(coolers), Some(tach), &mut p);
        assert_eq!(p.fans.as_slice(), [1234]);
        p.fan_pct = Some(0);
        NvApi::read_fans(0, Some(coolers), Some(tach), &mut p);
        assert_eq!(p.fans.as_slice(), [0]);
    }

    /// Driver API version words include the size of each structure.
    #[test]
    fn struct_sizes() {
        assert_eq!(size_of::<FanSpeedInfo>(), 12);
        assert_eq!(size_of::<FanCooler>(), 52);
        assert_eq!(size_of::<FanCoolers>(), 1704);
        assert_eq!(size_of::<ThermalSensors>(), 168);
    }
}
