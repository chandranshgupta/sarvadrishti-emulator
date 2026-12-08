//! Host-side guest RAM string & DEX carver (`DY-04` outside-in forensics ke liye).
//!
//! Guest VM ke andar bina agent daale, raw physical memory slice se printable ASCII
//! strings aur `dex\n035` / `dex\n039` headers carve karta hai.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarvedString {
    pub offset: usize,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarvedDex {
    pub offset: usize,
    pub file_size: u32,
}

/// Raw guest RAM me se `min_len` ya usse lambi printable ASCII strings nikalta hai.
pub fn carve_ascii_strings(ram: &[u8], min_len: usize, max_hits: usize) -> Vec<CarvedString> {
    let mut hits = Vec::new();
    let mut start: Option<usize> = None;

    for (i, &b) in ram.iter().enumerate() {
        let printable = (0x20..=0x7E).contains(&b);
        if printable {
            if start.is_none() {
                start = Some(i);
            }
        } else if let Some(s) = start.take() {
            if i - s >= min_len {
                hits.push(CarvedString {
                    offset: s,
                    value: String::from_utf8_lossy(&ram[s..i]).into_owned(),
                });
                if hits.len() >= max_hits {
                    return hits;
                }
            }
        }
    }
    if let Some(s) = start {
        if ram.len() - s >= min_len && hits.len() < max_hits {
            hits.push(CarvedString {
                offset: s,
                value: String::from_utf8_lossy(&ram[s..]).into_owned(),
            });
        }
    }
    hits
}

/// Raw guest RAM me se valid-looking `dex\n03x\0` headers carve karta hai.
pub fn carve_dex_headers(ram: &[u8], max_hits: usize) -> Vec<CarvedDex> {
    let mut out = Vec::new();
    if ram.len() < 112 {
        return out;
    }
    for i in 0..=ram.len() - 112 {
        if &ram[i..i + 4] == b"dex\n" && ram[i + 7] == 0 {
            let file_size = u32::from_le_bytes(ram[i + 32..i + 36].try_into().unwrap());
            let header_size = u32::from_le_bytes(ram[i + 36..i + 40].try_into().unwrap());
            if header_size == 0x70 && file_size >= 112 {
                out.push(CarvedDex {
                    offset: i,
                    file_size,
                });
                if out.len() >= max_hits {
                    break;
                }
            }
        }
    }
    out
}

/// Ek carved string ka encoding: ASCII bytes ya UTF-16LE (ART/Java heap strings aksar UTF-16 me).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrEncoding {
    Ascii,
    Utf16Le,
}

/// Streaming carve totals.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StringTotals {
    pub ascii: u64,
    pub utf16: u64,
    pub truncated: u64,
}

/// Poori RAM ki SAARI strings (koi hit cap nahi) `out` me likhta hai, ek line per string:
/// `A|U <tab> 0x<offset> <tab> <text>`. ASCII aur UTF-16LE (dono alignments) dono.
/// `max_len` se lambi string kaat di jaati hai aur `truncated` me gini jaati hai — line kabhi
/// bound se bahar nahi jaati. Linear time, ek pass per encoding/alignment.
pub fn write_all_strings(
    ram: &[u8],
    min_len: usize,
    max_len: usize,
    out: &mut dyn std::io::Write,
) -> std::io::Result<StringTotals> {
    let min_len = min_len.max(1);
    let mut t = StringTotals::default();
    let printable = |b: u8| (0x20..=0x7E).contains(&b);
    let mut emit = |enc: StrEncoding, off: usize, text: &[u8], t: &mut StringTotals| -> std::io::Result<()> {
        let (tag, cut) = match enc {
            StrEncoding::Ascii => {
                t.ascii += 1;
                ('A', text.len() > max_len)
            }
            StrEncoding::Utf16Le => {
                t.utf16 += 1;
                ('U', text.len() > max_len)
            }
        };
        if cut {
            t.truncated += 1;
        }
        let body = &text[..text.len().min(max_len)];
        write!(out, "{tag}\t{off:#010x}\t")?;
        out.write_all(body)?;
        out.write_all(if cut { b"...\n" } else { b"\n" })
    };
    // ASCII pass.
    let mut start: Option<usize> = None;
    for i in 0..=ram.len() {
        let p = i < ram.len() && printable(ram[i]);
        if p {
            start.get_or_insert(i);
        } else if let Some(s) = start.take() {
            if i - s >= min_len {
                emit(StrEncoding::Ascii, s, &ram[s..i], &mut t)?;
            }
        }
    }
    // UTF-16LE passes: (printable, 0x00) code units, alignment 0 aur 1.
    let mut text: Vec<u8> = Vec::new();
    for align in 0..2usize {
        let mut s0: Option<usize> = None;
        text.clear();
        let mut i = align;
        loop {
            let unit = if i + 1 < ram.len() { Some((ram[i], ram[i + 1])) } else { None };
            match unit {
                Some((c, 0)) if printable(c) => {
                    s0.get_or_insert(i);
                    if text.len() <= max_len {
                        text.push(c);
                    }
                }
                _ => {
                    if let Some(s) = s0.take() {
                        if (i - s) / 2 >= min_len {
                            emit(StrEncoding::Utf16Le, s, &text, &mut t)?;
                        }
                    }
                    text.clear();
                    if unit.is_none() {
                        break;
                    }
                }
            }
            i += 2;
        }
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_all_strings_finds_ascii_and_utf16_without_a_cap() {
        let mut ram = vec![0u8; 512];
        ram[8..24].copy_from_slice(b"api.evil.example");
        // "token=abc" UTF-16LE at an odd offset (alignment 1).
        for (k, c) in b"token=abcd".iter().enumerate() {
            ram[101 + k * 2] = *c;
        }
        ram[300..340].copy_from_slice(&[b'x'; 40]);
        let mut out = Vec::new();
        let t = write_all_strings(&ram, 8, 16, &mut out).unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.contains("A\t0x00000008\tapi.evil.example\n"), "{s}");
        assert!(s.contains("U\t0x00000065\ttoken=abcd\n"), "{s}");
        assert!(s.contains(&format!("A\t0x0000012c\t{}...\n", "x".repeat(16))), "{s}");
        assert_eq!((t.ascii, t.utf16, t.truncated), (2, 1, 1));
    }

    #[test]
    fn carves_ascii_urls_and_dex_header() {
        let mut ram = vec![0u8; 256];
        ram[16..37].copy_from_slice(b"https://c2.example/x!");
        ram[100..108].copy_from_slice(b"dex\n035\0");
        ram[132..136].copy_from_slice(&4096u32.to_le_bytes()); // file_size
        ram[136..140].copy_from_slice(&0x70u32.to_le_bytes()); // header_size

        let strs = carve_ascii_strings(&ram, 8, 10);
        assert_eq!(strs.len(), 1);
        assert_eq!(strs[0].offset, 16);
        assert_eq!(strs[0].value, "https://c2.example/x!");

        let dex = carve_dex_headers(&ram, 10);
        assert_eq!(dex.len(), 1);
        assert_eq!(dex[0].offset, 100);
        assert_eq!(dex[0].file_size, 4096);
    }
}
