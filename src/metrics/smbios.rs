//! CPU capabilities and physical memory (SMBIOS types 4, 16 and 17) from GetSystemFirmwareTable.

use windows::Win32::System::SystemInformation::{GetSystemFirmwareTable, RSMB};

#[derive(Clone, Debug)]
pub struct MemModule {
    pub slot: String,
    pub bank: String,
    pub mem_type: &'static str,
    /// rated speed, MT/s
    pub speed: u32,
    /// configured speed, MT/s (0 when the table does not carry it)
    pub configured_speed: u32,
    #[expect(dead_code, reason = "The --diag report includes this through Debug")]
    pub manufacturer: String,
    #[expect(dead_code, reason = "The --diag report includes this through Debug")]
    pub part: String,
    pub size: u64,
}

fn type_name(t: u8) -> &'static str {
    match t {
        0x03 => "DRAM",
        0x0F => "SDRAM",
        0x12 => "DDR",
        0x13 => "DDR2",
        0x14 => "DDR2 FB-DIMM",
        0x18 => "DDR3",
        0x1A => "DDR4",
        0x1B => "LPDDR",
        0x1C => "LPDDR2",
        0x1D => "LPDDR3",
        0x1E => "LPDDR4",
        0x20 => "HBM",
        0x21 => "HBM2",
        0x22 => "DDR5",
        0x23 => "LPDDR5",
        0x24 => "HBM3",
        _ => "",
    }
}

fn raw_table() -> Option<Vec<u8>> {
    unsafe {
        let size = GetSystemFirmwareTable(RSMB, 0, None);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let got = GetSystemFirmwareTable(RSMB, 0, Some(&mut buf));
        if got == 0 || got > size {
            return None;
        }
        buf.truncate(got as usize);
        Some(buf)
    }
}

/// String `index` (1-based) from the string area that follows a formatted structure.
/// BIOS defaults left in the memory fields ("Manufacturer00", "ModulePartNumber00",
/// "Undefined", "Unknown", all zeros or FF) read as empty.
fn placeholder(s: String) -> String {
    let l = s.to_ascii_lowercase();
    let junk = l.is_empty()
        || l.starts_with("manufacturer")
        || l.starts_with("modulepartnumber")
        || l.starts_with("partnum")
        || l == "undefined"
        || l == "unknown"
        || l == "not specified"
        || l.chars().all(|c| c == '0' || c == 'f' || c == ' ');
    if junk { String::new() } else { s }
}

fn smbios_string(strings: &[u8], index: u8) -> String {
    if index == 0 {
        return String::new();
    }
    let mut n = 1u8;
    let mut start = 0usize;
    for (i, b) in strings.iter().enumerate() {
        if *b == 0 {
            if n == index {
                return String::from_utf8_lossy(&strings[start..i]).trim().to_string();
            }
            n += 1;
            start = i + 1;
            if i + 1 < strings.len() && strings[i + 1] == 0 {
                break;
            }
        }
    }
    String::new()
}

#[derive(Default)]
pub struct HardwareInfo {
    pub mem_modules: Vec<MemModule>,
    pub mem_ecc: Option<bool>,
    pub smt_supported: Option<bool>,
}

/// Read CPU and memory records in one pass at startup.
pub fn hardware_info() -> HardwareInfo {
    let Some(raw) = raw_table() else { return Default::default() };
    // RawSMBIOSData: Used20CallingMethod, MajorVersion, MinorVersion, DmiRevision, Length (u32), table...
    let Some((header, bytes)) = raw.split_first_chunk::<8>() else { return Default::default() };
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    bytes.get(..len).map(parse_hardware).unwrap_or_default()
}

fn word(record: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([record[offset], record[offset + 1]])
}

/// SMBIOS Type 4, DSP0134 §7.5.9. Hardware Thread describes capability,
/// independent of which threads firmware or the OS currently enables.
fn smt_support(records: &[&[u8]]) -> Option<bool> {
    let mut populated = false;
    let mut unknown = false;
    for &cpu in records.iter().filter(|r| r[0] == 4) {
        let Some(status) = cpu.get(0x18) else { unknown = true; continue };
        if status & 0x40 == 0 { continue; } // empty socket
        populated = true;
        // DSP0134 table 26: FFh means 255 on older structures without an
        // extended count. A partial, zero or reserved extension is unknown.
        let count = |offset: usize, extended: usize| {
            match *cpu.get(offset)? {
                0 => None,
                0xff if cpu.len() > extended => {
                    let n = u16::from_le_bytes(cpu.get(extended..extended + 2)?.try_into().ok()?);
                    (255..u16::MAX).contains(&n).then_some(n)
                }
                n => Some(u16::from(n)),
            }
        };
        if let (Some(cores), Some(threads)) = (count(0x23, 0x2a), count(0x25, 0x2e))
            && threads > cores {
            return Some(true);
        }
        if cpu.len() < 0x28 {
            unknown = true;
            continue;
        }
        let flags = word(cpu, 0x26);
        if flags & 0x02 != 0 || flags & 0x03fc == 0 {
            unknown = true;
        } else if flags & 0x10 != 0 {
            return Some(true);
        }
    }
    (populated && !unknown).then_some(false)
}

/// Type 17 sizes are in KiB or MiB. 7FFFh delegates to the extended size.
fn device_size(device: &[u8]) -> Option<u64> {
    match word(device, 0x0C) {
        0 => Some(0),
        0xFFFF | 0x8000 => None,
        0x7FFF => {
            let ext = u32::from_le_bytes(device.get(0x1C..0x20)?.try_into().ok()?) & 0x7FFF_FFFF;
            (ext > 0).then_some(u64::from(ext) << 20)
        }
        size if size & 0x8000 != 0 => Some(u64::from(size & 0x7FFF) << 10),
        size => Some(u64::from(size) << 20),
    }
}

/// DMTF DSP0134 §§7.17–7.18. Type 16 identifies the correction method. Extra
/// bits on a Type 17 device alone could be parity, and DDR5 on-die ECC says
/// nothing about protection on the memory bus. Require consistent evidence
/// across populated system RAM slots, in either firmware record order.
fn system_ecc(records: &[&[u8]]) -> Option<bool> {
    let mut arrays = std::collections::BTreeMap::new();
    for &array in records.iter().filter(|r| r[0] == 16) {
        if array.len() < 0x0F {
            return None;
        }
        let slots = word(array, 0x0D);
        if slots == 0 || arrays.insert(word(array, 2), (array[5], array[6], slots)).is_some() {
            return None;
        }
    }

    let mut result = None;
    for &device in records.iter().filter(|r| r[0] == 17) {
        if device.len() < 0x15 {
            return None;
        }
        let (usage, correction, remaining) = arrays.get_mut(&word(device, 4))?;
        *remaining = remaining.checked_sub(1)?;
        if matches!(*usage, 4..=7) || device_size(device)? == 0 {
            continue; // empty slot or a non-system array (video, flash, NVRAM, cache)
        }
        let total = word(device, 8);
        let data = word(device, 0x0A);
        if *usage != 3 || total == u16::MAX || data == 0 || total < data {
            return None;
        }
        let ecc = match *correction {
            5 | 6 if total > data => true, // single-bit or multi-bit ECC
            3 if total == data => false,   // no hardware correction
            4 | 7 => false,                // parity and CRC only detect errors
            _ => return None,
        };
        if result.is_some_and(|previous| previous != ecc) {
            return None;
        }
        result = Some(ecc);
    }
    if arrays.values().any(|&(usage, _, missing)| usage == 3 && missing != 0) {
        return None;
    }
    result
}

fn parse_hardware(table: &[u8]) -> HardwareInfo {
    let mut out = HardwareInfo::default();
    let mut records = Vec::new();
    let mut off = 0usize;
    while off < table.len() {
        if off + 4 > table.len() {
            return out;
        }
        let stype = table[off];
        let len = table[off + 1] as usize;
        if len < 4 || off + len > table.len() {
            return out;
        }
        let formatted = &table[off..off + len];
        // strings: NUL-terminated, the area ends with an extra NUL
        let mut end = off + len;
        while end + 1 < table.len() && !(table[end] == 0 && table[end + 1] == 0) {
            end += 1;
        }
        if end + 2 > table.len() {
            return out;
        }
        let strings = &table[off + len..end + 2];
        if stype == 127 {
            break;
        }
        if matches!(stype, 4 | 16 | 17) {
            records.push(formatted);
        }
        if stype == 17 && len >= 0x15 {
            let u16_at = |o| word(formatted, o);
            if let Some(size) = device_size(formatted).filter(|&n| n > 0) {
                out.mem_modules.push(MemModule {
                    slot: smbios_string(strings, formatted[0x10]),
                    bank: smbios_string(strings, formatted[0x11]),
                    mem_type: type_name(formatted[0x12]),
                    speed: if len >= 0x17 { u16_at(0x15) as u32 } else { 0 },
                    configured_speed: if len >= 0x22 { u16_at(0x20) as u32 } else { 0 },
                    manufacturer: placeholder(if len >= 0x18 { smbios_string(strings, formatted[0x17]) } else { String::new() }),
                    part: placeholder(if len >= 0x1B { smbios_string(strings, formatted[0x1A]) } else { String::new() }),
                    size,
                });
            }
        }
        off = end + 2;
    }
    out.mem_ecc = system_ecc(&records);
    out.smt_supported = smt_support(&records);
    out
}

/// Channel id of a module from its locator strings: "Controller0-ChannelB-DIMM0" -> "0B",
/// "ChannelA-DIMM1" -> "A", "DIMM_B2" -> "B". None when the strings say nothing about it.
fn channel_id(m: &MemModule) -> Option<String> {
    for s in [&m.bank, &m.slot] {
        let lower = s.to_ascii_lowercase();
        if let Some(p) = lower.find("channel") {
            let rest = &lower[p + 7..];
            let rest = rest.trim_start_matches(|c: char| c == ' ' || c == '_' || c == '-' || c == '#');
            let id: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
            if id.is_empty() {
                continue;
            }
            let ctrl = lower.find("controller").map(|q| {
                let r = &lower[q + 10..];
                r.chars().take_while(|c| c.is_ascii_digit()).collect::<String>()
            });
            return Some(format!("{}{}", ctrl.unwrap_or_default(), id));
        }
    }
    // "DIMM_A1", "DIMM A2", "DIMM-B1": the letter is the channel
    let lower = m.slot.to_ascii_lowercase();
    if let Some(p) = lower.find("dimm") {
        let rest = lower[p + 4..].trim_start_matches(|c: char| c == ' ' || c == '_' || c == '-');
        let mut it = rest.chars();
        if let (Some(a), Some(b)) = (it.next(), it.next()) {
            if a.is_ascii_alphabetic() && b.is_ascii_digit() {
                return Some(a.to_string());
            }
        }
    }
    None
}

/// Number of memory channels in use: distinct channel ids of the populated modules.
pub fn channels(modules: &[MemModule]) -> Option<usize> {
    let mut ids: Vec<String> = Vec::new();
    for m in modules {
        let id = channel_id(m)?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    if ids.is_empty() {
        None
    } else {
        Some(ids.len())
    }
}

/// "DDR5 6000 MT/s, 2 x 16 GiB" style summary, or None without SMBIOS data.
pub fn summary(modules: &[MemModule]) -> Option<String> {
    let first = modules.first()?;
    let speed = if first.configured_speed > 0 { first.configured_speed } else { first.speed };
    let mut s = String::new();
    if !first.mem_type.is_empty() {
        s.push_str(first.mem_type);
    }
    if speed > 0 {
        if !s.is_empty() {
            s.push(' ');
        }
        s.push_str(&format!("{speed} MT/s"));
    }
    let same = modules.iter().all(|m| m.size == first.size);
    let sizes = if same {
        format!("{} \u{00D7} {}", modules.len(), crate::util::format_bytes(first.size))
    } else {
        modules.iter().map(|m| crate::util::format_bytes(m.size)).collect::<Vec<_>>().join(" + ")
    };
    if !s.is_empty() {
        s.push_str(", ");
    }
    s.push_str(&sizes);
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_memory(table: &[u8]) -> (Vec<MemModule>, Option<bool>) {
        let info = parse_hardware(table);
        (info.mem_modules, info.mem_ecc)
    }

    // Both helpers include the double-NUL terminator of the string area.
    fn array(handle: u16, usage: u8, correction: u8, slots: u16) -> Vec<u8> {
        let mut r = vec![0; 0x0F + 2];
        r[..2].copy_from_slice(&[16, 0x0F]);
        r[2..4].copy_from_slice(&handle.to_le_bytes());
        r[5] = usage;
        r[6] = correction;
        r[0x0D..0x0F].copy_from_slice(&slots.to_le_bytes());
        r
    }

    fn device(array: u16, total: u16, data: u16) -> Vec<u8> {
        let mut r = vec![0; 0x15 + 2];
        r[..2].copy_from_slice(&[17, 0x15]);
        r[4..6].copy_from_slice(&array.to_le_bytes());
        r[8..10].copy_from_slice(&total.to_le_bytes());
        r[10..12].copy_from_slice(&data.to_le_bytes());
        r[12..14].copy_from_slice(&8192u16.to_le_bytes());
        r[0x12] = 0x22; // DDR5, irrespective of bus ECC
        r
    }

    #[test]
    fn smt_support_respects_the_capability_bit_and_ignores_empty_sockets() {
        let mut cpu = [0u8; 0x32 + 2];
        cpu[..2].copy_from_slice(&[4, 0x32]);
        cpu[0x18] = 0x41;
        cpu[0x23] = 8;
        cpu[0x25] = 8;
        cpu[0x26] = 0x0c; // 64-bit, multi-core
        let mut empty = cpu;
        empty[0x18] = 0;
        empty[0x26] |= 0x10;
        assert_eq!(parse_hardware(&empty).smt_supported, None);
        assert_eq!(parse_hardware(&[cpu, empty].concat()).smt_supported, Some(false));
        cpu[0x26] |= 0x10; // SMT supported, one thread currently available per core
        assert_eq!(parse_hardware(&cpu).smt_supported, Some(true));
        for flags in [0, 2] {
            cpu[0x26] = flags;
            assert_eq!(parse_hardware(&cpu).smt_supported, None);
        }
        cpu[0x25] = 12; // hybrid processor
        assert_eq!(parse_hardware(&cpu).smt_supported, Some(true));
        cpu[0x23] = 0xff;
        cpu[0x25] = 0xff;
        cpu[0x2a..0x2c].copy_from_slice(&256u16.to_le_bytes());
        cpu[0x2e..0x30].copy_from_slice(&512u16.to_le_bytes());
        assert_eq!(parse_hardware(&cpu).smt_supported, Some(true));
        for end in 0..cpu.len() {
            assert_eq!(parse_hardware(&cpu[..end]).smt_supported, None);
        }
    }

    #[test]
    fn smt_legacy_counts_are_literal_only_when_the_extension_is_absent() {
        let mut cpu = [0u8; 0x30];
        cpu[0] = 4;
        cpu[0x18] = 0x41;
        cpu[0x23] = 128;
        cpu[0x25] = 0xff;
        cpu[0x26] = 2; // capabilities unknown, rely on the counts
        assert_eq!(smt_support(&[&cpu[..0x28]]), Some(true));
        assert_eq!(smt_support(&[&cpu[..0x2f]]), None);
        assert_eq!(smt_support(&[&cpu]), None);
        cpu[0x2e..].copy_from_slice(&u16::MAX.to_le_bytes());
        assert_eq!(smt_support(&[&cpu]), None);
    }

    #[test]
    fn system_ecc_uses_the_correction_method_and_the_memory_bus() {
        for (method, total, expected) in [
            (5, 72, true), (6, 80, true), (3, 64, false), (4, 72, false), (7, 64, false),
        ] {
            let (modules, ecc) = parse_memory(&[device(1, total, 64), array(1, 3, method, 1)].concat());
            assert_eq!(ecc, Some(expected));
            assert_eq!(modules[0].mem_type, "DDR5");
            assert_eq!(modules[0].size, 8 << 30);
        }
    }

    #[test]
    fn extended_sizes_must_be_present_before_counting_a_module() {
        let mut slot = device(1, 72, 64);
        slot[12..14].copy_from_slice(&0x7FFFu16.to_le_bytes());
        let (modules, ecc) = parse_memory(&[array(1, 3, 5, 1), slot.clone()].concat());
        assert!(modules.is_empty() && ecc.is_none());
        slot.resize(0x22 + 2, 0);
        slot[1] = 0x22;
        slot[0x1C..0x20].copy_from_slice(&32768u32.to_le_bytes());
        let (modules, ecc) = parse_memory(&[array(1, 3, 5, 1), slot].concat());
        assert_eq!(modules[0].size, 32 << 30);
        assert_eq!(ecc, Some(true));
    }

    #[test]
    fn only_populated_system_memory_arrays_affect_ecc() {
        let mut empty = device(1, u16::MAX, u16::MAX);
        empty[12..14].fill(0);
        let records = [
            array(1, 3, 5, 2), empty, device(1, 72, 64),
            array(2, 4, 3, 1), device(2, 64, 64), // video memory
        ];
        assert_eq!(parse_memory(&records.concat()).1, Some(true));
        let mixed = [records.concat(), array(3, 3, 3, 1), device(3, 64, 64)].concat();
        assert_eq!(parse_memory(&mixed).1, None);
    }

    #[test]
    fn incomplete_or_conflicting_firmware_never_guesses_ecc() {
        for (method, total, data) in [
            (0, 64, 64), (1, 72, 64), (2, 64, 64), (2, 72, 64),
            (3, 72, 64), (5, 64, 64), (6, 32, 64), (5, u16::MAX, 64), (3, 64, u16::MAX),
        ] {
            assert_eq!(parse_memory(&[array(1, 3, method, 1), device(1, total, data)].concat()).1, None);
        }
        assert_eq!(parse_memory(&device(1, 72, 64)).1, None);
        assert_eq!(parse_memory(&[array(1, 3, 5, 1), device(2, 72, 64)].concat()).1, None);
        assert_eq!(parse_memory(&[array(1, 3, 5, 2), device(1, 72, 64)].concat()).1, None);
        let table = [array(1, 3, 5, 1), device(1, 72, 64)].concat();
        for end in 0..table.len() {
            assert_eq!(parse_memory(&table[..end]).1, None);
        }
    }

    #[test]
    #[ignore]
    fn installed_memory_ecc() {
        let info = hardware_info();
        println!("Installed memory modules: {}, system ECC: {:?}", info.mem_modules.len(), info.mem_ecc);
    }
}
