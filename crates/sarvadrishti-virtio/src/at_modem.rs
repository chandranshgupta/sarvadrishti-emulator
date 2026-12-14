//! Minimal AT modem for the guest RIL (`libcuttlefish-ril-2.so`, used by Android 13 ranchu).
//!
//! RIL `vendor.qemu.vport.modem` (virtio-console port named `"modem"`) kholta hai aur AT
//! commands bhejta hai. Ye responder ek registered LTE SIM + ek data PDP context dikhata
//! hai, taaki RIL data call setup kare aur `AT+CGCONTRDP` se `eth0` configure kare:
//! `10.0.2.15/24`, gateway `10.0.2.2`, DNS `10.0.2.3` (sarvadrishti ka host network).
//!
//! Unknown commands par `OK` (most set-commands) — query (`?`) jo hum nahi jaante unpar
//! `ERROR`, taaki RIL galat state assume na kare. Har unknown command `unknown` me record
//! hota hai (debug ke liye).

use std::collections::BTreeSet;

pub const GUEST_IP: &str = "10.0.2.15";
/// Host gateway address (guest ko gateway ke roop me apna IP diya jaata hai; dekho CGCONTRDP).

#[allow(dead_code)]
pub const GATEWAY: &str = "10.0.2.2";
pub const DNS: &str = "10.0.2.3";
/// Emulator test network 310/260 (Android apns-conf me iska entry hai).
pub const IMSI: &str = "310260000000000";
/// Android emulator modem simulator ka test SIM ICCID: AVD ke /data me isi ka subscription
/// (T-Mobile 310/260, carrier config + APN) pehle se hai, to data turant allowed hota hai.
pub const ICCID: &str = "89860318640220133897";

/// Swapped-nibble BCD (SIM EF encoding). Odd length -> 'F' filler.
fn bcd_swapped(digits: &str) -> Vec<u8> {
    let d: Vec<u8> = digits.bytes().map(|c| c - b'0').collect();
    d.chunks(2).map(|p| p[0] | (p.get(1).copied().unwrap_or(0xF) << 4)).collect()
}

/// Transparent EF contents (fileid -> bytes) jo Android SIMRecords padhta hai.
fn sim_ef(fileid: u16) -> Option<Vec<u8>> {
    match fileid {
        // EF_ICCID
        0x2FE2 => Some(bcd_swapped(ICCID)),
        // EF_IMSI: len 8, first nibble = parity (9 = odd digit count), then IMSI digits.
        0x6F07 => {
            let mut digits = String::from("9");
            digits.push_str(IMSI);
            let mut v = vec![8u8];
            v.extend(bcd_swapped(&digits));
            Some(v)
        }
        // EF_AD: normal operation, MNC length 3 (310 260).
        0x6FAD => Some(vec![0x00, 0x00, 0x00, 0x03]),
        // EF_SPN: display condition 1 + "sarvadrishti" padded with 0xFF to 16.
        0x6F46 => {
            let mut v = vec![0x01];
            v.extend_from_slice(b"sarvadrishti");
            v.resize(17, 0xFF);
            Some(v)
        }
        _ => None,
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// Guest-driven buffers ki upper limits.
const MAX_PENDING_OUTPUT: usize = 64 * 1024;
const MAX_UNKNOWN: usize = 256;

/// `AT+CRSM=<cmd>,<fileid>,<p1>,<p2>,<p3>[,...]` -> `+CRSM: sw1,sw2[,"data"]`.
/// GET RESPONSE ka 15-byte 2G (SIM) format diya jaata hai, jo Android IccFileHandler parse karta hai.
fn crsm(args: &str) -> String {
    let f: Vec<i64> = args.split(',').take(5).map(|s| s.trim().parse().unwrap_or(-1)).collect();
    let (cmd, fileid) = (f.first().copied().unwrap_or(-1), f.get(1).copied().unwrap_or(-1) as u16);
    let Some(data) = sim_ef(fileid) else {
        return "+CRSM: 106,130".into(); // 6A82: file not found
    };
    match cmd {
        // GET RESPONSE: USIM FCP template (TS 102 221 §11.1.1.3). RIL ise khud 2G format me
        // convert karta hai (convertUsimToSim); seedha 2G format bhejne par GENERIC_FAILURE.
        192 => {
            let size = (data.len() as u16).to_be_bytes();
            let fid = fileid.to_be_bytes();
            let body = [
                0x82, 0x02, 0x41, 0x21, // file descriptor: working EF, transparent
                0x83, 0x02, fid[0], fid[1], // file identifier
                0x80, 0x02, size[0], size[1], // file size
                0x8A, 0x01, 0x05, // life cycle: operational, activated
            ];
            let mut fcp = vec![0x62, body.len() as u8];
            fcp.extend_from_slice(&body);
            format!("+CRSM: 144,0,\"{}\"", hex(&fcp))
        }
        // READ BINARY (offset p1:p2, length p3; 0 = rest).
        176 => {
            // p1/p2/p3 ek-ek byte hain; bahar ki value (negative bhi) reject, warna slice panic.
            let byte = |i: usize| u8::try_from(f.get(i).copied().unwrap_or(0)).ok().map(usize::from);
            let (Some(p1), Some(p2), Some(len)) = (byte(2), byte(3), byte(4)) else {
                return "+CRSM: 103,0".into(); // 6700: wrong length
            };
            let off = (p1 << 8) | p2;
            if off >= data.len() {
                return "+CRSM: 107,0".into(); // 6B00: wrong offset
            }
            let end = if len == 0 { data.len() } else { (off + len).min(data.len()) };
            format!("+CRSM: 144,0,\"{}\"", hex(&data[off..end]))
        }
        _ => "+CRSM: 106,129".into(), // 6A81: function not supported
    }
}

#[derive(Debug, Clone)]
pub struct AtModem {
    line: Vec<u8>,
    out: Vec<u8>,
    radio_on: bool,
    pdp_active: bool,
    apn: String,
    /// Commands jo humne pehchaane nahi (diagnostics).
    pub unknown: BTreeSet<String>,
    pub commands: u64,
    /// `true` = har command + reply `transcript` me (debug).
    pub log: bool,
    transcript: Vec<String>,
}

impl Default for AtModem {
    fn default() -> Self {
        Self::new()
    }
}

impl AtModem {
    pub fn new() -> Self {
        Self {
            line: Vec::new(),
            out: Vec::new(),
            radio_on: true,
            pdp_active: false,
            apn: "internet".into(),
            unknown: BTreeSet::new(),
            commands: 0,
            log: false,
            transcript: Vec::new(),
        }
    }

    /// Guest se aaye bytes; poori lines (`\r` / `\n`) process hoti hain.
    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if b == b'\r' || b == b'\n' {
                if !self.line.is_empty() {
                    let cmd = String::from_utf8_lossy(&self.line).trim().to_string();
                    self.line.clear();
                    if !cmd.is_empty() {
                        self.command(&cmd);
                    }
                }
            } else if self.line.len() < 4096 {
                self.line.push(b);
            }
        }
    }

    /// Guest ko bhejne wala pending output.
    pub fn take_output(&mut self, max: usize) -> Vec<u8> {
        let n = self.out.len().min(max);
        self.out.drain(..n).collect()
    }

    pub fn has_output(&self) -> bool {
        !self.out.is_empty()
    }

    fn reply(&mut self, lines: &[String], ok: bool) {
        // Guest padhe hi nahi to replies host RAM me jama na hon.
        if self.out.len() >= MAX_PENDING_OUTPUT {
            return;
        }
        for l in lines {
            self.out.extend_from_slice(b"\r\n");
            self.out.extend_from_slice(l.as_bytes());
            self.out.extend_from_slice(b"\r\n");
        }
        self.out.extend_from_slice(if ok { b"\r\nOK\r\n" } else { b"\r\nERROR\r\n" });
    }

    fn ok(&mut self, lines: &[&str]) {
        let v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        self.reply(&v, true);
    }

    fn command(&mut self, raw: &str) {
        self.commands += 1;
        let before = self.out.len();
        self.command_inner(raw);
        if self.log {
            let reply = String::from_utf8_lossy(&self.out[before..]).replace("\r\n", " ").trim().to_string();
            self.transcript.push(format!("{raw}  =>  {reply}"));
        }
    }

    /// `--modem-log` transcript (oldest first) nikalo.
    pub fn take_transcript(&mut self) -> Vec<String> {
        std::mem::take(&mut self.transcript)
    }

    fn command_inner(&mut self, raw: &str) {
        let upper = raw.to_ascii_uppercase();
        // Kuch RIL "AT+X;+Y" bhejte hain: sirf pehla handle (practically single commands aate hain).
        let cmd = upper.as_str();
        if !cmd.starts_with("AT") {
            return;
        }
        let reg = if self.radio_on { "1" } else { "0" };
        match cmd {
            "AT" | "ATE0Q0V1" | "ATE0" | "ATQ0" | "ATV1" | "ATS0=0" | "ATH" => self.ok(&[]),
            "AT+CPIN?" => self.ok(&["+CPIN: READY"]),
            "AT+CFUN?" => {
                let s = format!("+CFUN: {}", if self.radio_on { 1 } else { 0 });
                self.reply(&[s], true)
            }
            "AT+CIMI" => self.ok(&["310260000000000"]),
            "AT+CGSN" | "AT+GSN" => self.ok(&["358240051111110"]),
            "AT+CGMI" | "AT+GMI" => self.ok(&["sarvadrishti"]),
            "AT+CGMM" | "AT+GMM" => self.ok(&["sarvadrishti-modem"]),
            "AT+CGMR" | "AT+GMR" => self.ok(&["sarvadrishti-1"]),
            "AT+CNUM" => self.ok(&["+CNUM: ,\"15555215554\",129"]),
            "AT+CSQ" => self.ok(&["+CSQ: 25,99"]),
            "AT+CREG?" => self.reply(&[format!("+CREG: 2,{reg},\"0000\",\"00000000\",7")], true),
            "AT+CGREG?" => self.reply(&[format!("+CGREG: 2,{reg},\"0000\",\"00000000\",7")], true),
            "AT+CEREG?" => self.reply(&[format!("+CEREG: 2,{reg},\"0000\",\"00000000\",7")], true),
            "AT+COPS?" => self.ok(&["+COPS: 0,2,\"310260\",7"]),
            "AT+COPS=3,0;+COPS?;+COPS=3,1;+COPS?;+COPS=3,2;+COPS?" => self.ok(&[
                "+COPS: 0,0,\"sarvadrishti\",7",
                "+COPS: 0,1,\"sarvadrishti\",7",
                "+COPS: 0,2,\"310260\",7",
            ]),
            "AT+CTEC?" => self.ok(&["+CTEC: 0,\"f\""]),
            "AT+CGACT?" => {
                let s = format!("+CGACT: 1,{}", u8::from(self.pdp_active));
                self.reply(&[s], true)
            }
            "AT+CGDCONT?" => {
                let s = format!("+CGDCONT: 1,\"IP\",\"{}\",\"{GUEST_IP}\",0,0", self.apn);
                self.reply(&[s], true)
            }
            _ => self.command_with_args(cmd, raw),
        }
    }

    fn command_with_args(&mut self, cmd: &str, raw: &str) {
        if let Some(rest) = cmd.strip_prefix("AT+CFUN=") {
            self.radio_on = !rest.starts_with('0');
            return self.ok(&[]);
        }
        if cmd.starts_with("AT+CGDCONT=") {
            // AT+CGDCONT=1,"IP","apn",,0,0 — APN raw (case preserved) se lo. Is RIL me alag
            // `AT+CGACT=1,x` activation nahi aata: context define = active (modem simulator jaisa).
            if let Some(apn) = raw.split('"').nth(3) {
                if !apn.is_empty() {
                    self.apn = apn.to_string();
                }
            }
            self.pdp_active = true;
            return self.ok(&[]);
        }
        if cmd.starts_with("AT+CLCK=") {
            // Mode 2 = query: "+CLCK: 0" (unlocked). Data line ke bina RIL null-deref karta hai.
            let mode = cmd.split(',').nth(1).unwrap_or("");
            return if mode == "2" { self.ok(&["+CLCK: 0"]) } else { self.ok(&[]) };
        }
        if cmd == "AT+CICCID" {
            return self.ok(&[ICCID]);
        }
        if let Some(args) = cmd.strip_prefix("AT+CRSM=") {
            let line = crsm(args);
            return self.reply(&[line], true);
        }
        if cmd.starts_with("AT+CCHO=") || cmd.starts_with("AT+CGLA=") || cmd.starts_with("AT+CSIM=") {
            // Logical channels / raw APDU: support nahi (RIL error handle karta hai).
            return self.reply(&[], false);
        }
        if let Some(rest) = cmd.strip_prefix("AT+CGACT=") {
            self.pdp_active = rest.starts_with('1');
            return self.ok(&[]);
        }
        if cmd.starts_with("AT+CGCONTRDP") {
            if !self.pdp_active {
                return self.reply(&[], false);
            }
            // +CGCONTRDP: <cid>,<bearer>,<apn>,<local addr and subnet mask>,<gw>,<dns1>,<dns2>
            // RIL address ko hamesha /32 banata hai, to non-local gateway kabhi on-link nahi hota
            // (netd ENETUNREACH). Gateway = apna IP: /32 host route ise on-link banata hai, aur
            // host ARP "who-has 10.0.2.15" ka jawab gateway MAC se deta hai (net_host).
            let s = format!(
                "+CGCONTRDP: 1,5,\"{}\",\"{GUEST_IP}.255.255.255.255\",\"{GUEST_IP}\",\"{DNS}\",\"{DNS}\"",
                self.apn
            );
            return self.reply(&[s], true);
        }
        if cmd.starts_with("AT+CTEC") {
            return self.ok(&["+CTEC: 0,\"f\""]);
        }
        // Queries jo hum nahi jaante: ERROR (RIL galat value assume na kare).
        let key: String = cmd.chars().take_while(|c| *c != '=' && *c != '?').collect();
        if self.unknown.len() < MAX_UNKNOWN {
            self.unknown.insert(key);
        }
        if cmd.ends_with('?') {
            self.reply(&[], false)
        } else {
            self.ok(&[])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(m: &mut AtModem, cmd: &str) -> String {
        m.feed(format!("{cmd}\r").as_bytes());
        String::from_utf8(m.take_output(usize::MAX)).unwrap()
    }

    #[test]
    fn hostile_input_is_bounded() {
        let mut m = AtModem::new();
        assert!(run(&mut m, "AT+CRSM=176,12258,0,5,-1").contains("+CRSM: 103,0"));
        assert!(run(&mut m, "AT+CRSM=176,12258,-1,0,4").contains("+CRSM: 103,0"));
        for i in 0..5000 {
            m.feed(format!("AT+ZZ{i}\r").as_bytes());
        }
        assert!(m.unknown.len() <= MAX_UNKNOWN);
        assert!(m.take_output(usize::MAX).len() < MAX_PENDING_OUTPUT + 4096);
    }

    #[test]
    fn sim_registration_and_data_call() {
        let mut m = AtModem::new();
        assert_eq!(run(&mut m, "ATE0Q0V1"), "\r\nOK\r\n");
        assert!(run(&mut m, "AT+CPIN?").contains("+CPIN: READY"));
        assert!(run(&mut m, "AT+CEREG?").contains("+CEREG: 2,1"));
        // No data context yet.
        assert!(run(&mut m, "AT+CGCONTRDP=1").contains("ERROR"));
        assert_eq!(run(&mut m, "AT+CGDCONT=1,\"IP\",\"Fast.T-Mobile.com\""), "\r\nOK\r\n");
        assert_eq!(run(&mut m, "AT+CGACT=1,1"), "\r\nOK\r\n");
        let r = run(&mut m, "AT+CGCONTRDP=1");
        assert!(r.contains("+CGCONTRDP: 1,5,\"Fast.T-Mobile.com\",\"10.0.2.15.255.255.255.255\",\"10.0.2.15\",\"10.0.2.3\""), "{r}");
        assert!(r.ends_with("\r\nOK\r\n"));
        assert!(run(&mut m, "AT+CGACT?").contains("+CGACT: 1,1"));
    }

    #[test]
    fn radio_off_deregisters_and_unknowns_are_recorded() {
        let mut m = AtModem::new();
        run(&mut m, "AT+CFUN=0");
        assert!(run(&mut m, "AT+CFUN?").contains("+CFUN: 0"));
        assert!(run(&mut m, "AT+CREG?").contains("+CREG: 2,0"));
        assert!(run(&mut m, "AT+XYZZY?").contains("ERROR"));
        assert_eq!(run(&mut m, "AT+XYZZY=1"), "\r\nOK\r\n");
        assert!(m.unknown.contains("AT+XYZZY"));
    }

    #[test]
    fn split_and_crlf_input() {
        let mut m = AtModem::new();
        m.feed(b"AT+C");
        assert!(!m.has_output());
        m.feed(b"PIN?\r\n");
        assert!(String::from_utf8(m.take_output(usize::MAX)).unwrap().contains("READY"));
    }

    #[test]
    fn sim_files_and_locks() {
        let mut m = AtModem::new();
        assert!(run(&mut m, "AT+CLCK=\"FD\",2,\"\",7").contains("+CLCK: 0"));
        assert!(run(&mut m, "AT+CICCID").contains(ICCID));
        // EF_ICCID: GET RESPONSE says EF, transparent, 10 bytes; READ BINARY returns swapped BCD.
        let r = run(&mut m, "AT+CRSM=192,12258,0,0,15");
        assert!(r.contains("+CRSM: 144,0,\"620F82024121830" ) && r.contains("2FE28002000A8A0105\""), "{r}");
        let r = run(&mut m, "AT+CRSM=176,12258,0,0,10");
        assert!(r.contains("\"98683081462002318379\""), "{r}");
        // EF_IMSI: 08 + parity 9 + 310260000000000
        let r = run(&mut m, "AT+CRSM=176,28423,0,0,9");
        assert!(r.contains("\"083901620000000000\""), "{r}");
        // Unknown file -> 6A82.
        assert!(run(&mut m, "AT+CRSM=192,28472,0,0,15").contains("+CRSM: 106,130"));
        // Logical channel open unsupported -> ERROR.
        assert!(run(&mut m, "AT+CCHO=A00000015141434C00").contains("ERROR"));
    }

    #[test]
    fn cgdcont_alone_activates_context() {
        let mut m = AtModem::new();
        run(&mut m, "AT+CGDCONT=1,\"IP\",\"internet\",,0,0");
        assert!(run(&mut m, "AT+CGCONTRDP=1").contains("\"10.0.2.15.255.255.255.255\",\"10.0.2.15\""));
    }

    #[test]
    fn transcript_records_when_enabled() {
        let mut m = AtModem::new();
        m.log = true;
        run(&mut m, "AT+CPIN?");
        let t = m.take_transcript();
        assert_eq!(t, vec!["AT+CPIN?  =>  +CPIN: READY  OK".to_string()]);
    }
}
