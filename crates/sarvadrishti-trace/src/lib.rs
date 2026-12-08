//! sarvadrishti recording layer: har run ka apna folder, `events.jsonl` (JSON Lines), spans with
//! file/line/duration/status, touches (I/O), counters — aur wahi lines live channel par.
//!
//! Contract:
//! - `Recorder::create(root, level)` -> `root/<run-id>/events.jsonl` banata hai.
//! - Har event line me `run` (trace id), `seq`, `t_ms` (run start se), `wall_ms`, `kind`, `name`,
//!   `file`, `line`, `thread` aur caller ke fields. Secret-jaisi keys `***` ho jaati hain.
//! - Subscribers (live channel) ko pehle file ka replay, phir har nayi line milti hai. Slow
//!   subscriber VM ko kabhi block nahi karta: uski queue bhar jaaye to woh hata diya jaata hai.

pub mod channel;
pub mod json;
pub mod live;
pub mod runid;
pub mod settings;

use json::{escape_into, is_secret_key, value_into};
pub use json::V;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Recording detail level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Hamesha: steps, touches, per-second counters, milestones.
    Normal,
    /// Debug runs: har VM exit bhi (bahut bada).
    Trace,
}

/// Ek live subscriber ki queue ki capacity (lines). Bhar gayi = subscriber hata diya.
pub const SUBSCRIBER_QUEUE: usize = 65_536;

struct Sink {
    file: BufWriter<File>,
    subs: Vec<SyncSender<Arc<str>>>,
    dropped_subs: u64,
}

struct Inner {
    run_id: String,
    dir: PathBuf,
    level: Level,
    t0: Instant,
    seq: AtomicU64,
    step: AtomicU64,
    depth: AtomicU32,
    sink: Mutex<Sink>,
}

/// Cheap-to-clone handle; sab threads ek hi run me likhte hain.
#[derive(Clone)]
pub struct Recorder {
    inner: Arc<Inner>,
}

impl Recorder {
    /// `root/<run-id>/` banao aur `events.jsonl` kholo. Folder pehle se ho to error (overwrite nahi).
    pub fn create(root: &Path, level: Level) -> std::io::Result<Recorder> {
        Self::create_with_id(root, &runid::new_run_id(), level)
    }

    pub fn create_with_id(root: &Path, run_id: &str, level: Level) -> std::io::Result<Recorder> {
        std::fs::create_dir_all(root)?;
        let dir = root.join(run_id);
        std::fs::create_dir(&dir)?;
        let file = File::create(dir.join("events.jsonl"))?;
        Ok(Recorder {
            inner: Arc::new(Inner {
                run_id: run_id.to_string(),
                dir,
                level,
                t0: Instant::now(),
                seq: AtomicU64::new(0),
                step: AtomicU64::new(0),
                depth: AtomicU32::new(0),
                sink: Mutex::new(Sink { file: BufWriter::new(file), subs: Vec::new(), dropped_subs: 0 }),
            }),
        })
    }

    pub fn run_id(&self) -> &str {
        &self.inner.run_id
    }
    pub fn dir(&self) -> &Path {
        &self.inner.dir
    }
    pub fn level(&self) -> Level {
        self.inner.level
    }
    /// Run folder ke andar ek file ka path.
    pub fn path(&self, name: &str) -> PathBuf {
        self.inner.dir.join(name)
    }
    pub fn elapsed_ms(&self) -> u64 {
        self.inner.t0.elapsed().as_millis() as u64
    }

    /// Ek event line likho (caller ki file/line ke saath).
    #[track_caller]
    pub fn event(&self, kind: &str, name: &str, fields: &[(&str, V)]) {
        let loc = Location::caller();
        self.emit(kind, name, loc.file(), loc.line(), fields);
    }

    /// Bahar ke resource ka read/write/call (file, socket, adb, ...).
    #[track_caller]
    pub fn touch(&self, resource: &str, target: &str, op: &str, bytes: u64) {
        let loc = Location::caller();
        self.emit(
            "touch",
            resource,
            loc.file(),
            loc.line(),
            &[("target", V::from(target)), ("op", V::from(op)), ("bytes", V::U(bytes))],
        );
    }

    /// Step shuru; `Span` drop hone par duration + ok/error ke saath `span_end` likhta hai.
    #[track_caller]
    pub fn span(&self, name: &str) -> Span {
        let loc = Location::caller();
        let step = self.inner.step.fetch_add(1, Ordering::Relaxed) + 1;
        let depth = self.inner.depth.fetch_add(1, Ordering::Relaxed);
        self.emit(
            "span_start",
            name,
            loc.file(),
            loc.line(),
            &[("step", V::U(step)), ("depth", V::U(depth as u64))],
        );
        Span {
            rec: self.clone(),
            name: name.to_string(),
            file: loc.file(),
            line: loc.line(),
            step,
            start: Instant::now(),
            error: None,
            finished: false,
            fields: Vec::new(),
        }
    }

    /// Crash handler jaisi jagah ke liye: lock na mile to event chhod do (deadlock kabhi nahi).
    #[track_caller]
    pub fn try_event(&self, kind: &str, name: &str, fields: &[(&str, V)]) -> bool {
        let loc = Location::caller();
        let line = self.render(kind, name, loc.file(), loc.line(), fields);
        match self.inner.sink.try_lock() {
            Ok(mut sink) => {
                let _ = sink.file.write_all(line.as_bytes()).and_then(|_| sink.file.write_all(b"\n"));
                let _ = sink.file.flush();
                true
            }
            Err(_) => false,
        }
    }

    fn emit(&self, kind: &str, name: &str, file: &str, line: u32, fields: &[(&str, V)]) {
        let s = self.render(kind, name, file, line, fields);
        self.write_line(s);
    }

    fn render(&self, kind: &str, name: &str, file: &str, line: u32, fields: &[(&str, V)]) -> String {
        let seq = self.inner.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let mut s = String::with_capacity(160);
        s.push_str("{\"run\":");
        escape_into(&mut s, &self.inner.run_id);
        s.push_str(&format!(",\"seq\":{seq},\"t_ms\":{},\"wall_ms\":{},\"kind\":", self.elapsed_ms(), runid::unix_ms()));
        escape_into(&mut s, kind);
        s.push_str(",\"name\":");
        escape_into(&mut s, name);
        s.push_str(",\"file\":");
        escape_into(&mut s, &file.replace('\\', "/"));
        s.push_str(&format!(",\"line\":{line},\"thread\":"));
        escape_into(&mut s, std::thread::current().name().unwrap_or("?"));
        for (k, v) in fields {
            // Reserved keys ko caller overwrite na kare: prefix laga do.
            let key = if matches!(*k, "run" | "seq" | "t_ms" | "wall_ms" | "kind" | "name" | "file" | "line" | "thread") {
                format!("f_{k}")
            } else {
                k.to_string()
            };
            s.push(',');
            escape_into(&mut s, &key);
            s.push(':');
            if is_secret_key(k) {
                s.push_str("\"***\"");
            } else {
                value_into(&mut s, v);
            }
        }
        s.push('}');
        s
    }

    fn write_line(&self, line: String) {
        let line: Arc<str> = Arc::from(line);
        let Ok(mut sink) = self.inner.sink.lock() else { return };
        // File write fail ho to stderr par batao — chupchaap nahi (recording hi product hai).
        if let Err(e) = sink.file.write_all(line.as_bytes()).and_then(|_| sink.file.write_all(b"\n")) {
            eprintln!("sarvadrishti-trace: events.jsonl write failed: {e}");
        }
        let mut dropped = 0;
        sink.subs.retain(|tx| match tx.try_send(line.clone()) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                dropped += 1;
                false
            }
            Err(TrySendError::Disconnected(_)) => false,
        });
        sink.dropped_subs += dropped;
    }

    /// Buffered lines disk par.
    pub fn flush(&self) {
        if let Ok(mut sink) = self.inner.sink.lock() {
            let _ = sink.file.flush();
        }
    }

    /// Live subscriber: ab tak ki saari lines (replay) + aage ki lines ka receiver. Dono ek
    /// lock ke andar, isliye koi line na chhooti hai na do baar aati hai.
    pub fn subscribe(&self) -> std::io::Result<(String, Receiver<Arc<str>>)> {
        let mut sink = self.inner.sink.lock().map_err(|_| std::io::Error::other("recorder lock poisoned"))?;
        sink.file.flush()?;
        let mut replay = String::new();
        File::open(self.inner.dir.join("events.jsonl"))?.read_to_string(&mut replay)?;
        let (tx, rx) = sync_channel(SUBSCRIBER_QUEUE);
        sink.subs.push(tx);
        Ok((replay, rx))
    }

    /// Kitne slow subscribers queue bharne par hataye gaye.
    pub fn dropped_subscribers(&self) -> u64 {
        self.inner.sink.lock().map(|s| s.dropped_subs).unwrap_or(0)
    }
}

/// Ek step. Status sach batata hai: `end()` = `ok`, `fail()` = `error`, aur bina dono ke drop
/// (jaise `?` early return ya panic) = `abandoned` — kabhi jhootha `ok` nahi.
pub struct Span {
    rec: Recorder,
    name: String,
    file: &'static str,
    line: u32,
    step: u64,
    start: Instant,
    error: Option<String>,
    finished: bool,
    fields: Vec<(String, V)>,
}

impl Span {
    /// Step safal poora hua.
    pub fn end(mut self) {
        self.finished = true;
    }
    /// Step ka result/output field (span_end me jaata hai).
    pub fn set(&mut self, key: &str, v: impl Into<V>) {
        self.fields.push((key.to_string(), v.into()));
    }
    /// Step fail hua: message span_end me `status: error` ke saath.
    pub fn fail(&mut self, msg: impl Into<String>) {
        self.error = Some(msg.into());
    }
    /// `Result` ko span me record karke aage pass karo.
    pub fn check<T, E: std::fmt::Display>(&mut self, r: Result<T, E>) -> Result<T, E> {
        if let Err(e) = &r {
            self.fail(e.to_string());
        }
        r
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        self.rec.inner.depth.fetch_sub(1, Ordering::Relaxed);
        let mut f: Vec<(&str, V)> = vec![
            ("step", V::U(self.step)),
            ("duration_us", V::U(self.start.elapsed().as_micros() as u64)),
            (
                "status",
                V::from(match (&self.error, self.finished) {
                    (Some(_), _) => "error",
                    (None, true) => "ok",
                    (None, false) => "abandoned",
                }),
            ),
        ];
        if let Some(e) = &self.error {
            f.push(("error", V::from(e.as_str())));
        }
        for (k, v) in &self.fields {
            f.push((k.as_str(), v.clone()));
        }
        self.rec.emit("span_end", &self.name, self.file, self.line, &f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("sarvadrishti-trace-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    fn lines(rec: &Recorder) -> Vec<String> {
        rec.flush();
        std::fs::read_to_string(rec.path("events.jsonl")).unwrap().lines().map(String::from).collect()
    }

    #[test]
    fn span_records_location_duration_status_and_trace_id() {
        let root = tmp_root("span");
        let rec = Recorder::create_with_id(&root, "RUN1", Level::Normal).unwrap();
        {
            let mut s = rec.span("boot.load_kernel");
            s.set("bytes", 42u64);
            s.end();
        }
        {
            let mut s = rec.span("boot.bad");
            let _ = s.check(Err::<(), _>("disk missing"));
        }
        {
            // `?` jaisa early exit: end() nahi hua.
            let _s = rec.span("boot.early_return");
        }
        let l = lines(&rec);
        assert_eq!(l.len(), 6);
        assert!(l[5].contains(r#""status":"abandoned""#), "{}", l[5]);
        assert!(l[0].starts_with(r#"{"run":"RUN1","seq":1,"#), "{}", l[0]);
        assert!(l[0].contains(r#""kind":"span_start","name":"boot.load_kernel""#));
        assert!(l[0].contains("sarvadrishti-trace/src/lib.rs"), "{}", l[0]);
        assert!(l[1].contains(r#""kind":"span_end""#) && l[1].contains(r#""status":"ok""#) && l[1].contains(r#""bytes":42"#));
        assert!(l[1].contains("\"duration_us\":"));
        assert!(l[3].contains(r#""status":"error","error":"disk missing""#), "{}", l[3]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn secrets_are_redacted_and_reserved_keys_cannot_be_overwritten() {
        let root = tmp_root("secret");
        let rec = Recorder::create_with_id(&root, "RUN2", Level::Normal).unwrap();
        rec.event("log", "adb", &[("auth_token", V::from("abc123")), ("run", V::from("fake"))]);
        let l = lines(&rec);
        assert!(l[0].contains(r#""auth_token":"***""#) && !l[0].contains("abc123"), "{}", l[0]);
        assert!(l[0].starts_with(r#"{"run":"RUN2""#) && l[0].contains(r#""f_run":"fake""#));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn subscriber_gets_replay_then_live_lines_exactly_once() {
        let root = tmp_root("sub");
        let rec = Recorder::create_with_id(&root, "RUN3", Level::Normal).unwrap();
        rec.event("log", "before", &[]);
        let (replay, rx) = rec.subscribe().unwrap();
        rec.event("log", "after", &[]);
        assert_eq!(replay.lines().count(), 1);
        assert!(replay.contains("\"before\""));
        let live = rx.try_recv().unwrap();
        assert!(live.contains("\"after\"") && rx.try_recv().is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn existing_run_folder_is_never_overwritten() {
        let root = tmp_root("dup");
        let _a = Recorder::create_with_id(&root, "SAME", Level::Normal).unwrap();
        assert!(Recorder::create_with_id(&root, "SAME", Level::Normal).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
