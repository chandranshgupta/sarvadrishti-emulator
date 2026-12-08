//! 8253/8254 PIT — wahi timer jo Linux `tsc` calibrate karne ke liye padhta hai.
//!
//! Counter asli host clock se derive hota hai (`Instant`), isliye do reads ke
//! beech value genuinely badalti hai — kernel ko "stuck counter" nahi dikhta.
//!
//! Base frequency hardware ki hai: **1,193,182 Hz**.

use std::time::{Duration, Instant};

pub const PIT_HZ: u64 = 1_193_182;

/// Kitne channels: 0 = IRQ0 (system tick), 1 = DRAM refresh, 2 = speaker.
const CHANNELS: usize = 3;

#[derive(Debug, Clone)]
struct Channel {
    access: u8,
    mode: u8,
    reload: u16,
    /// Kitne bytes likhe ja chuke hain (access mode 3 = do bytes).
    written: u8,
    pending_lo: u8,
    started: Option<Instant>,
    /// Agla IRQ0 kab due hai (sirf channel 0).
    next_tick: Option<Instant>,
    /// Latch command se pakda gaya value.
    latched: Option<u16>,
    /// Latch ke baad low/high byte ka phase.
    latch_phase: u8,
}

impl Default for Channel {
    fn default() -> Self {
        Channel {
            access: 3,
            mode: 0,
            reload: 0,
            written: 0,
            pending_lo: 0,
            started: None,
            next_tick: None,
            latched: None,
            latch_phase: 0,
        }
    }
}

impl Channel {
    /// Abhi ka counter value (down-counter). `reload == 0` ka matlab 65536.
    fn current(&self, now: Instant) -> u16 {
        let reload = if self.reload == 0 {
            65536u64
        } else {
            self.reload as u64
        };
        let Some(start) = self.started else {
            return 0;
        };
        let elapsed_ns = now.saturating_duration_since(start).as_nanos() as u64;
        let ticks = elapsed_ns * PIT_HZ / 1_000_000_000;
        let value = match self.mode {
            // Mode 2 (rate generator) aur 3 (square wave) reload hote rehte hain.
            2 | 3 => reload - (ticks % reload),
            // One-shot modes: 0 tak gir kar ruk jate hain.
            _ => reload.saturating_sub(ticks),
        };
        (value & 0xffff) as u16
    }

    fn period(&self) -> Option<Duration> {
        if self.started.is_none() || !matches!(self.mode, 2 | 3) {
            return None;
        }
        // `reload == 0` ka matlab real 8254 mein 65536 (~18.2 Hz / 54.9 ms).
        let reload = if self.reload == 0 {
            65536u64
        } else {
            self.reload as u64
        };
        // period = reload / PIT_HZ seconds
        let nanos = (reload * 1_000_000_000) / PIT_HZ;
        Some(Duration::from_nanos(nanos.max(1)))
    }
}

#[derive(Debug, Clone)]
pub struct Pit {
    channels: [Channel; CHANNELS],
    /// `true` = next data-port access is a read (latch ke baad).
    read_pending: [bool; CHANNELS],
}

impl Default for Pit {
    fn default() -> Self {
        Pit::new()
    }
}

impl Pit {
    pub fn new() -> Self {
        Pit {
            channels: Default::default(),
            read_pending: [false; CHANNELS],
        }
    }

    pub fn handles(port: u16) -> bool {
        (0x40..=0x43).contains(&port)
    }

    /// Command register (0x43) ya kisi channel ka data port (0x40..0x42).
    pub fn write(&mut self, port: u16, value: u8, now: Instant) {
        if port == 0x43 {
            let ch = ((value >> 6) & 0x3) as usize;
            let access = (value >> 4) & 0x3;
            let mode = (value >> 1) & 0x7;
            if ch == 3 {
                // Read-back command: 8254 only — channel 0/2 latch.
                for (i, c) in self.channels.iter_mut().enumerate() {
                    if value & (1 << (i + 1)) == 0 {
                        c.latched = Some(c.current(now));
                        c.latch_phase = 0;
                    }
                }
                return;
            }
            let c = &mut self.channels[ch];
            c.access = access;
            c.mode = mode;
            c.written = 0;
            return;
        }
        let ch = (port - 0x40) as usize;
        if ch >= CHANNELS {
            return;
        }
        let c = &mut self.channels[ch];
        match c.access {
            1 => {
                c.reload = value as u16;
                c.started = Some(now);
                c.next_tick = c.period().map(|p| now + p);
            }
            2 => {
                c.reload = (value as u16) << 8;
                c.started = Some(now);
                c.next_tick = c.period().map(|p| now + p);
            }
            _ => {
                if c.written == 0 {
                    c.pending_lo = value;
                    c.written = 1;
                } else {
                    c.reload = u16::from_le_bytes([c.pending_lo, value]);
                    c.written = 0;
                    c.started = Some(now);
                    c.next_tick = c.period().map(|p| now + p);
                }
            }
        }
    }

    /// Data port read. Access mode 3 par pehle low byte, phir high byte.
    pub fn read(&mut self, port: u16, now: Instant) -> u8 {
        let ch = (port.wrapping_sub(0x40)) as usize;
        if ch >= CHANNELS {
            return 0;
        }
        // Latch pehle pakad lo: dono bytes same value se aane chahiye.
        let latched = self.channels[ch].latched;
        let phase = if latched.is_some() {
            let c = &mut self.channels[ch];
            let p = c.latch_phase;
            c.latch_phase ^= 1;
            if c.latch_phase == 0 {
                c.latched = None;
            }
            p
        } else {
            let p = self.read_pending[ch] as u8;
            self.read_pending[ch] = !self.read_pending[ch];
            p
        };
        let value = match latched {
            Some(v) => v,
            None => self.channels[ch].current(now),
        };
        let phase = match self.channels[ch].access {
            1 => 0,
            2 => 1,
            _ => phase,
        };
        if phase == 0 {
            (value & 0xff) as u8
        } else {
            (value >> 8) as u8
        }
    }

    /// Channel 0 ka tick due hai? (mode 2/3 par periodic)
    pub fn poll_irq0(&mut self, now: Instant) -> bool {
        let c = &mut self.channels[0];
        let Some(next) = c.next_tick else {
            return false;
        };
        if now < next {
            return false;
        }
        let period = c.period().unwrap_or(Duration::from_millis(10));
        // Bahut peeche reh gaye ho to catch-up storm na banao.
        c.next_tick = if now.saturating_duration_since(next) > period * 4 {
            Some(now + period)
        } else {
            Some(next + period)
        };
        true
    }

    /// Diagnostics: channel 0 ka programmed reload value.
    pub fn reload0(&self) -> u16 {
        self.channels[0].reload
    }

    /// Port 0x61 ka bit 5: channel 2 ka OUT pin.
    ///
    /// `pit_calibrate_tsc()` channel 2 ko mode 0 par program karke isi bit ka
    /// intezaar karta hai — jab tak ye high na ho, wahi loop chalta rehta hai.
    pub fn out2(&self, now: Instant) -> bool {
        let c = &self.channels[2];
        c.started.is_some() && c.current(now) == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program_rate_generator(pit: &mut Pit, reload: u16, now: Instant) {
        pit.write(0x43, 0x34, now); // ch0, lobyte/hibyte, mode 2
        pit.write(0x40, (reload & 0xff) as u8, now);
        pit.write(0x40, (reload >> 8) as u8, now);
    }

    #[test]
    fn counter_counts_down_over_time() {
        let t0 = Instant::now();
        let mut pit = Pit::new();
        program_rate_generator(&mut pit, 11932, t0);
        // Access mode 3 me do bytes aate hain: low phir high.
        fn read_full(pit: &mut Pit, at: Instant) -> u16 {
            let lo = pit.read(0x40, at);
            let hi = pit.read(0x40, at);
            u16::from_le_bytes([lo, hi])
        }
        let early = read_full(&mut pit, t0);
        let late = read_full(&mut pit, t0 + Duration::from_micros(500));
        assert!(late < early, "counter should count down: {early} -> {late}");
    }

    #[test]
    fn reload_value_is_read_back() {
        let t0 = Instant::now();
        let mut pit = Pit::new();
        program_rate_generator(&mut pit, 0x1234, t0);
        assert_eq!(pit.reload0(), 0x1234);
    }

    #[test]
    fn irq0_fires_once_per_period() {
        let t0 = Instant::now();
        let mut pit = Pit::new();
        // 11932 ticks ≈ 10 ms
        program_rate_generator(&mut pit, 11932, t0);
        assert!(!pit.poll_irq0(t0), "no tick before the period elapses");
        assert!(pit.poll_irq0(t0 + Duration::from_millis(11)));
        assert!(!pit.poll_irq0(t0 + Duration::from_millis(12)), "only one tick");
        assert!(pit.poll_irq0(t0 + Duration::from_millis(21)));
    }

    #[test]
    fn one_shot_does_not_repeat() {
        let t0 = Instant::now();
        let mut pit = Pit::new();
        pit.write(0x43, 0x30, t0); // ch0, mode 0 (interrupt on terminal count)
        pit.write(0x40, 100, t0);
        pit.write(0x40, 0, t0);
        assert!(!pit.poll_irq0(t0 + Duration::from_secs(1)));
    }

    #[test]
    fn latch_still_returns_two_bytes() {
        let t0 = Instant::now();
        let mut pit = Pit::new();
        program_rate_generator(&mut pit, 0x0fff, t0);
        let lo = pit.read(0x40, t0);
        let hi = pit.read(0x40, t0);
        let value = u16::from_le_bytes([lo, hi]);
        assert!(value > 0 && value <= 0x0fff, "got {value:#x}");
    }
}
