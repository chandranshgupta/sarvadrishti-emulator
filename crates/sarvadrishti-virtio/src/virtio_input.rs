//! Minimal `virtio-input` device (`sarvadrishti-virtio` ke liye, `device_id = 18`).
//!
//! Queue 0 = eventq (`virtio_input_event`: 8 bytes `{ type: u16, code: u16, value: i32 }`).
//! Touch/key events inject karke guest ko deliver karta hai.

use std::collections::VecDeque;

use crate::{guest_slice_mut, MmioTransport, VirtioError};

pub const VIRTIO_DEVICE_INPUT: u32 = 18;
pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_ABS: u16 = 0x03;
pub const SYN_REPORT: u16 = 0;

// linux/input-event-codes.h
pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_MT_SLOT: u16 = 0x2f;
pub const ABS_MT_POSITION_X: u16 = 0x35;
pub const ABS_MT_POSITION_Y: u16 = 0x36;
pub const ABS_MT_TRACKING_ID: u16 = 0x39;
pub const BTN_TOUCH: u16 = 0x14a;
pub const KEY_HOMEPAGE: u16 = 172;
pub const KEY_BACK: u16 = 158;
pub const KEY_POWER: u16 = 116;
pub const KEY_VOLUMEDOWN: u16 = 114;
pub const KEY_VOLUMEUP: u16 = 115;
pub const KEY_APPSELECT: u16 = 0x244;
pub const INPUT_PROP_DIRECT: u16 = 0x01;

// virtio-input config `select` values (virtio 1.2 §5.8.4)
pub const CFG_UNSET: u8 = 0x00;
pub const CFG_ID_NAME: u8 = 0x01;
pub const CFG_ID_SERIAL: u8 = 0x02;
pub const CFG_ID_DEVIDS: u8 = 0x03;
pub const CFG_PROP_BITS: u8 = 0x10;
pub const CFG_EV_BITS: u8 = 0x11;
pub const CFG_ABS_INFO: u8 = 0x12;

/// `virtio_input_config` = 8-byte header (select, subsel, size, reserved[5]) + 128-byte union.
pub const INPUT_CFG_LEN: usize = 136;

/// Touchscreen + navigation keys device identity aur capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputConfig {
    /// Ranchu ke `/vendor/usr/idc/virtio_input_multi_touch_1.idc` se match hota hai.
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub keys: Vec<u16>,
}

impl InputConfig {
    pub fn touchscreen(width: u32, height: u32) -> Self {
        Self {
            name: "virtio_input_multi_touch_1".into(),
            width,
            height,
            keys: vec![BTN_TOUCH, KEY_BACK, KEY_HOMEPAGE, KEY_APPSELECT, KEY_POWER, KEY_VOLUMEUP, KEY_VOLUMEDOWN],
        }
    }

    fn bitmap(bits: &[u16]) -> Vec<u8> {
        let max = bits.iter().copied().max().map(|m| m as usize / 8 + 1).unwrap_or(0);
        let mut v = vec![0u8; max.min(128)];
        for &b in bits {
            if let Some(byte) = v.get_mut(b as usize / 8) {
                *byte |= 1 << (b % 8);
            }
        }
        v
    }

    /// `select`/`subsel` ke liye poora 136-byte config image (`size` = valid union bytes).
    pub fn image(&self, select: u8, subsel: u8) -> Vec<u8> {
        let payload: Vec<u8> = match select {
            CFG_ID_NAME if subsel == 0 => self.name.as_bytes().iter().take(128).copied().collect(),
            CFG_ID_SERIAL if subsel == 0 => b"sarvadrishti-0".to_vec(),
            CFG_ID_DEVIDS if subsel == 0 => {
                // BUS_VIRTUAL 0x06, vendor/product/version
                let mut v = Vec::with_capacity(8);
                for x in [0x06u16, 0x0001, 0x0001, 0x0001] {
                    v.extend_from_slice(&x.to_le_bytes());
                }
                v
            }
            CFG_PROP_BITS if subsel == 0 => Self::bitmap(&[INPUT_PROP_DIRECT]),
            CFG_EV_BITS => match subsel as u16 {
                EV_KEY => Self::bitmap(&self.keys),
                EV_ABS => Self::bitmap(&[ABS_X, ABS_Y, ABS_MT_SLOT, ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_TRACKING_ID]),
                _ => Vec::new(),
            },
            CFG_ABS_INFO => {
                let max = match subsel as u16 {
                    ABS_X | ABS_MT_POSITION_X => Some(self.width - 1),
                    ABS_Y | ABS_MT_POSITION_Y => Some(self.height - 1),
                    ABS_MT_SLOT => Some(9),
                    ABS_MT_TRACKING_ID => Some(0xFFFF),
                    _ => None,
                };
                match max {
                    // min, max, fuzz, flat, res
                    Some(m) => [0u32, m, 0, 0, 0].iter().flat_map(|x| x.to_le_bytes()).collect(),
                    None => Vec::new(),
                }
            }
            _ => Vec::new(),
        };
        let mut out = vec![0u8; INPUT_CFG_LEN];
        out[0] = select;
        out[1] = subsel;
        out[2] = payload.len() as u8;
        out[8..8 + payload.len()].copy_from_slice(&payload);
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputEvent {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl InputEvent {
    pub fn to_bytes(self) -> [u8; 8] {
        let mut b = [0u8; 8];
        b[0..2].copy_from_slice(&self.kind.to_le_bytes());
        b[2..4].copy_from_slice(&self.code.to_le_bytes());
        b[4..8].copy_from_slice(&self.value.to_le_bytes());
        b
    }
}

pub struct VirtioInputMmio {
    pub transport: MmioTransport,
    pending: VecDeque<InputEvent>,
}

impl Default for VirtioInputMmio {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtioInputMmio {
    pub fn new() -> Self {
        Self {
            // queue 0 = eventq, queue 1 = statusq
            transport: MmioTransport::new(VIRTIO_DEVICE_INPUT, 2),
            pending: VecDeque::new(),
        }
    }

    pub fn push_event(&mut self, ev: InputEvent) {
        self.pending.push_back(ev);
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn push_key(&mut self, keycode: u16, pressed: bool) {
        self.pending.push_back(InputEvent {
            kind: EV_KEY,
            code: keycode,
            value: if pressed { 1 } else { 0 },
        });
        self.pending.push_back(InputEvent {
            kind: EV_SYN,
            code: SYN_REPORT,
            value: 0,
        });
    }

    /// Multitouch type-B down/move (slot 0). `x`,`y` display pixels me, ABS range ke andar clamp.
    pub fn touch(&mut self, cfg: &InputConfig, tracking_id: i32, x: i32, y: i32, down_edge: bool) {
        let x = x.clamp(0, cfg.width as i32 - 1);
        let y = y.clamp(0, cfg.height as i32 - 1);
        let ev = |kind, code, value| InputEvent { kind, code, value };
        if down_edge {
            self.pending.push_back(ev(EV_ABS, ABS_MT_SLOT, 0));
            self.pending.push_back(ev(EV_ABS, ABS_MT_TRACKING_ID, tracking_id));
        }
        self.pending.push_back(ev(EV_ABS, ABS_MT_POSITION_X, x));
        self.pending.push_back(ev(EV_ABS, ABS_MT_POSITION_Y, y));
        if down_edge {
            self.pending.push_back(ev(EV_KEY, BTN_TOUCH, 1));
        }
        self.pending.push_back(ev(EV_ABS, ABS_X, x));
        self.pending.push_back(ev(EV_ABS, ABS_Y, y));
        self.pending.push_back(ev(EV_SYN, SYN_REPORT, 0));
    }

    /// Multitouch type-B release (slot 0).
    pub fn touch_up(&mut self) {
        let ev = |kind, code, value| InputEvent { kind, code, value };
        self.pending.push_back(ev(EV_ABS, ABS_MT_SLOT, 0));
        self.pending.push_back(ev(EV_ABS, ABS_MT_TRACKING_ID, -1));
        self.pending.push_back(ev(EV_KEY, BTN_TOUCH, 0));
        self.pending.push_back(ev(EV_SYN, SYN_REPORT, 0));
    }

    /// Pending events ko guest ki eventq (queue 0) me likhta hai.
    pub fn deliver(&mut self, mem: &mut [u8]) -> Result<usize, VirtioError> {
        let mut sent = 0usize;
        while let Some(ev) = self.pending.front().copied() {
            let Some(head) = self.transport.queues[0].next_avail(mem)? else {
                break;
            };
            let chain = self.transport.queues[0].read_chain(mem, head)?;
            let mut written = 0u32;
            for d in chain {
                if d.is_device_writable() && d.len >= 8 {
                    let dst = guest_slice_mut(mem, d.addr, 8)?;
                    dst.copy_from_slice(&ev.to_bytes());
                    written = 8;
                    break;
                }
            }
            // Agar writable 8-byte descriptor mila tabhi event pop karo, warna event safe rakho
            if written == 8 {
                self.pending.pop_front();
                sent += 1;
            }
            self.transport.queues[0].push_used(mem, head, written)?;
            self.transport.queues[0].advance_avail();
        }
        if sent > 0 {
            self.transport.interrupt_status |= 1;
        }
        Ok(sent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DESC_F_WRITE;

    #[test]
    fn delivers_key_and_syn_events_to_eventq() {
        let mut mem = vec![0u8; 0x8000];
        let mut inp = VirtioInputMmio::new();
        inp.transport.write(crate::mmio::QUEUE_SEL, 0);
        inp.transport.write(crate::mmio::QUEUE_NUM, 4);
        inp.transport.write(crate::mmio::QUEUE_DESC_LOW, 0x1000);
        inp.transport.write(crate::mmio::DRIVER_DESC_LOW, 0x2000);
        inp.transport.write(crate::mmio::DEVICE_DESC_LOW, 0x3000);

        // 2 writable descriptors (slot 0 -> 0x4000, slot 1 -> 0x4100)
        for i in 0..2u64 {
            let d = 0x1000 + (i as usize) * 16;
            let buf = 0x4000 + i * 0x100;
            mem[d..d + 8].copy_from_slice(&buf.to_le_bytes());
            mem[d + 8..d + 12].copy_from_slice(&8u32.to_le_bytes());
            mem[d + 12..d + 14].copy_from_slice(&DESC_F_WRITE.to_le_bytes());
            mem[0x2000 + 4 + (i as usize) * 2..0x2000 + 6 + (i as usize) * 2]
                .copy_from_slice(&(i as u16).to_le_bytes());
        }
        mem[0x2002..0x2004].copy_from_slice(&2u16.to_le_bytes());

        inp.push_key(116, true); // KEY_POWER
        assert_eq!(inp.pending_len(), 2);
        assert_eq!(inp.deliver(&mut mem).unwrap(), 2);
        assert_eq!(inp.pending_len(), 0);
        assert_eq!(inp.transport.interrupt_status & 1, 1);
        assert_eq!(u16::from_le_bytes([mem[0x4000], mem[0x4001]]), EV_KEY);
        assert_eq!(u16::from_le_bytes([mem[0x4002], mem[0x4003]]), 116);
        assert_eq!(u16::from_le_bytes([mem[0x4100], mem[0x4101]]), EV_SYN);
    }

    #[test]
    fn preserves_pending_events_when_avail_ring_empty() {
        let mut mem = vec![0u8; 0x8000];
        let mut inp = VirtioInputMmio::new();
        inp.transport.write(crate::mmio::QUEUE_SEL, 0);
        inp.transport.write(crate::mmio::QUEUE_NUM, 4);
        inp.transport.write(crate::mmio::QUEUE_DESC_LOW, 0x1000);
        inp.transport.write(crate::mmio::DRIVER_DESC_LOW, 0x2000);
        inp.transport.write(crate::mmio::DEVICE_DESC_LOW, 0x3000);

        inp.push_key(116, true);
        assert_eq!(inp.deliver(&mut mem).unwrap(), 0);
        assert_eq!(inp.pending_len(), 2);
        assert_eq!(inp.transport.interrupt_status, 0);
    }

    #[test]
    fn config_space_describes_a_direct_multitouch_screen() {
        let cfg = InputConfig::touchscreen(720, 1280);
        let name = cfg.image(CFG_ID_NAME, 0);
        assert_eq!((name[0], name[1], name[2] as usize), (CFG_ID_NAME, 0, cfg.name.len()));
        assert_eq!(&name[8..8 + cfg.name.len()], cfg.name.as_bytes());

        let props = cfg.image(CFG_PROP_BITS, 0);
        assert_eq!((props[2], props[8]), (1, 1 << INPUT_PROP_DIRECT));

        let abs = cfg.image(CFG_EV_BITS, EV_ABS as u8);
        let has = |img: &[u8], bit: u16| img[8 + bit as usize / 8] & (1 << (bit % 8)) != 0;
        for b in [ABS_X, ABS_Y, ABS_MT_SLOT, ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_TRACKING_ID] {
            assert!(has(&abs, b), "abs bit {b:#x}");
        }
        assert!(!has(&abs, 0x30)); // ABS_MT_TOUCH_MAJOR not claimed
        let keys = cfg.image(CFG_EV_BITS, EV_KEY as u8);
        assert!(has(&keys, BTN_TOUCH) && has(&keys, KEY_BACK) && has(&keys, KEY_HOMEPAGE));
        assert_eq!(keys[2] as usize, KEY_APPSELECT as usize / 8 + 1);

        let ax = cfg.image(CFG_ABS_INFO, ABS_MT_POSITION_Y as u8);
        assert_eq!(ax[2], 20);
        assert_eq!(u32::from_le_bytes(ax[12..16].try_into().unwrap()), 1279);
        // Unsupported selections report size 0.
        assert_eq!(cfg.image(CFG_EV_BITS, 0x02)[2], 0); // EV_REL
        assert_eq!(cfg.image(CFG_ABS_INFO, 0x30)[2], 0);
        assert_eq!(cfg.image(CFG_UNSET, 0)[2], 0);
        assert_eq!(cfg.image(CFG_ID_NAME, 0).len(), INPUT_CFG_LEN);
    }

    #[test]
    fn touch_sequence_is_type_b_and_clamped() {
        let cfg = InputConfig::touchscreen(720, 1280);
        let mut inp = VirtioInputMmio::new();
        inp.touch(&cfg, 7, 800, -5, true);
        inp.touch(&cfg, 7, 10, 20, false);
        inp.touch_up();
        let evs: Vec<(u16, u16, i32)> = inp.pending.iter().map(|e| (e.kind, e.code, e.value)).collect();
        assert_eq!(
            evs,
            vec![
                (EV_ABS, ABS_MT_SLOT, 0),
                (EV_ABS, ABS_MT_TRACKING_ID, 7),
                (EV_ABS, ABS_MT_POSITION_X, 719),
                (EV_ABS, ABS_MT_POSITION_Y, 0),
                (EV_KEY, BTN_TOUCH, 1),
                (EV_ABS, ABS_X, 719),
                (EV_ABS, ABS_Y, 0),
                (EV_SYN, SYN_REPORT, 0),
                (EV_ABS, ABS_MT_POSITION_X, 10),
                (EV_ABS, ABS_MT_POSITION_Y, 20),
                (EV_ABS, ABS_X, 10),
                (EV_ABS, ABS_Y, 20),
                (EV_SYN, SYN_REPORT, 0),
                (EV_ABS, ABS_MT_SLOT, 0),
                (EV_ABS, ABS_MT_TRACKING_ID, -1),
                (EV_KEY, BTN_TOUCH, 0),
                (EV_SYN, SYN_REPORT, 0),
            ]
        );
    }
}
