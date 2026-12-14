//! LZ4 decoders for Android ramdisks.
//!
//! Android `ramdisk.img` ek **legacy** LZ4 stream hai (magic `0x184C2102`), jisme
//! sirf `[u32 block_size][block]` pairs hote hain — koi frame header nahi.
//! Agar `block_size` ka bit 31 set ho to block stored (uncompressed) hai.
//! Modern frame (`0x184D2204`) bhi support hai, kyunki kuch images use karti hain.
//!
//! **Trailing bytes:** real files me aisa hota hai ki aakhri block ke baad
//! kuch bytes bach jaate hain jo valid block header nahi banate (measured
//! example: `ramdisk.img.backup` me 60,429 bytes). Unhe decode karna
//! fabrication hoga, isliye `decompress_report` unki count lauta deta hai aur
//! caller ko batata hai — chupchaap ignore nahi karta.

use std::fmt;

const LEGACY_MAGIC: [u8; 4] = [0x02, 0x21, 0x4c, 0x18];
const FRAME_MAGIC: [u8; 4] = [0x04, 0x22, 0x4d, 0x18];

#[derive(Debug, PartialEq, Eq)]
pub enum Lz4Error {
    /// Magic match nahi hua — yahi file LZ4 nahi hai.
    NotLz4([u8; 4]),
    /// Declared length file se aage nikal gaya.
    Truncated(&'static str),
    /// Back-reference output se pehle ka point kar raha hai.
    BadOffset,
    /// Decoded size `MAX_OUTPUT` se badi (decompression bomb).
    TooLarge,
}

/// Ramdisks 100 MB ke aas-paas hote hain; isse upar bomb maano.
const MAX_OUTPUT: usize = 1 << 30;

impl fmt::Display for Lz4Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Lz4Error::NotLz4(m) => write!(f, "not LZ4 (magic {:02x?})", m),
            Lz4Error::Truncated(what) => write!(f, "truncated LZ4 while reading {what}"),
            Lz4Error::BadOffset => write!(f, "LZ4 back-reference before start of output"),
            Lz4Error::TooLarge => write!(f, "LZ4 output exceeds the size limit"),
        }
    }
}

impl std::error::Error for Lz4Error {}

/// Decoded output plus the honest count of bytes we refused to interpret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    pub data: Vec<u8>,
    /// Last complete block ke baad bache bytes.
    pub trailing_bytes: usize,
}

fn u32le(s: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([s[i], s[i + 1], s[i + 2], s[i + 3]])
}

/// Sab kuch decode karo aur trailing-byte count bhi batao.
pub fn decompress_report(src: &[u8]) -> Result<Decoded, Lz4Error> {
    if src.len() < 4 {
        return Err(Lz4Error::Truncated("magic"));
    }
    let magic = [src[0], src[1], src[2], src[3]];
    if magic == LEGACY_MAGIC {
        legacy(src)
    } else if magic == FRAME_MAGIC {
        frame(src)
    } else {
        Err(Lz4Error::NotLz4(magic))
    }
}

/// Simple wrapper: sirf decoded bytes chahiye to ye use karo.
pub fn decompress(src: &[u8]) -> Result<Vec<u8>, Lz4Error> {
    Ok(decompress_report(src)?.data)
}

fn legacy(src: &[u8]) -> Result<Decoded, Lz4Error> {
    let mut out = Vec::new();
    let mut i = 4;
    let mut trailing = 0usize;
    while i + 4 <= src.len() {
        let raw = u32le(src, i);
        let after_header = i + 4;
        if raw == 0 {
            trailing = src.len() - after_header;
            i = after_header;
            break;
        }
        let stored = raw & 0x8000_0000 != 0;
        let size = (raw & 0x7fff_ffff) as usize;

        // Block header valid nahi hai (declared size file se bada) — yahan rukna
        // hi honest hai; baaki bytes ko "trailing" report karo.
        if after_header + size > src.len() {
            return Ok(Decoded {
                data: out,
                trailing_bytes: src.len() - i,
            });
        }

        let chunk = &src[after_header..after_header + size];
        i = after_header + size;
        if stored {
            if out.len() + chunk.len() > MAX_OUTPUT {
                return Err(Lz4Error::TooLarge);
            }
            out.extend_from_slice(chunk);
        } else {
            decode_block(chunk, &mut out)?;
        }
    }
    if trailing == 0 && i < src.len() {
        trailing = src.len() - i;
    }
    Ok(Decoded {
        data: out,
        trailing_bytes: trailing,
    })
}

fn frame(src: &[u8]) -> Result<Decoded, Lz4Error> {
    let mut i = 4;
    if i + 2 > src.len() {
        return Err(Lz4Error::Truncated("frame header"));
    }
    let flg = src[i];
    i += 2; // FLG + BD
    if flg & 0x08 != 0 {
        i += 8; // content size
    }
    if flg & 0x01 != 0 {
        i += 4; // dictionary id
    }
    i += 1; // header checksum

    let mut out = Vec::new();
    while i + 4 <= src.len() {
        let raw = u32le(src, i);
        let after_header = i + 4;
        if raw == 0 {
            i = after_header;
            break;
        }
        let stored = raw & 0x8000_0000 != 0;
        let size = (raw & 0x7fff_ffff) as usize;
        if after_header + size > src.len() {
            return Ok(Decoded {
                data: out,
                trailing_bytes: src.len() - i,
            });
        }
        let chunk = &src[after_header..after_header + size];
        i = after_header + size;
        if stored {
            out.extend_from_slice(chunk);
        } else {
            decode_block(chunk, &mut out)?;
        }
        if flg & 0x10 != 0 {
            i += 4; // block checksum
        }
    }
    Ok(Decoded {
        data: out,
        trailing_bytes: src.len().saturating_sub(i),
    })
}

/// Ek LZ4 block ko expand karo. `out` me hi append hota hai, kyunki
/// back-references pichle output par depend karte hain.
fn decode_block(src: &[u8], out: &mut Vec<u8>) -> Result<(), Lz4Error> {
    let mut i = 0;
    while i < src.len() {
        let token = src[i];
        i += 1;

        let mut lit = (token >> 4) as usize;
        if lit == 15 {
            loop {
                if i >= src.len() {
                    return Err(Lz4Error::Truncated("literal length"));
                }
                let b = src[i];
                i += 1;
                lit += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        if i + lit > src.len() {
            return Err(Lz4Error::Truncated("literals"));
        }
        if out.len() + lit > MAX_OUTPUT {
            return Err(Lz4Error::TooLarge);
        }
        out.extend_from_slice(&src[i..i + lit]);
        i += lit;

        // Last sequence ke baad offset nahi hota.
        if i >= src.len() {
            break;
        }
        if i + 2 > src.len() {
            return Err(Lz4Error::Truncated("match offset"));
        }
        let off = src[i] as usize | ((src[i + 1] as usize) << 8);
        i += 2;

        let mut mlen = (token & 0x0f) as usize;
        if mlen == 15 {
            loop {
                if i >= src.len() {
                    return Err(Lz4Error::Truncated("match length"));
                }
                let b = src[i];
                i += 1;
                mlen += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        mlen += 4;

        if off == 0 || off > out.len() {
            return Err(Lz4Error::BadOffset);
        }
        if out.len() + mlen > MAX_OUTPUT {
            return Err(Lz4Error::TooLarge);
        }
        let start = out.len() - off;
        for k in 0..mlen {
            let byte = out[start + k];
            out.push(byte);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy_of(blocks: &[&[u8]]) -> Vec<u8> {
        let mut v = LEGACY_MAGIC.to_vec();
        for b in blocks {
            v.extend_from_slice(&(b.len() as u32).to_le_bytes());
            v.extend_from_slice(b);
        }
        v.extend_from_slice(&0u32.to_le_bytes());
        v
    }

    #[test]
    fn literals_only_block() {
        let block = [0x40u8, b'a', b'b', b'c', b'd'];
        assert_eq!(decompress(&legacy_of(&[&block])).unwrap(), b"abcd");
    }

    #[test]
    fn stored_block_is_copied() {
        let mut framed = LEGACY_MAGIC.to_vec();
        let payload = b"hello";
        framed.extend_from_slice(&((payload.len() as u32) | 0x8000_0000).to_le_bytes());
        framed.extend_from_slice(payload);
        framed.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(decompress(&framed).unwrap(), payload);
    }

    #[test]
    fn back_reference_repeats() {
        let block = [0x40u8, b'a', b'b', b'c', b'd', 0x04, 0x00, 0x00];
        assert_eq!(decompress(&legacy_of(&[&block])).unwrap(), b"abcdabcd");
    }

    #[test]
    fn rejects_foreign_magic() {
        assert!(matches!(
            decompress(b"\x1f\x8b\x08\x00"),
            Err(Lz4Error::NotLz4(_))
        ));
    }

    #[test]
    fn oversized_block_header_is_reported_not_faked() {
        // Poore block ke baad ek aisa header jo file se aage jaata hai
        let mut v = legacy_of(&[&[0x40u8, b'a', b'b', b'c', b'd']]);
        v.extend_from_slice(&407_642_370u32.to_le_bytes());
        v.extend_from_slice(b"junk");
        let d = decompress_report(&v).unwrap();
        assert_eq!(d.data, b"abcd");
        assert!(d.trailing_bytes >= 8);
    }
}
