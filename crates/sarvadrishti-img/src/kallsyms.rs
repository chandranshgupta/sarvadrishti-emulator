//! `kallsyms` decoder — decompressed kernel image se symbol table nikalta hai.
//!
//! Linux apni symbol table compressed form me `.rodata` me rakhta hai:
//!
//! ```text
//! kallsyms_offsets[]        s32 / per-symbol (base-relative ya absolute)
//! kallsyms_relative_base    u64
//! kallsyms_num_syms         u32
//! <ALGN 8 padding>
//! kallsyms_names[]          length-prefixed, token-compressed
//! <ALGN 4 padding>
//! kallsyms_markers[]        u32, har 256ve symbol ka offset
//! <ALGN 8 padding>
//! kallsyms_token_table[]    256 NUL-terminated token strings
//! kallsyms_token_index[]    256 u16, token_table me offsets
//! ```
//!
//! **Measured layout (kernel-ranchu, 5.15 GKI):** `kallsyms_names` sirf 4-byte
//! `num_syms` ke baad nahi aata — linker `ALGN 8` karta hai, isliye 4 bytes
//! padding aate hain. `kallsyms_markers` 4-byte aligned hai aur uske baad
//! token table se pehle phir 8 bytes padding hoti hai. In quirks ko ignore
//! karne par parser live kernel par `tables not found` deta hai (measured).
//!
//! Ye module image ko sirf padhta hai (koi allocation-heavy parse nahi) aur
//! apne aap se tables dhoondhta hai, kyunki raw kernel image me ELF symbols
//! nahi hote. Har discovery step aisa structural check karta hai jise galat
//! jagah par match nahi ho sakta (token table me exactly 256 NUL, markers
//! monotonic + `[0] == 0`, aur poora names stream exactly decode hona).

/// Names region itna bada nahi hota; isse zyada peeche dekhna waste hai.
const MAX_SCAN: usize = 8 << 20;
/// Sanity bound — asli kernel me ~100k symbols hote hain.
const MAX_SYMS: usize = 1 << 20;
/// Ek symbol ka expanded naam isse lamba nahi hona chahiye (sanity).
const MAX_NAME_TOKENS: usize = 512;

fn u16_at(m: &[u8], o: usize) -> Option<u16> {
    let b = m.get(o..o + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(m: &[u8], o: usize) -> Option<u32> {
    let b = m.get(o..o + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn u64_at(m: &[u8], o: usize) -> Option<u64> {
    let b = m.get(o..o + 8)?;
    Some(u64::from_le_bytes(b.try_into().ok()?))
}

pub struct Kallsyms<'a> {
    names: &'a [u8],
    token_table: &'a [u8],
    token_index: [u16; 256],
    offsets: &'a [u8],
    relative_base: u64,
    num_syms: usize,
    /// `CONFIG_KALLSYMS_ABSOLUTE_PERCPU`: negative offset ka matlab
    /// `base - 1 - offset` hota hai.
    absolute_percpu: bool,
}

impl<'a> Kallsyms<'a> {
    /// Poore image me tables dhoondo. Fail hone par `None` (koi panic nahi).
    pub fn parse(image: &'a [u8]) -> Option<Kallsyms<'a>> {
        let (table_start, index_start, token_index) = find_token_index(image)?;
        let (offsets_start, relative_base, num_syms, names_start, names_end) =
            find_num_syms(image, table_start, &token_index)?;

        let offsets = image.get(offsets_start..offsets_start + 4 * num_syms)?;
        let names = image.get(names_start..names_end)?;
        let token_table = image.get(table_start..index_start)?;

        let absolute_percpu = detect_absolute_percpu(offsets, num_syms);

        Some(Kallsyms {
            names,
            token_table,
            token_index,
            offsets,
            relative_base,
            num_syms,
            absolute_percpu,
        })
    }

    pub fn len(&self) -> usize {
        self.num_syms
    }

    pub fn is_empty(&self) -> bool {
        self.num_syms == 0
    }

    fn address(&self, i: usize) -> Option<u64> {
        let off = u32_at(self.offsets, i * 4)? as i32 as i64;
        Some(if self.absolute_percpu {
            if off >= 0 {
                off as u64
            } else {
                self.relative_base.wrapping_sub(1).wrapping_sub(off as u64)
            }
        } else {
            // BASE_RELATIVE: offset ko u32 maano aur base me jodo.
            self.relative_base.wrapping_add(off as u32 as u64)
        })
    }

    /// Names stream me `pos` par baithkar ek symbol expand karo.
    /// Return: `(naam — type char ke bina, kitne bytes khaye)`.
    fn expand_at(&self, pos: usize) -> Option<(String, usize)> {
        let mut i = pos;
        let mut len = *self.names.get(i)? as usize;
        i += 1;
        if len & 0x80 != 0 {
            len = (len & 0x7f) | ((*self.names.get(i)? as usize) << 7);
            i += 1;
        }
        if len > MAX_NAME_TOKENS {
            return None;
        }
        let mut out: Vec<u8> = Vec::with_capacity(len + 1);
        for _ in 0..len {
            let b = *self.names.get(i)? as usize;
            i += 1;
            let off = self.token_index[b] as usize;
            let rest = self.token_table.get(off..)?;
            let end = rest.iter().position(|&c| c == 0)?;
            out.extend_from_slice(&rest[..end]);
        }
        if out.is_empty() {
            return None;
        }
        // Pehla char symbol ka type hai (t/T/d/D/r/b/a/A...).
        out.remove(0);
        Some((String::from_utf8_lossy(&out).into_owned(), i - pos))
    }

    pub fn name(&self, i: usize) -> Option<String> {
        if i >= self.num_syms {
            return None;
        }
        let mut pos = 0usize;
        for k in 0..=i {
            let (name, used) = self.expand_at(pos)?;
            if k == i {
                return Some(name);
            }
            pos += used;
        }
        None
    }

    /// `addr` ko cover karne wala symbol: `(naam, symbol ke andar offset)`.
    pub fn lookup(&self, addr: u64) -> Option<(String, u64)> {
        let mut pos = 0usize;
        let mut best: Option<(String, u64)> = None;
        for i in 0..self.num_syms {
            let (name, used) = self.expand_at(pos)?;
            pos += used;
            let a = self.address(i)?;
            if a <= addr {
                match &best {
                    Some((_, ba)) if *ba > a => {}
                    _ => best = Some((name, a)),
                }
            }
        }
        best.map(|(name, base)| (name, addr - base))
    }
}

/// Token index array ka signature: 256 monotonic u16, `[0] == 0`, aur uske
/// pehle exactly 256 NUL-terminated printable tokens.
fn find_token_index(image: &[u8]) -> Option<(usize, usize, [u16; 256])> {
    let mut i = 0usize;
    while i + 512 <= image.len() {
        // Sasta prefilter: index[0] == 0.
        if image[i] != 0 || image[i + 1] != 0 {
            i += 1;
            continue;
        }
        let mut index = [0u16; 256];
        let mut ok = true;
        let mut prev = 0u32;
        for (k, slot) in index.iter_mut().enumerate() {
            let Some(v) = u16_at(image, i + k * 2) else {
                ok = false;
                break;
            };
            let v = v as u32;
            if k > 0 && v <= prev {
                ok = false;
                break;
            }
            if v > 0x8000 {
                ok = false;
                break;
            }
            prev = v;
            *slot = v as u16;
        }
        if !ok {
            i += 1;
            continue;
        }

        // Last token ka terminator index_start - 1 par hona chahiye.
        if i == 0 || image[i - 1] != 0 {
            i += 1;
            continue;
        }
        let mut start = i - 1;
        while start > 0 && image[start - 1] != 0 {
            start -= 1;
        }
        let Some(table_start) = start.checked_sub(index[255] as usize) else {
            i += 1;
            continue;
        };

        // Poore token table me exactly 256 NUL aur sirf printable bytes.
        let mut zeros = 0usize;
        let mut printable = true;
        for &b in &image[table_start..i] {
            if b == 0 {
                zeros += 1;
            } else if !(0x20..=0x7e).contains(&b) {
                printable = false;
                break;
            }
        }
        if printable && zeros == 256 {
            return Some((table_start, i, index));
        }
        i += 1;
    }
    None
}

/// `kallsyms_num_syms` + `kallsyms_names` ka joda dhoondo.
///
/// Har candidate ko poora decode karke hi accept karte hain: names stream ko
/// `num_syms` symbols me *exactly* khatam hona chahiye aur uske baad ka markers
/// array monotonic hona chahiye. Isse galat offset par match hona practically
/// impossible hai.
fn find_num_syms(
    image: &[u8],
    table_start: usize,
    token_index: &[u16; 256],
) -> Option<(usize, u64, usize, usize, usize)> {
    let token_table = image.get(table_start..)?;
    let scan_from = table_start.saturating_sub(MAX_SCAN);
    let mut p = scan_from;
    // Hostile RAM dump har offset par lakhon naam walk na karwaye: kul budget.
    let mut budget = 64 * MAX_SYMS;
    while p + 4 <= table_start {
        let n = u32_at(image, p)? as usize;
        let plausible = n > 0
            && n <= MAX_SYMS
            && p >= 8
            && u64_at(image, p - 8).is_some_and(|b| b >= 0xffff_8000_0000_0000);
        if plausible {
            budget = budget.checked_sub(n)?;
        }
        if let Some(hit) = try_num_syms(image, p, table_start, token_table, token_index) {
            return Some(hit);
        }
        p += 1;
    }
    None
}

fn try_num_syms(
    image: &[u8],
    p: usize,
    table_start: usize,
    token_table: &[u8],
    token_index: &[u16; 256],
) -> Option<(usize, u64, usize, usize, usize)> {
    let num_syms = u32_at(image, p)? as usize;
    if num_syms == 0 || num_syms > MAX_SYMS {
        return None;
    }
    // `kallsyms_offsets` bilkul `4 * num_syms` bytes `relative_base` se pehle
    // baithta hai; `relative_base` khud `num_syms` se 8 bytes pehle.
    let offsets_start = p.checked_sub(8 + 4 * num_syms)?;
    let relative_base = u64_at(image, p - 8)?;
    // Kernel-space base (`_text`). Random bytes is bound ko cross nahi karte.
    if relative_base < 0xffff_8000_0000_0000 {
        return None;
    }

    // `kallsyms_names` linker ke `ALGN 8` ke baad shuru hota hai.
    let names_start = (p + 4 + 7) & !7;
    let region = image.get(names_start..table_start)?;
    let names_len = names_consumed(region, num_syms, token_table, token_index)?;
    // Compressed naam average ~14 bytes; ye bounds har random match hata dete hain.
    if names_len < 2 * num_syms || names_len > 40 * num_syms {
        return None;
    }
    let names_end = names_start + names_len;

    // Marker table 4-byte aligned hoti hai, aur token table se pehle 8-byte
    // alignment padding aa sakti hai (measured: dono).
    let markers_start = (names_end + 3) & !3;
    let markers_bytes = num_syms.div_ceil(256) * 4;
    let markers_end = markers_start.checked_add(markers_bytes)?;
    if markers_end > table_start || table_start - markers_end > 8 {
        return None;
    }
    // Markers[0] == 0 aur poora array non-decreasing aur names ke andar.
    let mut prev = 0u32;
    for k in 0..num_syms.div_ceil(256) {
        let v = u32_at(image, markers_start + 4 * k)?;
        let ok = if k == 0 { v == 0 } else { v >= prev };
        if !ok || v as usize >= names_len {
            return None;
        }
        prev = v;
    }
    Some((offsets_start, relative_base, num_syms, names_start, names_end))
}

/// `num` symbols ke liye kitne bytes khaye — mid-way invalid token par `None`.
fn names_consumed(
    names: &[u8],
    num: usize,
    token_table: &[u8],
    token_index: &[u16; 256],
) -> Option<usize> {
    let mut i = 0usize;
    for _ in 0..num {
        let mut len = *names.get(i)? as usize;
        i += 1;
        if len & 0x80 != 0 {
            len = (len & 0x7f) | ((*names.get(i)? as usize) << 7);
            i += 1;
        }
        if len > MAX_NAME_TOKENS {
            return None;
        }
        for _ in 0..len {
            let b = *names.get(i)? as usize;
            i += 1;
            let off = token_index[b] as usize;
            let rest = token_table.get(off..)?;
            let end = rest.iter().position(|&c| c == 0)?;
            if !rest[..end].iter().all(|c| (0x20..=0x7e).contains(c)) {
                return None;
            }
        }
    }
    Some(i)
}

/// `CONFIG_KALLSYMS_ABSOLUTE_PERCPU` on hai ya nahi.
///
/// On hone par text/data symbols ka offset *negative* (s32) hota hai
/// (`base - 1 - addr`), percpu symbols ka absolute. Measured kernel-ranchu me
/// 152230 me se 151929 offsets negative hain, isliye high-bit ratio hi
/// decisive signal hai.
fn detect_absolute_percpu(offsets: &[u8], num: usize) -> bool {
    let sample = num.min(4096);
    if sample == 0 {
        return false;
    }
    let negative = (0..sample)
        .filter(|i| u32_at(offsets, i * 4).is_some_and(|v| v & 0x8000_0000 != 0))
        .count();
    negative * 4 > sample
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 0xffff_ffff_8100_0000;

    /// Synthetic image: offsets, relative_base, num_syms, names, markers,
    /// token_table, token_index — asli kernel jaisa layout.
    ///
    /// Token table me har printable byte ka single-char token rakha hai, isliye
    /// compressed naam ke bytes plain naam ke bytes hi rehte hain.
    ///
    /// `quirks` on hone par wahi linker padding aati hai jo kernel-ranchu me
    /// measured thi: `ALGN 8` names se pehle, `ALGN 4` markers se pehle aur
    /// `ALGN 8` token table se pehle.
    fn fixture_with(names: &[&str], addrs: &[u64], absolute_percpu: bool, quirks: bool) -> Vec<u8> {
        let mut token_table = Vec::new();
        let mut token_index = [0u16; 256];
        for (b, slot) in token_index.iter_mut().enumerate() {
            *slot = token_table.len() as u16;
            if (0x20..0x7f).contains(&b) {
                token_table.push(b as u8);
            }
            token_table.push(0);
        }

        let mut names_blob = Vec::new();
        let mut markers = Vec::new();
        for (i, n) in names.iter().enumerate() {
            if i % 256 == 0 {
                markers.push(names_blob.len() as u32);
            }
            assert!(n.len() <= 0x7f);
            names_blob.push(n.len() as u8);
            names_blob.extend_from_slice(n.as_bytes());
        }

        let mut offsets = Vec::new();
        for &addr in addrs {
            // ABSOLUTE_PERCPU: base se neeche wale symbols absolute, baaki
            // negative (`base - 1 - addr`) par store hote hain.
            let raw = if absolute_percpu {
                if addr <= BASE {
                    addr as u32
                } else {
                    BASE.wrapping_sub(1).wrapping_sub(addr) as u32
                }
            } else {
                (addr - BASE) as u32
            };
            offsets.extend_from_slice(&raw.to_le_bytes());
        }

        let mut img = Vec::new();
        img.extend_from_slice(&offsets);
        img.extend_from_slice(&BASE.to_le_bytes());
        img.extend_from_slice(&(names.len() as u32).to_le_bytes());
        if quirks {
            while img.len() % 8 != 0 {
                img.push(0);
            }
        }
        img.extend_from_slice(&names_blob);
        if quirks {
            while img.len() % 4 != 0 {
                img.push(0);
            }
        }
        for m in &markers {
            img.extend_from_slice(&m.to_le_bytes());
        }
        if quirks {
            while img.len() % 8 != 0 {
                img.push(0);
            }
        }
        img.extend_from_slice(&token_table);
        for idx in &token_index {
            img.extend_from_slice(&idx.to_le_bytes());
        }
        img
    }

    /// Default fixture bhi real linker padding ke saath banti hai — kernel me
    /// `kallsyms_names` kabhi bhi `num_syms` ke turant baad nahi hota.
    fn fixture(names: &[&str]) -> Vec<u8> {
        let addrs: Vec<u64> = (0..names.len()).map(|i| BASE + i as u64 * 16).collect();
        fixture_with(names, &addrs, false, true)
    }

    #[test]
    fn round_trips_symbols_and_addresses() {
        let names = ["Tstart_kernel", "Dsome_lock", "tdo_thing", "Dflag"];
        let img = fixture(&names);
        let ks = Kallsyms::parse(&img).expect("tables milni chahiye");

        assert_eq!(ks.len(), 4);
        for (i, want) in names.iter().enumerate() {
            // Pehla char type hai — strip ho jata hai.
            assert_eq!(ks.name(i).unwrap(), &want[1..]);
            assert_eq!(ks.address(i).unwrap(), BASE + (i as u64) * 16);
        }
    }

    #[test]
    fn lookup_resolves_enclosing_symbol_and_offset() {
        let names = ["Talpha", "Tbeta", "Tgamma"];
        let img = fixture(&names);
        let ks = Kallsyms::parse(&img).unwrap();

        let (name, off) = ks.lookup(BASE + 16 + 5).unwrap();
        assert_eq!(name, "beta");
        assert_eq!(off, 5);

        // Pehle symbol se pehle koi symbol nahi.
        assert!(ks.lookup(BASE - 1).is_none());
    }

    #[test]
    fn handles_more_than_one_marker_page() {
        let owned: Vec<String> = (0..300).map(|i| format!("Tfunc_{i}")).collect();
        let refs: Vec<&str> = owned.iter().map(|s| s.as_str()).collect();
        let img = fixture(&refs);
        let ks = Kallsyms::parse(&img).unwrap();
        assert_eq!(ks.len(), 300);
        assert_eq!(ks.name(299).unwrap(), "func_299");
        let (name, _) = ks.lookup(BASE + 299 * 16).unwrap();
        assert_eq!(name, "func_299");
    }

    /// kernel-ranchu (5.15 GKI) ka measured layout: `num_syms` ke baad 4 bytes
    /// `ALGN 8` padding, markers 4-aligned, aur token table se pehle 8 bytes.
    /// Saath hi `CONFIG_KALLSYMS_ABSOLUTE_PERCPU`: percpu symbols absolute
    /// offset par, baaki negative offset par.
    #[test]
    fn handles_linker_padding_and_absolute_percpu() {
        let names = [
            "A__per_cpu_start",
            "Afixed_percpu_data",
            "Tstart_kernel",
            "Dsome_lock",
            "B__brk_limit",
        ];
        let addrs = [
            0u64,
            0x2b,
            BASE + 0x1000,
            BASE + 0x5000,
            BASE + 0x2a0_0000,
        ];
        let img = fixture_with(&names, &addrs, true, true);
        let ks = Kallsyms::parse(&img).expect("padded layout parse hona chahiye");

        assert_eq!(ks.len(), names.len());
        for (i, want) in names.iter().enumerate() {
            assert_eq!(ks.name(i).unwrap(), &want[1..]);
            assert_eq!(ks.address(i).unwrap(), addrs[i]);
        }

        let (name, off) = ks.lookup(BASE + 0x1000 + 0x10).unwrap();
        assert_eq!(name, "start_kernel");
        assert_eq!(off, 0x10);

        // Percpu symbols absolute address par resolve hote hain, base par nahi.
        let (name, off) = ks.lookup(0x2b).unwrap();
        assert_eq!(name, "fixed_percpu_data");
        assert_eq!(off, 0);
    }

    #[test]
    fn garbage_image_yields_none() {
        assert!(Kallsyms::parse(&[0u8; 4096]).is_none());
        let noisy: Vec<u8> = (0..8192u32).map(|i| (i * 37 % 251) as u8).collect();
        assert!(Kallsyms::parse(&noisy).is_none());
    }
}
