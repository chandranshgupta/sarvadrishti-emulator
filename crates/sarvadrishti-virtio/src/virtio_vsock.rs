//! VirtIO socket device (`virtio-vsock`, device_id=19) for direct host<->guest `adbd`.
//!
//! Android 13 (`adbd`) vsock port `5555` par listen karta hai, isliye `eth0` ya
//! modem ke bina bhi host `adb connect 127.0.0.1:5555` seedha guest `adbd` tak
//! pahunch sakta hai. Queues: 0 = RX (host -> guest), 1 = TX (guest -> host), 2 = Event.

use std::collections::{HashMap, VecDeque};

use crate::{guest_slice, guest_slice_mut, MmioTransport, VirtioError};

pub const VIRTIO_ID_VSOCK: u32 = 19;
pub const HOST_CID: u64 = 2;
pub const GUEST_CID: u64 = 3;
pub const HDR_LEN: usize = 44;

const TYPE_STREAM: u16 = 1;
const OP_REQUEST: u16 = 1;
const OP_RESPONSE: u16 = 2;
const OP_RST: u16 = 3;
const OP_SHUTDOWN: u16 = 4;
const OP_RW: u16 = 5;
const OP_CREDIT_UPDATE: u16 = 6;
const OP_CREDIT_REQUEST: u16 = 7;

const BUF_ALLOC: u32 = 256 * 1024;
const MAX_CHUNK: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct VsockHdr {
    src_cid: u64,
    dst_cid: u64,
    src_port: u32,
    dst_port: u32,
    len: u32,
    typ: u16,
    op: u16,
    flags: u32,
    buf_alloc: u32,
    fwd_cnt: u32,
}

impl VsockHdr {
    fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < HDR_LEN {
            return None;
        }
        let u64_ = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        let u32_ = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let u16_ = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        Some(Self {
            src_cid: u64_(0),
            dst_cid: u64_(8),
            src_port: u32_(16),
            dst_port: u32_(20),
            len: u32_(24),
            typ: u16_(28),
            op: u16_(30),
            flags: u32_(32),
            buf_alloc: u32_(36),
            fwd_cnt: u32_(40),
        })
    }

    fn encode(&self) -> [u8; HDR_LEN] {
        let mut b = [0u8; HDR_LEN];
        b[0..8].copy_from_slice(&self.src_cid.to_le_bytes());
        b[8..16].copy_from_slice(&self.dst_cid.to_le_bytes());
        b[16..20].copy_from_slice(&self.src_port.to_le_bytes());
        b[20..24].copy_from_slice(&self.dst_port.to_le_bytes());
        b[24..28].copy_from_slice(&self.len.to_le_bytes());
        b[28..30].copy_from_slice(&self.typ.to_le_bytes());
        b[30..32].copy_from_slice(&self.op.to_le_bytes());
        b[32..36].copy_from_slice(&self.flags.to_le_bytes());
        b[36..40].copy_from_slice(&self.buf_alloc.to_le_bytes());
        b[40..44].copy_from_slice(&self.fwd_cnt.to_le_bytes());
        b
    }
}

#[derive(Debug, Default)]
struct VsockConn {
    connected: bool,
    closed: bool,
    tx_cnt: u32,
    rx_cnt: u32,
    peer_buf_alloc: u32,
    peer_fwd_cnt: u32,
    to_host: VecDeque<u8>,
}

/// Guest-driven queues ki upper limits.
const MAX_RX_PACKETS: usize = 4096;
const MAX_TO_HOST: usize = 4 * 1024 * 1024;

/// VirtIO-vsock device state.
#[derive(Debug)]
pub struct VirtioVsockMmio {
    pub transport: MmioTransport,
    pub driver_ready: bool,
    rx_queue: VecDeque<Vec<u8>>,
    conns: HashMap<(u32, u32), VsockConn>,
}

impl Default for VirtioVsockMmio {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtioVsockMmio {
    pub fn new() -> Self {
        Self {
            transport: MmioTransport::new(VIRTIO_ID_VSOCK, 3),
            driver_ready: false,
            rx_queue: VecDeque::new(),
            conns: HashMap::new(),
        }
    }

    /// PCI config space: `guest_cid: u64` (8 bytes).
    pub fn config_bytes(&self) -> Vec<u8> {
        GUEST_CID.to_le_bytes().to_vec()
    }

    fn enqueue_pkt(&mut self, hdr: VsockHdr, payload: &[u8]) {
        // Guest RX buffers na de to control packets drop (credit cumulative hai); data packets rakho.
        if hdr.op != OP_RW && self.rx_queue.len() >= MAX_RX_PACKETS {
            return;
        }
        let mut pkt = Vec::with_capacity(HDR_LEN + payload.len());
        pkt.extend_from_slice(&hdr.encode());
        pkt.extend_from_slice(payload);
        self.rx_queue.push_back(pkt);
    }

    /// Host side se guest ke `guest_port` (e.g. 5555) par stream connect karo.
    pub fn open_host_conn(&mut self, host_port: u32, guest_port: u32) {
        self.conns.insert((host_port, guest_port), VsockConn::default());
        self.enqueue_pkt(
            VsockHdr {
                src_cid: HOST_CID,
                dst_cid: GUEST_CID,
                src_port: host_port,
                dst_port: guest_port,
                len: 0,
                typ: TYPE_STREAM,
                op: OP_REQUEST,
                flags: 0,
                buf_alloc: BUF_ALLOC,
                fwd_cnt: 0,
            },
            &[],
        );
    }

    /// Host -> guest data bhejo.
    pub fn send_host_data(&mut self, host_port: u32, guest_port: u32, data: &[u8]) {
        let Some(conn) = self.conns.get_mut(&(host_port, guest_port)) else {
            return;
        };
        if !conn.connected || conn.closed {
            return;
        }
        let fwd_cnt = conn.tx_cnt;
        for chunk in data.chunks(MAX_CHUNK) {
            conn.rx_cnt = conn.rx_cnt.wrapping_add(chunk.len() as u32);
            let mut pkt = Vec::with_capacity(HDR_LEN + chunk.len());
            pkt.extend_from_slice(
                &VsockHdr {
                    src_cid: HOST_CID,
                    dst_cid: GUEST_CID,
                    src_port: host_port,
                    dst_port: guest_port,
                    len: chunk.len() as u32,
                    typ: TYPE_STREAM,
                    op: OP_RW,
                    flags: 0,
                    buf_alloc: BUF_ALLOC,
                    fwd_cnt,
                }
                .encode(),
            );
            pkt.extend_from_slice(chunk);
            self.rx_queue.push_back(pkt);
        }
    }

    /// Host side se connection band karo.
    pub fn close_host_conn(&mut self, host_port: u32, guest_port: u32) {
        if let Some(conn) = self.conns.remove(&(host_port, guest_port)) {
            self.enqueue_pkt(
                VsockHdr {
                    src_cid: HOST_CID,
                    dst_cid: GUEST_CID,
                    src_port: host_port,
                    dst_port: guest_port,
                    len: 0,
                    typ: TYPE_STREAM,
                    op: OP_RST,
                    flags: 0,
                    buf_alloc: BUF_ALLOC,
                    fwd_cnt: conn.tx_cnt,
                },
                &[],
            );
        }
    }

    pub fn is_connected(&self, host_port: u32, guest_port: u32) -> bool {
        self.conns
            .get(&(host_port, guest_port))
            .is_some_and(|c| c.connected && !c.closed)
    }

    /// Kitne bytes guest abhi le sakta hai (virtio-vsock credit:
    /// `peer_buf_alloc - (bytes_sent - peer_fwd_cnt)`). Connect se pehle 0.
    pub fn host_credit(&self, host_port: u32, guest_port: u32) -> usize {
        self.conns
            .get(&(host_port, guest_port))
            .filter(|c| c.connected && !c.closed)
            .map(|c| c.peer_buf_alloc.saturating_sub(c.rx_cnt.wrapping_sub(c.peer_fwd_cnt)) as usize)
            .unwrap_or(0)
    }

    pub fn is_closed(&self, host_port: u32, guest_port: u32) -> bool {
        self.conns
            .get(&(host_port, guest_port))
            .map_or(true, |c| c.closed)
    }

    pub fn take_guest_data(&mut self, host_port: u32, guest_port: u32) -> Vec<u8> {
        self.conns
            .get_mut(&(host_port, guest_port))
            .map(|c| c.to_host.drain(..).collect())
            .unwrap_or_default()
    }

    pub fn notify_queue(&mut self, mem: &mut [u8], q_idx: u16) -> Result<(), VirtioError> {
        match q_idx {
            1 => {
                self.driver_ready = true;
                self.drain_tx(mem)?;
                self.deliver_rx(mem)
            }
            0 => {
                self.driver_ready = true;
                self.deliver_rx(mem)
            }
            2 => {
                self.driver_ready = true;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn drain_tx(&mut self, mem: &mut [u8]) -> Result<(), VirtioError> {
        let mut handled = false;
        while let Some(head) = self.transport.queues[1].next_avail(mem)? {
            self.transport.queues[1].advance_avail();
            let chain = self.transport.queues[1].read_chain(mem, head)?;
            let mut raw = Vec::new();
            for d in &chain {
                if !d.is_device_writable() && d.len > 0 {
                    raw.extend_from_slice(guest_slice(mem, d.addr, d.len as usize)?);
                }
            }
            if let Some(hdr) = VsockHdr::parse(&raw) {
                let payload_end = HDR_LEN.saturating_add(hdr.len as usize).min(raw.len());
                let payload = &raw[HDR_LEN..payload_end];
                self.handle_tx_pkt(hdr, payload);
            }
            self.transport.queues[1].push_used(mem, head, 0)?;
            handled = true;
        }
        if handled {
            self.transport.interrupt_status |= 1;
        }
        Ok(())
    }

    fn handle_tx_pkt(&mut self, hdr: VsockHdr, payload: &[u8]) {
        let key = (hdr.dst_port, hdr.src_port);
        match hdr.op {
            OP_RESPONSE => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.connected = true;
                    conn.peer_buf_alloc = hdr.buf_alloc;
                    conn.peer_fwd_cnt = hdr.fwd_cnt;
                }
            }
            OP_RW => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    // Host drain na kar paye to cap ke baad bytes drop (hostile guest credit ignore kare).
                    if conn.to_host.len() + payload.len() > MAX_TO_HOST {
                        return;
                    }
                    conn.to_host.extend(payload);
                    conn.tx_cnt = conn.tx_cnt.wrapping_add(payload.len() as u32);
                    conn.peer_buf_alloc = hdr.buf_alloc;
                    conn.peer_fwd_cnt = hdr.fwd_cnt;
                    let fwd = conn.tx_cnt;
                    self.enqueue_pkt(
                        VsockHdr {
                            src_cid: HOST_CID,
                            dst_cid: GUEST_CID,
                            src_port: key.0,
                            dst_port: key.1,
                            len: 0,
                            typ: TYPE_STREAM,
                            op: OP_CREDIT_UPDATE,
                            flags: 0,
                            buf_alloc: BUF_ALLOC,
                            fwd_cnt: fwd,
                        },
                        &[],
                    );
                }
            }
            OP_CREDIT_REQUEST => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.peer_buf_alloc = hdr.buf_alloc;
                    conn.peer_fwd_cnt = hdr.fwd_cnt;
                    let fwd = conn.tx_cnt;
                    self.enqueue_pkt(
                        VsockHdr {
                            src_cid: HOST_CID,
                            dst_cid: GUEST_CID,
                            src_port: key.0,
                            dst_port: key.1,
                            len: 0,
                            typ: TYPE_STREAM,
                            op: OP_CREDIT_UPDATE,
                            flags: 0,
                            buf_alloc: BUF_ALLOC,
                            fwd_cnt: fwd,
                        },
                        &[],
                    );
                }
            }
            OP_CREDIT_UPDATE => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.peer_buf_alloc = hdr.buf_alloc;
                    conn.peer_fwd_cnt = hdr.fwd_cnt;
                }
            }
            OP_SHUTDOWN | OP_RST => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.closed = true;
                    if hdr.op == OP_SHUTDOWN {
                        let fwd = conn.tx_cnt;
                        self.enqueue_pkt(
                            VsockHdr {
                                src_cid: HOST_CID,
                                dst_cid: GUEST_CID,
                                src_port: key.0,
                                dst_port: key.1,
                                len: 0,
                                typ: TYPE_STREAM,
                                op: OP_RST,
                                flags: 0,
                                buf_alloc: BUF_ALLOC,
                                fwd_cnt: fwd,
                            },
                            &[],
                        );
                    }
                }
            }
            OP_REQUEST => {
                // Guest se aayi unknown connection requests ko RST se cleanly reject karo.
                self.enqueue_pkt(
                    VsockHdr {
                        src_cid: hdr.dst_cid,
                        dst_cid: hdr.src_cid,
                        src_port: hdr.dst_port,
                        dst_port: hdr.src_port,
                        len: 0,
                        typ: hdr.typ,
                        op: OP_RST,
                        flags: 0,
                        buf_alloc: BUF_ALLOC,
                        fwd_cnt: 0,
                    },
                    &[],
                );
            }
            _ => {}
        }
    }

    pub fn deliver_rx(&mut self, mem: &mut [u8]) -> Result<(), VirtioError> {
        let mut sent = false;
        while let Some(front) = self.rx_queue.front() {
            let Ok(Some(head)) = self.transport.queues[0].next_avail(mem) else {
                break;
            };
            let chain = self.transport.queues[0].read_chain(mem, head)?;
            // Guest ke posted buffers (Linux: 4 KiB) se bada packet kabhi truncate nahi karna:
            // header ka `len` guest kernel trust karta hai (warna usercopy BUG / panic).
            // OP_RW ko capacity ke hisaab se split karo, baaki aage ke liye queue me rakho.
            let cap: usize = chain
                .iter()
                .filter(|d| d.is_device_writable())
                .map(|d| d.len as usize)
                .sum();
            if front.len() > cap {
                let fits_payload = cap.saturating_sub(HDR_LEN);
                let hdr = VsockHdr::parse(&front[..HDR_LEN.min(front.len())]);
                match hdr {
                    Some(h) if h.op == OP_RW && fits_payload > 0 => {
                        let pkt = self.rx_queue.pop_front().unwrap();
                        let payload = &pkt[HDR_LEN..];
                        let mut first = VsockHdr { len: fits_payload as u32, ..h }.encode().to_vec();
                        first.extend_from_slice(&payload[..fits_payload]);
                        let mut rest = VsockHdr { len: (payload.len() - fits_payload) as u32, ..h }.encode().to_vec();
                        rest.extend_from_slice(&payload[fits_payload..]);
                        self.rx_queue.push_front(rest);
                        self.rx_queue.push_front(first);
                    }
                    _ => {
                        // Header bhi nahi samata: buffer khali lautao, packet rakho.
                        self.transport.queues[0].advance_avail();
                        self.transport.queues[0].push_used(mem, head, 0)?;
                        sent = true;
                        continue;
                    }
                }
            }
            let pkt = self.rx_queue.front().unwrap();
            let mut written = 0usize;
            for d in &chain {
                if d.is_device_writable() && d.len > 0 && written < pkt.len() {
                    let take = (d.len as usize).min(pkt.len() - written);
                    let dst = guest_slice_mut(mem, d.addr, take)?;
                    dst.copy_from_slice(&pkt[written..written + take]);
                    written += take;
                }
            }
            self.transport.queues[0].advance_avail();
            self.transport.queues[0].push_used(mem, head, written as u32)?;
            self.rx_queue.pop_front();
            sent = true;
        }
        if sent {
            self.transport.interrupt_status |= 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Queue;

    fn setup_queue(mem: &mut [u8], q: &mut Queue, desc_addr: u64, avail_addr: u64, used_addr: u64) {
        q.num = 8;
        q.desc_addr = desc_addr;
        q.avail_addr = avail_addr;
        q.used_addr = used_addr;
        mem[avail_addr as usize..avail_addr as usize + 4].fill(0);
        mem[used_addr as usize..used_addr as usize + 4].fill(0);
    }

    fn write_desc(mem: &mut [u8], desc_base: u64, idx: u16, addr: u64, len: u32, flags: u16) {
        let off = desc_base as usize + (idx as usize) * 16;
        mem[off..off + 8].copy_from_slice(&addr.to_le_bytes());
        mem[off + 8..off + 12].copy_from_slice(&len.to_le_bytes());
        mem[off + 12..off + 14].copy_from_slice(&flags.to_le_bytes());
        mem[off + 14..off + 16].copy_from_slice(&0u16.to_le_bytes());
    }

    fn push_avail(mem: &mut [u8], avail_base: u64, slot: u16, head: u16) {
        let base = avail_base as usize;
        mem[base + 4 + (slot as usize) * 2..base + 6 + (slot as usize) * 2]
            .copy_from_slice(&head.to_le_bytes());
        let new_idx = slot + 1;
        mem[base + 2..base + 4].copy_from_slice(&new_idx.to_le_bytes());
    }

    #[test]
    fn host_open_and_guest_rw_roundtrip() {
        let mut mem = vec![0u8; 0x20000];
        let mut vsock = VirtioVsockMmio::new();
        setup_queue(&mut mem, &mut vsock.transport.queues[0], 0x1000, 0x2000, 0x3000);
        setup_queue(&mut mem, &mut vsock.transport.queues[1], 0x4000, 0x5000, 0x6000);

        write_desc(&mut mem, 0x1000, 0, 0x7000, 256, 2);
        push_avail(&mut mem, 0x2000, 0, 0);

        vsock.open_host_conn(10001, 5555);
        vsock.deliver_rx(&mut mem).unwrap();
        assert_eq!(vsock.transport.queues[0].used_idx, 1);
        let req = VsockHdr::parse(&mem[0x7000..0x7000 + HDR_LEN]).unwrap();
        assert_eq!(req.op, OP_REQUEST);
        assert_eq!(req.dst_port, 5555);

        // Guest sends OP_RESPONSE + OP_RW("CNXN")
        let resp = VsockHdr {
            src_cid: GUEST_CID,
            dst_cid: HOST_CID,
            src_port: 5555,
            dst_port: 10001,
            len: 0,
            typ: TYPE_STREAM,
            op: OP_RESPONSE,
            flags: 0,
            buf_alloc: BUF_ALLOC,
            fwd_cnt: 0,
        };
        mem[0x8000..0x8000 + HDR_LEN].copy_from_slice(&resp.encode());
        write_desc(&mut mem, 0x4000, 0, 0x8000, HDR_LEN as u32, 0);
        push_avail(&mut mem, 0x5000, 0, 0);

        let rw = VsockHdr {
            src_cid: GUEST_CID,
            dst_cid: HOST_CID,
            src_port: 5555,
            dst_port: 10001,
            len: 4,
            typ: TYPE_STREAM,
            op: OP_RW,
            flags: 0,
            buf_alloc: BUF_ALLOC,
            fwd_cnt: 0,
        };
        mem[0x9000..0x9000 + HDR_LEN].copy_from_slice(&rw.encode());
        mem[0x9000 + HDR_LEN..0x9000 + HDR_LEN + 4].copy_from_slice(b"CNXN");
        write_desc(&mut mem, 0x4000, 1, 0x9000, (HDR_LEN + 4) as u32, 0);
        push_avail(&mut mem, 0x5000, 1, 1);

        vsock.notify_queue(&mut mem, 1).unwrap();
        assert!(vsock.is_connected(10001, 5555));
        assert_eq!(vsock.take_guest_data(10001, 5555), b"CNXN");
    }

    #[test]
    fn large_host_write_is_split_to_fit_guest_rx_buffers() {
        let mut mem = vec![0u8; 0x40000];
        let mut vsock = VirtioVsockMmio::new();
        setup_queue(&mut mem, &mut vsock.transport.queues[0], 0x1000, 0x2000, 0x3000);
        vsock.open_host_conn(10001, 5555);
        let resp = VsockHdr {
            src_cid: GUEST_CID,
            dst_cid: HOST_CID,
            src_port: 5555,
            dst_port: 10001,
            typ: TYPE_STREAM,
            op: OP_RESPONSE,
            buf_alloc: BUF_ALLOC,
            ..Default::default()
        };
        vsock.handle_tx_pkt(resp, &[]);
        vsock.rx_queue.clear(); // drop the REQUEST
        let data: Vec<u8> = (0..10_000u32).map(|i| i as u8).collect();
        vsock.send_host_data(10001, 5555, &data); // one 10000-byte OP_RW (< MAX_CHUNK)

        // Guest posts 4 KiB buffers, like Linux virtio_vsock.
        for i in 0..8u16 {
            write_desc(&mut mem, 0x1000, i, 0x10000 + i as u64 * 0x1000, 4096, 2);
            push_avail(&mut mem, 0x2000, i, i);
        }
        vsock.deliver_rx(&mut mem).unwrap();
        assert!(vsock.rx_queue.is_empty());
        let used = vsock.transport.queues[0].used_idx as u64;
        assert_eq!(used, 3); // 4052 + 4052 + 1896
        let mut got = Vec::new();
        for i in 0..used {
            let base = 0x10000 + i as usize * 0x1000;
            let h = VsockHdr::parse(&mem[base..base + HDR_LEN]).unwrap();
            assert!(h.len as usize + HDR_LEN <= 4096, "packet {i} len {} overflows buffer", h.len);
            assert_eq!(h.op, OP_RW);
            got.extend_from_slice(&mem[base + HDR_LEN..base + HDR_LEN + h.len as usize]);
        }
        assert_eq!(got, data);
    }

    #[test]
    fn host_credit_tracks_guest_buffer() {
        let mut vsock = VirtioVsockMmio::new();
        vsock.open_host_conn(10001, 5555);
        assert_eq!(vsock.host_credit(10001, 5555), 0); // not connected yet
        let hdr = |op, fwd_cnt| VsockHdr {
            src_cid: GUEST_CID,
            dst_cid: HOST_CID,
            src_port: 5555,
            dst_port: 10001,
            len: 0,
            typ: TYPE_STREAM,
            op,
            flags: 0,
            buf_alloc: 100,
            fwd_cnt,
        };
        vsock.handle_tx_pkt(hdr(OP_RESPONSE, 0), &[]);
        assert_eq!(vsock.host_credit(10001, 5555), 100);
        vsock.send_host_data(10001, 5555, &[0u8; 60]);
        assert_eq!(vsock.host_credit(10001, 5555), 40);
        vsock.handle_tx_pkt(hdr(OP_CREDIT_UPDATE, 60), &[]);
        assert_eq!(vsock.host_credit(10001, 5555), 100);
        vsock.handle_tx_pkt(hdr(OP_RST, 60), &[]);
        assert_eq!(vsock.host_credit(10001, 5555), 0);
    }
}
