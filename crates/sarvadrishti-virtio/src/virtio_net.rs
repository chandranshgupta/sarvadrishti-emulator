//! Minimal `virtio-net` device model + `virtio-mmio` VirtQueue wiring + PCAP hook.
//!
//! VirtIO 1.x MMIO net device (`device_id = 1`, queues: `0 = RX`, `1 = TX`):
//! - 12-byte `virtio_net_hdr_v1` header strip/prepend karta hai
//! - Guest se aane wale har TX Ethernet frame ko `PcapWriter` me record karta hai
//! - `VirtioNetMmio` guest memory ke VirtQueues par TX drain aur RX deliver karta hai

use std::collections::VecDeque;
use std::io::{self, Write};
use std::time::Duration;

use crate::pcap_writer::PcapWriter;
use crate::{guest_slice, guest_slice_mut, MmioTransport, VirtioError};

pub const VIRTIO_DEVICE_NET: u32 = 1;
pub const VIRTIO_NET_HDR_LEN: usize = 12;

/// VirtIO-Net feature flags (`virtio_net.ko` MAC + link status ke liye).
pub const VIRTIO_NET_F_MAC: u64 = 1 << 5;
pub const VIRTIO_NET_F_STATUS: u64 = 1 << 16;
pub const VIRTIO_NET_S_LINK_UP: u16 = 1;
pub const VIRTIO_NET_FEATURES: u64 = VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS;

/// `virtio_net_config` bytes (`mac[6]` + `status: le16`).
pub fn device_config(mac: [u8; 6], link_up: bool) -> Vec<u8> {
    let mut cfg = Vec::with_capacity(8);
    cfg.extend_from_slice(&mac);
    let status: u16 = if link_up { VIRTIO_NET_S_LINK_UP } else { 0 };
    cfg.extend_from_slice(&status.to_le_bytes());
    cfg
}

/// VirtIO 1.x `virtio_net_hdr_v1` (12 bytes, little-endian).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VirtioNetHdr {
    pub flags: u8,
    pub gso_type: u8,
    pub hdr_len: u16,
    pub gso_size: u16,
    pub csum_start: u16,
    pub csum_offset: u16,
    pub num_buffers: u16,
}

impl VirtioNetHdr {
    pub fn to_bytes(self) -> [u8; VIRTIO_NET_HDR_LEN] {
        let mut b = [0u8; VIRTIO_NET_HDR_LEN];
        b[0] = self.flags;
        b[1] = self.gso_type;
        b[2..4].copy_from_slice(&self.hdr_len.to_le_bytes());
        b[4..6].copy_from_slice(&self.gso_size.to_le_bytes());
        b[6..8].copy_from_slice(&self.csum_start.to_le_bytes());
        b[8..10].copy_from_slice(&self.csum_offset.to_le_bytes());
        b[10..12].copy_from_slice(&self.num_buffers.to_le_bytes());
        b
    }
}

/// Minimal `virtio-net` state: MAC, RX queue, aur optional live PCAP tap.
pub struct VirtioNet<W: Write> {
    pub mac: [u8; 6],
    rx_queue: VecDeque<Vec<u8>>,
    pcap: Option<PcapWriter<W>>,
    pub tx_packets: u64,
    pub rx_packets: u64,
}

impl<W: Write> VirtioNet<W> {
    pub fn new(mac: [u8; 6], pcap: Option<PcapWriter<W>>) -> Self {
        Self {
            mac,
            rx_queue: VecDeque::new(),
            pcap,
            tx_packets: 0,
            rx_packets: 0,
        }
    }

    /// Guest TX buffer (`[12-byte virtio_net_hdr][Ethernet frame]`) ko parse karta hai,
    /// PCAP me likhta hai, aur raw Ethernet frame return karta hai.
    pub fn handle_tx(&mut self, buf: &[u8], ts: Duration) -> io::Result<Option<Vec<u8>>> {
        if buf.len() <= VIRTIO_NET_HDR_LEN {
            return Ok(None);
        }
        let frame = &buf[VIRTIO_NET_HDR_LEN..];
        if let Some(ref mut p) = self.pcap {
            p.write_packet(ts, frame)?;
        }
        self.tx_packets += 1;
        Ok(Some(frame.to_vec()))
    }

    /// Host se guest ko bhejne ke liye ek Ethernet frame queue karta hai (PCAP me bhi record hota hai).
    pub fn enqueue_rx(&mut self, frame: &[u8], ts: Duration) -> io::Result<()> {
        if let Some(ref mut p) = self.pcap {
            p.write_packet(ts, frame)?;
        }
        let hdr = VirtioNetHdr {
            num_buffers: 1,
            ..Default::default()
        };
        let mut pkt = Vec::with_capacity(VIRTIO_NET_HDR_LEN + frame.len());
        pkt.extend_from_slice(&hdr.to_bytes());
        pkt.extend_from_slice(frame);
        self.rx_queue.push_back(pkt);
        self.rx_packets += 1;
        Ok(())
    }

    /// Guest ko deliver hone ke liye ruke packets (NAT backpressure).
    pub fn rx_backlog(&self) -> usize {
        self.rx_queue.len()
    }

    /// Guest RX ring me likhne ke liye agla `[hdr + frame]` packet nikalta hai.
    pub fn pop_rx(&mut self) -> Option<Vec<u8>> {
        self.rx_queue.pop_front()
    }
}

/// `virtio-mmio` v2 wrapper: queue 0 = RX, queue 1 = TX.
pub struct VirtioNetMmio<W: Write> {
    pub net: VirtioNet<W>,
    pub transport: MmioTransport,
}

impl<W: Write> VirtioNetMmio<W> {
    pub fn new(mac: [u8; 6], pcap: Option<PcapWriter<W>>) -> Self {
        Self {
            net: VirtioNet::new(mac, pcap),
            transport: MmioTransport::new(VIRTIO_DEVICE_NET, 2),
        }
    }

    /// TX queue (queue 1) se pending Ethernet frames nikal kar PCAP me likhta hai
    /// aur raw frames return karta hai (host handler ko bhejne ke liye).
    pub fn notify_tx(&mut self, mem: &mut [u8], ts: Duration) -> Result<Vec<Vec<u8>>, VirtioError> {
        let mut frames = Vec::new();
        let mut pushed = 0usize;
        while let Some(head) = self.transport.queues[1].next_avail(mem)? {
            let chain = self.transport.queues[1].read_chain(mem, head)?;
            let mut combined = Vec::new();
            for d in chain {
                if !d.is_device_writable() {
                    combined.extend_from_slice(guest_slice(mem, d.addr, d.len as usize)?);
                }
            }
            if let Some(frame) = self.net.handle_tx(&combined, ts)? {
                frames.push(frame);
            }
            self.transport.queues[1].push_used(mem, head, 0)?;
            self.transport.queues[1].advance_avail();
            pushed += 1;
        }
        if pushed > 0 {
            self.transport.interrupt_status |= 1;
        }
        Ok(frames)
    }

    /// Queued RX packets ko guest ki RX queue (queue 0) ke writable buffers me likhta hai.
    pub fn deliver_rx(&mut self, mem: &mut [u8]) -> Result<usize, VirtioError> {
        let mut delivered = 0usize;
        while let Some(pkt) = self.net.rx_queue.front() {
            let Some(head) = self.transport.queues[0].next_avail(mem)? else {
                break;
            };
            let chain = self.transport.queues[0].read_chain(mem, head)?;
            let mut off = 0usize;
            for d in chain {
                if !d.is_device_writable() || off >= pkt.len() {
                    continue;
                }
                let take = (d.len as usize).min(pkt.len() - off);
                let dst = guest_slice_mut(mem, d.addr, take)?;
                dst.copy_from_slice(&pkt[off..off + take]);
                off += take;
            }
            self.transport.queues[0].push_used(mem, head, off as u32)?;
            self.transport.queues[0].advance_avail();
            let _ = self.net.pop_rx();
            delivered += 1;
        }
        if delivered > 0 {
            self.transport.interrupt_status |= 1;
        }
        Ok(delivered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tx_and_rx_record_frames_to_pcap() {
        let mut pcap_buf = Vec::new();
        {
            let pcap = PcapWriter::new(&mut pcap_buf, 65535).unwrap();
            let mut net = VirtioNet::new([0x52, 0x54, 0x00, 0x12, 0x34, 0x56], Some(pcap));

            // Guest TX: 12-byte hdr + 14-byte dummy Ethernet frame
            let mut tx = vec![0u8; VIRTIO_NET_HDR_LEN];
            tx.extend_from_slice(&[0xFF; 14]);
            let frame = net.handle_tx(&tx, Duration::from_millis(10)).unwrap().unwrap();
            assert_eq!(frame.len(), 14);
            assert_eq!(net.tx_packets, 1);

            // Host RX
            net.enqueue_rx(&[0xAA; 20], Duration::from_millis(20)).unwrap();
            let rx = net.pop_rx().unwrap();
            assert_eq!(rx.len(), VIRTIO_NET_HDR_LEN + 20);
            assert_eq!(net.rx_packets, 1);
        }
        // 24B global header + (16 + 14) TX + (16 + 20) RX = 90 bytes
        assert_eq!(pcap_buf.len(), 24 + 30 + 36);
    }

    #[test]
    fn device_config_sets_mac_and_link_up() {
        let mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let cfg_up = device_config(mac, true);
        assert_eq!(cfg_up.len(), 8);
        assert_eq!(&cfg_up[0..6], &mac);
        assert_eq!(u16::from_le_bytes([cfg_up[6], cfg_up[7]]), VIRTIO_NET_S_LINK_UP);

        let cfg_down = device_config(mac, false);
        assert_eq!(u16::from_le_bytes([cfg_down[6], cfg_down[7]]), 0);
        assert_eq!(VIRTIO_NET_FEATURES, (1 << 5) | (1 << 16));
    }

    #[test]
    fn mmio_notify_tx_and_deliver_rx_roundtrip() {
        use crate::DESC_F_WRITE;

        let mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let mut mmio = VirtioNetMmio::<Vec<u8>>::new(mac, None);
        let mut mem = vec![0u8; 0x10000];

        // Queue 0 (RX) @ desc=0x1000, avail=0x2000, used=0x3000
        mmio.transport.queues[0].num = 4;
        mmio.transport.queues[0].desc_addr = 0x1000;
        mmio.transport.queues[0].avail_addr = 0x2000;
        mmio.transport.queues[0].used_addr = 0x3000;

        // RX descriptor 0 -> writable buffer at 0x8000 (len 256)
        mem[0x1000..0x1008].copy_from_slice(&0x8000u64.to_le_bytes());
        mem[0x1008..0x100C].copy_from_slice(&256u32.to_le_bytes());
        mem[0x100C..0x100E].copy_from_slice(&DESC_F_WRITE.to_le_bytes());
        mem[0x2002..0x2004].copy_from_slice(&1u16.to_le_bytes()); // avail_idx = 1
        mem[0x2004..0x2006].copy_from_slice(&0u16.to_le_bytes()); // ring[0] = 0

        // Queue 1 (TX) @ desc=0x4000, avail=0x5000, used=0x6000
        mmio.transport.queues[1].num = 4;
        mmio.transport.queues[1].desc_addr = 0x4000;
        mmio.transport.queues[1].avail_addr = 0x5000;
        mmio.transport.queues[1].used_addr = 0x6000;

        // TX descriptor 0 -> readable buffer at 0x9000 (12B hdr + 14B frame)
        let mut tx_pkt = vec![0u8; VIRTIO_NET_HDR_LEN];
        tx_pkt.extend_from_slice(&[0xAB; 14]);
        mem[0x9000..0x9000 + tx_pkt.len()].copy_from_slice(&tx_pkt);
        mem[0x4000..0x4008].copy_from_slice(&0x9000u64.to_le_bytes());
        mem[0x4008..0x400C].copy_from_slice(&(tx_pkt.len() as u32).to_le_bytes());
        mem[0x5002..0x5004].copy_from_slice(&1u16.to_le_bytes()); // avail_idx = 1
        mem[0x5004..0x5006].copy_from_slice(&0u16.to_le_bytes()); // ring[0] = 0

        let frames = mmio.notify_tx(&mut mem, Duration::from_millis(1)).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], vec![0xAB; 14]);
        assert_eq!(mmio.transport.interrupt_status & 1, 1);
        assert_eq!(u16::from_le_bytes([mem[0x6002], mem[0x6003]]), 1);

        mmio.transport.interrupt_status = 0;
        mmio.net.enqueue_rx(&[0xCD; 20], Duration::from_millis(2)).unwrap();
        let delivered = mmio.deliver_rx(&mut mem).unwrap();
        assert_eq!(delivered, 1);
        assert_eq!(mmio.transport.interrupt_status & 1, 1);
        assert_eq!(u16::from_le_bytes([mem[0x3002], mem[0x3003]]), 1);
        assert_eq!(
            u32::from_le_bytes(mem[0x3008..0x300C].try_into().unwrap()),
            (VIRTIO_NET_HDR_LEN + 20) as u32
        );
        assert_eq!(&mem[0x8000 + VIRTIO_NET_HDR_LEN..0x8000 + VIRTIO_NET_HDR_LEN + 20], &[0xCD; 20]);
    }
}
