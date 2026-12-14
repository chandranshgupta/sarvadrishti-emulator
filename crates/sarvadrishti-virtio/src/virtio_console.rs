//! VirtIO multiport console device (`virtio-console`, device_id=3).
//!
//! Port 0 (`hvc0`) console sink aur Port 1 (`hvc1`) `goldfish-logcat` stream
//! ke liye hai. Multiport feature ke saath 6 queues hoti hain:
//! - 0: port 0 RX, 1: port 0 TX
//! - 2: control RX (host -> guest), 3: control TX (guest -> host)
//! - 4: port 1 RX, 5: port 1 TX (`goldfish-logcat`)

use std::collections::VecDeque;

use crate::{guest_slice, guest_slice_mut, MmioTransport, VirtioError};

pub const VIRTIO_ID_CONSOLE: u32 = 3;
pub const F_SIZE: u64 = 1 << 0;
pub const F_MULTIPORT: u64 = 1 << 1;
pub const CONSOLE_FEATURES: u64 = F_SIZE | F_MULTIPORT;
pub const MAX_NR_PORTS: u32 = 3;
/// Guest-driven buffers ki upper limits.
const MAX_LOG_LINE: usize = 64 * 1024;
const MAX_LOG_LINES: usize = 10_000;
const MAX_PENDING_CTL: usize = 64;
/// Port 2: named `"modem"` (guest RIL `vendor.qemu.vport.modem`), queues 6 (RX) / 7 (TX).
pub const MODEM_PORT: u32 = 2;
/// `2 * (MAX_NR_PORTS + 1)` queues: per-port RX/TX + control RX/TX.
pub const NUM_QUEUES: usize = 8;

/// VirtIO console control message events (`virtio_console_control`).
mod ctl {
    pub const DEVICE_READY: u16 = 0;
    pub const DEVICE_ADD: u16 = 1;
    pub const PORT_READY: u16 = 3;
    pub const CONSOLE_PORT: u16 = 4;
    pub const PORT_OPEN: u16 = 6;
    #[allow(dead_code)]
    pub const PORT_NAME: u16 = 7;
}

/// Host -> guest control message payload.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CtlMsg {
    id: u32,
    event: u16,
    value: u16,
    extra: Vec<u8>,
}

impl CtlMsg {
    fn new(id: u32, event: u16, value: u16) -> Self {
        Self {
            id,
            event,
            value,
            extra: Vec::new(),
        }
    }

    #[allow(dead_code)]
    fn with_name(id: u32, name: &[u8]) -> Self {
        Self {
            id,
            event: ctl::PORT_NAME,
            value: 1,
            extra: name.to_vec(),
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + self.extra.len());
        out.extend_from_slice(&self.id.to_le_bytes());
        out.extend_from_slice(&self.event.to_le_bytes());
        out.extend_from_slice(&self.value.to_le_bytes());
        out.extend_from_slice(&self.extra);
        out
    }
}

/// Multiport `virtio-console` state.
#[derive(Debug)]
pub struct VirtioConsoleMmio {
    pub transport: MmioTransport,
    pending_ctl: VecDeque<CtlMsg>,
    port1_buf: Vec<u8>,
    pub logcat_lines: VecDeque<String>,
    pub port_open: [bool; MAX_NR_PORTS as usize],
    pub modem: crate::at_modem::AtModem,
}

impl Default for VirtioConsoleMmio {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtioConsoleMmio {
    pub fn new() -> Self {
        Self {
            transport: MmioTransport::new(VIRTIO_ID_CONSOLE, NUM_QUEUES),
            pending_ctl: VecDeque::new(),
            port1_buf: Vec::new(),
            logcat_lines: VecDeque::new(),
            port_open: [false; MAX_NR_PORTS as usize],
            modem: crate::at_modem::AtModem::new(),
        }
    }

    /// PCI config space bytes: cols(u16=80), rows(u16=25), max_nr_ports(u32=2), emerg_wr(u32=0).
    pub fn config_bytes(&self) -> Vec<u8> {
        let mut cfg = Vec::with_capacity(12);
        cfg.extend_from_slice(&80u16.to_le_bytes());
        cfg.extend_from_slice(&25u16.to_le_bytes());
        cfg.extend_from_slice(&MAX_NR_PORTS.to_le_bytes());
        cfg.extend_from_slice(&0u32.to_le_bytes());
        cfg
    }

    /// Guest ne jis queue ko notify kiya hai usko process karo.
    pub fn notify_queue(&mut self, mem: &mut [u8], q_idx: u16) -> Result<(), VirtioError> {
        match q_idx {
            1 => self.drain_port_tx(mem, 1, false),
            5 => self.drain_port_tx(mem, 5, true),
            3 => {
                self.drain_ctl_tx(mem)?;
                self.deliver_ctl(mem)
            }
            2 => self.deliver_ctl(mem),
            // Modem port: TX (7) AT commands -> responder; RX (6) = naye buffers -> replies bhejo.
            7 => {
                self.drain_modem_tx(mem)?;
                self.deliver_modem_rx(mem)
            }
            6 => self.deliver_modem_rx(mem),
            0 | 4 => Ok(()),
            _ => Ok(()),
        }
    }

    fn drain_modem_tx(&mut self, mem: &mut [u8]) -> Result<(), VirtioError> {
        let mut handled = false;
        while let Some(head) = self.transport.queues[7].next_avail(mem)? {
            self.transport.queues[7].advance_avail();
            let chain = self.transport.queues[7].read_chain(mem, head)?;
            for d in &chain {
                if !d.is_device_writable() && d.len > 0 {
                    let bytes = guest_slice(mem, d.addr, d.len as usize)?.to_vec();
                    self.modem.feed(&bytes);
                }
            }
            self.transport.queues[7].push_used(mem, head, 0)?;
            handled = true;
        }
        if handled {
            self.transport.interrupt_status |= 1;
        }
        Ok(())
    }

    /// Pending AT replies ko guest ke posted RX buffers (queue 6) me likho.
    pub fn deliver_modem_rx(&mut self, mem: &mut [u8]) -> Result<(), VirtioError> {
        let mut sent = false;
        while self.modem.has_output() {
            let Ok(Some(head)) = self.transport.queues[6].next_avail(mem) else {
                break;
            };
            let chain = self.transport.queues[6].read_chain(mem, head)?;
            let mut written = 0usize;
            for d in &chain {
                if d.is_device_writable() && d.len > 0 {
                    let chunk = self.modem.take_output(d.len as usize);
                    if chunk.is_empty() {
                        break;
                    }
                    guest_slice_mut(mem, d.addr, chunk.len())?.copy_from_slice(&chunk);
                    written += chunk.len();
                }
            }
            self.transport.queues[6].advance_avail();
            self.transport.queues[6].push_used(mem, head, written as u32)?;
            sent = true;
        }
        if sent {
            self.transport.interrupt_status |= 1;
        }
        Ok(())
    }

    /// Port 1 (`hvc1` = `goldfish-logcat`) se aayi nayi lines nikalo.
    pub fn take_logcat_lines(&mut self) -> Vec<String> {
        self.logcat_lines.drain(..).collect()
    }

    fn drain_port_tx(
        &mut self,
        mem: &mut [u8],
        q_idx: usize,
        capture_logcat: bool,
    ) -> Result<(), VirtioError> {
        let mut handled = false;
        while let Some(head) = self.transport.queues[q_idx].next_avail(mem)? {
            self.transport.queues[q_idx].advance_avail();
            let chain = self.transport.queues[q_idx].read_chain(mem, head)?;
            if capture_logcat {
                for d in &chain {
                    if !d.is_device_writable() && d.len > 0 {
                        let bytes = guest_slice(mem, d.addr, d.len as usize)?;
                        self.push_logcat_bytes(bytes);
                    }
                }
            }
            self.transport.queues[q_idx].push_used(mem, head, 0)?;
            handled = true;
        }
        if handled {
            self.transport.interrupt_status |= 1;
        }
        Ok(())
    }

    fn push_logcat_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            // Newline kabhi na aaye to bhi line cap par flush; queue bhi bounded.
            if b == b'\n' || self.port1_buf.len() >= MAX_LOG_LINE {
                if b != b'\n' {
                    self.port1_buf.push(b);
                }
                let line = String::from_utf8_lossy(&self.port1_buf)
                    .trim_end_matches('\r')
                    .to_string();
                self.port1_buf.clear();
                if !line.is_empty() {
                    if self.logcat_lines.len() >= MAX_LOG_LINES {
                        self.logcat_lines.pop_front();
                    }
                    self.logcat_lines.push_back(line);
                }
            } else {
                self.port1_buf.push(b);
            }
        }
    }

    fn drain_ctl_tx(&mut self, mem: &mut [u8]) -> Result<(), VirtioError> {
        let mut handled = false;
        while let Some(head) = self.transport.queues[3].next_avail(mem)? {
            self.transport.queues[3].advance_avail();
            let chain = self.transport.queues[3].read_chain(mem, head)?;
            let mut buf = Vec::new();
            for d in &chain {
                if !d.is_device_writable() && d.len > 0 {
                    buf.extend_from_slice(guest_slice(mem, d.addr, d.len as usize)?);
                }
            }
            if buf.len() >= 8 {
                let id = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
                let event = u16::from_le_bytes([buf[4], buf[5]]);
                let value = u16::from_le_bytes([buf[6], buf[7]]);
                // Guest replies ke liye RX buffer na de to naye control messages ignore.
                if self.pending_ctl.len() < MAX_PENDING_CTL {
                    self.handle_ctl_msg(id, event, value);
                }
            }
            self.transport.queues[3].push_used(mem, head, 0)?;
            handled = true;
        }
        if handled {
            self.transport.interrupt_status |= 1;
        }
        Ok(())
    }

    fn handle_ctl_msg(&mut self, id: u32, event: u16, value: u16) {
        match event {
            ctl::DEVICE_READY if value == 1 => {
                for port in 0..MAX_NR_PORTS {
                    self.pending_ctl.push_back(CtlMsg::new(port, ctl::DEVICE_ADD, 1));
                }
            }
            ctl::PORT_READY if value == 1 => {
                // Port 0 (`hvc0`) aur Port 1 (`hvc1`) dono unnamed console ports hain
                // taaki Linux `/dev/hvc0` aur `/dev/hvc1` (`goldfish-logcat`) banaye.
                if id == 0 || id == 1 {
                    self.pending_ctl.push_back(CtlMsg::new(id, ctl::CONSOLE_PORT, 1));
                } else if id == MODEM_PORT {
                    // Named port: /sys/class/virtio-ports/vportNpM/name = "modem" ->
                    // qemu-props `vendor.qemu.vport.modem` set karta hai.
                    self.pending_ctl.push_back(CtlMsg::with_name(id, b"modem"));
                }
                self.pending_ctl.push_back(CtlMsg::new(id, ctl::PORT_OPEN, 1));
            }
            ctl::PORT_OPEN => {
                if let Some(slot) = self.port_open.get_mut(id as usize) {
                    *slot = value != 0;
                }
            }
            _ => {}
        }
    }

    pub fn deliver_ctl(&mut self, mem: &mut [u8]) -> Result<(), VirtioError> {
        let mut sent = false;
        while let Some(msg) = self.pending_ctl.front() {
            let Ok(Some(head)) = self.transport.queues[2].next_avail(mem) else {
                break;
            };
            let payload = msg.encode();
            let chain = self.transport.queues[2].read_chain(mem, head)?;
            let mut written = 0usize;
            for d in &chain {
                if d.is_device_writable() && d.len > 0 && written < payload.len() {
                    let take = (d.len as usize).min(payload.len() - written);
                    let dst = guest_slice_mut(mem, d.addr, take)?;
                    dst.copy_from_slice(&payload[written..written + take]);
                    written += take;
                }
            }
            self.transport.queues[2].advance_avail();
            self.transport.queues[2].push_used(mem, head, written as u32)?;
            self.pending_ctl.pop_front();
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
    fn device_ready_enqueues_device_add_for_two_ports() {
        let mut mem = vec![0u8; 0x20000];
        let mut con = VirtioConsoleMmio::new();
        setup_queue(&mut mem, &mut con.transport.queues[2], 0x1000, 0x2000, 0x3000);
        setup_queue(&mut mem, &mut con.transport.queues[3], 0x4000, 0x5000, 0x6000);

        // 2 RX buffers in ctl_rx (q2)
        write_desc(&mut mem, 0x1000, 0, 0x7000, 64, 2);
        write_desc(&mut mem, 0x1000, 1, 0x7100, 64, 2);
        push_avail(&mut mem, 0x2000, 0, 0);
        push_avail(&mut mem, 0x2000, 1, 1);

        // DEVICE_READY in ctl_tx (q3)
        let mut msg = [0u8; 8];
        msg[4..6].copy_from_slice(&ctl::DEVICE_READY.to_le_bytes());
        msg[6..8].copy_from_slice(&1u16.to_le_bytes());
        mem[0x8000..0x8008].copy_from_slice(&msg);
        write_desc(&mut mem, 0x4000, 0, 0x8000, 8, 0);
        push_avail(&mut mem, 0x5000, 0, 0);

        con.notify_queue(&mut mem, 3).unwrap();
        assert_eq!(con.transport.queues[2].used_idx, 2);
        // Port 0 DEVICE_ADD
        assert_eq!(u32::from_le_bytes(mem[0x7000..0x7004].try_into().unwrap()), 0);
        assert_eq!(u16::from_le_bytes(mem[0x7004..0x7006].try_into().unwrap()), ctl::DEVICE_ADD);
        // Port 1 DEVICE_ADD
        assert_eq!(u32::from_le_bytes(mem[0x7100..0x7104].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(mem[0x7104..0x7106].try_into().unwrap()), ctl::DEVICE_ADD);
    }

    #[test]
    fn port1_tx_captures_logcat_lines() {
        let mut mem = vec![0u8; 0x20000];
        let mut con = VirtioConsoleMmio::new();
        setup_queue(&mut mem, &mut con.transport.queues[5], 0x1000, 0x2000, 0x3000);

        let line = b"01-01 00:00:01.000 I/init: hello\n";
        mem[0x9000..0x9000 + line.len()].copy_from_slice(line);
        write_desc(&mut mem, 0x1000, 0, 0x9000, line.len() as u32, 0);
        push_avail(&mut mem, 0x2000, 0, 0);

        con.notify_queue(&mut mem, 5).unwrap();
        let lines = con.take_logcat_lines();
        assert_eq!(lines, vec!["01-01 00:00:01.000 I/init: hello"]);
    }

    #[test]
    fn modem_port_is_named_and_answers_at_commands() {
        let mut mem = vec![0u8; 0x20000];
        let mut con = VirtioConsoleMmio::new();
        assert_eq!(con.transport.queues.len(), NUM_QUEUES);
        // PORT_READY for port 2 -> PORT_NAME "modem" + PORT_OPEN.
        con.handle_ctl_msg(MODEM_PORT, ctl::PORT_READY, 1);
        let names: Vec<_> = con.pending_ctl.iter().map(|m| (m.id, m.event, m.extra.clone())).collect();
        assert_eq!(names[0], (MODEM_PORT, ctl::PORT_NAME, b"modem".to_vec()));
        assert_eq!(names[1].1, ctl::PORT_OPEN);

        // RX buffer posted on q6, AT command on q7.
        setup_queue(&mut mem, &mut con.transport.queues[6], 0x1000, 0x2000, 0x3000);
        setup_queue(&mut mem, &mut con.transport.queues[7], 0x4000, 0x5000, 0x6000);
        write_desc(&mut mem, 0x1000, 0, 0x7000, 256, 2);
        push_avail(&mut mem, 0x2000, 0, 0);
        let cmd = b"AT+CPIN?\r";
        mem[0x8000..0x8000 + cmd.len()].copy_from_slice(cmd);
        write_desc(&mut mem, 0x4000, 0, 0x8000, cmd.len() as u32, 0);
        push_avail(&mut mem, 0x5000, 0, 0);
        con.notify_queue(&mut mem, 7).unwrap();
        let used_len = u32::from_le_bytes(mem[0x3008..0x300C].try_into().unwrap()) as usize;
        let reply = String::from_utf8_lossy(&mem[0x7000..0x7000 + used_len]).to_string();
        assert_eq!(reply, "\r\n+CPIN: READY\r\n\r\nOK\r\n");
    }
}
