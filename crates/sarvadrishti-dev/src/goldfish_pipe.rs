//! Minimal `goldfish_pipe` v2 MMIO device (`sarvadrishti-dev` ke liye).
//!
//! `androidboot.qemu=1` ke saath Android init `qemu-props` chalata hai jo
//! `/dev/goldfish_pipe` par `pipe:qemud:qemu-props` khol kar properties padhta hai.
//! Ye MMIO model `goldfish_pipe_v2` protocol (OPEN/CLOSE/POLL/READ/WRITE) handle karta hai
//! taaki `qemu-props` bina hang hue cleanly exit ho sake.

use std::collections::{HashMap, VecDeque};

/// Ek write me itne bytes; per-pipe buffers bhi itne tak.
const MAX_WRITE: usize = 1 << 20;
const MAX_BUFFERED: usize = 256 * 1024;

pub const GOLDFISH_PIPE_GPA: u64 = 0xD001_0000;
pub const GOLDFISH_PIPE_SIZE: u64 = 0x2000;
pub const GOLDFISH_PIPE_VERSION: u32 = 2;

// Goldfish Pipe v2 MMIO register offsets
const REG_CMD: u64 = 0x00;
const REG_SIGNAL_BUFFER_HIGH: u64 = 0x04;
const REG_SIGNAL_BUFFER: u64 = 0x08;
const REG_SIGNAL_BUFFER_COUNT: u64 = 0x0C;
const REG_OPEN_BUFFER_HIGH: u64 = 0x14;
const REG_OPEN_BUFFER: u64 = 0x18;
const REG_GET_SIGNALLED_ALT1: u64 = 0x1C;
const REG_GET_SIGNALLED: u64 = 0x20;
const REG_VERSION: u64 = 0x24;
const REG_GET_SIGNALLED_ALT2: u64 = 0x28;
const REG_GET_SIGNALLED_ALT3: u64 = 0x30;

// Pipe command codes (`goldfish_pipe_v2.h` enum PipeCmdCode)
pub const PIPE_CMD_OPEN: i32 = 1;
pub const PIPE_CMD_CLOSE: i32 = 2;
pub const PIPE_CMD_POLL: i32 = 3;
pub const PIPE_CMD_WRITE: i32 = 4;
pub const PIPE_CMD_WAKE_ON_WRITE: i32 = 5;
pub const PIPE_CMD_READ: i32 = 6;
pub const PIPE_CMD_WAKE_ON_READ: i32 = 7;
pub const PIPE_CMD_WAKE_ON_DONE_IO: i32 = 8;

pub const PIPE_POLL_IN: i32 = 1 << 0;
pub const PIPE_POLL_OUT: i32 = 1 << 1;
pub const PIPE_POLL_HUP: i32 = 1 << 2;

// QEMU goldfish_pipe_v2.h PipeError enum (-1, -2, -3, -4)
pub const PIPE_ERROR_INVAL: i32 = -1;
pub const PIPE_ERROR_AGAIN: i32 = -2;
pub const PIPE_ERROR_NOMEM: i32 = -3;
pub const PIPE_ERROR_IO: i32 = -4;

#[derive(Debug, Clone)]
struct PipeChannel {
    cmd_buf_gpa: u64,
    service: Option<String>,
    rx_queue: VecDeque<u8>,
    tx_buf: Vec<u8>,
    eof: bool,
}

/// Goldfish Pipe v2 MMIO state machine.
#[derive(Debug, Clone)]
pub struct GoldfishPipe {
    signal_buf_gpa: u64,
    signal_buf_count: u32,
    open_buf_gpa: u64,
    open_cmd_buf_gpa: u64,
    rw_params_max_count: usize,
    pipes: HashMap<u32, PipeChannel>,
    signalled: Vec<(u32, u32)>,
    props: Vec<(String, String)>,
    next_gl_puid: u64,
}

impl Default for GoldfishPipe {
    fn default() -> Self {
        Self::new()
    }
}

impl GoldfishPipe {
    pub fn new() -> Self {
        Self {
            signal_buf_gpa: 0,
            signal_buf_count: 0,
            open_buf_gpa: 0,
            open_cmd_buf_gpa: 0,
            rw_params_max_count: 32,
            pipes: HashMap::new(),
            signalled: Vec::new(),
            props: vec![
                ("qemu.sf.lcd_density".into(), "320".into()),
                ("ro.hardware.hwcomposer".into(), "ranchu".into()),
            ],
            next_gl_puid: 1,
        }
    }

    pub fn handles(gpa: u64) -> bool {
        (GOLDFISH_PIPE_GPA..GOLDFISH_PIPE_GPA + GOLDFISH_PIPE_SIZE).contains(&gpa)
    }

    /// Optional `key=value` boot properties set karta hai jo `qemud:qemu-props` ko milengi.
    pub fn set_props(&mut self, props: Vec<(String, String)>) {
        self.props = props;
    }

    pub fn irq_pending(&self) -> bool {
        !self.signalled.is_empty()
    }

    /// MMIO register read. `REG_GET_SIGNALLED` par `signal_buf_gpa` me signalled entries likhta hai.
    pub fn read(&mut self, gpa: u64, mem: &mut [u8]) -> u32 {
        match gpa.saturating_sub(GOLDFISH_PIPE_GPA) {
            REG_VERSION => GOLDFISH_PIPE_VERSION,
            REG_GET_SIGNALLED
            | REG_GET_SIGNALLED_ALT1
            | REG_GET_SIGNALLED_ALT2
            | REG_GET_SIGNALLED_ALT3 => self.flush_signalled(mem),
            _ => 0,
        }
    }

    /// MMIO register write. `true` return karta hai agar host ko IRQ raise karna chahiye.
    pub fn write(&mut self, gpa: u64, val: u32, mem: &mut [u8]) -> bool {
        match gpa.saturating_sub(GOLDFISH_PIPE_GPA) {
            REG_SIGNAL_BUFFER_HIGH => {
                self.signal_buf_gpa =
                    (self.signal_buf_gpa & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
            }
            REG_SIGNAL_BUFFER => {
                self.signal_buf_gpa =
                    (self.signal_buf_gpa & 0xFFFF_FFFF_0000_0000) | (val as u64);
            }
            REG_SIGNAL_BUFFER_COUNT => {
                self.signal_buf_count = val;
            }
            REG_OPEN_BUFFER_HIGH => {
                self.open_buf_gpa =
                    (self.open_buf_gpa & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
            }
            REG_OPEN_BUFFER => {
                self.open_buf_gpa =
                    (self.open_buf_gpa & 0xFFFF_FFFF_0000_0000) | (val as u64);
                self.read_open_param(mem);
            }
            REG_CMD => {
                self.exec_cmd(val, mem);
            }
            _ => {}
        }
        self.irq_pending()
    }

    fn read_open_param(&mut self, mem: &[u8]) {
        let base = self.open_buf_gpa as usize;
        let (Some(cmd_gpa), Some(max_cnt)) = (rd_u64(mem, base), base.checked_add(8).and_then(|o| rd_u32(mem, o)))
        else {
            return;
        };
        self.open_cmd_buf_gpa = cmd_gpa;
        // Linux 5.15 goldfish_pipe_v2.ko MAX_BUFFERS_PER_COMMAND = 336 bhejta hai (4 KiB page bharne ke liye).
        if (1..=512).contains(&(max_cnt as usize)) {
            self.rw_params_max_count = max_cnt as usize;
        }
    }

    fn flush_signalled(&mut self, mem: &mut [u8]) -> u32 {
        let cap = self.signal_buf_count as usize;
        let count = self.signalled.len().min(cap);
        let base = self.signal_buf_gpa as usize;
        for (i, &(id, flags)) in self.signalled.iter().enumerate().take(count) {
            let Some(off) = i.checked_mul(8).and_then(|d| base.checked_add(d)) else {
                break;
            };
            if let Some(dst) = off.checked_add(8).and_then(|end| mem.get_mut(off..end)) {
                dst[..4].copy_from_slice(&id.to_le_bytes());
                dst[4..].copy_from_slice(&flags.to_le_bytes());
            }
        }
        self.signalled.drain(..count);
        count as u32
    }

    fn exec_cmd(&mut self, pipe_id: u32, mem: &mut [u8]) {
        let cmd_gpa = if let Some(ch) = self.pipes.get(&pipe_id) {
            ch.cmd_buf_gpa
        } else {
            // Driver probe ke baad open_buf_gpa me naya command_buffer_ptr likhta hai
            self.read_open_param(mem);
            self.open_cmd_buf_gpa
        };
        let base = cmd_gpa as usize;
        // Header (cmd, id, status, reserved) = 16 bytes poore RAM ke andar hone chahiye.
        if base.checked_add(16).map_or(true, |end| end > mem.len()) {
            return;
        }
        let Some(cmd) = rd_i32(mem, base) else {
            return;
        };

        match cmd {
            PIPE_CMD_OPEN => {
                self.pipes.insert(
                    pipe_id,
                    PipeChannel {
                        cmd_buf_gpa: cmd_gpa,
                        service: None,
                        rx_queue: VecDeque::new(),
                        tx_buf: Vec::new(),
                        eof: false,
                    },
                );
                write_i32(mem, base + 8, 0);
            }
            PIPE_CMD_CLOSE => {
                self.pipes.remove(&pipe_id);
                write_i32(mem, base + 8, 0);
            }
            PIPE_CMD_POLL => {
                let mask = if let Some(ch) = self.pipes.get(&pipe_id) {
                    let mut m = PIPE_POLL_OUT;
                    if !ch.rx_queue.is_empty() || ch.eof {
                        m |= PIPE_POLL_IN;
                    }
                    if ch.eof && ch.rx_queue.is_empty() {
                        m |= PIPE_POLL_HUP;
                    }
                    m
                } else {
                    PIPE_ERROR_INVAL
                };
                write_i32(mem, base + 8, mask);
            }
            PIPE_CMD_WRITE => {
                let written = self.handle_write(pipe_id, base, mem);
                match written {
                    Some(n) => {
                        self.write_consumed(mem, base, n as i32);
                        write_i32(mem, base + 8, n as i32);
                    }
                    None => write_i32(mem, base + 8, PIPE_ERROR_INVAL),
                }
            }
            PIPE_CMD_READ => {
                let (status, n) = self.handle_read(pipe_id, base, mem);
                self.write_consumed(mem, base, n as i32);
                write_i32(mem, base + 8, status);
            }
            PIPE_CMD_WAKE_ON_READ | PIPE_CMD_WAKE_ON_WRITE | PIPE_CMD_WAKE_ON_DONE_IO => {
                write_i32(mem, base + 8, 0);
            }
            _ => {
                write_i32(mem, base + 8, PIPE_ERROR_INVAL);
            }
        }
    }

    fn rw_meta_offsets(&self, base: usize) -> (usize, usize, usize, usize) {
        // Linux 5.15 goldfish_pipe_v2.h rw_params layout:
        // 0x10: buffers_count (u32), 0x14: consumed_size (i32),
        // 0x18: ptrs[max_count] (u64), 0x18 + 8*max_count: sizes[max_count] (u32)
        let count_off = base + 16;
        let consumed_off = base + 20;
        let ptrs_off = base + 24;
        let sizes_off = ptrs_off + self.rw_params_max_count * 8;
        (ptrs_off, sizes_off, count_off, consumed_off)
    }

    fn write_consumed(&self, mem: &mut [u8], base: usize, consumed: i32) {
        let (_, _, _, consumed_off) = self.rw_meta_offsets(base);
        write_i32(mem, consumed_off, consumed);
    }

    /// i-th `(ptr, size)` of rw_params; array RAM ke bahar ho to `None` (guest bug/attack).
    fn rw_buf(mem: &[u8], ptrs_off: usize, sizes_off: usize, i: usize) -> Option<(usize, usize)> {
        let addr = rd_u64(mem, ptrs_off.checked_add(i.checked_mul(8)?)?)? as usize;
        let len = rd_u32(mem, sizes_off.checked_add(i.checked_mul(4)?)?)? as usize;
        Some((addr, len))
    }

    fn handle_write(&mut self, pipe_id: u32, base: usize, mem: &[u8]) -> Option<usize> {
        let (ptrs_off, sizes_off, count_off, _) = self.rw_meta_offsets(base);
        let buf_count = (rd_u32(mem, count_off)? as usize).min(self.rw_params_max_count);

        let mut payload = Vec::new();
        for i in 0..buf_count {
            let Some((addr, len)) = Self::rw_buf(mem, ptrs_off, sizes_off, i) else {
                break;
            };
            if let Some(src) = addr.checked_add(len).and_then(|end| mem.get(addr..end)) {
                // Cap ke baad partial write: guest ko consumed count milta hai.
                let room = MAX_WRITE - payload.len();
                payload.extend_from_slice(&src[..src.len().min(room)]);
            }
        }

        let props_snapshot = self.props.clone();
        let next_puid = &mut self.next_gl_puid;
        let ch = self.pipes.get_mut(&pipe_id)?;
        let total = payload.len();
        let mut rest = payload.as_slice();

        if ch.service.is_none() {
            let (name, after_nul) = match rest.iter().position(|&b| b == 0) {
                Some(nul) => (
                    String::from_utf8_lossy(&rest[..nul]).into_owned(),
                    &rest[nul + 1..],
                ),
                None => (
                    String::from_utf8_lossy(rest)
                        .trim_end_matches('\0')
                        .to_string(),
                    &[][..],
                ),
            };
            rest = after_nul;

            if name.contains("boot-properties") || name.contains("qemu-props") {
                for (k, v) in &props_snapshot {
                    let kv = format!("{k}={v}");
                    let frame = format!("{:04x}{kv}", kv.len());
                    ch.rx_queue.extend(frame.as_bytes());
                }
                // qemud:boot-properties list ends with 0001\0 (same as simee)
                ch.rx_queue.extend(b"0001\0");
                ch.eof = true;
            } else if name == "pipe:refcount"
                || name == "refcount"
                || name == "pipe:GLProcessPipe"
                || name == "GLProcessPipe"
                || name.contains("qemud:sensors")
                || name.contains("qemud:fingerprintlisten")
                || name.contains("qemud:gps")
                || name.contains("qemud:camera")
                || name.contains("QemuMiscPipe")
                || name.contains("clipboard")
                || name.contains("multidisplay")
            {
                // HAL pipes khule rehte hain (`eof = false`) taaki HAL abort ya retry loop me na jaye.
                ch.eof = false;
            } else {
                // Unknown service ko immediate EOF do taaki guest stall na ho
                ch.eof = true;
            }
            ch.service = Some(name);
        }

        if !rest.is_empty() {
            let svc = ch.service.as_deref().unwrap_or("");
            if svc == "pipe:GLProcessPipe" || svc == "GLProcessPipe" {
                ch.tx_buf.extend_from_slice(rest);
                if ch.tx_buf.len() >= 4 {
                    ch.tx_buf.drain(..4);
                    let puid = *next_puid;
                    *next_puid += 1;
                    ch.rx_queue.extend(puid.to_le_bytes());
                }
            } else if svc.contains("qemud:sensors") {
                ch.tx_buf.extend_from_slice(rest);
                // list-sensors -> 0 sensors ("00010")
                if ch.tx_buf.windows(12).any(|w| w == b"list-sensors") {
                    ch.tx_buf.clear();
                    ch.rx_queue.extend(b"00010");
                } else if ch.tx_buf.len() > 256 {
                    ch.tx_buf.clear();
                }
            } else if svc == "pipe:refcount" || svc == "refcount" {
                // 4-byte color buffer handle accept karo; host cleanup abhi noop hai.
                ch.tx_buf.extend_from_slice(rest);
                while ch.tx_buf.len() >= 4 {
                    ch.tx_buf.drain(..4);
                }
            } else if svc.contains("qemud:camera") {
                ch.tx_buf.extend_from_slice(rest);
                if ch.tx_buf.windows(4).any(|w| w == b"list") {
                    ch.tx_buf.clear();
                    // 8-hex-digit len + "ok\0" (empty camera list, camera-provider crash rokne ke liye)
                    ch.rx_queue.extend(b"00000003ok\0");
                } else if ch.tx_buf.len() > 256 {
                    ch.tx_buf.clear();
                }
            }
        }

        // Guest padhe hi nahi ya framing bheje hi nahi to buffers na badhein.
        ch.tx_buf.truncate(MAX_BUFFERED);
        ch.rx_queue.truncate(MAX_BUFFERED);
        if !ch.rx_queue.is_empty() {
            self.signalled.push((pipe_id, 2)); // WAKE_READ
        }
        Some(total)
    }

    fn handle_read(&mut self, pipe_id: u32, base: usize, mem: &mut [u8]) -> (i32, usize) {
        let (ptrs_off, sizes_off, count_off, _) = self.rw_meta_offsets(base);
        let Some(count) = rd_u32(mem, count_off) else {
            return (PIPE_ERROR_INVAL, 0);
        };
        let buf_count = (count as usize).min(self.rw_params_max_count);

        let Some(ch) = self.pipes.get_mut(&pipe_id) else {
            return (PIPE_ERROR_INVAL, 0);
        };
        if ch.rx_queue.is_empty() {
            return if ch.eof {
                (PIPE_ERROR_IO, 0)
            } else {
                (PIPE_ERROR_AGAIN, 0)
            };
        }

        let mut copied = 0usize;
        for i in 0..buf_count {
            if ch.rx_queue.is_empty() {
                break;
            }
            let Some((addr, len)) = Self::rw_buf(mem, ptrs_off, sizes_off, i) else {
                break;
            };
            if let Some(dsts) = addr.checked_add(len).and_then(|end| mem.get_mut(addr..end)) {
                for dst in dsts {
                    if let Some(b) = ch.rx_queue.pop_front() {
                        *dst = b;
                        copied += 1;
                    } else {
                        break;
                    }
                }
            }
        }
        (copied as i32, copied)
    }
}

/// Guest-controlled offsets: kabhi panic nahi (VMM `panic = "abort"` hai), out-of-range = `None`.
fn rd_bytes<const N: usize>(mem: &[u8], off: usize) -> Option<[u8; N]> {
    mem.get(off..off.checked_add(N)?)?.try_into().ok()
}

fn rd_u32(mem: &[u8], off: usize) -> Option<u32> {
    rd_bytes::<4>(mem, off).map(u32::from_le_bytes)
}

fn rd_i32(mem: &[u8], off: usize) -> Option<i32> {
    rd_bytes::<4>(mem, off).map(i32::from_le_bytes)
}

fn rd_u64(mem: &[u8], off: usize) -> Option<u64> {
    rd_bytes::<8>(mem, off).map(u64::from_le_bytes)
}

fn write_i32(mem: &mut [u8], off: usize, val: i32) {
    if let Some(dst) = off.checked_add(4).and_then(|end| mem.get_mut(off..end)) {
        dst.copy_from_slice(&val.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_open_param(mem: &mut [u8], open_gpa: u64, cmd_gpa: u64, max_cnt: u32) {
        let off = open_gpa as usize;
        mem[off..off + 8].copy_from_slice(&cmd_gpa.to_le_bytes());
        mem[off + 8..off + 12].copy_from_slice(&max_cnt.to_le_bytes());
    }

    /// Hostile guest: command buffer at the end of RAM (header + count fit, ptr/size arrays
    /// don't), huge open/signal buffer addresses. Must never panic (VMM is `panic = "abort"`).
    #[test]
    fn hostile_guest_addresses_do_not_panic() {
        let mut mem = vec![0u8; 0x4000];
        let len = mem.len();
        let mut pipe = GoldfishPipe::new();
        let open_gpa = 0x100u64;
        let cmd_gpa = (len - 20) as u64; // count @ base+16 fits, ptrs @ base+24 do not
        setup_open_param(&mut mem, open_gpa, cmd_gpa, 512);
        pipe.write(GOLDFISH_PIPE_GPA + REG_OPEN_BUFFER, open_gpa as u32, &mut mem);
        let base = cmd_gpa as usize;
        mem[base..base + 4].copy_from_slice(&PIPE_CMD_OPEN.to_le_bytes());
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 7, &mut mem);
        for cmd in [PIPE_CMD_WRITE, PIPE_CMD_READ] {
            mem[base..base + 4].copy_from_slice(&cmd.to_le_bytes());
            mem[base + 16..base + 20].copy_from_slice(&500u32.to_le_bytes());
            pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 7, &mut mem);
        }
        // Open buffer near u64::MAX (high + low halves).
        pipe.write(GOLDFISH_PIPE_GPA + REG_OPEN_BUFFER_HIGH, 0xFFFF_FFFF, &mut mem);
        pipe.write(GOLDFISH_PIPE_GPA + REG_OPEN_BUFFER, 0xFFFF_FFF8, &mut mem);
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 99, &mut mem);
        // Signal buffer near the top of the address space.
        pipe.write(GOLDFISH_PIPE_GPA + REG_SIGNAL_BUFFER_HIGH, 0xFFFF_FFFF, &mut mem);
        pipe.write(GOLDFISH_PIPE_GPA + REG_SIGNAL_BUFFER, 0xFFFF_FFF0, &mut mem);
        pipe.write(GOLDFISH_PIPE_GPA + REG_SIGNAL_BUFFER_COUNT, 64, &mut mem);
        let _ = pipe.read(GOLDFISH_PIPE_GPA + REG_GET_SIGNALLED, &mut mem);
    }

    #[test]
    fn version_register_reports_v2() {
        let mut pipe = GoldfishPipe::new();
        let mut mem = vec![0u8; 0x1000];
        assert!(GoldfishPipe::handles(GOLDFISH_PIPE_GPA));
        assert!(!GoldfishPipe::handles(GOLDFISH_PIPE_GPA + GOLDFISH_PIPE_SIZE));
        assert_eq!(pipe.read(GOLDFISH_PIPE_GPA + REG_VERSION, &mut mem), 2);
    }

    #[test]
    fn qemu_props_handshake_delivers_framed_props_and_eof() {
        let mut mem = vec![0u8; 0x4000];
        let mut pipe = GoldfishPipe::new();
        pipe.set_props(vec![("ro.kernel.qemu".into(), "1".into())]);

        let open_gpa = 0x1000u64;
        let cmd_gpa = 0x1200u64;
        let max_cnt = 16usize;
        // Probe par REG_OPEN_BUFFER likha jata hai, phir OPEN se pehle RAM update hoti hai
        pipe.write(GOLDFISH_PIPE_GPA + REG_OPEN_BUFFER, open_gpa as u32, &mut mem);
        setup_open_param(&mut mem, open_gpa, cmd_gpa, max_cnt as u32);

        // 1. OPEN pipe id=0
        write_i32(&mut mem, cmd_gpa as usize, PIPE_CMD_OPEN);
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 0, &mut mem);
        assert_eq!(i32::from_le_bytes(mem[0x1208..0x120C].try_into().unwrap()), 0);

        // 2. WRITE "pipe:qemud:boot-properties\0"
        let svc = b"pipe:qemud:boot-properties\0";
        mem[0x2000..0x2000 + svc.len()].copy_from_slice(svc);
        write_i32(&mut mem, cmd_gpa as usize, PIPE_CMD_WRITE);
        let count_off = cmd_gpa as usize + 16;
        let consumed_off = cmd_gpa as usize + 20;
        let ptrs_off = cmd_gpa as usize + 24;
        let sizes_off = ptrs_off + max_cnt * 8;
        mem[ptrs_off..ptrs_off + 8].copy_from_slice(&0x2000u64.to_le_bytes()); // ptrs[0]
        mem[sizes_off..sizes_off + 4].copy_from_slice(&(svc.len() as u32).to_le_bytes());
        mem[count_off..count_off + 4].copy_from_slice(&1u32.to_le_bytes());
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 0, &mut mem);
        assert_eq!(
            i32::from_le_bytes(mem[consumed_off..consumed_off + 4].try_into().unwrap()),
            svc.len() as i32
        );

        // 3. READ framed property ("0010ro.kernel.qemu=10001\0")
        write_i32(&mut mem, cmd_gpa as usize, PIPE_CMD_READ);
        mem[ptrs_off..ptrs_off + 8].copy_from_slice(&0x2400u64.to_le_bytes());
        mem[sizes_off..sizes_off + 4].copy_from_slice(&64u32.to_le_bytes());
        mem[count_off..count_off + 4].copy_from_slice(&1u32.to_le_bytes());
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 0, &mut mem);
        let n = i32::from_le_bytes(mem[consumed_off..consumed_off + 4].try_into().unwrap()) as usize;
        assert_eq!(&mem[0x2400..0x2400 + n], b"0010ro.kernel.qemu=10001\0");

        // 4. Next READ => EOF (consumed=0, status=PIPE_ERROR_IO)
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 0, &mut mem);
        assert_eq!(
            i32::from_le_bytes(mem[0x1208..0x120C].try_into().unwrap()),
            PIPE_ERROR_IO
        );
        assert_eq!(
            i32::from_le_bytes(mem[consumed_off..consumed_off + 4].try_into().unwrap()),
            0
        );

        // 5. CLOSE
        write_i32(&mut mem, cmd_gpa as usize, PIPE_CMD_CLOSE);
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 0, &mut mem);
        assert_eq!(i32::from_le_bytes(mem[0x1208..0x120C].try_into().unwrap()), 0);
    }

    #[test]
    fn supports_linux_max_buffers_336() {
        let mut mem = vec![0u8; 0x6000];
        let mut pipe = GoldfishPipe::new();
        let open_gpa = 0x1000u64;
        let cmd_gpa = 0x2000u64;
        let max_cnt = 336usize;
        setup_open_param(&mut mem, open_gpa, cmd_gpa, max_cnt as u32);
        pipe.write(GOLDFISH_PIPE_GPA + REG_OPEN_BUFFER, open_gpa as u32, &mut mem);

        write_i32(&mut mem, cmd_gpa as usize, PIPE_CMD_OPEN);
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 1, &mut mem);

        let svc = b"pipe:opengles\0";
        mem[0x4000..0x4000 + svc.len()].copy_from_slice(svc);
        write_i32(&mut mem, cmd_gpa as usize, PIPE_CMD_WRITE);
        let count_off = cmd_gpa as usize + 16;
        let consumed_off = cmd_gpa as usize + 20;
        let ptrs_off = cmd_gpa as usize + 24;
        let sizes_off = ptrs_off + max_cnt * 8;
        mem[ptrs_off..ptrs_off + 8].copy_from_slice(&0x4000u64.to_le_bytes());
        mem[sizes_off..sizes_off + 4].copy_from_slice(&(svc.len() as u32).to_le_bytes());
        mem[count_off..count_off + 4].copy_from_slice(&1u32.to_le_bytes());
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 1, &mut mem);

        assert_eq!(
            i32::from_le_bytes(mem[consumed_off..consumed_off + 4].try_into().unwrap()),
            svc.len() as i32
        );
    }

    #[test]
    fn gl_process_pipe_returns_unique_puid_and_refcount_stays_open() {
        let mut mem = vec![0u8; 0x5000];
        let mut pipe = GoldfishPipe::new();
        let open_gpa = 0x1000u64;
        let cmd_gpa = 0x1200u64;
        let max_cnt = 16usize;
        setup_open_param(&mut mem, open_gpa, cmd_gpa, max_cnt as u32);
        pipe.write(GOLDFISH_PIPE_GPA + REG_OPEN_BUFFER, open_gpa as u32, &mut mem);

        let count_off = cmd_gpa as usize + 16;
        let consumed_off = cmd_gpa as usize + 20;
        let ptrs_off = cmd_gpa as usize + 24;
        let sizes_off = ptrs_off + max_cnt * 8;

        // Open GLProcessPipe (id=1)
        write_i32(&mut mem, cmd_gpa as usize, PIPE_CMD_OPEN);
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 1, &mut mem);

        let svc = b"pipe:GLProcessPipe\0";
        mem[0x2000..0x2000 + svc.len()].copy_from_slice(svc);
        write_i32(&mut mem, cmd_gpa as usize, PIPE_CMD_WRITE);
        mem[ptrs_off..ptrs_off + 8].copy_from_slice(&0x2000u64.to_le_bytes());
        mem[sizes_off..sizes_off + 4].copy_from_slice(&(svc.len() as u32).to_le_bytes());
        mem[count_off..count_off + 4].copy_from_slice(&1u32.to_le_bytes());
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 1, &mut mem);

        // Write 4-byte confirm -> read 8-byte puid == 1
        mem[0x2000..0x2004].copy_from_slice(&100u32.to_le_bytes());
        mem[sizes_off..sizes_off + 4].copy_from_slice(&4u32.to_le_bytes());
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 1, &mut mem);

        write_i32(&mut mem, cmd_gpa as usize, PIPE_CMD_READ);
        mem[ptrs_off..ptrs_off + 8].copy_from_slice(&0x2400u64.to_le_bytes());
        mem[sizes_off..sizes_off + 4].copy_from_slice(&8u32.to_le_bytes());
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 1, &mut mem);
        assert_eq!(i32::from_le_bytes(mem[consumed_off..consumed_off + 4].try_into().unwrap()), 8);
        assert_eq!(u64::from_le_bytes(mem[0x2400..0x2408].try_into().unwrap()), 1);

        // Open refcount (id=2) -> read returns ERR_AGAIN (not EOF)
        write_i32(&mut mem, cmd_gpa as usize, PIPE_CMD_OPEN);
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 2, &mut mem);
        let rc = b"pipe:refcount\0";
        mem[0x2000..0x2000 + rc.len()].copy_from_slice(rc);
        write_i32(&mut mem, cmd_gpa as usize, PIPE_CMD_WRITE);
        mem[ptrs_off..ptrs_off + 8].copy_from_slice(&0x2000u64.to_le_bytes());
        mem[sizes_off..sizes_off + 4].copy_from_slice(&(rc.len() as u32).to_le_bytes());
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 2, &mut mem);

        write_i32(&mut mem, cmd_gpa as usize, PIPE_CMD_READ);
        pipe.write(GOLDFISH_PIPE_GPA + REG_CMD, 2, &mut mem);
        assert_eq!(i32::from_le_bytes(mem[0x1208..0x120C].try_into().unwrap()), PIPE_ERROR_AGAIN);
    }
}
