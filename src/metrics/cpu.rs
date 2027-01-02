//! Per-core CPU usage through NtQuerySystemInformation(SystemProcessorPerformanceInformation),
//! the same source the classic Task Manager uses.

use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessorPerformanceInformation};
use windows::Win32::System::SystemServices::LTP_PC_SMT;
use windows::Win32::System::SystemInformation::{GetLogicalProcessorInformationEx, GetSystemInfo, LOGICAL_PROCESSOR_RELATIONSHIP, RelationProcessorCore, RelationProcessorPackage, SYSTEM_INFO};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcPerf {
    idle: i64,
    kernel: i64,
    user: i64,
    dpc: i64,
    interrupt: i64,
    interrupt_count: u32,
}

pub struct Cpu {
    prev: Vec<ProcPerf>,
    pub cores: Vec<f32>,
    pub total: f32,
    pub system: f32,
    pub user: f32,
    pub name: String,
    /// model name per package (socket), in package order
    pub socket_names: Vec<String>,
    /// EfficiencyClass per logical processor (higher = faster core; hybrid Intel: P = 1, E = 0).
    pub classes: Vec<u8>,
    /// Package (socket) index per logical processor.
    pub packages: Vec<u8>,
    /// true for a logical processor that is the second (or later) thread of a physical core:
    /// SMT / Hyper-Threading
    pub smt: Vec<bool>,
    /// None when Windows did not return a complete core topology.
    pub smt_enabled: Option<bool>,
}

/// Read the Windows core records once for both the bar layout and the CPU card.
/// The chart samples group zero, but SMT can be active in any processor group.
struct Topology {
    classes: Vec<u8>,
    packages: Vec<u8>,
    siblings: Vec<bool>,
    smt_enabled: Option<bool>,
}

impl Topology {
    fn new(n: usize) -> Self {
        Self { classes: vec![0; n], packages: vec![0; n], siblings: vec![false; n], smt_enabled: None }
    }

    fn read(&mut self, kind: LOGICAL_PROCESSOR_RELATIONSHIP) {
        let mut len = 0u32;
        unsafe { let _ = GetLogicalProcessorInformationEx(kind, None, &mut len); }
        if len == 0 { return; }
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        unsafe {
            if GetLogicalProcessorInformationEx(kind, Some(buf.as_mut_ptr().cast()), &mut len).is_err() {
                return;
            }
            // The variable-length records are 8-byte aligned on Windows x64.
            let bytes = std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), size_of_val(buf.as_slice()));
            if let Some(data) = bytes.get(..len as usize) {
                self.parse(kind, data);
            }
        }
    }

    fn parse(&mut self, kind: LOGICAL_PROCESSOR_RELATIONSHIP, mut bytes: &[u8]) {
        // Stage group zero on the stack. A truncated later record must not
        // leave half a core layout or a fictitious socket in the chart.
        let cores = kind == RelationProcessorCore;
        let mut ids = [0u8; 64];
        let mut siblings = [false; 64];
        let mut seen = 0u64;
        let mut other_groups = false;
        let mut entry = 0u8;
        let mut enabled = false;
        while !bytes.is_empty() {
            // Header followed by PROCESSOR_RELATIONSHIP and its GROUP_AFFINITY array.
            let Some(header) = bytes.first_chunk::<32>() else { return };
            let size = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
            let groups = u16::from_le_bytes([header[30], header[31]]) as usize;
            if header[..4] != kind.0.to_le_bytes() || groups == 0 || (cores && groups != 1)
                || size < 32 + 16 * groups || size > bytes.len() {
                return;
            }
            let (affinities, _) = bytes[32..32 + 16 * groups].as_chunks::<16>();
            for affinity in affinities {
                let mut mask = u64::from_le_bytes(affinity[..8].try_into().unwrap());
                let group = u16::from_le_bytes([affinity[8], affinity[9]]);
                if mask == 0 { return; }
                if cores {
                    enabled |= header[8] & LTP_PC_SMT as u8 != 0 || mask.count_ones() > 1;
                }
                if group != 0 {
                    other_groups = true;
                    continue;
                }
                if seen & mask != 0 { return; }
                seen |= mask;
                let first = mask.trailing_zeros();
                while mask != 0 {
                    let bit = mask.trailing_zeros();
                    let i = bit as usize;
                    if cores {
                        ids[i] = header[9];
                        siblings[i] = bit != first;
                    } else {
                        ids[i] = entry;
                    }
                    mask &= mask - 1;
                }
            }
            entry = entry.saturating_add(1);
            bytes = &bytes[size..];
        }
        // GetSystemInfo counts the caller's group. Only on a single-group
        // system can we use that count to check group zero for missing cores.
        let n = self.classes.len();
        if seen == 0 || n > ids.len() || (!other_groups && seen.count_ones() as usize != n) { return; }
        if cores {
            self.classes.copy_from_slice(&ids[..n]);
            self.siblings.copy_from_slice(&siblings[..n]);
            self.smt_enabled = Some(enabled);
        } else {
            self.packages.copy_from_slice(&ids[..n]);
        }
    }
}

impl Cpu {
    pub fn new() -> Self {
        let n = unsafe {
            let mut si = SYSTEM_INFO::default();
            GetSystemInfo(&mut si);
            si.dwNumberOfProcessors.max(1) as usize
        };
        let name_of = |i: usize| {
            crate::util::reg_sz_hklm(&format!(r"HARDWARE\DESCRIPTION\System\CentralProcessor\{i}"), "ProcessorNameString")
                .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                .unwrap_or_default()
        };
        let name = name_of(0);
        let mut topology = Topology::new(n);
        topology.read(RelationProcessorCore);
        topology.read(RelationProcessorPackage);
        let Topology { classes, packages, siblings: smt, smt_enabled } = topology;
        // the registry keys follow the logical processor numbers: the first one of each package
        let sockets = packages.iter().cloned().max().map_or(1, |m| m as usize + 1);
        let socket_names = (0..sockets)
            .map(|p| packages.iter().position(|&x| x as usize == p).map(name_of).filter(|s| !s.is_empty()).unwrap_or_else(|| name.clone()))
            .collect();
        let mut c = Self {
            prev: vec![ProcPerf::default(); n], cores: vec![0.0; n], total: 0.0, system: 0.0, user: 0.0,
            name, socket_names, classes, packages, smt, smt_enabled,
        };
        let _ = c.query(); // prime
        c
    }

    fn query(&mut self) -> Option<Vec<ProcPerf>> {
        let n = self.prev.len();
        let mut buf = vec![ProcPerf::default(); n];
        let mut ret = 0u32;
        let status = unsafe {
            NtQuerySystemInformation(
                SystemProcessorPerformanceInformation,
                buf.as_mut_ptr() as *mut _,
                (n * std::mem::size_of::<ProcPerf>()) as u32,
                &mut ret,
            )
        };
        if status.is_err() {
            return None;
        }
        let got = (ret as usize / std::mem::size_of::<ProcPerf>()).min(n);
        buf.truncate(got);
        let out = buf.clone();
        self.prev = buf;
        Some(out)
    }

    pub fn update(&mut self) {
        let prev = self.prev.clone();
        let Some(cur) = self.query() else { return };
        let n = cur.len().min(prev.len());
        self.cores.resize(n, 0.0);
        let mut busy_sum = 0f64;
        let mut sys_sum = 0f64;
        let mut user_sum = 0f64;
        let mut total_sum = 0f64;
        for i in 0..n {
            // kernel time includes idle time
            let kernel = cur[i].kernel - prev[i].kernel;
            let user = cur[i].user - prev[i].user;
            let idle = cur[i].idle - prev[i].idle;
            let total = kernel + user;
            let busy = (total - idle).max(0);
            let u = if total > 0 { busy as f64 / total as f64 } else { 0.0 };
            self.cores[i] = u.clamp(0.0, 1.0) as f32;
            busy_sum += busy as f64;
            sys_sum += (kernel - idle).max(0) as f64;
            user_sum += user.max(0) as f64;
            total_sum += total as f64;
        }
        if total_sum > 0.0 {
            self.total = (busy_sum / total_sum).clamp(0.0, 1.0) as f32;
            self.system = (sys_sum / total_sum).clamp(0.0, 1.0) as f32;
            self.user = (user_sum / total_sum).clamp(0.0, 1.0) as f32;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relation(kind: LOGICAL_PROCESSOR_RELATIONSHIP, group: u16, mask: u64, class: u8) -> [u8; 48] {
        let mut r = [0; 48];
        r[..4].copy_from_slice(&kind.0.to_le_bytes());
        r[4] = 48;
        r[8] = u8::from(kind == RelationProcessorCore && mask.count_ones() > 1);
        r[9] = class;
        r[30] = 1;
        r[32..40].copy_from_slice(&mask.to_le_bytes());
        r[40..42].copy_from_slice(&group.to_le_bytes());
        r
    }

    #[test]
    fn smt_uses_all_groups_but_preserves_the_visible_core_order() {
        let mut t = Topology::new(4);
        let cores = [
            relation(RelationProcessorCore, 0, 0b0101, 1),
            relation(RelationProcessorCore, 0, 0b0010, 0),
            relation(RelationProcessorCore, 0, 0b1000, 0),
        ];
        t.parse(RelationProcessorCore, cores.as_flattened());
        t.parse(RelationProcessorPackage, &relation(RelationProcessorPackage, 0, 0b1111, 0));
        assert_eq!(t.smt_enabled, Some(true));
        assert_eq!(t.classes, [1, 0, 1, 0]);
        assert_eq!(t.siblings, [false, false, true, false]);
        assert_eq!(t.packages, [0; 4]);

        let mut t = Topology::new(1);
        let other_group = [relation(RelationProcessorCore, 0, 1, 0), relation(RelationProcessorCore, 1, 3, 1)];
        t.parse(RelationProcessorCore, other_group.as_flattened());
        assert_eq!(t.smt_enabled, Some(true));
        assert_eq!(t.siblings, [false]);
        assert_eq!(t.classes, [0]);
    }

    #[test]
    fn missing_core_records_do_not_turn_zero_filled_ids_into_smt_siblings() {
        let cores = [relation(RelationProcessorCore, 0, 1, 0), relation(RelationProcessorCore, 0, 2, 0)];
        let mut t = Topology::new(2);
        t.parse(RelationProcessorCore, cores.as_flattened());
        assert_eq!(t.smt_enabled, Some(false));
        for bytes in [&[][..], &cores.as_flattened()[..95], &[0; 48][..]] {
            let mut t = Topology::new(2);
            t.parse(RelationProcessorCore, bytes);
            assert_eq!(t.smt_enabled, None);
            assert_eq!(t.siblings, [false; 2]);
        }
    }

    #[test]
    fn incomplete_topology_never_publishes_partial_core_or_socket_data() {
        let pair = relation(RelationProcessorCore, 0, 3, 1);
        let single = relation(RelationProcessorCore, 0, 1, 0);
        for bytes in [
            single.to_vec(),
            [pair, single].concat(),
            [pair, single].as_flattened()[..95].to_vec(),
        ] {
            let mut t = Topology::new(2);
            t.parse(RelationProcessorCore, &bytes);
            assert_eq!(t.smt_enabled, None);
            assert_eq!(t.siblings, [false; 2]);
            assert_eq!(t.classes, [0; 2]);
        }
        let mut t = Topology::new(2);
        t.parse(RelationProcessorCore, &pair);
        let packages = [relation(RelationProcessorPackage, 0, 1, 0), relation(RelationProcessorPackage, 0, 2, 0)];
        let mut truncated = packages.concat();
        truncated.push(0);
        t.parse(RelationProcessorPackage, &truncated);
        assert_eq!(t.packages, [0; 2]);
        assert_eq!(t.smt_enabled, Some(true));
        t.parse(RelationProcessorPackage, packages.as_flattened());
        assert_eq!(t.packages, [0, 1]);
    }
}
