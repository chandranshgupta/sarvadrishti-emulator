//! User-mode NAT (slirp/passt jaisa): guest ke TCP/UDP flows host sockets par relay.
//!
//! - **TCP**: guest ka connection sarvadrishti me terminate hota hai. Host `TcpStream` background
//!   thread me connect hota hai (vCPU kabhi block nahi). Connect ke baad SYN-ACK (MSS 1460),
//!   phir dono taraf data relay: guest ka advertised window respect, in-order segments only
//!   (out-of-order = duplicate ACK, guest retransmit karta hai), FIN/RST dono taraf.
//!   virtio-net RX lossless hai, isliye guest ki taraf retransmission ki zaroorat nahi.
//! - **UDP**: har `(guest port, dst)` ke liye ek connected host `UdpSocket`, 60 s idle expiry.
//! - **DNS** (`10.0.2.3:53`): host OS resolver (`getaddrinfo`) se, alag thread me.
//!   A records answer; AAAA/others = NOERROR khali (guest IPv4-only).
//! - **Security**: host loopback (`127.0.0.0/8`) aur `10.0.2.2` (gateway) par guest-initiated
//!   flows kabhi relay nahi hote (RST) — guest host ke local services tak nahi pahunch sakta.

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

pub const MSS: usize = 1460;
const TO_HOST_CAP: usize = 256 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const UDP_IDLE: Duration = Duration::from_secs(60);
const TCP_IDLE: Duration = Duration::from_secs(600);

const FIN: u8 = 0x01;
const SYN: u8 = 0x02;
const RST: u8 = 0x04;
const PSH: u8 = 0x08;
const ACK: u8 = 0x10;

/// Guest ke liye ek outgoing frame banane wala builder (net_host se inject hota hai).
pub trait FrameSink {
    fn tcp(&self, src: [u8; 4], sport: u16, dst: [u8; 4], dport: u16, seq: u32, ack: u32, flags: u8, mss: bool, data: &[u8]) -> Vec<u8>;
    fn udp(&self, src: [u8; 4], sport: u16, dst: [u8; 4], dport: u16, data: &[u8]) -> Vec<u8>;
}

/// `(guest_port, remote_ip, remote_port)`
pub type FlowKey = (u16, [u8; 4], u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TcpPhase {
    Connecting,
    SynRcvd,
    Established,
}

struct TcpFlow {
    phase: TcpPhase,
    stream: Option<TcpStream>,
    /// Next guest sequence we expect.
    rcv_nxt: u32,
    snd_isn: u32,
    snd_nxt: u32,
    snd_una: u32,
    guest_wnd: u32,
    to_host: Vec<u8>,
    guest_fin: bool,
    host_shut: bool,
    host_eof: bool,
    fin_sent: bool,
    last: Instant,
}

struct UdpFlow {
    sock: UdpSocket,
    last: Instant,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NatStats {
    pub tcp_opened: u64,
    pub tcp_refused: u64,
    pub udp_flows: u64,
    pub dns_queries: u64,
    pub bytes_out: u64,
    pub bytes_in: u64,
    pub blocked: u64,
    /// Log cap ke baad jo attempts record nahi hue.
    pub conn_log_dropped: u64,
}

/// Controlled-internet limits (analysis mode). `None` = koi limit nahi (everyday NAT).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Ek minute me max naye flows (TCP SYN + naye UDP flows).
    pub max_new_flows_per_min: u32,
    /// Poore run ke liye max bytes (out + in).
    pub max_bytes: u64,
}

impl Limits {
    /// Controlled mode ka default: 120 naye flows/min, 200 MiB total.
    pub const CONTROLLED: Limits = Limits { max_new_flows_per_min: 120, max_bytes: 200 * 1024 * 1024 };
}

/// Ek connection attempt ka record (har SYN / naya UDP flow), verdict ke saath.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnEntry {
    pub ms: u128,
    pub proto: &'static str,
    pub dst: [u8; 4],
    pub dport: u16,
    /// "allowed", "blocked-range" ya "blocked-limit".
    pub verdict: &'static str,
}

const CONN_LOG_CAP: usize = 100_000;
/// Ek saath itne hi connect / DNS threads; guest host threads khatam na kar sake.
const MAX_PENDING: usize = 256;

pub struct Nat {
    guest_ip: [u8; 4],
    limits: Option<Limits>,
    recent_flows: std::collections::VecDeque<Instant>,
    started: Instant,
    conn_log: Vec<ConnEntry>,
    tcp: HashMap<FlowKey, TcpFlow>,
    udp: HashMap<FlowKey, UdpFlow>,
    connect_tx: Sender<(FlowKey, std::io::Result<TcpStream>)>,
    connect_rx: Receiver<(FlowKey, std::io::Result<TcpStream>)>,
    dns_tx: Sender<([u8; 4], u16, [u8; 4], Vec<u8>)>,
    dns_rx: Receiver<([u8; 4], u16, [u8; 4], Vec<u8>)>,
    dns_inflight: usize,
    recent_dns: std::collections::VecDeque<Instant>,
    isn_seed: u32,
    pub stats: NatStats,
    /// Resolved/queried domains (analysis log).
    pub domains: Vec<String>,
}

/// Guest-initiated flow ka destination allowed hai?
/// Block: host loopback, gateway, broadcast, multicast, aur saari private/link-local/CGNAT
/// ranges (user ka home LAN, router, cloud metadata 169.254.x.x) - malware LAN tak na pahunche.
pub fn destination_allowed(dst: [u8; 4], gateway: [u8; 4]) -> bool {
    let ip = Ipv4Addr::from(dst);
    // 100.64.0.0/10 (CGNAT) ke liye std helper stable nahi hai, isliye manual check.
    let cgnat = dst[0] == 100 && (dst[1] & 0xC0) == 64;
    // Baaki special-use: 0/8, IETF, documentation, benchmarking, reserved 240/4.
    let special = matches!(
        dst,
        [0, ..] | [192, 0, 0, _] | [192, 0, 2, _] | [198, 18 | 19, ..] | [198, 51, 100, _] | [203, 0, 113, _] | [240..=255, ..]
    );
    !(special
        || ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_private()
        || ip.is_link_local()
        || cgnat
        || dst == gateway)
}

impl Nat {
    /// Limits lagao (controlled mode). Har naya flow inhe check karta hai.
    pub fn set_limits(&mut self, l: Limits) {
        self.limits = Some(l);
    }

    /// Ab tak ke connection attempts (verdict ke saath), cap 100k.
    pub fn conn_log(&self) -> &[ConnEntry] {
        &self.conn_log
    }

    /// Naya flow allowed hai? Range check + rate + byte cap; har attempt log hota hai.
    fn admit(&mut self, proto: &'static str, dst: [u8; 4], dport: u16, gateway: [u8; 4]) -> bool {
        let verdict = if !destination_allowed(dst, gateway) {
            "blocked-range"
        } else if let Some(l) = self.limits {
            let now = Instant::now();
            while self.recent_flows.front().is_some_and(|t| now.duration_since(*t).as_secs() >= 60) {
                self.recent_flows.pop_front();
            }
            if self.recent_flows.len() as u32 >= l.max_new_flows_per_min || self.over_byte_cap() {
                "blocked-limit"
            } else {
                self.recent_flows.push_back(now);
                "allowed"
            }
        } else {
            "allowed"
        };
        self.log_conn(proto, dst, dport, verdict);
        verdict == "allowed"
    }

    /// Attempt ko log karo; cap ke baad chupchap nahi, ginti rakho.
    fn log_conn(&mut self, proto: &'static str, dst: [u8; 4], dport: u16, verdict: &'static str) {
        if self.conn_log.len() < CONN_LOG_CAP {
            self.conn_log.push(ConnEntry { ms: self.started.elapsed().as_millis(), proto, dst, dport, verdict });
        } else {
            self.stats.conn_log_dropped += 1;
        }
        if verdict != "allowed" {
            self.stats.blocked += 1;
        }
    }

    fn over_byte_cap(&self) -> bool {
        self.limits.is_some_and(|l| self.stats.bytes_out + self.stats.bytes_in >= l.max_bytes)
    }

    pub fn new(guest_ip: [u8; 4]) -> Self {
        let (connect_tx, connect_rx) = channel();
        let (dns_tx, dns_rx) = channel();
        Self {
            guest_ip,
            tcp: HashMap::new(),
            udp: HashMap::new(),
            connect_tx,
            connect_rx,
            dns_tx,
            dns_rx,
            dns_inflight: 0,
            recent_dns: std::collections::VecDeque::new(),
            isn_seed: 0x5A5A_0000,
            limits: None,
            recent_flows: std::collections::VecDeque::new(),
            started: Instant::now(),
            conn_log: Vec::new(),
            stats: NatStats::default(),
            domains: Vec::new(),
        }
    }

    pub fn tcp_flows(&self) -> usize {
        self.tcp.len()
    }

    /// Guest TCP segment (`dst` remote). Turant bhejne wale frames return.
    pub fn on_tcp(&mut self, sink: &dyn FrameSink, dst: [u8; 4], tcp: &[u8], gateway: [u8; 4]) -> Vec<Vec<u8>> {
        if tcp.len() < 20 {
            return Vec::new();
        }
        let sport = u16::from_be_bytes([tcp[0], tcp[1]]);
        let dport = u16::from_be_bytes([tcp[2], tcp[3]]);
        let seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
        let ackn = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
        let off = ((tcp[12] >> 4) as usize) * 4;
        if off < 20 || off > tcp.len() {
            return Vec::new();
        }
        let flags = tcp[13];
        let wnd = u16::from_be_bytes([tcp[14], tcp[15]]) as u32;
        let payload = &tcp[off..];
        let key: FlowKey = (sport, dst, dport);
        let gip = self.guest_ip;
        let rst_for = |seq_out: u32, ack_out: u32| sink.tcp(dst, dport, gip, sport, seq_out, ack_out, RST | ACK, false, &[]);

        if flags & RST != 0 {
            if let Some(f) = self.tcp.remove(&key) {
                if let Some(s) = f.stream {
                    let _ = s.shutdown(Shutdown::Both);
                }
            }
            return Vec::new();
        }

        if flags & SYN != 0 && flags & ACK == 0 {
            if let Some(f) = self.tcp.get(&key) {
                // SYN retransmit: connect abhi chal raha hai ya SYN-ACK dobara bhejo.
                return if f.phase == TcpPhase::SynRcvd {
                    vec![sink.tcp(dst, dport, gip, sport, f.snd_isn, f.rcv_nxt, SYN | ACK, true, &[])]
                } else {
                    Vec::new()
                };
            }
            let pending = self.tcp.values().filter(|f| f.phase == TcpPhase::Connecting).count();
            if pending >= MAX_PENDING || !self.admit("tcp", dst, dport, gateway) {
                return vec![rst_for(0, seq.wrapping_add(1))];
            }
            self.isn_seed = self.isn_seed.wrapping_add(0x0001_0F13);
            let isn = self.isn_seed;
            self.tcp.insert(
                key,
                TcpFlow {
                    phase: TcpPhase::Connecting,
                    stream: None,
                    rcv_nxt: seq.wrapping_add(1),
                    snd_isn: isn,
                    snd_nxt: isn.wrapping_add(1),
                    snd_una: isn.wrapping_add(1),
                    guest_wnd: wnd.max(1),
                    to_host: Vec::new(),
                    guest_fin: false,
                    host_shut: false,
                    host_eof: false,
                    fin_sent: false,
                    last: Instant::now(),
                },
            );
            let tx = self.connect_tx.clone();
            let addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(dst), dport));
            // `thread::spawn` fail hone par panic karta hai; Builder fail ho to flow timeout se hat jaata hai.
            let _ = std::thread::Builder::new().spawn(move || {
                let r = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT);
                let _ = tx.send((key, r));
            });
            return Vec::new();
        }

        let capped = self.over_byte_cap();
        let Some(f) = self.tcp.get_mut(&key) else {
            // Unknown flow: RST (guest hang na kare).
            if flags & ACK != 0 {
                return vec![rst_for(ackn, 0)];
            }
            return vec![rst_for(0, seq.wrapping_add(payload.len() as u32))];
        };
        f.last = Instant::now();
        f.guest_wnd = wnd;
        let mut out = Vec::new();

        if flags & ACK != 0 {
            // ACK in (snd_una, snd_nxt]
            let acked = ackn.wrapping_sub(f.snd_una);
            let outstanding = f.snd_nxt.wrapping_sub(f.snd_una);
            if acked <= outstanding {
                f.snd_una = ackn;
            }
            if f.phase == TcpPhase::SynRcvd && ackn == f.snd_isn.wrapping_add(1) {
                f.phase = TcpPhase::Established;
            }
        }
        if f.phase == TcpPhase::Connecting {
            return out;
        }

        let mut need_ack = false;
        if !payload.is_empty() && !capped {
            if seq == f.rcv_nxt && f.to_host.len() + payload.len() <= TO_HOST_CAP && !f.guest_fin {
                f.to_host.extend_from_slice(payload);
                f.rcv_nxt = f.rcv_nxt.wrapping_add(payload.len() as u32);
                self.stats.bytes_out += payload.len() as u64;
            }
            need_ack = true; // in-order -> naya ACK; warna duplicate ACK
        }
        if flags & FIN != 0 && seq.wrapping_add(payload.len() as u32) == f.rcv_nxt && !f.guest_fin {
            f.rcv_nxt = f.rcv_nxt.wrapping_add(1);
            f.guest_fin = true;
            need_ack = true;
        }
        if need_ack {
            out.push(sink.tcp(dst, dport, gip, sport, f.snd_nxt, f.rcv_nxt, ACK, false, &[]));
        }
        out
    }

    /// Guest UDP datagram (non-DNS).
    pub fn on_udp(&mut self, sport: u16, dst: [u8; 4], dport: u16, data: &[u8], gateway: [u8; 4]) {
        let key: FlowKey = (sport, dst, dport);
        // Naya flow hi limit/log ke andar aata hai; chalte flow ka data seedha jaata hai.
        if !self.udp.contains_key(&key) && !self.admit("udp", dst, dport, gateway) {
            return;
        }
        if self.over_byte_cap() {
            return;
        }
        if !self.udp.contains_key(&key) {
            let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else { return };
            if sock.connect(SocketAddrV4::new(Ipv4Addr::from(dst), dport)).is_err() || sock.set_nonblocking(true).is_err() {
                return;
            }
            self.stats.udp_flows += 1;
            self.udp.insert(key, UdpFlow { sock, last: Instant::now() });
        }
        if let Some(f) = self.udp.get_mut(&key) {
            f.last = Instant::now();
            if f.sock.send(data).is_ok() {
                self.stats.bytes_out += data.len() as u64;
            }
        }
    }

    /// DNS query (guest -> `server:53`). Jawab baad me `poll` se aata hai.
    pub fn on_dns(&mut self, guest_ip: [u8; 4], sport: u16, server: [u8; 4], query: &[u8]) {
        let Some((name, qtype, q_end)) = parse_question(query) else { return };
        self.stats.dns_queries += 1;
        if self.domains.len() < CONN_LOG_CAP {
            self.domains.push(name.clone());
        }
        // DNS bhi policy aur log se guzre: controlled mode me alag rate (flows ka 4 guna) aur byte cap.
        let mut allowed = self.dns_inflight < MAX_PENDING && !self.over_byte_cap();
        if let Some(l) = self.limits {
            let now = Instant::now();
            while self.recent_dns.front().is_some_and(|t| now.duration_since(*t).as_secs() >= 60) {
                self.recent_dns.pop_front();
            }
            allowed &= (self.recent_dns.len() as u32) < l.max_new_flows_per_min.saturating_mul(4);
            if allowed {
                self.recent_dns.push_back(now);
            }
        }
        self.log_conn("dns", server, 53, if allowed { "allowed" } else { "blocked-limit" });
        if !allowed {
            return;
        }
        let tx = self.dns_tx.clone();
        let query = query[..q_end].to_vec();
        let filter = self.limits.is_some();
        let spawned = std::thread::Builder::new().spawn(move || {
            // Controlled mode: private / host addresses jawab me nahi (LAN ka naksha na mile).
            let answer = resolve(&name, qtype).map(|mut v| {
                if filter {
                    v.retain(|ip| destination_allowed(ip.octets(), [10, 0, 2, 2]));
                }
                v
            });
            let resp = build_dns_response(&query, answer);
            let _ = tx.send((guest_ip, sport, server, resp));
        });
        if spawned.is_ok() {
            self.dns_inflight += 1;
        }
    }

    /// Host side se aaye events -> guest frames. `budget` = max frames (RX backlog control).
    pub fn poll(&mut self, sink: &dyn FrameSink, budget: usize) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let gip = self.guest_ip;

        // DNS answers
        while let Ok((guest_ip, sport, server, resp)) = self.dns_rx.try_recv() {
            self.dns_inflight = self.dns_inflight.saturating_sub(1);
            out.push(sink.udp(server, 53, guest_ip, sport, &resp));
        }

        // Byte cap poora: chalte flows bhi band, sirf naye nahi.
        if self.over_byte_cap() {
            for ((sport, dst, dport), f) in self.tcp.drain() {
                out.push(sink.tcp(dst, dport, gip, sport, f.snd_nxt, f.rcv_nxt, RST | ACK, false, &[]));
                if let Some(s) = f.stream {
                    let _ = s.shutdown(Shutdown::Both);
                }
            }
            self.udp.clear();
        }

        // Finished connects
        while let Ok((key, res)) = self.connect_rx.try_recv() {
            let (sport, dst, dport) = key;
            let Some(f) = self.tcp.get_mut(&key) else { continue };
            match res.and_then(|s| s.set_nonblocking(true).map(|_| s)) {
                Ok(s) => {
                    let _ = s.set_nodelay(true);
                    f.stream = Some(s);
                    f.phase = TcpPhase::SynRcvd;
                    self.stats.tcp_opened += 1;
                    out.push(sink.tcp(dst, dport, gip, sport, f.snd_isn, f.rcv_nxt, SYN | ACK, true, &[]));
                }
                Err(_) => {
                    self.stats.tcp_refused += 1;
                    out.push(sink.tcp(dst, dport, gip, sport, 0, f.rcv_nxt, RST | ACK, false, &[]));
                    self.tcp.remove(&key);
                }
            }
        }

        // TCP relay
        let mut dead = Vec::new();
        let mut buf = [0u8; MSS];
        for (key, f) in self.tcp.iter_mut() {
            let (sport, dst, dport) = *key;
            if f.phase == TcpPhase::Connecting {
                if f.last.elapsed() > CONNECT_TIMEOUT + Duration::from_secs(5) {
                    dead.push(*key);
                }
                continue;
            }
            let Some(stream) = f.stream.as_mut() else { continue };
            // guest -> host
            while !f.to_host.is_empty() {
                match stream.write(&f.to_host) {
                    Ok(0) => break,
                    Ok(n) => {
                        f.to_host.drain(..n);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => {
                        out.push(sink.tcp(dst, dport, gip, sport, f.snd_nxt, f.rcv_nxt, RST | ACK, false, &[]));
                        dead.push(*key);
                        break;
                    }
                }
            }
            if f.guest_fin && f.to_host.is_empty() && !f.host_shut {
                let _ = stream.shutdown(Shutdown::Write);
                f.host_shut = true;
            }
            // host -> guest (window ke andar)
            if f.phase == TcpPhase::Established && !f.host_eof {
                loop {
                    if out.len() >= budget {
                        break;
                    }
                    let in_flight = f.snd_nxt.wrapping_sub(f.snd_una);
                    let room = f.guest_wnd.saturating_sub(in_flight) as usize;
                    if room == 0 {
                        break;
                    }
                    let want = room.min(MSS);
                    match stream.read(&mut buf[..want]) {
                        Ok(0) => {
                            f.host_eof = true;
                            break;
                        }
                        Ok(n) => {
                            out.push(sink.tcp(dst, dport, gip, sport, f.snd_nxt, f.rcv_nxt, ACK | PSH, false, &buf[..n]));
                            f.snd_nxt = f.snd_nxt.wrapping_add(n as u32);
                            f.last = Instant::now();
                            self.stats.bytes_in += n as u64;
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                        Err(_) => {
                            out.push(sink.tcp(dst, dport, gip, sport, f.snd_nxt, f.rcv_nxt, RST | ACK, false, &[]));
                            dead.push(*key);
                            break;
                        }
                    }
                }
            }
            if f.host_eof && !f.fin_sent {
                out.push(sink.tcp(dst, dport, gip, sport, f.snd_nxt, f.rcv_nxt, FIN | ACK, false, &[]));
                f.snd_nxt = f.snd_nxt.wrapping_add(1);
                f.fin_sent = true;
            }
            let done = f.guest_fin && f.fin_sent && f.snd_una == f.snd_nxt && f.to_host.is_empty();
            if done || f.last.elapsed() > TCP_IDLE {
                dead.push(*key);
            }
        }
        for k in dead {
            if let Some(f) = self.tcp.remove(&k) {
                if let Some(s) = f.stream {
                    let _ = s.shutdown(Shutdown::Both);
                }
            }
        }

        // UDP replies + expiry
        let mut udp_dead = Vec::new();
        let mut ubuf = [0u8; 65536];
        for (key, f) in self.udp.iter_mut() {
            let (sport, dst, dport) = *key;
            while out.len() < budget {
                match f.sock.recv(&mut ubuf) {
                    Ok(n) => {
                        out.push(sink.udp(dst, dport, gip, sport, &ubuf[..n]));
                        self.stats.bytes_in += n as u64;
                        f.last = Instant::now();
                    }
                    Err(_) => break,
                }
            }
            if f.last.elapsed() > UDP_IDLE {
                udp_dead.push(*key);
            }
        }
        for k in udp_dead {
            self.udp.remove(&k);
        }
        out
    }
}

/// DNS question parse: `(name, qtype, end_of_question)`.
pub fn parse_question(q: &[u8]) -> Option<(String, u16, usize)> {
    if q.len() < 12 || u16::from_be_bytes([q[4], q[5]]) == 0 {
        return None;
    }
    let mut i = 12;
    let mut labels = Vec::new();
    loop {
        let len = *q.get(i)? as usize;
        i += 1;
        if len == 0 {
            break;
        }
        if len > 63 {
            return None;
        }
        labels.push(String::from_utf8_lossy(q.get(i..i + len)?).to_string());
        i += len;
    }
    let qtype = u16::from_be_bytes([*q.get(i)?, *q.get(i + 1)?]);
    // QTYPE ke baad QCLASS ke 2 byte bhi hone chahiye; warna caller ka `query[..q_end]` panic karta hai.
    q.get(i + 2..i + 4)?;
    Some((labels.join("."), qtype, i + 4))
}

/// `None` = NXDOMAIN; `Some(addrs)` = NOERROR with these A records.
fn resolve(name: &str, qtype: u16) -> Option<Vec<Ipv4Addr>> {
    if qtype != 1 {
        // AAAA / HTTPS / others: guest IPv4-only — khali NOERROR.
        return Some(Vec::new());
    }
    match (name, 0u16).to_socket_addrs() {
        Ok(it) => {
            let mut v: Vec<Ipv4Addr> = it
                .filter_map(|a| match a {
                    SocketAddr::V4(v4) => Some(*v4.ip()),
                    _ => None,
                })
                .collect();
            v.dedup();
            Some(v)
        }
        Err(_) => None,
    }
}

/// `query` = header + question (exactly). Answer section A records, TTL 60.
pub fn build_dns_response(query: &[u8], answer: Option<Vec<Ipv4Addr>>) -> Vec<u8> {
    let mut r = Vec::with_capacity(query.len() + 64);
    r.extend_from_slice(&query[0..2]);
    let rd = query[2] & 0x01;
    let (rcode, addrs) = match answer {
        Some(a) => (0u8, a),
        None => (3u8, Vec::new()),
    };
    r.push(0x80 | rd); // QR=1, opcode 0, RD copied
    r.push(0x80 | rcode); // RA=1
    r.extend_from_slice(&1u16.to_be_bytes());
    r.extend_from_slice(&(addrs.len() as u16).to_be_bytes());
    r.extend_from_slice(&0u32.to_be_bytes());
    r.extend_from_slice(&query[12..]);
    for a in addrs {
        r.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01]);
        r.extend_from_slice(&60u32.to_be_bytes());
        r.extend_from_slice(&4u16.to_be_bytes());
        r.extend_from_slice(&a.octets());
    }
    r
}

#[cfg(test)]
mod tests {
    /// QCLASS ke bina kata hua query: reject ho, slice panic (abort) na ho.
    #[test]
    fn truncated_dns_question_is_rejected() {
        let mut q = vec![0, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, b'a', 0, 0, 1];
        assert!(super::parse_question(&q).is_none(), "QCLASS gayab");
        q.push(0);
        assert!(super::parse_question(&q).is_none(), "QCLASS aadha");
        q.push(1);
        assert_eq!(super::parse_question(&q).map(|p| p.2), Some(q.len()));
    }

    use super::*;
    use std::net::TcpListener;

    /// Frames ko simple tuple me record karta hai.
    struct Rec;
    impl FrameSink for Rec {
        fn tcp(&self, src: [u8; 4], sport: u16, dst: [u8; 4], dport: u16, seq: u32, ack: u32, flags: u8, mss: bool, data: &[u8]) -> Vec<u8> {
            let mut v = vec![b'T', flags, mss as u8];
            v.extend_from_slice(&src);
            v.extend_from_slice(&sport.to_be_bytes());
            v.extend_from_slice(&dst);
            v.extend_from_slice(&dport.to_be_bytes());
            v.extend_from_slice(&seq.to_be_bytes());
            v.extend_from_slice(&ack.to_be_bytes());
            v.extend_from_slice(data);
            v
        }
        fn udp(&self, src: [u8; 4], sport: u16, dst: [u8; 4], dport: u16, data: &[u8]) -> Vec<u8> {
            let mut v = vec![b'U'];
            v.extend_from_slice(&src);
            v.extend_from_slice(&sport.to_be_bytes());
            v.extend_from_slice(&dst);
            v.extend_from_slice(&dport.to_be_bytes());
            v.extend_from_slice(data);
            v
        }
    }

    fn seg(sport: u16, dport: u16, seq: u32, ack: u32, flags: u8, data: &[u8]) -> Vec<u8> {
        let mut t = vec![0u8; 20];
        t[0..2].copy_from_slice(&sport.to_be_bytes());
        t[2..4].copy_from_slice(&dport.to_be_bytes());
        t[4..8].copy_from_slice(&seq.to_be_bytes());
        t[8..12].copy_from_slice(&ack.to_be_bytes());
        t[12] = 0x50;
        t[13] = flags;
        t[14..16].copy_from_slice(&65535u16.to_be_bytes());
        t.extend_from_slice(data);
        t
    }

    fn u32_at(f: &[u8], o: usize) -> u32 {
        u32::from_be_bytes(f[o..o + 4].try_into().unwrap())
    }

    const GW: [u8; 4] = [10, 0, 2, 2];

    fn poll_until(nat: &mut Nat, pred: impl Fn(&[Vec<u8>]) -> bool) -> Vec<Vec<u8>> {
        let mut all = Vec::new();
        for _ in 0..400 {
            all.extend(nat.poll(&Rec, 64));
            if pred(&all) {
                return all;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        all
    }

    /// Real localhost echo server tak poora handshake + data + close (loopback block ko
    /// bypass karne ke liye test 127.0.0.1 ko allowed dst maan kar `connect` path chalata hai).
    #[test]
    fn tcp_relay_round_trip_through_real_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut b = [0u8; 5];
            s.read_exact(&mut b).unwrap();
            s.write_all(&b.to_ascii_uppercase()).unwrap();
            // close -> guest gets FIN
        });
        let mut nat = Nat::new([10, 0, 2, 15]);
        let dst = [127, 0, 0, 1];
        // Gateway param ko kuch aur rakh ke loopback-block test se alag: is test me direct
        // `on_tcp` ke andar destination_allowed loopback ko block karega, isliye flow manually.
        assert!(!destination_allowed(dst, GW));
        // Manually insert as if allowed: use a non-loopback-looking key path by calling internals.
        nat.isn_seed = 1000;
        let key: FlowKey = (5000, dst, port);
        nat.tcp.insert(
            key,
            TcpFlow {
                phase: TcpPhase::Connecting,
                stream: None,
                rcv_nxt: 101,
                snd_isn: 7000,
                snd_nxt: 7001,
                snd_una: 7001,
                guest_wnd: 65535,
                to_host: Vec::new(),
                guest_fin: false,
                host_shut: false,
                host_eof: false,
                fin_sent: false,
                last: Instant::now(),
            },
        );
        let tx = nat.connect_tx.clone();
        std::thread::spawn(move || {
            let r = TcpStream::connect(("127.0.0.1", port));
            let _ = tx.send((key, r));
        });
        // SYN-ACK with MSS
        let f = poll_until(&mut nat, |a| a.iter().any(|f| f[0] == b'T' && f[1] == SYN | ACK));
        let synack = f.iter().find(|f| f[1] == SYN | ACK).unwrap();
        assert_eq!(synack[2], 1); // MSS option
        assert_eq!(u32_at(synack, 15), 7000);
        assert_eq!(u32_at(synack, 19), 101);
        // Guest ACK + data "hello"
        assert!(nat.on_tcp(&Rec, dst, &seg(5000, port, 101, 7001, ACK, &[]), GW).is_empty());
        let acks = nat.on_tcp(&Rec, dst, &seg(5000, port, 101, 7001, ACK | PSH, b"hello"), GW);
        assert_eq!(u32_at(&acks[0], 19), 106); // acked 5 bytes
        // Out-of-order segment -> duplicate ACK (rcv_nxt unchanged)
        let dup = nat.on_tcp(&Rec, dst, &seg(5000, port, 200, 7001, ACK | PSH, b"zz"), GW);
        assert_eq!(u32_at(&dup[0], 19), 106);
        // Echo "HELLO" arrives, then FIN from host.
        let f = poll_until(&mut nat, |a| a.iter().any(|f| f[1] & FIN != 0));
        let data: Vec<u8> = f.iter().filter(|f| f[1] & PSH != 0).flat_map(|f| f[23..].to_vec()).collect();
        assert_eq!(data, b"HELLO");
        assert_eq!(nat.stats.bytes_in, 5);
        assert_eq!(nat.stats.bytes_out, 5);
    }

    #[test]
    fn private_and_link_local_ranges_are_refused() {
        // Home LAN, router, cloud metadata, CGNAT: kabhi allowed nahi.
        for dst in [[192, 168, 1, 1], [192, 168, 0, 50], [10, 1, 2, 3], [172, 16, 0, 1], [172, 31, 255, 254],
                    [169, 254, 169, 254], [100, 64, 0, 1], [100, 127, 255, 254]] {
            assert!(!destination_allowed(dst, GW), "{dst:?} blocked hona chahiye");
        }
        // Public addresses (aur private range ke bahar ke paas wale) allowed rehte hain.
        for dst in [[93, 184, 216, 34], [8, 8, 8, 8], [172, 32, 0, 1], [172, 15, 0, 1], [100, 63, 0, 1], [100, 128, 0, 1]] {
            assert!(destination_allowed(dst, GW), "{dst:?} allowed hona chahiye");
        }
    }

    #[test]
    fn controlled_mode_limits_flows_and_logs_every_attempt() {
        let mut nat = Nat::new([10, 0, 2, 15]);
        nat.set_limits(Limits { max_new_flows_per_min: 2, max_bytes: u64::MAX });
        let pub1 = [93, 184, 216, 34];
        // Do naye flows allowed (host connect background me hota hai), teesra rate limit se RST.
        let r1 = nat.on_tcp(&Rec, pub1, &seg(4001, 80, 1, 0, SYN, &[]), GW);
        let r2 = nat.on_tcp(&Rec, pub1, &seg(4002, 80, 1, 0, SYN, &[]), GW);
        let r3 = nat.on_tcp(&Rec, pub1, &seg(4003, 80, 1, 0, SYN, &[]), GW);
        assert!(r1.is_empty() && r2.is_empty(), "allowed flow ka SYN-ACK connect ke baad aata hai");
        assert_eq!(r3.len(), 1);
        assert_eq!(r3[0][1], RST | ACK);
        // LAN par bhi RST aur log me alag verdict.
        let r4 = nat.on_tcp(&Rec, [192, 168, 1, 1], &seg(4004, 80, 1, 0, SYN, &[]), GW);
        assert_eq!(r4[0][1], RST | ACK);
        let v: Vec<&str> = nat.conn_log().iter().map(|c| c.verdict).collect();
        assert_eq!(v, ["allowed", "allowed", "blocked-limit", "blocked-range"]);
        assert_eq!(nat.stats.blocked, 2);
    }

    #[test]
    fn byte_cap_blocks_new_flows() {
        let mut nat = Nat::new([10, 0, 2, 15]);
        nat.set_limits(Limits { max_new_flows_per_min: 1000, max_bytes: 10 });
        nat.stats.bytes_out = 10;
        let r = nat.on_tcp(&Rec, [8, 8, 8, 8], &seg(4005, 443, 1, 0, SYN, &[]), GW);
        assert_eq!(r[0][1], RST | ACK);
        assert_eq!(nat.conn_log()[0].verdict, "blocked-limit");
    }

    #[test]
    fn syn_to_loopback_or_gateway_is_refused() {
        let mut nat = Nat::new([10, 0, 2, 15]);
        for dst in [[127, 0, 0, 1], GW, [255, 255, 255, 255]] {
            let out = nat.on_tcp(&Rec, dst, &seg(4000, 80, 1, 0, SYN, &[]), GW);
            assert_eq!(out.len(), 1);
            assert_eq!(out[0][1], RST | ACK);
        }
        assert_eq!(nat.stats.blocked, 3);
        assert_eq!(nat.tcp_flows(), 0);
    }

    #[test]
    fn unknown_flow_gets_rst() {
        let mut nat = Nat::new([10, 0, 2, 15]);
        let out = nat.on_tcp(&Rec, [93, 184, 216, 34], &seg(4000, 80, 5, 9, ACK, b"x"), GW);
        assert_eq!(out[0][1], RST | ACK);
    }

    #[test]
    fn dns_response_shape() {
        // Query: id 0xBEEF, RD, 1 question "a.b" A IN
        let mut q = vec![0xBE, 0xEF, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
        q.extend_from_slice(&[1, b'a', 1, b'b', 0, 0, 1, 0, 1]);
        let (name, qtype, end) = parse_question(&q).unwrap();
        assert_eq!((name.as_str(), qtype, end), ("a.b", 1, q.len()));
        let r = build_dns_response(&q, Some(vec![Ipv4Addr::new(1, 2, 3, 4)]));
        assert_eq!(&r[0..4], &[0xBE, 0xEF, 0x81, 0x80]);
        assert_eq!(u16::from_be_bytes([r[6], r[7]]), 1);
        assert_eq!(&r[r.len() - 4..], &[1, 2, 3, 4]);
        let nx = build_dns_response(&q, None);
        assert_eq!(nx[3] & 0x0F, 3);
    }

    #[test]
    fn controlled_mode_hides_private_answers_and_logs_dns() {
        let mut nat = Nat::new([10, 0, 2, 15]);
        nat.set_limits(Limits::CONTROLLED);
        let mut q = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0, 9];
        q.extend_from_slice(b"localhost");
        q.extend_from_slice(&[0, 0, 1, 0, 1]);
        nat.on_dns([10, 0, 2, 15], 3333, [10, 0, 2, 3], &q);
        let f = poll_until(&mut nat, |a| !a.is_empty());
        assert!(!f[0].ends_with(&[127, 0, 0, 1]), "{:?}", f[0]);
        assert_eq!((nat.conn_log()[0].proto, nat.conn_log()[0].verdict), ("dns", "allowed"));
    }

    #[test]
    fn dns_resolves_localhost_through_host_resolver() {
        let mut nat = Nat::new([10, 0, 2, 15]);
        let mut q = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
        q.extend_from_slice(&[9]);
        q.extend_from_slice(b"localhost");
        q.extend_from_slice(&[0, 0, 1, 0, 1]);
        nat.on_dns([10, 0, 2, 15], 3333, [10, 0, 2, 3], &q);
        let f = poll_until(&mut nat, |a| !a.is_empty());
        assert_eq!(f[0][0], b'U');
        assert!(f[0].ends_with(&[127, 0, 0, 1]), "{:?}", f[0]);
        assert_eq!(nat.domains, vec!["localhost"]);
    }
}
