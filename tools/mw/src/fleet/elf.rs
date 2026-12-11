//! The no-fuse guard for images written through a debug probe.
//!
//! design.md NF1–NF5: nothing here may write fuses, OTP or option bytes.
//! A debug probe writes wherever an ELF says, so before `probe-rs` sees an
//! image every address it would load is checked against the chip's
//! forbidden range (the nRF52's UICR/FICR at 0x1000_0000 and above, the
//! STM32's system memory, OTP and option bytes in 0x1FFF_0000..). The
//! justfile did this with `readelf | awk`; this is the same check on the
//! ELF32 headers themselves — section addresses **and** the physical
//! addresses of loadable segments, which is what a flasher actually
//! writes.

/// An inclusive address range that must never be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Forbidden {
    pub lo: u32,
    pub hi: u32,
    /// What lives there, for the refusal.
    pub what: &'static str,
}

/// nRF52833: UICR, FICR and everything else from 0x1000_0000 up to RAM.
pub const NRF52: Forbidden = Forbidden {
    lo: 0x1000_0000,
    hi: 0x1FFF_FFFF,
    what: "UICR/FICR",
};

/// STM32G0: system memory, the OTP area and the option bytes.
pub const STM32G0: Forbidden = Forbidden {
    lo: 0x1FFF_0000,
    hi: 0x1FFF_FFFF,
    what: "system memory, OTP, option bytes",
};

fn u16le(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32le(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn overlaps(addr: u32, size: u32, f: Forbidden) -> bool {
    let end = addr.saturating_add(size.saturating_sub(1));
    size > 0 && addr <= f.hi && end >= f.lo
}

/// Checks a little-endian ELF32 image. `Ok(())` when nothing it carries
/// lands in `forbidden`; `Err` names the first offender, or says why the
/// file could not be read as ELF32 (an unreadable image is refused, not
/// waved through).
pub fn check(image: &[u8], forbidden: Forbidden) -> Result<(), String> {
    const TRUNC: &str = "not a complete ELF32 file (truncated header table)";
    if image.get(..4) != Some(b"\x7fELF") {
        return Err("not an ELF file".into());
    }
    if image.get(4) != Some(&1) || image.get(5) != Some(&1) {
        return Err("not a little-endian ELF32 file".into());
    }
    let h32 = |at| u32le(image, at).ok_or(TRUNC);
    let h16 = |at| u16le(image, at).map(usize::from).ok_or(TRUNC);
    let (phoff, shoff) = (h32(28)? as usize, h32(32)? as usize);
    let (phentsize, phnum) = (h16(42)?, h16(44)?);
    let (shentsize, shnum) = (h16(46)?, h16(48)?);
    let refuse = |kind: &str, addr: u32, size: u32| {
        Err(format!(
            "a {kind} at 0x{addr:08x} (0x{size:x} bytes) lies in 0x{:08x}-0x{:08x} ({}): refusing to flash",
            forbidden.lo, forbidden.hi, forbidden.what
        ))
    };
    for i in 0..phnum {
        let at = phoff + i * phentsize;
        let (ty, paddr, filesz) = (h32(at)?, h32(at + 12)?, h32(at + 16)?);
        // PT_LOAD with bytes in the file: what a flasher writes.
        if ty == 1 && overlaps(paddr, filesz, forbidden) {
            return refuse("loadable segment", paddr, filesz);
        }
    }
    for i in 0..shnum {
        let at = shoff + i * shentsize;
        let (ty, flags, addr, size) = (h32(at + 4)?, h32(at + 8)?, h32(at + 12)?, h32(at + 20)?);
        // SHF_ALLOC and not SHT_NULL: a section with an address of its own.
        if ty != 0 && flags & 2 != 0 && overlaps(addr, size, forbidden) {
            return refuse("section", addr, size);
        }
    }
    Ok(())
}

/// A minimal ELF32 for tests: one PT_LOAD segment and one allocated
/// section, at the given addresses.
#[cfg(test)]
pub fn test_image(seg_paddr: u32, seg_filesz: u32, sec_addr: u32, sec_size: u32) -> Vec<u8> {
    let mut e = vec![0u8; 52 + 32 + 2 * 40];
    e[..4].copy_from_slice(b"\x7fELF");
    e[4] = 1; // ELFCLASS32
    e[5] = 1; // little endian
    let put32 =
        |e: &mut Vec<u8>, at: usize, v: u32| e[at..at + 4].copy_from_slice(&v.to_le_bytes());
    let put16 =
        |e: &mut Vec<u8>, at: usize, v: u16| e[at..at + 2].copy_from_slice(&v.to_le_bytes());
    put32(&mut e, 28, 52); // e_phoff
    put32(&mut e, 32, 84); // e_shoff
    put16(&mut e, 42, 32); // e_phentsize
    put16(&mut e, 44, 1); // e_phnum
    put16(&mut e, 46, 40); // e_shentsize
    put16(&mut e, 48, 2); // e_shnum (the null section, then ours)
    put32(&mut e, 52, 1); // p_type = PT_LOAD
    put32(&mut e, 52 + 12, seg_paddr);
    put32(&mut e, 52 + 16, seg_filesz);
    let s = 84 + 40;
    put32(&mut e, s + 4, 1); // sh_type = SHT_PROGBITS
    put32(&mut e, s + 8, 2); // sh_flags = SHF_ALLOC
    put32(&mut e, s + 12, sec_addr);
    put32(&mut e, s + 20, sec_size);
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flash_and_ram_pass() {
        assert_eq!(
            check(
                &test_image(0x0800_0000, 0x4000, 0x0800_0000, 0x4000),
                STM32G0
            ),
            Ok(())
        );
        assert_eq!(
            check(&test_image(0x0000_0000, 0x6A000, 0x2000_0000, 0x100), NRF52),
            Ok(())
        );
        // An empty segment or section at a forbidden address writes nothing.
        assert_eq!(
            check(&test_image(0x1FFF_6800, 0, 0x1FFF_6800, 0), STM32G0),
            Ok(())
        );
    }

    #[test]
    fn a_segment_or_section_in_the_range_is_refused() {
        let e = check(&test_image(0x1FFF_6800, 8, 0x0800_0000, 4), STM32G0).unwrap_err();
        assert!(
            e.contains("loadable segment at 0x1fff6800") && e.contains("option bytes"),
            "{e}"
        );
        let e = check(&test_image(0x0800_0000, 4, 0x1FFF_0000, 1), STM32G0).unwrap_err();
        assert!(
            e.contains("section at 0x1fff0000") && e.contains("refusing to flash"),
            "{e}"
        );
        let e = check(&test_image(0x1000_1000, 4, 0, 0), NRF52).unwrap_err();
        assert!(e.contains("UICR/FICR"), "{e}");
        // Reaching into the range from below counts.
        assert!(check(&test_image(0x0FFF_FFF0, 0x20, 0, 0), NRF52).is_err());
        // Just below and just above do not.
        assert!(check(&test_image(0x0FFF_FFF0, 0x10, 0x2000_0000, 4), NRF52).is_ok());
        // An address near the top of the space does not wrap.
        assert!(check(&test_image(0xFFFF_FFF0, 0xFFFF_FFFF, 0, 0), NRF52).is_ok());
    }

    #[test]
    fn non_alloc_and_non_load_entries_are_ignored() {
        let mut e = test_image(0x1FFF_6800, 8, 0x1FFF_6800, 8);
        e[52] = 4; // PT_NOTE
        let s = 84 + 40;
        e[s + 8] = 0; // not SHF_ALLOC (debug info carries stale addresses)
        assert_eq!(check(&e, STM32G0), Ok(()));
    }

    #[test]
    fn what_is_not_elf32_is_refused() {
        assert_eq!(check(b"UF2\n....", NRF52).unwrap_err(), "not an ELF file");
        assert_eq!(check(b"", NRF52).unwrap_err(), "not an ELF file");
        let mut e = test_image(0, 0, 0, 0);
        e[4] = 2;
        assert!(check(&e, NRF52).unwrap_err().contains("ELF32"));
        let mut e = test_image(0, 0, 0, 0);
        e[5] = 2;
        assert!(check(&e, NRF52).unwrap_err().contains("little-endian"));
        let whole = test_image(0, 0, 0, 0);
        for cut in [10, 40, 60, 100, 130] {
            let e = check(&whole[..cut], NRF52).unwrap_err();
            assert!(e.contains("truncated"), "cut {cut}: {e}");
        }
    }
}
