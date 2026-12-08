//! ACPI tables: RSDP + XSDT + MADT.
//!
//! Sirf utna hi banate hain jitna Linux boot ke liye maangta hai. Bina MADT ke
//! kernel `smp_found_config = 0` par `APIC: Switch to Virtual Wire mode setup
//! with no configuration` wale degenerate path me chala jata hai aur wahan
//! hamesha ke liye spin kar deta hai (measured).
//!
//! Tables ek hi blob me base par rakhi jati hain:
//!
//! ```text
//! +0x000  RSDP (36 B)
//! +0x040  XSDT
//! +0x100  MADT
//! ```

/// Root System Description Pointer revision 2 (XSDT wala).
pub const RSDP_REVISION: u8 = 2;
pub const OEM_ID: &[u8; 6] = b"RUSTAM";
pub const CREATOR_ID: &[u8; 4] = b"SRVD";
/// MADT me declared local APIC MMIO base.
pub const LAPIC_BASE: u32 = 0xfee0_0000;
/// PCAT_COMPAT flag: 8259 PIC bhi maujood hai (ISA IRQs legacy route par).
pub const MADT_PCAT_COMPAT: u32 = 1;

pub const RSDP_OFFSET: usize = 0x000;
pub const XSDT_OFFSET: usize = 0x040;
pub const MADT_OFFSET: usize = 0x100;
pub const BLOB_SIZE: usize = 0x400;

/// ACPI checksum: saare bytes ka sum 0 mod 256 hona chahiye.
pub fn checksum(bytes: &[u8]) -> u8 {
    let mut sum = 0u8;
    for b in bytes {
        sum = sum.wrapping_add(*b);
    }
    0u8.wrapping_sub(sum)
}

fn header(sig: &[u8; 4], revision: u8, oem_table_id: &[u8; 8]) -> Vec<u8> {
    let mut t = Vec::with_capacity(64);
    t.extend_from_slice(sig);
    t.extend_from_slice(&0u32.to_le_bytes()); // length: seal me bharti hai
    t.push(revision);
    t.push(0); // checksum: seal me bharti hai
    t.extend_from_slice(OEM_ID);
    t.extend_from_slice(oem_table_id);
    t.extend_from_slice(&1u32.to_le_bytes()); // OEM revision
    t.extend_from_slice(CREATOR_ID);
    t.extend_from_slice(&1u32.to_le_bytes()); // creator revision
    t
}

/// Length + checksum bhar do. Header ke bina koi table valid nahi hoti.
fn seal(mut t: Vec<u8>) -> Vec<u8> {
    let len = t.len() as u32;
    t[4..8].copy_from_slice(&len.to_le_bytes());
    let c = checksum(&t);
    t[9] = c;
    t
}

/// Madt (Multiple APIC Description Table): ek enabled BSP LAPIC + LINT0 NMI.
///
/// IO-APIC entry **jaan-boojh kar nahi** daali: uska MMIO programming WHPX ke
/// bina-instruction-bytes MMIO exits par decode nahi ho sakta, jabki PIC wala
/// legacy route I/O ports par hai jise hum poora emulate karte hain.
pub fn madt() -> Vec<u8> {
    let mut t = header(b"APIC", 5, b"SRVDMADT");
    t.extend_from_slice(&LAPIC_BASE.to_le_bytes());
    t.extend_from_slice(&MADT_PCAT_COMPAT.to_le_bytes());

    // Type 0: Processor Local APIC — BSP, acpi_id 0, apic_id 0, enabled.
    t.push(0); // type
    t.push(8); // length
    t.push(0); // ACPI processor id
    t.push(0); // APIC id
    t.extend_from_slice(&1u32.to_le_bytes()); // flags: enabled

    // Type 4: Local APIC NMI — sab CPUs, LINT0, conforms_to_spec.
    t.push(4); // type
    t.push(6); // length
    t.push(0xff); // processor id: sab
    t.extend_from_slice(&0u16.to_le_bytes()); // flags
    t.push(0); // LINT#

    seal(t)
}

/// ACPI MADT Type 1 (IO-APIC, 12 bytes) entry builder.
pub fn madt_ioapic_entry(ioapic_id: u8, addr: u32, gsi_base: u32) -> [u8; 12] {
    let mut b = [0u8; 12];
    b[0] = 1; // Type = 1 (I/O APIC)
    b[1] = 12; // Length = 12
    b[2] = ioapic_id;
    b[3] = 0; // Reserved
    b[4..8].copy_from_slice(&addr.to_le_bytes());
    b[8..12].copy_from_slice(&gsi_base.to_le_bytes());
    b
}

/// MADT with BSP LAPIC + NMI + ek IO-APIC entry (opt-in symmetric I/O mode ke liye).
pub fn madt_with_ioapic(ioapic_id: u8, addr: u32, gsi_base: u32) -> Vec<u8> {
    madt_smp(1, ioapic_id, addr, gsi_base)
}

/// Sabse zyada vCPUs jo MADT me likhe ja sakte hain (APIC id 8-bit, aur sarvadrishti ka hard cap).
pub const MAX_CPUS: u8 = 16;

/// SMP MADT: `cpus` Local APIC entries (APIC id = ACPI id = vCPU index), phir IO-APIC + NMI.
/// WHPX me vCPU index hi APIC id hota hai, isliye ids 0..cpus seedhe match karte hain.
/// `cpus == 1` par output purane single-CPU MADT jaisa hi byte-for-byte hai.
pub fn madt_smp(cpus: u8, ioapic_id: u8, addr: u32, gsi_base: u32) -> Vec<u8> {
    let cpus = cpus.clamp(1, MAX_CPUS);
    let mut t = header(b"APIC", 5, b"SRVDMADT");
    t.extend_from_slice(&LAPIC_BASE.to_le_bytes());
    t.extend_from_slice(&MADT_PCAT_COMPAT.to_le_bytes());

    // Type 0: har vCPU ka LAPIC (0 = BSP, baaki APs jo INIT/SIPI se uthte hain)
    for id in 0..cpus {
        t.push(0);
        t.push(8);
        t.push(id); // ACPI processor id
        t.push(id); // APIC id
        t.extend_from_slice(&1u32.to_le_bytes()); // flags: enabled
    }

    // Type 1: IO-APIC
    t.extend_from_slice(&madt_ioapic_entry(ioapic_id, addr, gsi_base));


    // Type 4: Local APIC NMI
    t.push(4);
    t.push(6);
    t.push(0xff);
    t.extend_from_slice(&0u16.to_le_bytes());
    t.push(0);

    seal(t)
}

/// Extended System Description Table: sirf MADT.
pub fn xsdt(madt_gpa: u64) -> Vec<u8> {
    let mut t = header(b"XSDT", 1, b"SRVDXSDT");
    t.extend_from_slice(&madt_gpa.to_le_bytes());
    seal(t)
}

fn aml_pkg(prefix: &[u8], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(prefix.len() + 2 + body.len());
    out.extend_from_slice(prefix);
    let len1 = body.len() + 1;
    if len1 < 64 {
        out.push(len1 as u8);
    } else {
        let len2 = body.len() + 2;
        out.push(0x40 | ((len2 & 0x0F) as u8));
        out.push((len2 >> 4) as u8);
    }
    out.extend_from_slice(body);
    out
}

/// Minimal ACPI DSDT with `\_SB.PCI0` + `_PRT` routing PCI devs 1..4 INTA -> GSI 5..8.
pub fn dsdt() -> Vec<u8> {
    let mut t = header(b"DSDT", 2, b"SRVDDSDT");

    // Name (_HID, EISAID("PNP0A03"))
    let mut hid = vec![0x08];
    hid.extend_from_slice(b"_HID");
    hid.push(0x0C);
    hid.extend_from_slice(&0x030A_D041u32.to_le_bytes());

    // Name (_PRT, Package() { ... })
    let mut prt_body = vec![9u8]; // 9 entries: devs 1..9 -> GSIs 5..7, 14, 15, 11..13, 16
    for (dev, gsi) in [
        (1u32, 5u8),
        (2, 6),
        (3, 7),
        (4, 14),
        (5, 15),
        (6, 11),
        (7, 12),
        (8, 13),
        (9, 16),
    ] {
        let mut entry = vec![4u8, 0x0C];
        entry.extend_from_slice(&((dev << 16) | 0xFFFF).to_le_bytes());
        entry.push(0x00); // pin 0 (INTA)
        entry.push(0x00); // source 0 (GSI)
        entry.push(0x0A); // BytePrefix
        entry.push(gsi);
        prt_body.extend_from_slice(&aml_pkg(&[0x12], &entry));
    }
    let mut prt = vec![0x08];
    prt.extend_from_slice(b"_PRT");
    prt.extend_from_slice(&aml_pkg(&[0x12], &prt_body));

    let mut pci0_body = Vec::new();
    pci0_body.extend_from_slice(b"PCI0");
    pci0_body.extend_from_slice(&hid);
    pci0_body.extend_from_slice(&prt);
    let pci0 = aml_pkg(&[0x5B, 0x82], &pci0_body);

    // Device (GFSH) { Name (_HID, "GFSH0003") Name (_CRS, Memory32Fixed(0xD0010000, 0x2000) + IRQ 10) }
    let mut gfsh_hid = vec![0x08];
    gfsh_hid.extend_from_slice(b"_HID");
    gfsh_hid.push(0x0D); // StringPrefix
    gfsh_hid.extend_from_slice(b"GFSH0003\0");

    let mut crs_bytes = Vec::with_capacity(23);
    // Memory32Fixed: tag 0x86, len 9, ReadWrite (1), base 0xD001_0000, size 0x2000
    crs_bytes.extend_from_slice(&[0x86, 0x09, 0x00, 0x01]);
    crs_bytes.extend_from_slice(&0xD001_0000u32.to_le_bytes());
    crs_bytes.extend_from_slice(&0x0000_2000u32.to_le_bytes());
    // Extended Interrupt: tag 0x89, len 6, Consumer/Level/ActiveHigh/Exclusive (1), count 1, GSI 10
    crs_bytes.extend_from_slice(&[0x89, 0x06, 0x00, 0x01, 0x01]);
    crs_bytes.extend_from_slice(&10u32.to_le_bytes());
    // EndTag
    crs_bytes.extend_from_slice(&[0x79, 0x00]);

    let mut buf_body = vec![0x0A, crs_bytes.len() as u8];
    buf_body.extend_from_slice(&crs_bytes);
    let mut gfsh_crs = vec![0x08];
    gfsh_crs.extend_from_slice(b"_CRS");
    gfsh_crs.extend_from_slice(&aml_pkg(&[0x11], &buf_body));

    let mut gfsh_body = Vec::new();
    gfsh_body.extend_from_slice(b"GFSH");
    gfsh_body.extend_from_slice(&gfsh_hid);
    gfsh_body.extend_from_slice(&gfsh_crs);
    let gfsh = aml_pkg(&[0x5B, 0x82], &gfsh_body);

    let mut sb_body = Vec::new();
    sb_body.extend_from_slice(b"\\_SB_");
    sb_body.extend_from_slice(&pci0);
    sb_body.extend_from_slice(&gfsh);
    t.extend_from_slice(&aml_pkg(&[0x10], &sb_body));

    // Name (_S5, Package () { 5, 5, 0, 0 }): ACPI soft-off. Linux poweroff PM1a_CNT (0x604)
    // me SLP_TYP=5 | SLP_EN likhta hai; VMM ise clean "guest powered off" maanta hai.
    t.push(0x08);
    t.extend_from_slice(b"_S5_");
    t.extend_from_slice(&aml_pkg(&[0x12], &[4, 0x0A, S5_SLP_TYP as u8, 0x0A, S5_SLP_TYP as u8, 0x00, 0x00]));

    seal(t)
}

/// `_S5` sleep type value advertised in the DSDT.
pub const S5_SLP_TYP: u16 = 5;
/// PM1a control block I/O port (FADT `PM1a_CNT_BLK`).
pub const PM1A_CNT_PORT: u16 = 0x604;

/// `PM1a_CNT` write = soft-off request? (`SLP_EN` bit 13 + `SLP_TYP` bits 10..12 == `_S5`).
pub fn is_s5_request(pm1_cnt: u16) -> bool {
    pm1_cnt & (1 << 13) != 0 && (pm1_cnt >> 10) & 0x7 == S5_SLP_TYP
}

/// ACPI FADT (`FACP`, rev 5, 244 bytes): `PM_TMR_BLK` + `DSDT` + legacy PIC.
pub fn fadt(pm_tmr_blk: u32) -> Vec<u8> {
    fadt_with_dsdt(pm_tmr_blk, 0)
}

/// ACPI FADT (`FACP`, rev 5, 244 bytes) with explicit `DSDT` / `X_DSDT` GPA.
pub fn fadt_with_dsdt(pm_tmr_blk: u32, dsdt_gpa: u64) -> Vec<u8> {
    let mut t = header(b"FACP", 5, b"SRVDFADT");
    // FADT rev 5 total length = 244 bytes (header 36 + body 208)
    t.resize(244, 0);
    // Offset 40: DSDT (4 B), Offset 46: SCI_INT = 9 (avoid IRQ0 timer), Offset 140: X_DSDT (8 B)
    t[40..44].copy_from_slice(&(dsdt_gpa as u32).to_le_bytes());
    t[46..48].copy_from_slice(&9u16.to_le_bytes());
    // Offset 56: PM1a_EVT_BLK (4 B), 64: PM1a_CNT_BLK (4 B), 88: PM1_EVT_LEN (1 B), 89: PM1_CNT_LEN (1 B)
    t[56..60].copy_from_slice(&0x600u32.to_le_bytes());
    t[64..68].copy_from_slice(&0x604u32.to_le_bytes());
    t[88] = 4;
    t[89] = 2;
    // Offset 76: PM_TMR_BLK (4 B)
    t[76..80].copy_from_slice(&pm_tmr_blk.to_le_bytes());
    // Offset 91: PM_TMR_LEN = 4
    t[91] = 4;
    // Offset 109: IAPC_BOOT_ARCH (bit 1 = 8042? 0; bit 0 = LEGACY_DEVICES = 1)
    t[109..111].copy_from_slice(&1u16.to_le_bytes());
    // Offset 112: Flags — bit 8 = TMR_VAL_EXT (0 -> 24-bit) | bit 4 = PWR_BUTTON (1)
    t[112..116].copy_from_slice(&(1u32 << 4).to_le_bytes());
    t[140..148].copy_from_slice(&dsdt_gpa.to_le_bytes());
    seal(t)
}

/// ACPI HPET table (`HPET`, rev 1, 56 bytes) pointing to `hpet_gpa` (`0xFED0_0000`).
pub fn hpet_table(hpet_gpa: u64) -> Vec<u8> {
    let mut t = header(b"HPET", 1, b"SRVDHPET");
    t.resize(56, 0);
    // Offset 36: Event Timer Block ID (PCI vendor 0x8086, 64-bit, 3 comparators)
    let block_id: u32 = 0x8086_A201;
    t[36..40].copy_from_slice(&block_id.to_le_bytes());
    // Offset 40..52: GAS (AddressSpaceID=0 SystemMemory, BitWidth=64, BitOffset=0, AccessSize=0, Address=hpet_gpa)
    t[40] = 0;
    t[41] = 64;
    t[44..52].copy_from_slice(&hpet_gpa.to_le_bytes());
    // Offset 52: HPET Number = 0, Offset 53..55: Minimum Clock Tick = 128
    t[53..55].copy_from_slice(&128u16.to_le_bytes());
    seal(t)
}

/// Poora ACPI blob (`RSDP + XSDT + MADT(optional IO-APIC) + FADT + HPET`).
pub fn build_full(base: u64, with_ioapic: bool, hpet_gpa: u64, pm_tmr_blk: u32) -> Tables {
    build_full_smp(base, 1, with_ioapic, hpet_gpa, pm_tmr_blk)
}

/// `build_full` jaisa, par MADT me `cpus` vCPUs (IO-APIC mode me). Non-IO-APIC MADT
/// hamesha single-CPU rehta hai.
pub fn build_full_smp(base: u64, cpus: u8, with_ioapic: bool, hpet_gpa: u64, pm_tmr_blk: u32) -> Tables {
    let xsdt_gpa = base + XSDT_OFFSET as u64;
    let madt_gpa = base + MADT_OFFSET as u64;
    let madt_bytes = if with_ioapic {
        madt_smp(cpus, 0, 0xfec0_0000, 0)
    } else {
        madt()
    };
    let fadt_off = MADT_OFFSET + ((madt_bytes.len() + 15) & !15);
    let hpet_off = fadt_off + ((244 + 15) & !15);
    let hpet_bytes = hpet_table(hpet_gpa);
    let hpet_tbl_gpa = base + hpet_off as u64;

    let dsdt_off = hpet_off + ((hpet_bytes.len() + 15) & !15);
    let dsdt_bytes = dsdt();
    let dsdt_gpa = base + dsdt_off as u64;

    let fadt_bytes = fadt_with_dsdt(pm_tmr_blk, dsdt_gpa);
    let fadt_gpa = base + fadt_off as u64;

    let mut xsdt_tbl = header(b"XSDT", 1, b"SRVDXSDT");
    xsdt_tbl.extend_from_slice(&madt_gpa.to_le_bytes());
    xsdt_tbl.extend_from_slice(&fadt_gpa.to_le_bytes());
    xsdt_tbl.extend_from_slice(&hpet_tbl_gpa.to_le_bytes());
    let xsdt_bytes = seal(xsdt_tbl);
    let rsdp_bytes = rsdp(xsdt_gpa, 36);

    let total_len = (dsdt_off + dsdt_bytes.len()).max(BLOB_SIZE);
    let mut blob = vec![0u8; total_len];
    blob[RSDP_OFFSET..RSDP_OFFSET + rsdp_bytes.len()].copy_from_slice(&rsdp_bytes);
    blob[XSDT_OFFSET..XSDT_OFFSET + xsdt_bytes.len()].copy_from_slice(&xsdt_bytes);
    blob[MADT_OFFSET..MADT_OFFSET + madt_bytes.len()].copy_from_slice(&madt_bytes);
    blob[fadt_off..fadt_off + fadt_bytes.len()].copy_from_slice(&fadt_bytes);
    blob[hpet_off..hpet_off + hpet_bytes.len()].copy_from_slice(&hpet_bytes);
    blob[dsdt_off..dsdt_off + dsdt_bytes.len()].copy_from_slice(&dsdt_bytes);

    Tables {
        blob,
        rsdp_gpa: base + RSDP_OFFSET as u64,
        xsdt_gpa,
        madt_gpa,
    }
}

/// RSDP revision 2.
pub fn rsdp(xsdt_gpa: u64, rsdp_len: usize) -> Vec<u8> {
    let mut t = vec![0u8; 36];
    t[0..8].copy_from_slice(b"RSD PTR ");
    t[8] = 0; // checksum: neeche
    t[9..15].copy_from_slice(OEM_ID);
    t[15] = RSDP_REVISION;
    t[16..20].copy_from_slice(&0u32.to_le_bytes()); // RSDT: XSDT hi use hota hai
    t[20..24].copy_from_slice(&(rsdp_len as u32).to_le_bytes());
    t[24..32].copy_from_slice(&xsdt_gpa.to_le_bytes());
    // Revision 2 me pehle 20 bytes ka checksum aur poore 36 bytes ka extended
    // checksum, dono alag.
    t[8] = checksum(&t[0..20]);
    t[32] = checksum(&t[..36]);
    t
}

/// Ek blob jo `base` GPA par likha jata hai. `rsdp_gpa` boot_params me jata hai.
pub struct Tables {
    pub blob: Vec<u8>,
    pub rsdp_gpa: u64,
    pub xsdt_gpa: u64,
    pub madt_gpa: u64,
}

pub fn build(base: u64) -> Tables {
    let xsdt_gpa = base + XSDT_OFFSET as u64;
    let madt_gpa = base + MADT_OFFSET as u64;

    let mut blob = vec![0u8; BLOB_SIZE];
    let madt = madt();
    let xsdt = xsdt(madt_gpa);
    let rsdp = rsdp(xsdt_gpa, 36);

    blob[RSDP_OFFSET..RSDP_OFFSET + rsdp.len()].copy_from_slice(&rsdp);
    blob[XSDT_OFFSET..XSDT_OFFSET + xsdt.len()].copy_from_slice(&xsdt);
    blob[MADT_OFFSET..MADT_OFFSET + madt.len()].copy_from_slice(&madt);

    Tables {
        blob,
        rsdp_gpa: base + RSDP_OFFSET as u64,
        xsdt_gpa,
        madt_gpa,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u32_at(m: &[u8], o: usize) -> u32 {
        u32::from_le_bytes(m[o..o + 4].try_into().unwrap())
    }

    fn u64_at(m: &[u8], o: usize) -> u64 {
        u64::from_le_bytes(m[o..o + 8].try_into().unwrap())
    }

    // MADT entries (header 44 B ke baad) me se type-0 LAPIC entries ke (acpi_id, apic_id, flags).
    fn lapics(m: &[u8]) -> Vec<(u8, u8, u32)> {
        let mut out = Vec::new();
        let mut o = 44;
        while o + 2 <= m.len() {
            let (ty, len) = (m[o], m[o + 1] as usize);
            if len == 0 {
                break;
            }
            if ty == 0 {
                out.push((m[o + 2], m[o + 3], u32_at(m, o + 4)));
            }
            o += len;
        }
        out
    }

    #[test]
    fn madt_smp_one_cpu_is_identical_to_old_layout() {
        assert_eq!(madt_smp(1, 0, 0xfec0_0000, 0), madt_with_ioapic(0, 0xfec0_0000, 0));
    }

    #[test]
    fn madt_smp_lists_every_vcpu_with_matching_ids() {
        let m = madt_smp(4, 0, 0xfec0_0000, 0);
        assert_eq!(checksum(&m), 0);
        assert_eq!(lapics(&m), vec![(0, 0, 1), (1, 1, 1), (2, 2, 1), (3, 3, 1)]);
        // IO-APIC entry abhi bhi maujood
        let e = madt_ioapic_entry(0, 0xfec0_0000, 0);
        assert!(m.windows(12).any(|w| w == e));
    }

    #[test]
    fn madt_smp_clamps_cpu_count() {
        assert_eq!(lapics(&madt_smp(0, 0, 0xfec0_0000, 0)).len(), 1);
        assert_eq!(lapics(&madt_smp(200, 0, 0xfec0_0000, 0)).len(), MAX_CPUS as usize);
    }

    #[test]
    fn build_full_smp_tables_stay_valid() {
        let t = build_full_smp(0x0700_0000, 8, true, 0xfed0_0000, 0x608);
        let madt_off = (t.madt_gpa - 0x0700_0000) as usize;
        let len = u32_at(&t.blob, madt_off + 4) as usize;
        let madt = &t.blob[madt_off..madt_off + len];
        assert_eq!(checksum(madt), 0);
        assert_eq!(lapics(madt).len(), 8);
    }

    #[test]
    fn every_table_checksums_to_zero() {
        let m = madt();
        assert_eq!(checksum(&m), 0);
        assert_eq!(u32_at(&m, 4) as usize, m.len());

        let x = xsdt(0x1234_5678);
        assert_eq!(checksum(&x), 0);
        assert_eq!(u32_at(&x, 4) as usize, x.len());

        let r = rsdp(0x1234_5678, 36);
        assert_eq!(checksum(&r[0..20]), 0);
        assert_eq!(checksum(&r[..36]), 0);
        assert_eq!(&r[0..8], b"RSD PTR ");
        assert_eq!(r[15], 2);
    }

    #[test]
    fn madt_declares_one_enabled_lapic_and_no_ioapic() {
        let m = madt();
        assert_eq!(&m[0..4], b"APIC");
        assert_eq!(u32_at(&m, 36), LAPIC_BASE);
        assert_eq!(u32_at(&m, 40), MADT_PCAT_COMPAT);

        // Entry stream 44 se shuru hoti hai.
        let mut off = 44;
        let mut lapics = 0;
        let mut ioapics = 0;
        while off < m.len() {
            let kind = m[off];
            let len = m[off + 1] as usize;
            assert!(len >= 2, "entry length sane hona chahiye");
            match kind {
                0 => {
                    lapics += 1;
                    assert_eq!(m[off + 2], 0, "ACPI processor id");
                    assert_eq!(m[off + 3], 0, "APIC id");
                    assert_eq!(u32_at(&m, off + 4), 1, "flags: enabled");
                }
                1 => ioapics += 1,
                _ => {}
            }
            off += len;
        }
        assert_eq!(off, m.len(), "entries exactly table ke end tak");
        assert_eq!(lapics, 1);
        assert_eq!(ioapics, 0);
    }

    #[test]
    fn rsdp_points_at_xsdt_which_points_at_madt() {
        let t = build(0x0700_0000);
        let r = &t.blob[RSDP_OFFSET..RSDP_OFFSET + 36];
        assert_eq!(u64_at(r, 24), t.xsdt_gpa);
        assert_eq!(t.rsdp_gpa, 0x0700_0000);
        assert_eq!(t.xsdt_gpa, 0x0700_0040);
        assert_eq!(t.madt_gpa, 0x0700_0100);

        let x = &t.blob[XSDT_OFFSET..];
        assert_eq!(&x[0..4], b"XSDT");
        assert_eq!(u64_at(x, 36), t.madt_gpa);
        assert_eq!(checksum(x), 0);
    }

    #[test]
    fn madt_with_ioapic_includes_valid_type1_entry() {
        let m = madt_with_ioapic(0, 0xfec0_0000, 0);
        assert_eq!(checksum(&m), 0);
        assert_eq!(&m[0..4], b"APIC");
        let e = madt_ioapic_entry(0, 0xfec0_0000, 0);
        assert!(m.windows(12).any(|w| w == e));
    }

    #[test]
    fn dsdt_declares_s5_and_pm1_decoder_matches_linux() {
        let d = dsdt();
        assert_eq!(checksum(&d), 0);
        // Name(_S5_, Package(4){ BytePrefix 5, BytePrefix 5, Zero, Zero })
        let s5 = [0x08, b'_', b'S', b'5', b'_', 0x12, 0x08, 0x04, 0x0A, 0x05, 0x0A, 0x05, 0x00, 0x00];
        assert!(d.windows(s5.len()).any(|w| w == s5));
        // Linux acpi_hw_legacy_sleep: (SLP_TYP << 10) | SLP_EN
        assert!(is_s5_request((5 << 10) | (1 << 13)));
        assert!(!is_s5_request(5 << 10)); // SLP_EN not set yet
        assert!(!is_s5_request((3 << 10) | (1 << 13))); // S3, not soft-off
    }

    #[test]
    fn build_full_includes_fadt_and_hpet_with_valid_checksums() {
        let f = fadt(0x608);
        assert_eq!(&f[0..4], b"FACP");
        assert_eq!(checksum(&f), 0);

        let h = hpet_table(0xfed0_0000);
        assert_eq!(&h[0..4], b"HPET");
        assert_eq!(checksum(&h), 0);

        let full = build_full(0x0700_0000, true, 0xfed0_0000, 0x608);
        let x = &full.blob[XSDT_OFFSET..];
        let x_len = u32_at(x, 4) as usize;
        assert_eq!(checksum(&x[..x_len]), 0);
        // XSDT has 36B header + 3 * 8B pointers (MADT, FADT, HPET)
        assert_eq!(x_len, 36 + 24);
    }

    #[test]
    fn dsdt_includes_gfsh_device_with_valid_checksum() {
        let d = dsdt();
        assert_eq!(&d[0..4], b"DSDT");
        assert_eq!(checksum(&d), 0);
        assert!(d.windows(4).any(|w| w == b"GFSH"));
        assert!(d.windows(9).any(|w| w == b"GFSH0003\0"));
        assert!(d.windows(4).any(|w| w == 0xD001_0000u32.to_le_bytes()));
    }
}
