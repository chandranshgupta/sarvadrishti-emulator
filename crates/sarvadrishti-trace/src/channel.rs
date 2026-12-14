//! Live channel: run folder me ek AF_UNIX socket (`live.sock`). Koi network port nahi khulta;
//! Windows 10 1803+ par Winsock AF_UNIX (raw FFI, zero deps), Linux/macOS par std ka UnixListener —
//! ek hi protocol har OS par.
//!
//! Protocol (UTF-8 lines, `\n`):
//! - Server -> client: `events.jsonl` ka replay, ek `replay_end` marker line, phir har nayi event line (live).
//! - Client -> server: commands `ping` | `dump`. Max 256 bytes per line; lambi line ya unknown
//!   command par connection band (boundary validation). Har command ek `command` event banata hai,
//!   jo sab clients ko dikhta hai.

use crate::{Recorder, V};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

/// Client se aaya hua validated command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Ping,
    /// Abhi RAM dump + strings lo.
    Dump,
    /// App Focus: is package par kendrit karo (naam runtime phir se validate karta hai).
    Focus(String),
    /// APK install karke uspar focus.
    FocusApk(String),
    Unfocus,
    /// Focused app ke process ki memory dump.
    FocusDump,
    /// Phone ki files ka baseline se diff (created/changed/deleted) -> `files-changed.txt`.
    FileDiff,
}

impl Command {
    /// Event name (argument ke bina).
    pub fn name(&self) -> &'static str {
        match self {
            Command::Ping => "ping",
            Command::Dump => "dump",
            Command::Focus(_) => "focus",
            Command::FocusApk(_) => "focus-apk",
            Command::Unfocus => "unfocus",
            Command::FocusDump => "focus-dump",
            Command::FileDiff => "filediff",
        }
    }
}

pub const MAX_COMMAND_LINE: usize = 256;

pub fn parse_command(line: &str) -> Option<Command> {
    let t = line.trim();
    if t.chars().any(|c| c.is_control()) {
        return None;
    }
    let (verb, arg) = match t.split_once(' ') {
        Some((v, a)) => (v, a.trim()),
        None => (t, ""),
    };
    // Package: sirf [A-Za-z0-9._] (shell tak jaata hai). APK path: koi control char nahi, .apk.
    let pkg_ok = |a: &str| !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_');
    match (verb, arg) {
        ("ping", "") => Some(Command::Ping),
        ("dump", "") => Some(Command::Dump),
        ("unfocus", "") => Some(Command::Unfocus),
        ("focus-dump", "") => Some(Command::FocusDump),
        ("filediff", "") => Some(Command::FileDiff),
        ("focus", a) if pkg_ok(a) => Some(Command::Focus(a.to_string())),
        ("focus-apk", a) if a.to_ascii_lowercase().ends_with(".apk") => Some(Command::FocusApk(a.to_string())),
        _ => None,
    }
}

#[cfg(windows)]
mod sys {
    use std::io;
    use std::path::Path;

    pub type Raw = usize;
    const INVALID: Raw = !0;
    const AF_UNIX: i32 = 1;
    const SOCK_STREAM: i32 = 1;
    const SD_BOTH: i32 = 2;
    /// `sockaddr_un`: u16 family + 108-byte path.
    pub const PATH_MAX: usize = 108;

    #[link(name = "ws2_32")]
    extern "system" {
        fn WSAStartup(ver: u16, data: *mut u8) -> i32;
        fn WSAGetLastError() -> i32;
        fn socket(af: i32, ty: i32, proto: i32) -> Raw;
        fn bind(s: Raw, name: *const u8, len: i32) -> i32;
        fn connect(s: Raw, name: *const u8, len: i32) -> i32;
        fn listen(s: Raw, backlog: i32) -> i32;
        fn accept(s: Raw, addr: *mut u8, len: *mut i32) -> Raw;
        fn recv(s: Raw, buf: *mut u8, len: i32, flags: i32) -> i32;
        fn send(s: Raw, buf: *const u8, len: i32, flags: i32) -> i32;
        fn shutdown(s: Raw, how: i32) -> i32;
        fn closesocket(s: Raw) -> i32;
    }

    fn last_err(what: &str) -> io::Error {
        let code = unsafe { WSAGetLastError() };
        io::Error::other(format!("{what}: winsock error {code}"))
    }

    fn init() -> io::Result<()> {
        static ONCE: std::sync::Once = std::sync::Once::new();
        static mut RC: i32 = 0;
        ONCE.call_once(|| {
            // WSADATA x64 par 408 bytes; hum sirf return code dekhte hain.
            let mut data = [0u8; 512];
            unsafe { RC = WSAStartup(0x0202, data.as_mut_ptr()) };
        });
        let rc = unsafe { RC };
        if rc != 0 {
            return Err(io::Error::other(format!("WSAStartup failed: {rc}")));
        }
        Ok(())
    }

    fn addr(path: &Path) -> io::Result<([u8; 2 + PATH_MAX], i32)> {
        let p = path.to_str().ok_or_else(|| io::Error::other("socket path is not UTF-8"))?;
        if p.len() >= PATH_MAX {
            return Err(io::Error::other(format!("socket path too long ({} >= {PATH_MAX} bytes): {p}", p.len())));
        }
        let mut a = [0u8; 2 + PATH_MAX];
        a[..2].copy_from_slice(&(AF_UNIX as u16).to_le_bytes());
        a[2..2 + p.len()].copy_from_slice(p.as_bytes());
        Ok((a, (2 + p.len() + 1) as i32))
    }

    pub struct Sock(pub Raw);

    impl Sock {
        fn new() -> io::Result<Sock> {
            init()?;
            let s = unsafe { socket(AF_UNIX, SOCK_STREAM, 0) };
            if s == INVALID {
                return Err(last_err("socket(AF_UNIX)"));
            }
            Ok(Sock(s))
        }
        pub fn listen(path: &Path) -> io::Result<Sock> {
            let (a, len) = addr(path)?;
            let s = Sock::new()?;
            if unsafe { bind(s.0, a.as_ptr(), len) } != 0 {
                return Err(last_err("bind"));
            }
            if unsafe { listen(s.0, 8) } != 0 {
                return Err(last_err("listen"));
            }
            Ok(s)
        }
        pub fn connect(path: &Path) -> io::Result<Sock> {
            let (a, len) = addr(path)?;
            let s = Sock::new()?;
            if unsafe { connect(s.0, a.as_ptr(), len) } != 0 {
                return Err(last_err("connect"));
            }
            Ok(s)
        }
        pub fn accept(&self) -> io::Result<Sock> {
            let c = unsafe { accept(self.0, std::ptr::null_mut(), std::ptr::null_mut()) };
            if c == INVALID {
                return Err(last_err("accept"));
            }
            Ok(Sock(c))
        }
        pub fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
            let n = unsafe { recv(self.0, buf.as_mut_ptr(), buf.len().min(i32::MAX as usize) as i32, 0) };
            if n < 0 {
                return Err(last_err("recv"));
            }
            Ok(n as usize)
        }
        pub fn send(&self, buf: &[u8]) -> io::Result<usize> {
            let n = unsafe { send(self.0, buf.as_ptr(), buf.len().min(i32::MAX as usize) as i32, 0) };
            if n < 0 {
                return Err(last_err("send"));
            }
            Ok(n as usize)
        }
        /// Doosre thread ka blocked recv/accept jagao.
        pub fn shutdown(&self) {
            unsafe { shutdown(self.0, SD_BOTH) };
        }
    }

    impl Drop for Sock {
        fn drop(&mut self) {
            unsafe { closesocket(self.0) };
        }
    }

    /// Listening socket ka blocked `accept` todne ke liye: handle band karo.
    pub fn close_listener(s: &Sock) {
        unsafe { closesocket(s.0) };
    }
}

#[cfg(unix)]
mod sys {
    use std::io::{self, Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;

    pub enum Sock {
        L(UnixListener),
        S(UnixStream),
    }

    impl Sock {
        pub fn listen(path: &Path) -> io::Result<Sock> {
            Ok(Sock::L(UnixListener::bind(path)?))
        }
        pub fn connect(path: &Path) -> io::Result<Sock> {
            Ok(Sock::S(UnixStream::connect(path)?))
        }
        pub fn accept(&self) -> io::Result<Sock> {
            match self {
                Sock::L(l) => Ok(Sock::S(l.accept()?.0)),
                Sock::S(_) => Err(io::Error::other("not a listener")),
            }
        }
        pub fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
            match self {
                Sock::S(s) => (&*s).read(buf),
                Sock::L(_) => Err(io::Error::other("listener")),
            }
        }
        pub fn send(&self, buf: &[u8]) -> io::Result<usize> {
            match self {
                Sock::S(s) => (&*s).write(buf),
                Sock::L(_) => Err(io::Error::other("listener")),
            }
        }
        pub fn shutdown(&self) {
            if let Sock::S(s) = self {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
        }
    }

    pub fn close_listener(s: &Sock) {
        // Unix par accept todne ke liye khud se ek dummy connect kaafi hai; caller karta hai.
        let _ = s;
    }
}

/// Connected stream (server ya client side), thread-shareable.
#[derive(Clone)]
pub struct Stream(Arc<sys::Sock>);

impl Stream {
    pub fn write_all_bytes(&self, mut buf: &[u8]) -> io::Result<()> {
        while !buf.is_empty() {
            let n = self.0.send(buf)?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "socket closed"));
            }
            buf = &buf[n..];
        }
        Ok(())
    }
    pub fn shutdown(&self) {
        self.0.shutdown();
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.recv(buf)
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.send(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Bounded line reader: `max` se lambi line = error (attacker memory nahi bhar sakta).
pub struct LineReader {
    s: Stream,
    buf: Vec<u8>,
    max: usize,
}

impl LineReader {
    pub fn new(s: Stream, max: usize) -> Self {
        LineReader { s, buf: Vec::new(), max }
    }
    /// `Ok(None)` = peer ne band kiya.
    pub fn next_line(&mut self) -> io::Result<Option<String>> {
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=pos).collect();
                let text = String::from_utf8(line[..line.len() - 1].to_vec())
                    .map_err(|_| io::Error::other("line is not UTF-8"))?;
                return Ok(Some(text.trim_end_matches('\r').to_string()));
            }
            if self.buf.len() > self.max {
                return Err(io::Error::other(format!("line longer than {} bytes", self.max)));
            }
            let mut chunk = [0u8; 4096];
            let n = self.s.read(&mut chunk)?;
            if n == 0 {
                return Ok(None);
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }
}

/// Client side (Control Center, `sarvadrishti watch`, tests).
pub struct Client {
    stream: Stream,
    lines: LineReader,
}

impl Client {
    pub fn connect(path: &Path) -> io::Result<Client> {
        let stream = Stream(Arc::new(sys::Sock::connect(path)?));
        // Event lines lambi ho sakti hain (serial, strings) — client side 1 MiB tak.
        Ok(Client { lines: LineReader::new(stream.clone(), 1 << 20), stream })
    }
    pub fn send_line(&self, line: &str) -> io::Result<()> {
        self.stream.write_all_bytes(format!("{line}\n").as_bytes())
    }
    pub fn read_line(&mut self) -> io::Result<Option<String>> {
        self.lines.next_line()
    }
}

/// Run ka live server. `shutdown()` par socket file bhi hat jaati hai.
pub struct LiveServer {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    listener: Arc<sys::Sock>,
    clients: Arc<Mutex<Vec<Stream>>>,
    accept_thread: Option<std::thread::JoinHandle<()>>,
}

impl LiveServer {
    /// `rec.dir()/live.sock` par listen karo. Commands `cmds` par aate hain.
    pub fn start(rec: &Recorder, cmds: Sender<Command>) -> io::Result<LiveServer> {
        let path = rec.path("live.sock");
        // Socket par peer auth nahi hai: run folder sirf owner aur SYSTEM ke liye.
        if let Some(dir) = path.parent() {
            if let Err(e) = restrict_to_owner(dir) {
                rec.event("channel", "acl_failed", &[("error", V::from(e))]);
            }
        }
        let _ = std::fs::remove_file(&path);
        let listener = Arc::new(sys::Sock::listen(&path)?);
        let stop = Arc::new(AtomicBool::new(false));
        let clients: Arc<Mutex<Vec<Stream>>> = Arc::new(Mutex::new(Vec::new()));
        let (l2, s2, c2, r2) = (listener.clone(), stop.clone(), clients.clone(), rec.clone());
        let accept_thread = std::thread::Builder::new()
            .name("live-accept".into())
            .spawn(move || accept_loop(l2, s2, c2, r2, cmds))?;
        rec.event("channel", "listen", &[("path", V::from(path.display().to_string()))]);
        Ok(LiveServer { path, stop, listener, clients, accept_thread: Some(accept_thread) })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        sys::close_listener(&self.listener);
        // Unix: blocked accept ko jagane ke liye ek connect.
        #[cfg(unix)]
        let _ = sys::Sock::connect(&self.path);
        if let Ok(cs) = self.clients.lock() {
            for c in cs.iter() {
                c.shutdown();
            }
        }
        if let Some(t) = self.accept_thread.take() {
            let _ = t.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Inherited permissions hatao; full access sirf OWNER RIGHTS (S-1-3-4) aur SYSTEM (S-1-5-18).
#[cfg(windows)]
fn restrict_to_owner(dir: &std::path::Path) -> Result<(), String> {
    let root = std::env::var_os("SystemRoot").ok_or("SystemRoot is not set")?;
    let out = std::process::Command::new(std::path::Path::new(&root).join("System32").join("icacls.exe"))
        .arg(dir)
        .args(["/inheritance:r", "/grant:r", "*S-1-3-4:(OI)(CI)F", "*S-1-5-18:(OI)(CI)F"])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("icacls exit {:?}", out.status.code()))
    }
}

#[cfg(not(windows))]
fn restrict_to_owner(_dir: &std::path::Path) -> Result<(), String> {
    Ok(())
}

fn accept_loop(
    listener: Arc<sys::Sock>,
    stop: Arc<AtomicBool>,
    clients: Arc<Mutex<Vec<Stream>>>,
    rec: Recorder,
    cmds: Sender<Command>,
) {
    let mut next_id = 0u64;
    while !stop.load(Ordering::SeqCst) {
        let sock = match listener.accept() {
            Ok(s) => s,
            Err(e) => {
                if !stop.load(Ordering::SeqCst) {
                    rec.event("channel", "accept_error", &[("error", V::from(e.to_string()))]);
                }
                break;
            }
        };
        if stop.load(Ordering::SeqCst) {
            break;
        }
        next_id += 1;
        let id = next_id;
        let stream = Stream(Arc::new(sock));
        if let Ok(mut cs) = clients.lock() {
            cs.push(stream.clone());
        }
        rec.event("channel", "client_connected", &[("client", V::U(id))]);
        // Writer: replay + live lines.
        let (w, r) = (stream.clone(), rec.clone());
        let _ = std::thread::Builder::new().name(format!("live-w{id}")).spawn(move || {
            let Ok((replay, rx)) = r.subscribe() else { return };
            // Replay ke baad ek marker: clients jaan lein ki yahan se live events shuru hain
            // (file me nahi likha jaata — sirf is connection ke liye).
            let marker = b"{\"kind\":\"channel\",\"name\":\"replay_end\"}
";
            if w.write_all_bytes(replay.as_bytes()).is_err() || w.write_all_bytes(marker).is_err() {
                return;
            }
            while let Ok(line) = rx.recv() {
                let mut b = Vec::with_capacity(line.len() + 1);
                b.extend_from_slice(line.as_bytes());
                b.push(b'\n');
                if w.write_all_bytes(&b).is_err() {
                    break;
                }
            }
        });
        // Reader: commands, bounded + validated.
        let (rd, r, tx) = (stream, rec.clone(), cmds.clone());
        let _ = std::thread::Builder::new().name(format!("live-r{id}")).spawn(move || {
            let mut lines = LineReader::new(rd.clone(), MAX_COMMAND_LINE);
            loop {
                match lines.next_line() {
                    Ok(Some(l)) => match parse_command(&l) {
                        Some(c) => {
                            let arg = match &c {
                                Command::Focus(a) | Command::FocusApk(a) => a.clone(),
                                _ => String::new(),
                            };
                            r.event("command", c.name(), &[("client", V::U(id)), ("arg", V::from(arg))]);
                            if tx.send(c).is_err() {
                                break;
                            }
                        }
                        None => {
                            r.event("channel", "rejected_command", &[("client", V::U(id)), ("bytes", V::U(l.len() as u64))]);
                            rd.shutdown();
                            break;
                        }
                    },
                    Ok(None) => break,
                    Err(e) => {
                        r.event("channel", "client_error", &[("client", V::U(id)), ("error", V::from(e.to_string()))]);
                        rd.shutdown();
                        break;
                    }
                }
            }
            r.event("channel", "client_disconnected", &[("client", V::U(id))]);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Level;
    use std::time::{Duration, Instant};

    fn read_until(c: &mut Client, needle: &str) -> Vec<String> {
        let mut got = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match c.read_line() {
                Ok(Some(l)) => {
                    let hit = l.contains(needle);
                    got.push(l);
                    if hit {
                        return got;
                    }
                }
                _ => break,
            }
        }
        panic!("never saw {needle}; got {got:?}");
    }

    #[test]
    fn commands_are_validated() {
        assert_eq!(parse_command("dump\r"), Some(Command::Dump));
        assert_eq!(parse_command(" ping "), Some(Command::Ping));
        assert_eq!(parse_command("rm -rf /"), None);
        assert_eq!(parse_command("focus com.nekki.shadowfight"), Some(Command::Focus("com.nekki.shadowfight".into())));
        assert_eq!(parse_command("focus com.x;reboot"), None);
        assert_eq!(parse_command("focus"), None);
        assert_eq!(parse_command("focus-apk E:/a b/x.APK"), Some(Command::FocusApk("E:/a b/x.APK".into())));
        assert_eq!(parse_command("focus-apk C:/x.exe"), None);
        assert_eq!(parse_command("unfocus"), Some(Command::Unfocus));
        assert_eq!(parse_command("dump now"), None);
    }

    #[test]
    fn client_gets_replay_live_events_and_can_send_commands() {
        // Chhota root: AF_UNIX path 108 bytes se kam rehna chahiye.
        let root = std::env::temp_dir().join(format!("xt{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let rec = Recorder::create_with_id(&root, "R", Level::Normal).unwrap();
        rec.event("log", "early", &[]);
        let (tx, rx) = std::sync::mpsc::channel();
        let srv = LiveServer::start(&rec, tx).unwrap();
        let mut c = Client::connect(srv.path()).unwrap();
        let replay = read_until(&mut c, "\"early\"");
        assert!(replay.iter().any(|l| l.contains("\"early\"")));
        // Replay ke baad marker, phir live events.
        read_until(&mut c, "replay_end");
        rec.event("log", "late", &[]);
        read_until(&mut c, "\"late\"");
        c.send_line("dump").unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), Command::Dump);
        // Control Center in dono par nirbhar hai: command event me `arg`, aur replay_end marker.
        let cmd_line = read_until(&mut c, "\"kind\":\"command\",\"name\":\"dump\"");
        assert!(cmd_line.last().unwrap().contains("\"arg\":\"\""), "command events carry `arg`");
        // Unknown command: server connection band karta hai, command nahi bhejta.
        c.send_line("format c:").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(500)).is_err());
        // Connection band: aage koi line nahi, aur rejection event file me hai.
        while let Ok(Some(_)) = c.read_line() {}
        rec.flush();
        let file = std::fs::read_to_string(rec.path("events.jsonl")).unwrap();
        assert!(file.contains("rejected_command"), "{file}");
        srv.shutdown();
        // Reparse point: exists() follow karta hai, isliye symlink_metadata se check.
        assert!(std::fs::symlink_metadata(root.join("R").join("live.sock")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
