//! Linux / Android `bootconfig` trailer builder (`sarvadrishti-loader` ke liye).
//!
//! Format (`Documentation/admin-guide/bootconfig.rst`):
//! `[initrd][bootconfig][padding(\0 -> 4-byte aligned)][size(le32)][checksum(le32)][#BOOTCONFIG\n]`

pub const BOOTCONFIG_MAGIC: &[u8; 12] = b"#BOOTCONFIG\n";

/// `params` lines (`key = value`) ko `\n`-separated bootconfig block me pack karta hai,
/// 4-byte align karta hai, aur 20-byte trailer (`size + csum + #BOOTCONFIG\n`) lagata hai.
pub fn build_trailer(params: &[&str]) -> Vec<u8> {
    let mut text = String::new();
    for line in params {
        text.push_str(line);
        if !line.ends_with('\n') {
            text.push('\n');
        }
    }

    let mut out = text.into_bytes();
    let pad = (4 - (out.len() & 3)) & 3;
    out.resize(out.len() + pad, 0);

    let size = out.len() as u32;
    let csum: u32 = out.iter().map(|&b| b as u32).sum();

    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&csum.to_le_bytes());
    out.extend_from_slice(BOOTCONFIG_MAGIC);
    out
}

/// Diye gaye `initrd` bytes ke aakhir me bootconfig + trailer append karta hai.
pub fn append_to_initrd(initrd: &[u8], params: &[&str]) -> Vec<u8> {
    let trailer = build_trailer(params);
    let mut out = Vec::with_capacity(initrd.len() + trailer.len());
    out.extend_from_slice(initrd);
    out.extend_from_slice(&trailer);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_aligned_bootconfig_with_checksum_and_magic() {
        let blob = build_trailer(&["androidboot.hardware = ranchu", "androidboot.selinux = permissive"]);
        // Padded data + 4(size) + 4(csum) + 12(magic)
        assert!(blob.ends_with(BOOTCONFIG_MAGIC));
        let data_len = blob.len() - 20;
        assert_eq!(data_len % 4, 0);

        let size = u32::from_le_bytes(blob[data_len..data_len + 4].try_into().unwrap());
        let csum = u32::from_le_bytes(blob[data_len + 4..data_len + 8].try_into().unwrap());
        let expected_sum: u32 = blob[..data_len].iter().map(|&b| b as u32).sum();
        assert_eq!(size as usize, data_len);
        assert_eq!(csum, expected_sum);
    }
}
