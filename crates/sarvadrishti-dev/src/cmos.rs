//! CMOS / MC146818 RTC (`0x70` index, `0x71` data) model (`sarvadrishti-dev` ke liye).
//!
//! `kernel-ranchu` boot par CMOS registers `0x00..0x0D` padhta hai (clock + status).
//! Clock registers har read par **host UTC** se compute hote hain (BCD, 24h — Register B
//! jaisa declare karta hai). Guest agar clock set kare (Register B `SET` bit 1 -> 0), to
//! uska host se offset yaad rakha jaata hai. Fixed date dena HTTPS certificate checks tod
//! deta hai, isliye live time.

use std::time::{SystemTime, UNIX_EPOCH};

pub const CMOS_INDEX_PORT: u16 = 0x70;
pub const CMOS_DATA_PORT: u16 = 0x71;

const REG_SEC: usize = 0x00;
const REG_MIN: usize = 0x02;
const REG_HOUR: usize = 0x04;
const REG_DOW: usize = 0x06;
const REG_DAY: usize = 0x07;
const REG_MONTH: usize = 0x08;
const REG_YEAR: usize = 0x09;
const REG_B: usize = 0x0B;
const REG_CENTURY: usize = 0x32;
const REG_B_SET: u8 = 0x80;

#[derive(Debug, Clone)]
pub struct Cmos {
    index: u8,
    ram: [u8; 128],
    /// Guest time - host time (seconds); guest ke clock set karne par badalta hai.
    offset_secs: i64,
    /// Test hook: fixed "host now" (unix seconds).
    fixed_now: Option<i64>,
}

impl Default for Cmos {
    fn default() -> Self {
        Self::new()
    }
}

fn bcd(v: u32) -> u8 {
    (((v / 10) << 4) | (v % 10)) as u8
}

fn from_bcd(v: u8) -> u32 {
    ((v >> 4) as u32) * 10 + (v & 0x0F) as u32
}

/// Days since 1970-01-01 -> (year, month 1..=12, day 1..=31). (H. Hinnant, civil_from_days)
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// (year, month, day) -> days since 1970-01-01. (H. Hinnant, days_from_civil)
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

impl Cmos {
    pub fn new() -> Self {
        let mut ram = [0u8; 128];
        ram[0x0A] = 0x26; // Register A: 32.768 kHz, UIP=0
        ram[REG_B] = 0x02; // Register B: 24-hour mode, BCD
        ram[0x0D] = 0x80; // Register D: VRT=1 (valid RAM & time)
        Self { index: 0, ram, offset_secs: 0, fixed_now: None }
    }

    /// Tests ke liye: host clock ko fixed unix time par rakho.
    pub fn with_fixed_now(mut self, unix: i64) -> Self {
        self.fixed_now = Some(unix);
        self
    }

    pub fn handles(port: u16) -> bool {
        port == CMOS_INDEX_PORT || port == CMOS_DATA_PORT
    }

    fn host_now(&self) -> i64 {
        self.fixed_now.unwrap_or_else(|| {
            SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
        })
    }

    /// Current guest wall time -> clock registers (BCD).
    fn refresh_clock(&mut self) {
        let t = self.host_now() + self.offset_secs;
        let days = t.div_euclid(86_400);
        let secs = t.rem_euclid(86_400) as u32;
        let (y, m, d) = civil_from_days(days);
        self.ram[REG_SEC] = bcd(secs % 60);
        self.ram[REG_MIN] = bcd((secs / 60) % 60);
        self.ram[REG_HOUR] = bcd(secs / 3600);
        // 1970-01-01 was a Thursday; RTC day-of-week 1 = Sunday.
        self.ram[REG_DOW] = bcd(((days + 4).rem_euclid(7) + 1) as u32);
        self.ram[REG_DAY] = bcd(d);
        self.ram[REG_MONTH] = bcd(m);
        self.ram[REG_YEAR] = bcd((y.rem_euclid(100)) as u32);
        self.ram[REG_CENTURY] = bcd((y / 100) as u32);
    }

    /// Guest ke likhe clock registers -> unix seconds.
    fn registers_to_unix(&self) -> i64 {
        let y = from_bcd(self.ram[REG_CENTURY]) as i64 * 100 + from_bcd(self.ram[REG_YEAR]) as i64;
        let days = days_from_civil(y, from_bcd(self.ram[REG_MONTH]), from_bcd(self.ram[REG_DAY]));
        days * 86_400
            + from_bcd(self.ram[REG_HOUR]) as i64 * 3600
            + from_bcd(self.ram[REG_MIN]) as i64 * 60
            + from_bcd(self.ram[REG_SEC]) as i64
    }

    pub fn read(&mut self, port: u16) -> u8 {
        if port == CMOS_INDEX_PORT {
            return self.index;
        }
        let reg = (self.index & 0x7F) as usize;
        let setting = self.ram[REG_B] & REG_B_SET != 0;
        if !setting && matches!(reg, REG_SEC | REG_MIN | REG_HOUR | REG_DOW | REG_DAY | REG_MONTH | REG_YEAR | REG_CENTURY) {
            self.refresh_clock();
        }
        let val = self.ram[reg];
        // Register C clears on read
        if reg == 0x0C {
            self.ram[0x0C] = 0;
        }
        val
    }

    pub fn write(&mut self, port: u16, val: u8) {
        if port == CMOS_INDEX_PORT {
            self.index = val & 0x7F;
            return;
        }
        let reg = (self.index & 0x7F) as usize;
        // Status C/D read-only; baaki writable
        if reg == 0x0C || reg == 0x0D {
            return;
        }
        if reg == REG_B {
            let was_setting = self.ram[REG_B] & REG_B_SET != 0;
            if !was_setting && val & REG_B_SET != 0 {
                // Guest clock set karne wala hai: current time freeze karo.
                self.refresh_clock();
            }
            self.ram[REG_B] = val;
            if was_setting && val & REG_B_SET == 0 {
                self.offset_secs = self.registers_to_unix() - self.host_now();
            }
            return;
        }
        self.ram[reg] = val;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rd(c: &mut Cmos, reg: u8) -> u8 {
        c.write(CMOS_INDEX_PORT, reg);
        c.read(CMOS_DATA_PORT)
    }

    #[test]
    fn cmos_status_d_valid() {
        let mut c = Cmos::new();
        c.write(CMOS_INDEX_PORT, 0x80 | 0x0D); // NMI bit masked
        assert_eq!(c.read(CMOS_DATA_PORT), 0x80);
    }

    #[test]
    fn clock_follows_host_utc() {
        // 2026-12-01 05:43:21 UTC (Tuesday)
        let t = days_from_civil(2026, 12, 1) * 86_400 + 5 * 3600 + 43 * 60 + 21;
        let mut c = Cmos::new().with_fixed_now(t);
        assert_eq!(rd(&mut c, 0x09), 0x26);
        assert_eq!(rd(&mut c, 0x32), 0x20);
        assert_eq!(rd(&mut c, 0x08), 0x12);
        assert_eq!(rd(&mut c, 0x07), 0x01);
        assert_eq!(rd(&mut c, 0x04), 0x05);
        assert_eq!(rd(&mut c, 0x02), 0x43);
        assert_eq!(rd(&mut c, 0x00), 0x21);
        assert_eq!(rd(&mut c, 0x06), 0x03); // Tuesday (Sunday = 1)
    }

    #[test]
    fn guest_set_clock_keeps_offset() {
        let t = days_from_civil(2026, 12, 1) * 86_400;
        let mut c = Cmos::new().with_fixed_now(t);
        let wr = |c: &mut Cmos, reg: u8, v: u8| {
            c.write(CMOS_INDEX_PORT, reg);
            c.write(CMOS_DATA_PORT, v);
        };
        wr(&mut c, 0x0B, 0x82); // SET
        wr(&mut c, 0x04, 0x10); // 10:00
        wr(&mut c, 0x0B, 0x02); // clear SET -> offset = +10h
        assert_eq!(rd(&mut c, 0x04), 0x10);
        assert_eq!(rd(&mut c, 0x07), 0x01);
    }

    #[test]
    fn civil_round_trip() {
        for d in [-1, 0, 59, 365, 11_000, 20_788, 30_000] {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
        assert_eq!(civil_from_days(0), (1970, 1, 1));
    }
}
