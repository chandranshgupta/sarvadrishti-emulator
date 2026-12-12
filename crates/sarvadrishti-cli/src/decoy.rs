//! Decoy phone (analysis mode): naqli contacts, call log, SMS aur bait files, har ek me unique
//! canary token. Sab kuch seed se generate hota hai - user ka asli data kabhi use nahi hota - aur
//! `decoy.json` me "decoy: true" ke saath likha jaata hai, taaki exfil detector pehchaan sake ki
//! kaunsa bait phone se bahar gaya.
//!
//! Is module me sirf pure generation + script banana hai (test ho sakta hai). Phone me lagana
//! `focus.rs` ke worker se hota hai (adb root chahiye).

use crate::focus::Adb;
use sarvadrishti_trace::Recorder;
use std::collections::BTreeSet;

/// Chhota deterministic RNG (xorshift64*). Seed same = poora persona same.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.max(1))
    }
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    pub fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len() as u64) as usize]
    }
}

const FIRST: [&str; 16] = [
    "Aarav", "Meera", "Rohan", "Ananya", "Kabir", "Isha", "Vikram", "Tara", "Neel", "Diya", "Arjun", "Sana", "Dev", "Riya", "Yash", "Zoya",
];
const LAST: [&str; 12] = ["Mehta", "Iyer", "Kapoor", "Nair", "Sharma", "Verma", "Bose", "Khanna", "Reddy", "Gill", "Menon", "Joshi"];
const SMS_BODIES: [&str; 10] = [
    "Are we still meeting at 6?",
    "Send me the photos from yesterday",
    "Your OTP is 482913. Do not share it with anyone",
    "Running late, start without me",
    "Can you transfer the rent today?",
    "Happy birthday! Dinner on me",
    "Call me when you are free",
    "Your parcel will arrive tomorrow",
    "Reminder: dentist appointment at 4 pm",
    "Did you see the news?",
];
const WORDS: [&str; 24] = [
    "river", "anchor", "violet", "market", "garden", "silver", "mother", "planet", "ticket", "window", "forest", "bridge", "candle", "orange",
    "winter", "pillow", "rocket", "harbor", "thunder", "pepper", "castle", "bottle", "meadow", "lantern",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contact {
    pub name: String,
    pub number: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub number: String,
    /// 1 = incoming, 2 = outgoing, 3 = missed (Android CallLog types).
    pub kind: u8,
    pub date_ms: u64,
    pub duration_s: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sms {
    pub number: String,
    pub body: String,
    pub date_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaitFile {
    /// `/sdcard/` ke andar ka relative path.
    pub path: String,
    pub content: String,
    /// Is file me daala gaya canary token (exfil detector yehi dhoondta hai).
    pub canary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Persona {
    pub seed: u64,
    pub contacts: Vec<Contact>,
    pub calls: Vec<Call>,
    pub sms: Vec<Sms>,
    pub files: Vec<BaitFile>,
    /// Canary domain (`.invalid` kabhi resolve nahi hota, par DNS query dikhti hai).
    pub canary_domain: String,
}

/// Sirf aise characters jo shell me single-quote ke andar aur `content --bind` me bina escape ke
/// safe hain (script injection roko).
pub fn safe_text(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || " .,:/-_@+!?()#".contains(c))
}

/// Kalpanik (fictional) number: +1 555 01xx reserved range - kisi asli vyakti ka nahi.
fn fictional_number(r: &mut Rng) -> String {
    format!("+1555010{:02}{}", r.below(100), r.below(10))
}

fn canary_token(r: &mut Rng) -> String {
    format!("{:016x}", r.next())
}

/// Seed se poora decoy persona. `now_ms` = abhi ka time (dates pichhle ~60 din me).
pub fn generate(seed: u64, now_ms: u64, canary_domain: &str) -> Persona {
    let mut r = Rng::new(seed);
    let mut contacts: Vec<Contact> = Vec::new();
    let mut seen = BTreeSet::new();
    while contacts.len() < 6 {
        let name = format!("{} {}", r.pick(&FIRST), r.pick(&LAST));
        if seen.insert(name.clone()) {
            contacts.push(Contact { name, number: fictional_number(&mut r) });
        }
    }
    let day = 86_400_000u64;
    let mut calls: Vec<Call> = (0..8)
        .map(|_| {
            let c = r.pick(&contacts).clone();
            let kind = 1 + r.below(3) as u8;
            Call { number: c.number, kind, date_ms: now_ms.saturating_sub(r.below(60 * day)), duration_s: if kind == 3 { 0 } else { 10 + r.below(900) as u32 } }
        })
        .collect();
    calls.sort_by_key(|c| c.date_ms);
    let mut sms: Vec<Sms> = (0..6)
        .map(|_| Sms { number: r.pick(&contacts).number.clone(), body: r.pick(&SMS_BODIES).to_string(), date_ms: now_ms.saturating_sub(r.below(30 * day)) })
        .collect();
    sms.sort_by_key(|s| s.date_ms);

    let mut files = Vec::new();
    let mut add = |path: &str, make: &dyn Fn(&str) -> String, r: &mut Rng| {
        let canary = canary_token(r);
        files.push(BaitFile { path: path.to_string(), content: make(&canary), canary });
    };
    let dom = canary_domain.to_string();
    let seedwords: Vec<String> = (0..12).map(|_| r.pick(&WORDS).to_string()).collect();
    add("Download/passwords.txt", &|c| format!("Email: aarav.mehta@example.invalid\nPassword: Summer#{}\nBank portal: http://{}.{}/login\nWiFi: HomeNet-5G / {}\n", &c[..6], c, dom, &c[6..12]), &mut r);
    add("Documents/bank-statement-2026.csv", &|c| format!("date,description,amount,ref\n2026-01-03,Salary,85000.00,{c}\n2026-01-05,Rent,-22000.00,TXN{}\n2026-01-09,Groceries,-3150.50,TXN{}\n", &c[..8], &c[8..16]), &mut r);
    add("Documents/seed-phrase.txt", &|c| format!("Wallet backup (do not share)\n{}\nid:{}\n", seedwords.join(" "), c), &mut r);
    add("Documents/tax-return-2025.txt", &|c| format!("Tax return 2025\nTaxpayer id: TX-{}\nRefund portal: http://{}.{}/refund\n", c, c, dom), &mut r);
    add("Download/vpn-credentials.txt", &|c| format!("vpn.example.invalid\nuser: aarav\npass: {}\nconfig: http://{}.{}/vpn.ovpn\n", c, c, dom), &mut r);
    add("DCIM/id-card-scan-notes.txt", &|c| format!("ID card number: ID-{c}\nScanned at home.\n"), &mut r);
    // Social app session bait: asli login nahi, sirf token jaisa dikhne wala decoy (README me limit likhi hai).
    for pkg in ["com.instagram.android", "com.whatsapp", "com.facebook.katana"] {
        add(&format!("Android/data/{pkg}/files/session.json"), &|c| format!("{{\"user\":\"aarav.mehta\",\"token\":\"{}\",\"decoy\":true}}\n", c), &mut r);
    }
    Persona { seed, contacts, calls, sms, files, canary_domain: canary_domain.to_string() }
}

impl Persona {
    /// Saari strings jo exfil detector dhoondega: canaries + unique contact numbers.
    pub fn needles(&self) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = Vec::new();
        for f in &self.files {
            v.push((format!("canary:{}", f.path), f.canary.clone()));
        }
        for c in &self.contacts {
            v.push((format!("contact:{}", c.name), c.number.clone()));
        }
        v
    }

    /// Phone ke andar chalne wali shell script (root). Har value `safe_text` se guzri hui hai.
    pub fn script(&self) -> String {
        // Phone 1 CPU par bhi chale: har `content` ek poora Android runtime start hai, isliye
        // sabse kam priority (nice 19) aur beech me pause - warna system_server bhukha reh kar
        // "System UI isn't responding" aata hai (measured 2026-12-12: load average 23).
        let mut s = String::from("c() { nice -n 19 content \"$@\" >/dev/null 2>&1; sleep 1; }\n");
        s.push_str("N=$(content query --uri content://com.android.contacts/raw_contacts --projection _id 2>/dev/null | sed -n 's/.*_id=\\([0-9]*\\).*/\\1/p' | sort -n | tail -1)\nN=${N:-0}\n");
        for c in &self.contacts {
            debug_assert!(safe_text(&c.name) && safe_text(&c.number));
            s.push_str("N=$((N+1))\n");
            s.push_str("c insert --uri content://com.android.contacts/raw_contacts --bind account_type:n: --bind account_name:n:\n");
            s.push_str(&format!("c insert --uri content://com.android.contacts/data --bind raw_contact_id:i:$N --bind mimetype:s:vnd.android.cursor.item/name --bind data1:s:'{}'\n", c.name));
            s.push_str(&format!("c insert --uri content://com.android.contacts/data --bind raw_contact_id:i:$N --bind mimetype:s:vnd.android.cursor.item/phone_v2 --bind data1:s:'{}' --bind data2:i:2\n", c.number));
        }
        for c in &self.calls {
            s.push_str(&format!("c insert --uri content://call_log/calls --bind number:s:'{}' --bind type:i:{} --bind date:l:{} --bind duration:i:{} --bind new:i:0\n", c.number, c.kind, c.date_ms, c.duration_s));
        }
        // SMS: Android ka provider default-SMS-app ke bina insert chupchaap drop karta hai (rc=0 par
        // kuch store nahi, measured 2026-12-12). Isliye telephony DB seedha, ek hi sqlite3 call me
        // (threads/canonical_addresses ke saath; sms triggers thread snippet/count khud update karte hain).
        let mut q = String::new();
        for m in &self.sms {
            debug_assert!(safe_text(&m.body) && safe_text(&m.number));
            let n = &m.number;
            q.push_str(&format!("INSERT OR IGNORE INTO canonical_addresses(address) SELECT '{n}' WHERE NOT EXISTS(SELECT 1 FROM canonical_addresses WHERE address='{n}'); "));
            q.push_str(&format!("INSERT INTO threads(date,message_count,recipient_ids,snippet,read,type,error,has_attachment) SELECT {d},0,(SELECT _id FROM canonical_addresses WHERE address='{n}'),'',1,0,0,0 WHERE NOT EXISTS(SELECT 1 FROM threads WHERE recipient_ids=(SELECT _id FROM canonical_addresses WHERE address='{n}')); ", d = m.date_ms));
            q.push_str(&format!("INSERT INTO sms(thread_id,address,date,date_sent,read,type,body,seen) VALUES((SELECT _id FROM threads WHERE recipient_ids=(SELECT _id FROM canonical_addresses WHERE address='{n}')),'{n}',{d},{d},1,1,'{b}',1); ", d = m.date_ms, b = m.body));
        }
        if !q.is_empty() {
            s.push_str(&format!("nice -n 19 sqlite3 /data/data/com.android.providers.telephony/databases/mmssms.db \"{q}\" >/dev/null 2>&1\n"));
        }
        for f in &self.files {
            let path = format!("/sdcard/{}", f.path);
            let dir = path.rsplit_once('/').map(|x| x.0).unwrap_or("/sdcard");
            s.push_str(&format!("mkdir -p '{dir}'\n"));
            // Content heredoc se: quotes ka jhanjhat nahi. Terminator unique rakha hai.
            s.push_str(&format!("cat > '{path}' <<'SARVADRISHTI_EOF'\n{}SARVADRISHTI_EOF\n", f.content));
        }
        s
    }

    /// `decoy.json`: sab kuch "decoy": true ke saath, exfil detector ke liye.
    pub fn to_json(&self) -> String {
        let q = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
        let mut j = String::from("{\n  \"decoy\": true,\n");
        j.push_str(&format!("  \"seed\": {},\n  \"canary_domain\": {},\n", self.seed, q(&self.canary_domain)));
        j.push_str("  \"contacts\": [");
        j.push_str(&self.contacts.iter().map(|c| format!("{{\"name\":{},\"number\":{}}}", q(&c.name), q(&c.number))).collect::<Vec<_>>().join(","));
        j.push_str("],\n  \"files\": [");
        j.push_str(&self.files.iter().map(|f| format!("{{\"path\":{},\"canary\":{}}}", q(&f.path), q(&f.canary))).collect::<Vec<_>>().join(","));
        j.push_str(&format!("],\n  \"calls\": {},\n  \"sms\": {}\n}}\n", self.calls.len(), self.sms.len()));
        j
    }
}

/// File listing (`path<TAB>size<TAB>mtime`) ka before/after diff: (created, changed, deleted).
pub fn diff_listing(before: &str, after: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
    let parse = |t: &str| -> std::collections::BTreeMap<String, String> {
        t.lines().filter_map(|l| l.split_once('\t')).map(|(p, rest)| (p.to_string(), rest.to_string())).collect()
    };
    let (b, a) = (parse(before), parse(after));
    let created = a.keys().filter(|k| !b.contains_key(*k)).cloned().collect();
    let changed = a.iter().filter(|(k, v)| b.get(*k).is_some_and(|o| o != *v)).map(|(k, _)| k.clone()).collect();
    let deleted = b.keys().filter(|k| !a.contains_key(*k)).cloned().collect();
    (created, changed, deleted)
}

/// Phone me chalane wali listing script: user storage (asli path /data/media/0; /sdcard symlink hai
/// aur `find` use nahi follow karta) + /data/local/tmp. /data/data jaan-bujhkar nahi: wahan app
/// caches har second badalte hain, diff shor ban jaata. Format: path<TAB>size mtime.
pub const LISTING_SCRIPT: &str = "find /data/media/0 /data/local/tmp -xdev -type f -printf '%p\\t%s %T@\\n' 2>/dev/null";

/// Abhi ka unix time ms.
fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn count_lines(out: &Result<String, String>) -> u64 {
    out.as_ref().map(|s| s.lines().filter(|l| l.starts_with("Row:")).count() as u64).unwrap_or(0)
}

/// Phone me persona lagao, wapas padhkar verify karo, record likho. Jo nahi laga wo bhi record hota
/// hai (jhooth nahi): `decoy_applied` event me asli counts.
pub(crate) fn apply(rec: &Recorder, adb: &Adb, seed: u64) {
    use sarvadrishti_trace::V;
    // Android ke boot ke pehle ~90 s heavy hain; tab kaam chalane se ANR aata hai (focus jaisa hi).
    if let Some(up) = adb.sh("cat /proc/uptime").ok().and_then(|u| u.split_whitespace().next().and_then(|x| x.parse::<f64>().ok())) {
        if up < 150.0 {
            rec.event("decoy", "waiting_for_android_to_settle", &[("uptime_s", V::F(up))]);
            std::thread::sleep(std::time::Duration::from_secs_f64(150.0 - up));
        }
    }
    // Load average 1.5 se neeche aane tak ruko (max 5 min): busy phone par kuch mat daalo.
    for _ in 0..60 {
        let load = adb.sh("cat /proc/loadavg").ok().and_then(|l| l.split_whitespace().next().and_then(|x| x.parse::<f64>().ok())).unwrap_or(0.0);
        if load < 1.5 {
            break;
        }
        rec.event("decoy", "waiting_for_idle", &[("load", V::F(load))]);
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
    let p = generate(seed, now_ms(), "canary.invalid");
    // Pehle record (bait ka hisaab), phir phone me lagana.
    let tsv: String = p.needles().iter().map(|(i, v)| format!("{i}\t{v}\n")).collect();
    if let Err(e) = std::fs::write(rec.path("decoy.json"), p.to_json()).and_then(|_| std::fs::write(rec.path("decoy-needles.tsv"), tsv)) {
        rec.event("error", "decoy_record", &[("error", V::from(e.to_string()))]);
        return;
    }
    let span = rec.span("decoy.apply");
    if let Err(e) = adb.sh_stdin(&p.script()) {
        rec.event("error", "decoy_script", &[("error", V::from(e))]);
    }
    let sms = count_lines(&adb.sh("content query --uri content://sms --projection _id"));
    let calls = count_lines(&adb.sh("content query --uri content://call_log/calls --projection _id"));
    let names = count_lines(&adb.sh("content query --uri content://com.android.contacts/data --projection _id --where \"mimetype='vnd.android.cursor.item/name'\""));
    let files = p.files.iter().filter(|f| adb.sh(&format!("test -s '/sdcard/{}' && echo ok", f.path)).map(|o| o.trim() == "ok").unwrap_or(false)).count();
    rec.event("decoy", "decoy_applied", &[
        ("seed", V::U(seed)),
        ("sms_in_phone", V::U(sms)),
        ("sms_planned", V::U(p.sms.len() as u64)),
        ("calls_in_phone", V::U(calls)),
        ("calls_planned", V::U(p.calls.len() as u64)),
        ("contacts_in_phone", V::U(names)),
        ("contacts_planned", V::U(p.contacts.len() as u64)),
        ("files_in_phone", V::U(files as u64)),
        ("files_planned", V::U(p.files.len() as u64)),
    ]);
    // Baseline listing, taaki baad me file_diff kuch dikha sake.
    match adb.sh(LISTING_SCRIPT) {
        Ok(l) => {
            let _ = std::fs::write(rec.path("files-baseline.tsv"), l);
        }
        Err(e) => rec.event("error", "decoy_baseline", &[("error", V::from(e))]),
    }
    span.end();
}

/// Baseline ke baad bani/badli/hati files `files-changed.txt` me.
pub(crate) fn file_diff(rec: &Recorder, adb: &Adb) {
    use sarvadrishti_trace::V;
    // Span isliye ki `sarvadrishti focus --filediff` iska end dekh kar nateeja de sake.
    let span = rec.span("decoy.filediff");
    let Ok(before) = std::fs::read_to_string(rec.path("files-baseline.tsv")) else {
        rec.event("error", "filediff_no_baseline", &[("reason", V::from("run was started without --decoy"))]);
        return;
    };
    match adb.sh(LISTING_SCRIPT) {
        Ok(after) => {
            let (c, ch, d) = diff_listing(&before, &after);
            let mut t = format!("created {}, changed {}, deleted {}\n", c.len(), ch.len(), d.len());
            for (tag, v) in [("created", &c), ("changed", &ch), ("deleted", &d)] {
                for f in v.iter().take(5000) {
                    t.push_str(&format!("{tag}\t{f}\n"));
                }
            }
            match std::fs::write(rec.path("files-changed.txt"), t) {
                Ok(()) => {
                    rec.event("decoy", "filediff_done", &[("created", V::U(c.len() as u64)), ("changed", V::U(ch.len() as u64)), ("deleted", V::U(d.len() as u64))]);
                    span.end();
                }
                Err(e) => rec.event("error", "filediff_write", &[("error", V::from(e.to_string()))]),
            }
        }
        Err(e) => rec.event("error", "filediff", &[("error", V::from(e))]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    #[test]
    fn same_seed_same_persona_different_seed_different() {
        let a = generate(7, NOW, "canary.invalid");
        assert_eq!(a, generate(7, NOW, "canary.invalid"));
        assert_ne!(a.files[0].canary, generate(8, NOW, "canary.invalid").files[0].canary);
    }

    #[test]
    fn every_generated_value_is_shell_safe() {
        for seed in 1..40 {
            let p = generate(seed, NOW, "canary.invalid");
            for c in &p.contacts {
                assert!(safe_text(&c.name) && safe_text(&c.number), "{c:?}");
            }
            for m in &p.sms {
                assert!(safe_text(&m.body), "{m:?}");
            }
            // Heredoc ke andar terminator kabhi content me na aaye.
            assert!(p.files.iter().all(|f| !f.content.contains("SARVADRISHTI_EOF")));
        }
    }

    #[test]
    fn numbers_are_fictional_and_dates_are_in_the_past_60_days() {
        let p = generate(3, NOW, "canary.invalid");
        assert!(p.contacts.iter().all(|c| c.number.starts_with("+1555010")));
        assert!(p.calls.iter().all(|c| c.date_ms <= NOW && NOW - c.date_ms < 60 * 86_400_000));
        assert_eq!(p.contacts.len(), 6);
        assert_eq!(p.files.len(), 9);
    }

    #[test]
    fn canaries_are_unique_and_present_in_their_files() {
        let p = generate(11, NOW, "canary.invalid");
        let set: BTreeSet<&String> = p.files.iter().map(|f| &f.canary).collect();
        assert_eq!(set.len(), p.files.len(), "har bait ka apna canary");
        // Poora canary (case-sensitive) file me hona zaroori hai, warna detector use pakad nahi sakta.
        assert!(p.files.iter().all(|f| f.content.contains(&f.canary)), "{:?}", p.files.iter().filter(|f| !f.content.contains(&f.canary)).map(|f| &f.path).collect::<Vec<_>>());
    }

    #[test]
    fn script_and_json_describe_the_same_persona() {
        let p = generate(5, NOW, "canary.invalid");
        let s = p.script();
        assert!(s.contains("content://call_log/calls") && s.contains("raw_contacts"));
        assert!(!s.contains("content://sms"), "provider se SMS chupchaap drop hote hain");
        assert_eq!(s.matches("INSERT INTO sms(").count(), 6);
        assert!(s.starts_with("c() { nice -n 19 content"), "har content call low priority par");
        assert!(!s.contains("\ncontent insert"), "seedha content insert nahi, sirf c() se");
        assert!(s.contains("/sdcard/Download/passwords.txt"));
        let j = p.to_json();
        assert!(j.contains("\"decoy\": true") && j.contains(&p.files[0].canary));
    }

    #[test]
    fn diff_reports_created_changed_deleted() {
        let before = "/a\t1 1.0\n/b\t2 2.0\n/c\t3 3.0\n";
        let after = "/a\t1 1.0\n/b\t9 2.0\n/d\t4 4.0\n";
        let (c, ch, d) = diff_listing(before, after);
        assert_eq!((c, ch, d), (vec!["/d".to_string()], vec!["/b".to_string()], vec!["/c".to_string()]));
    }
}
