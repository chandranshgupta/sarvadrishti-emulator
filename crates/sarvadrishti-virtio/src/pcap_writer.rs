//! Zero-dependency `.pcap` writer (`virtio-net` + Sarvadrishti `DY-05` ke liye).
//!
//! Classic libpcap format (little-endian, microsecond resolution, LinkType Ethernet = 1).

use std::io::{self, Write};
use std::time::Duration;

const PCAP_MAGIC: u32 = 0xA1B2_C3D4;
const PCAP_VERSION_MAJOR: u16 = 2;
const PCAP_VERSION_MINOR: u16 = 4;
const LINKTYPE_ETHERNET: u32 = 1;

pub struct PcapWriter<W: Write> {
    out: W,
}

impl<W: Write> PcapWriter<W> {
    /// Naya PCAP stream shuru karta hai aur 24-byte global header likhta hai.
    pub fn new(mut out: W, snaplen: u32) -> io::Result<Self> {
        let mut hdr = [0u8; 24];
        hdr[0..4].copy_from_slice(&PCAP_MAGIC.to_le_bytes());
        hdr[4..6].copy_from_slice(&PCAP_VERSION_MAJOR.to_le_bytes());
        hdr[6..8].copy_from_slice(&PCAP_VERSION_MINOR.to_le_bytes());
        // thiszone (0), sigfigs (0) -> bytes 8..16 already 0
        hdr[16..20].copy_from_slice(&snaplen.to_le_bytes());
        hdr[20..24].copy_from_slice(&LINKTYPE_ETHERNET.to_le_bytes());
        out.write_all(&hdr)?;
        Ok(Self { out })
    }

    /// Ek Ethernet frame (ya captured slice) PCAP record ke roop me likhta hai.
    pub fn write_packet(&mut self, ts: Duration, frame: &[u8]) -> io::Result<()> {
        let secs = ts.as_secs() as u32;
        let usecs = ts.subsec_micros();
        let len = frame.len() as u32;

        let mut rec = [0u8; 16];
        rec[0..4].copy_from_slice(&secs.to_le_bytes());
        rec[4..8].copy_from_slice(&usecs.to_le_bytes());
        rec[8..12].copy_from_slice(&len.to_le_bytes());
        rec[12..16].copy_from_slice(&len.to_le_bytes());
        self.out.write_all(&rec)?;
        self.out.write_all(frame)?;
        Ok(())
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }

    /// Andar ka writer wapas (tests me bane hue pcap bytes padhne ke liye).
    pub fn into_inner(self) -> W {
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_valid_pcap_header_and_record() {
        let mut buf = Vec::new();
        let mut w = PcapWriter::new(&mut buf, 65535).unwrap();
        w.write_packet(Duration::from_millis(1500), &[0xAA, 0xBB, 0xCC, 0xDD])
            .unwrap();
        w.flush().unwrap();

        assert_eq!(buf.len(), 24 + 16 + 4);
        assert_eq!(&buf[0..4], &PCAP_MAGIC.to_le_bytes());
        assert_eq!(&buf[20..24], &LINKTYPE_ETHERNET.to_le_bytes());
        // Record timestamp = 1s, 500_000us, len = 4
        assert_eq!(&buf[24..28], &1u32.to_le_bytes());
        assert_eq!(&buf[28..32], &500_000u32.to_le_bytes());
        assert_eq!(&buf[32..36], &4u32.to_le_bytes());
        assert_eq!(&buf[40..44], &[0xAA, 0xBB, 0xCC, 0xDD]);
    }
}
