//! Exfiltration detector: run folder ki capture files (pcap, DNS log, memory strings, logs) me
//! decoy persona ke har canary/number ko dhoondta hai - plain, hex, base64 aur URL-encoded roop me.
//!
//! Limit (jhooth nahi): TLS/encrypted payload ke andar ka data pcap me nahi dikhta. Detector
//! sirf wahi pakadta hai jo wire par (DNS naam, plain HTTP, ya kisi bhi unencrypted roop me) ya RAM
//! strings me dikhe. "Nahi mila" ka matlab "nahi gaya" nahi hai.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// Kaunsa bait (`canary:Download/passwords.txt` ya `contact:Aarav Mehta`).
    pub item: String,
    /// Run folder ki kaunsi file me mila.
    pub file: String,
    /// `plain`, `hex`, `base64` ya `urlenc`.
    pub encoding: &'static str,
    pub offset: u64,
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for ch in data.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        out.push(B64[(n >> 18) as usize & 63]);
        out.push(B64[(n >> 12) as usize & 63]);
        if ch.len() > 1 {
            out.push(B64[(n >> 6) as usize & 63]);
        }
        if ch.len() > 2 {
            out.push(B64[n as usize & 63]);
        }
    }
    out
}

/// Ek needle ke saare search roop: (bytes, encoding). Base64 ke teen alignment (0/1/2 byte aage)
/// kyunki payload me kahin bhi aa sakta hai - sirf bichhla (stable) hissa liya jaata hai.
fn variants(needle: &str) -> Vec<(Vec<u8>, &'static str)> {
    let b = needle.as_bytes();
    let mut v: Vec<(Vec<u8>, &'static str)> = vec![(b.to_vec(), "plain")];
    v.push((b.iter().flat_map(|x| format!("{x:02x}").into_bytes()).collect(), "hex"));
    // `+` URL me %2B hota hai.
    if needle.contains('+') {
        v.push((needle.replace('+', "%2B").into_bytes(), "urlenc"));
    }
    for pad in 0..3usize {
        let mut padded = vec![b'x'; pad];
        padded.extend_from_slice(b);
        let enc = base64(&padded);
        // Pehle 4 chars padding ke saath mix hote hain; end ka partial group bhi hata do.
        let start = if pad == 0 { 0 } else { 4 };
        let end = enc.len() - (enc.len() % 4);
        if end > start + 8 {
            v.push((enc[start..end].to_vec(), "base64"));
        }
    }
    v
}

struct Pattern {
    bytes: Vec<u8>,
    item: usize,
    enc: &'static str,
}

/// Ek byte slice (ek file ka tukda) me saare patterns; first-4-bytes index se linear scan.
fn scan_chunk(pats: &[Pattern], index: &HashMap<[u8; 4], Vec<usize>>, data: &[u8], base: u64, prev_end: u64, file: &str, items: &[String], out: &mut Vec<Hit>) {
    if data.len() < 4 {
        return;
    }
    for i in 0..=data.len() - 4 {
        if let Some(cands) = index.get(&[data[i], data[i + 1], data[i + 2], data[i + 3]]) {
            for &pi in cands {
                let p = &pats[pi];
                // Dobara na ginne ke liye: match tabhi gino jab wo pichhle chunk ke end ke aage tak jaata ho
                // (jo pehle poora andar tha wo pichhle round me gin chuka hai).
                if base + (i + p.bytes.len()) as u64 > prev_end && data[i..].starts_with(&p.bytes) {
                    out.push(Hit { item: items[p.item].clone(), file: file.to_string(), encoding: p.enc, offset: base + i as u64 });
                }
            }
        }
    }
}

/// Ek file ko tukdon me stream karke scan karo (RAM bachti hai; bade pcap/strings ke liye).
pub fn scan_file(path: &Path, needles: &[(String, String)]) -> Result<Vec<Hit>, String> {
    let items: Vec<String> = needles.iter().map(|n| n.0.clone()).collect();
    let mut pats: Vec<Pattern> = Vec::new();
    for (i, (_, n)) in needles.iter().enumerate() {
        for (bytes, enc) in variants(n) {
            if bytes.len() >= 8 {
                pats.push(Pattern { bytes, item: i, enc });
            }
        }
    }
    let mut index: HashMap<[u8; 4], Vec<usize>> = HashMap::new();
    for (pi, p) in pats.iter().enumerate() {
        index.entry([p.bytes[0], p.bytes[1], p.bytes[2], p.bytes[3]]).or_default().push(pi);
    }
    let maxlen = pats.iter().map(|p| p.bytes.len()).max().unwrap_or(0);
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let mut f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    const CHUNK: usize = 4 * 1024 * 1024;
    let mut buf: Vec<u8> = Vec::with_capacity(CHUNK + maxlen);
    let (mut base, mut prev_end) = (0u64, 0u64);
    let mut hits = Vec::new();
    let mut chunk = vec![0u8; CHUNK];
    loop {
        let n = f.read(&mut chunk).map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        scan_chunk(&pats, &index, &buf, base, prev_end, &name, &items, &mut hits);
        prev_end = base + buf.len() as u64;
        // Agle round ke liye sirf akhri maxlen-1 bytes rakho (chunk border par kata hua match).
        let keep = buf.len().min(maxlen.saturating_sub(1));
        let drop = buf.len() - keep;
        base += drop as u64;
        buf.drain(..drop);
    }
    Ok(hits)
}

/// Poore run folder ko scan karo (decoy.json ko chhodkar - usme needles khud likhe hain).
pub fn scan_run(dir: &Path, needles: &[(String, String)]) -> Result<Vec<Hit>, String> {
    let mut all = Vec::new();
    let rd = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut files: Vec<_> = rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_file()).collect();
    files.sort();
    for p in files {
        let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if matches!(name.as_str(), "decoy.json" | "decoy-needles.tsv" | "exfil.txt" | "live.sock" | "files-baseline.tsv" | "files-changed.txt") {
            continue;
        }
        all.extend(scan_file(&p, needles)?);
    }
    Ok(all)
}

/// `sarvadrishti exfil <run-folder>`: decoy-needles.tsv padho, run scan karo, `exfil.txt` likho aur dikhao.
pub fn cmd_exfil(args: &[String]) -> Result<(), String> {
    let dir = std::path::PathBuf::from(args.first().ok_or("usage: sarvadrishti exfil <run-folder>")?);
    let tsv = std::fs::read_to_string(dir.join("decoy-needles.tsv")).map_err(|e| format!("{}: {e} (was the run started with a decoy phone?)", dir.join("decoy-needles.tsv").display()))?;
    let needles: Vec<(String, String)> = tsv.lines().filter_map(|l| l.split_once('\t')).map(|(a, b)| (a.to_string(), b.to_string())).collect();
    let hits = scan_run(&dir, &needles)?;
    let text = report(&hits, needles.len());
    std::fs::write(dir.join("exfil.txt"), &text).map_err(|e| format!("write exfil.txt: {e}"))?;
    print!("{text}");
    Ok(())
}

/// Insaan ke padhne layak report.
pub fn report(hits: &[Hit], needle_count: usize) -> String {
    let mut s = String::new();
    if hits.is_empty() {
        s.push_str(&format!("No decoy value found in the captures ({needle_count} checked).\nThis does not prove nothing left: encrypted traffic is not readable here.\n"));
        return s;
    }
    s.push_str(&format!("{} sighting(s) of decoy values in the captures:\n", hits.len()));
    for h in hits {
        s.push_str(&format!("  {}  found in {} ({}, byte {})\n", h.item, h.file, h.encoding, h.offset));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("sarvadrishti-exfil-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn needles() -> Vec<(String, String)> {
        vec![("canary:Download/passwords.txt".into(), "0123456789abcdef".into()), ("contact:Aarav Mehta".into(), "+15550100425".into())]
    }

    #[test]
    fn finds_plain_hex_base64_and_urlencoded() {
        let d = tmp("enc");
        let mut data = b"GET /x?id=".to_vec();
        data.extend_from_slice(b"0123456789abcdef");
        data.extend_from_slice(b" HTTP/1.1\r\nX: ");
        data.extend(b"0123456789abcdef".iter().flat_map(|b| format!("{b:02x}").into_bytes()));
        data.extend_from_slice(b"\r\nY: ");
        data.extend(base64(b"0123456789abcdef"));
        data.extend_from_slice(b"\r\nZ: %2B15550100425 ");
        data.extend(vec![b'.'; 300]);
        std::fs::write(d.join("net.pcap"), &data).unwrap();
        let hits = scan_run(&d, &needles()).unwrap();
        let enc: Vec<&str> = hits.iter().map(|h| h.encoding).collect();
        for e in ["plain", "hex", "base64", "urlenc"] {
            assert!(enc.contains(&e), "{e} nahi mila: {hits:?}");
        }
        assert!(hits.iter().any(|h| h.item.starts_with("contact:") && h.encoding == "urlenc"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn finds_base64_at_every_alignment() {
        let d = tmp("align");
        for pad in 0..3usize {
            let mut payload = vec![b'q'; pad];
            payload.extend_from_slice(b"0123456789abcdef");
            payload.extend_from_slice(b"tail");
            std::fs::write(d.join(format!("a{pad}.bin")), base64(&payload)).unwrap();
        }
        let hits = scan_run(&d, &needles()).unwrap();
        for pad in 0..3 {
            assert!(hits.iter().any(|h| h.file == format!("a{pad}.bin") && h.encoding == "base64"), "alignment {pad}: {hits:?}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn clean_run_has_no_hits_and_report_says_so_honestly() {
        let d = tmp("clean");
        std::fs::write(d.join("dns.txt"), "example.com\nupdate.example.org\n").unwrap();
        let hits = scan_run(&d, &needles()).unwrap();
        assert!(hits.is_empty());
        assert!(report(&hits, 2).contains("does not prove"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn match_split_across_chunk_boundary_is_counted_once() {
        let d = tmp("chunk");
        // 4 MiB chunk border ke theek bichh me canary.
        let mut data = vec![b'.'; 4 * 1024 * 1024 - 7];
        data.extend_from_slice(b"0123456789abcdef");
        data.extend(vec![b'.'; 1000]);
        std::fs::write(d.join("big.bin"), &data).unwrap();
        let hits = scan_run(&d, &needles()).unwrap();
        let plain: Vec<_> = hits.iter().filter(|h| h.encoding == "plain").collect();
        assert_eq!(plain.len(), 1, "{hits:?}");
        assert_eq!(plain[0].offset, (4 * 1024 * 1024 - 7) as u64);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn decoy_json_itself_is_not_scanned() {
        let d = tmp("skip");
        std::fs::write(d.join("decoy.json"), "0123456789abcdef").unwrap();
        assert!(scan_run(&d, &needles()).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
