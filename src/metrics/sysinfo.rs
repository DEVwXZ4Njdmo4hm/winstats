//! Light system facts for the popups, none needing elevation: CPU caches, base / boost clock,
//! virtualization (read once), memory reserved by the hardware (once), and
//! the page file use (read while the popup is open).

use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Win32::System::Power::{CallNtPowerInformation, ProcessorInformation};
use windows::Win32::System::SystemInformation::{GetLogicalProcessorInformationEx, GetPhysicallyInstalledSystemMemory, RelationCache, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX};
use windows::Win32::System::Threading::{IsProcessorFeaturePresent, PROCESSOR_FEATURE_ID};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Smt {
    Unsupported,
    Disabled,
    Enabled,
}

impl Smt {
    fn detect(enabled: Option<bool>, supported: Option<bool>) -> Option<Self> {
        // A live sibling is conclusive even if the firmware reports no capability.
        match enabled? {
            true => Some(Self::Enabled),
            false => supported.map(|yes| if yes { Self::Disabled } else { Self::Unsupported }),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CpuInfo {
    pub smt: Option<Smt>,
    /// Total bytes for each level reported by Windows, starting at L1.
    pub cache: Vec<u64>,
    /// rated clock, MHz
    pub base_mhz: Option<u32>,
    /// maximum boost clock where CPUID reports it (Intel, Skylake and later), MHz
    pub max_mhz: Option<u32>,
    /// virtualization enabled in firmware; None where Windows cannot tell (Windows 7)
    pub virtualization: Option<bool>,
    /// a hypervisor runs (Hyper-V, VBS, or this is a VM): the firmware switch is hidden then
    pub hypervisor: bool,
}

impl CpuInfo {
    pub fn last_level_cache(&self) -> Option<u64> {
        self.cache.iter().rev().copied().find(|&bytes| bytes > 0)
    }
}

pub fn cpu_info(smt_enabled: Option<bool>, smt_supported: Option<bool>) -> CpuInfo {
    CpuInfo {
        smt: Smt::detect(smt_enabled, smt_supported),
        cache: caches(), base_mhz: base_clock(), max_mhz: boost_clock(),
        virtualization: virtualization(), hypervisor: hypervisor(),
    }
}

#[test]
fn smt_state_requires_evidence_for_both_off_states() {
    assert_eq!(Smt::detect(Some(true), None), Some(Smt::Enabled));
    assert_eq!(Smt::detect(Some(true), Some(false)), Some(Smt::Enabled));
    assert_eq!(Smt::detect(Some(false), Some(true)), Some(Smt::Disabled));
    assert_eq!(Smt::detect(Some(false), Some(false)), Some(Smt::Unsupported));
    assert_eq!(Smt::detect(Some(false), None), None);
    assert_eq!(Smt::detect(None, Some(true)), None);
}

#[test]
#[ignore = "read the running machine's core topology and firmware"]
fn installed_smt() {
    let cpu = super::cpu::Cpu::new();
    let supported = super::smbios::hardware_info().smt_supported;
    let info = cpu_info(cpu.smt_enabled, supported);
    let siblings = cpu.smt.iter().filter(|&&s| s).count();
    println!("{}: {} logical processors, {siblings} siblings in group zero, firmware support {supported:?}, SMT {:?}", cpu.name, cpu.cores.len(), info.smt);
    if siblings > 0 { assert_eq!(info.smt, Some(Smt::Enabled)); }
}

#[test]
#[ignore = "read the cache topology from the local Windows kernel"]
fn installed_last_level_cache() {
    let cpu = cpu_info(None, None);
    let bytes = cpu.last_level_cache().expect("Windows did not report cache sizes");
    println!("Windows cache levels in bytes: {:?}, LLC: {}", cpu.cache, crate::util::format_bytes(bytes));
    assert!(bytes > 0);
}

fn caches() -> Vec<u64> {
    let mut out = Vec::new();
    let mut len = 0u32;
    unsafe { let _ = GetLogicalProcessorInformationEx(RelationCache, None, &mut len); }
    if len == 0 { return out; }
    // The returned records vary in size. The full union can be larger than
    // an individual cache record, so only read the fields present in that record.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    unsafe {
        if GetLogicalProcessorInformationEx(RelationCache, Some(buf.as_mut_ptr().cast()), &mut len).is_err() {
            return out;
        }
    }
    const LEVEL: usize = std::mem::offset_of!(SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, Anonymous.Cache.Level);
    const SIZE: usize = std::mem::offset_of!(SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, Anonymous.Cache.CacheSize);
    // Windows x64 is little-endian. Each header contains relationship and size.
    let mut bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), size_of_val(buf.as_slice())) };
    bytes = &bytes[..bytes.len().min(len as usize)];
    while let Some(header) = bytes.first_chunk::<8>() {
        let size = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
        if size < SIZE + 4 || size > bytes.len() { break; }
        let (record, rest) = bytes.split_at(size);
        bytes = rest;
        let level = record[LEVEL] as usize;
        if level > 0 && record[..4] == RelationCache.0.to_le_bytes() {
            if level > out.len() { out.resize(level, 0); }
            out[level - 1] += u64::from(u32::from_le_bytes(record[SIZE..SIZE + 4].try_into().unwrap()));
        }
    }
    out
}

/// PROCESSOR_POWER_INFORMATION
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PowerInfo {
    number: u32,
    max_mhz: u32,
    current_mhz: u32,
    mhz_limit: u32,
    max_idle_state: u32,
    current_idle_state: u32,
}

/// Current clock of each logical processor from the power manager, MHz; for Windows 7 and 8,
/// which lack the "% Processor Performance" counter. Coarse (the P-state, not turbo bins).
pub fn current_clocks() -> Vec<u32> {
    let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).max(1);
    let mut v = vec![PowerInfo::default(); n.max(64)];
    let size = (v.len() * std::mem::size_of::<PowerInfo>()) as u32;
    let st = unsafe { CallNtPowerInformation(ProcessorInformation, None, 0, Some(v.as_mut_ptr() as *mut _), size) };
    if st.is_err() {
        return Vec::new();
    }
    let out: Vec<u32> = v.iter().take(n).map(|p| p.current_mhz).collect();
    if out.iter().all(|m| *m == 0) {
        return Vec::new();
    }
    out
}

fn base_clock() -> Option<u32> {
    let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).max(1);
    let mut v = vec![PowerInfo::default(); n.max(64)];
    let size = (v.len() * std::mem::size_of::<PowerInfo>()) as u32;
    let st = unsafe { CallNtPowerInformation(ProcessorInformation, None, 0, Some(v.as_mut_ptr() as *mut _), size) };
    if st.is_err() {
        return None;
    }
    v.iter().map(|p| p.max_mhz).max().filter(|m| *m > 0)
}

fn cpuid(leaf: u32, sub: u32) -> (u32, u32, u32, u32) {
    use std::arch::x86_64::__cpuid_count;
    let r = __cpuid_count(leaf, sub);
    (r.eax, r.ebx, r.ecx, r.edx)
}

fn boost_clock() -> Option<u32> {
    // leaf 0x16 (processor frequency information) exists on Intel since Skylake
    let (max_leaf, ..) = cpuid(0, 0);
    if max_leaf < 0x16 {
        return None;
    }
    let (_, max, ..) = cpuid(0x16, 0);
    let max = max & 0xFFFF;
    (max > 0).then_some(max)
}

/// CPUID leaf 1, ECX bit 31: set by every hypervisor for the OS it runs.
fn hypervisor() -> bool {
    cpuid(1, 0).2 >> 31 & 1 == 1
}

fn virtualization() -> Option<bool> {
    // PF_VIRT_FIRMWARE_ENABLED exists from Windows 8; Windows 7 always answers false
    if crate::util::windows_build() < 9200 {
        return None;
    }
    Some(unsafe { IsProcessorFeaturePresent(PROCESSOR_FEATURE_ID(21)) }.as_bool())
}

/// Installed RAM the OS does not see (firmware, integrated graphics, reservations), bytes.
pub fn hardware_reserved(visible: u64) -> u64 {
    let mut kb = 0u64;
    if unsafe { GetPhysicallyInstalledSystemMemory(&mut kb) }.is_err() {
        return 0;
    }
    (kb * 1024).saturating_sub(visible)
}

/// SYSTEM_PAGEFILE_INFORMATION
#[repr(C)]
struct PageFileInfo {
    next_entry_offset: u32,
    total_size: u32,
    total_in_use: u32,
    peak_usage: u32,
    name_len: u16,
    name_max: u16,
    name: *const u16,
}

/// (in use, size) over all page files, bytes; (0, 0) without a page file.
pub fn page_file() -> (u64, u64) {
    let page = 4096u64;
    let mut buf = vec![0u8; 4096];
    let mut ret = 0u32;
    // SystemPageFileInformation = 18
    let st = unsafe { NtQuerySystemInformation(SYSTEM_INFORMATION_CLASS(18), buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut ret) };
    if st.is_err() || ret == 0 {
        return (0, 0);
    }
    let (mut used, mut total) = (0u64, 0u64);
    let mut off = 0usize;
    while off + std::mem::size_of::<PageFileInfo>() <= buf.len() {
        let p = unsafe { &*(buf.as_ptr().add(off) as *const PageFileInfo) };
        used += p.total_in_use as u64 * page;
        total += p.total_size as u64 * page;
        if p.next_entry_offset == 0 {
            break;
        }
        off += p.next_entry_offset as usize;
    }
    (used, total)
}
