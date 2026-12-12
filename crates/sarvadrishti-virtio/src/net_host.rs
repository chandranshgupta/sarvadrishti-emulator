//! Minimal zero-dependency host network stack (`virtio-net` ke liye).
//!
//! Guest (`10.0.2.15/24`) ke liye handle karta hai:
//! - ARP (`10.0.2.2` / `10.0.2.3`)
//! - DHCP (`Discover` -> `Offer`, `Request` -> `Ack`)
//! - ICMP Echo Request -> Echo Reply
//! - DNS (`UDP 53` -> sinkhole `10.0.2.2` ya `NXDOMAIN`, aur queried domains log karta hai)
//! - TCP `adbd` bridge (`10.0.2.2:<host_port>` <-> `10.0.2.15:5555`, real TCP checksum + seq/ack)

use std::collections::{HashMap, VecDeque};

pub const GUEST_IP: [u8; 4] = [10, 0, 2, 15];
pub const GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];
pub const DNS_IP: [u8; 4] = [10, 0, 2, 3];
pub const SUBNET_MASK: [u8; 4] = [255, 255, 255, 0];
pub const GATEWAY_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x02];

const ETHERTYPE_ARP: u16 = 0x0806;
const ETHERTYPE_IPV4: u16 = 0x0800;

const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_PSH: u8 = 0x08;
const TCP_ACK: u8 = 0x10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DnsMode {
    /// Har domain ko `10.0.2.2` par resolve karta hai (offline malware capture).
    Sinkhole,
    /// `NXDOMAIN` (rcode 3) wapas bhejta hai.
    NxDomain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TcpState {
    SynSent,
    Established,
    Closed,
}

#[derive(Debug, Clone)]
pub struct TcpConn {
    pub id: u32,
    pub host_port: u16,
    pub guest_port: u16,
    pub state: TcpState,
    pub host_seq: u32,
    pub guest_seq: u32,
    pub rx_from_guest: VecDeque<u8>,
}

/// Stateful host network responder (`ARP + DHCP + ICMP + DNS + TCP adbd bridge`).
pub struct HostNet {
    pub guest_mac: [u8; 6],
    pub dns_mode: DnsMode,
    pub dns_queries: Vec<String>,
    next_conn_id: u32,
    next_host_port: u16,
    conns: HashMap<(u16, u16), TcpConn>,
    /// `Some` = internet NAT mode (host sockets); `None` = offline (sinkhole DNS + RST).
    pub nat: Option<crate::nat::Nat>,
}

/// NAT ke frames is guest MAC ke liye banata hai.
struct Sink {
    guest_mac: [u8; 6],
}

impl crate::nat::FrameSink for Sink {
    fn tcp(&self, src: [u8; 4], sport: u16, dst: [u8; 4], dport: u16, seq: u32, ack: u32, flags: u8, mss: bool, data: &[u8]) -> Vec<u8> {
        build_tcp_eth_opts(self.guest_mac, src, dst, sport, dport, seq, ack, flags, mss, data)
    }
    fn udp(&self, src: [u8; 4], sport: u16, dst: [u8; 4], dport: u16, data: &[u8]) -> Vec<u8> {
        let len = (8 + data.len()) as u16;
        let mut udp = Vec::with_capacity(len as usize);
        udp.extend_from_slice(&sport.to_be_bytes());
        udp.extend_from_slice(&dport.to_be_bytes());
        udp.extend_from_slice(&len.to_be_bytes());
        udp.extend_from_slice(&0u16.to_be_bytes());
        udp.extend_from_slice(data);
        let csum = udp_checksum(src, dst, &udp);
        udp[6..8].copy_from_slice(&csum.to_be_bytes());
        wrap_ipv4_eth(self.guest_mac, src, dst, 17, &udp)
    }
}

impl HostNet {
    pub fn new(guest_mac: [u8; 6], dns_mode: DnsMode) -> Self {
        Self {
            guest_mac,
            dns_mode,
            dns_queries: Vec::new(),
            next_conn_id: 1,
            next_host_port: 40000,
            conns: HashMap::new(),
            nat: None,
        }
    }

    /// Internet access on: guest TCP/UDP/DNS host ke through (dekho `nat.rs`).
    pub fn enable_nat(&mut self) {
        self.nat = Some(crate::nat::Nat::new(GUEST_IP));
    }

    /// Controlled internet: NAT + flow rate limit + byte cap + connection log.
    pub fn enable_controlled_nat(&mut self) {
        self.enable_nat();
        if let Some(n) = self.nat.as_mut() {
            n.set_limits(crate::nat::Limits::CONTROLLED);
        }
    }

    /// NAT ke host-side events (connect done, data, DNS answers) -> guest frames.
    /// `budget` = max frames (guest RX backlog ke hisaab se).
    pub fn poll(&mut self, budget: usize) -> Vec<Vec<u8>> {
        let sink = Sink { guest_mac: self.guest_mac };
        match self.nat.as_mut() {
            Some(nat) => nat.poll(&sink, budget),
            None => Vec::new(),
        }
    }

    /// Host side se guest ke port (e.g. `5555` `adbd`) par TCP SYN initiate karta hai.
    /// Return: `(conn_id, ethernet_syn_frame)`.
    pub fn connect_guest(&mut self, guest_port: u16) -> (u32, Vec<u8>) {
        let id = self.next_conn_id;
        self.next_conn_id += 1;
        let host_port = self.next_host_port;
        self.next_host_port = self.next_host_port.wrapping_add(1).max(40000);

        let isn = 0x1000_0000u32.wrapping_add(id * 0x1000);
        let conn = TcpConn {
            id,
            host_port,
            guest_port,
            state: TcpState::SynSent,
            host_seq: isn.wrapping_add(1),
            guest_seq: 0,
            rx_from_guest: VecDeque::new(),
        };
        let syn = build_tcp_eth(
            self.guest_mac,
            GATEWAY_IP,
            GUEST_IP,
            host_port,
            guest_port,
            isn,
            0,
            TCP_SYN,
            &[],
        );
        self.conns.insert((host_port, guest_port), conn);
        (id, syn)
    }

    /// Connected TCP session par guest ko payload bhejne ke liye Ethernet frame banata hai.
    pub fn send_tcp(&mut self, conn_id: u32, data: &[u8]) -> Option<Vec<u8>> {
        let conn = self.conns.values_mut().find(|c| c.id == conn_id)?;
        if conn.state != TcpState::Established || data.is_empty() {
            return None;
        }
        let seq = conn.host_seq;
        conn.host_seq = conn.host_seq.wrapping_add(data.len() as u32);
        Some(build_tcp_eth(
            self.guest_mac,
            GATEWAY_IP,
            GUEST_IP,
            conn.host_port,
            conn.guest_port,
            seq,
            conn.guest_seq,
            TCP_ACK | TCP_PSH,
            data,
        ))
    }

    pub fn poll_tcp(&mut self, conn_id: u32) -> Option<Vec<u8>> {
        let conn = self.conns.values_mut().find(|c| c.id == conn_id)?;
        if conn.rx_from_guest.is_empty() {
            return None;
        }
        Some(conn.rx_from_guest.drain(..).collect())
    }

    pub fn tcp_state(&self, conn_id: u32) -> Option<TcpState> {
        self.conns.values().find(|c| c.id == conn_id).map(|c| c.state)
    }

    /// Guest se aaye Ethernet frame ko process karke optional reply frames return karta hai.
    pub fn on_guest_frame(&mut self, frame: &[u8]) -> Vec<Vec<u8>> {
        if frame.len() < 14 {
            return Vec::new();
        }
        let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
        let payload = &frame[14..];
        match ethertype {
            ETHERTYPE_ARP => handle_arp(payload, self.guest_mac).into_iter().collect(),
            ETHERTYPE_IPV4 => self.handle_ipv4(payload),
            _ => Vec::new(),
        }
    }

    fn handle_ipv4(&mut self, ip: &[u8]) -> Vec<Vec<u8>> {
        if ip.len() < 20 {
            return Vec::new();
        }
        let ihl = ((ip[0] & 0x0F) as usize) * 4;
        if ihl < 20 || ip.len() < ihl {
            return Vec::new();
        }
        let total_len = u16::from_be_bytes([ip[2], ip[3]]) as usize;
        if total_len < ihl || total_len > ip.len() {
            return Vec::new();
        }
        let proto = ip[9];
        let Ok(src_ip) = <[u8; 4]>::try_from(&ip[12..16]) else {
            return Vec::new();
        };
        let Ok(dst_ip) = <[u8; 4]>::try_from(&ip[16..20]) else {
            return Vec::new();
        };
        let body = &ip[ihl..total_len];

        match proto {
            // ICMP Echo
            1 if dst_ip == GATEWAY_IP && body.len() >= 8 && body[0] == 8 => {
                let mut icmp = body.to_vec();
                icmp[0] = 0;
                icmp[2] = 0;
                icmp[3] = 0;
                let csum = internet_checksum(&icmp);
                icmp[2..4].copy_from_slice(&csum.to_be_bytes());
                vec![wrap_ipv4_eth(self.guest_mac, GATEWAY_IP, src_ip, 1, &icmp)]
            }
            // UDP: DHCP (67) ya DNS (53)
            17 if body.len() >= 8 => {
                let sport = u16::from_be_bytes([body[0], body[1]]);
                let dport = u16::from_be_bytes([body[2], body[3]]);
                let udp_len = u16::from_be_bytes([body[4], body[5]]) as usize;
                if udp_len < 8 || udp_len > body.len() {
                    return Vec::new();
                }
                let udp_data = &body[8..udp_len];
                if sport == 68 && dport == 67 && udp_data.len() >= 240 {
                    handle_dhcp(udp_data, self.guest_mac).into_iter().collect()
                } else if dport == 53 && (dst_ip == DNS_IP || dst_ip == GATEWAY_IP) {
                    if let Some(nat) = self.nat.as_mut() {
                        // Host OS resolver; jawab `poll()` se aata hai.
                        if let Some((name, _, _)) = crate::nat::parse_question(udp_data) {
                            self.dns_queries.push(name);
                        }
                        nat.on_dns(src_ip, sport, dst_ip, udp_data);
                        return Vec::new();
                    }
                    self.handle_dns(src_ip, dst_ip, sport, udp_data)
                        .into_iter()
                        .collect()
                } else if let Some(nat) = self.nat.as_mut() {
                    nat.on_udp(sport, dst_ip, dport, udp_data, GATEWAY_IP);
                    Vec::new()
                } else {
                    Vec::new()
                }
            }
            // TCP
            6 if body.len() >= 20 => self.handle_tcp(src_ip, dst_ip, body),
            _ => Vec::new(),
        }
    }

    fn handle_dns(
        &mut self,
        src_ip: [u8; 4],
        server_ip: [u8; 4],
        sport: u16,
        dns: &[u8],
    ) -> Option<Vec<u8>> {
        if dns.len() < 12 {
            return None;
        }
        let qdcount = u16::from_be_bytes([dns[4], dns[5]]);
        if qdcount == 0 {
            return None;
        }
        let (domain, q_end) = parse_dns_qname(dns, 12)?;
        if q_end + 4 > dns.len() {
            return None;
        }
        self.dns_queries.push(domain);
        let qtype = u16::from_be_bytes([dns[q_end], dns[q_end + 1]]);
        let question_slice = &dns[12..q_end + 4];

        let mut resp = Vec::with_capacity(64 + question_slice.len());
        resp.extend_from_slice(&dns[0..2]); // Transaction ID
        let flags: u16 = match self.dns_mode {
            DnsMode::Sinkhole => 0x8180, // Standard response, no error
            DnsMode::NxDomain => 0x8183, // NXDOMAIN
        };
        resp.extend_from_slice(&flags.to_be_bytes());
        resp.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT = 1
        let ancount: u16 = if self.dns_mode == DnsMode::Sinkhole && qtype == 1 {
            1
        } else {
            0
        };
        resp.extend_from_slice(&ancount.to_be_bytes()); // ANCOUNT
        resp.extend_from_slice(&0u32.to_be_bytes()); // NSCOUNT, ARCOUNT
        resp.extend_from_slice(question_slice);

        if ancount == 1 {
            resp.extend_from_slice(&0xC00Cu16.to_be_bytes()); // Name pointer to offset 12
            resp.extend_from_slice(&1u16.to_be_bytes()); // Type A
            resp.extend_from_slice(&1u16.to_be_bytes()); // Class IN
            resp.extend_from_slice(&60u32.to_be_bytes()); // TTL 60s
            resp.extend_from_slice(&4u16.to_be_bytes()); // RDLENGTH
            resp.extend_from_slice(&GATEWAY_IP); // Sinkhole IP
        }

        let udp_len = (8 + resp.len()) as u16;
        let mut udp = Vec::with_capacity(udp_len as usize);
        udp.extend_from_slice(&53u16.to_be_bytes());
        udp.extend_from_slice(&sport.to_be_bytes());
        udp.extend_from_slice(&udp_len.to_be_bytes());
        udp.extend_from_slice(&0u16.to_be_bytes());
        udp.extend_from_slice(&resp);
        let csum = udp_checksum(server_ip, src_ip, &udp);
        udp[6..8].copy_from_slice(&csum.to_be_bytes());
        Some(wrap_ipv4_eth(self.guest_mac, server_ip, src_ip, 17, &udp))
    }

    fn handle_tcp(&mut self, src_ip: [u8; 4], dst_ip: [u8; 4], tcp: &[u8]) -> Vec<Vec<u8>> {
        let sport = u16::from_be_bytes([tcp[0], tcp[1]]);
        let dport = u16::from_be_bytes([tcp[2], tcp[3]]);
        let seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
        let data_off = ((tcp[12] >> 4) as usize) * 4;
        if data_off < 20 || data_off > tcp.len() {
            return Vec::new();
        }
        let flags = tcp[13];
        let payload = &tcp[data_off..];

        // Agar host->guest active connection match hoti hai (dst_ip == GATEWAY_IP)
        if dst_ip == GATEWAY_IP {
            if let Some(conn) = self.conns.get_mut(&(dport, sport)) {
                if (flags & TCP_RST) != 0 {
                    conn.state = TcpState::Closed;
                    return Vec::new();
                }
                if conn.state == TcpState::SynSent && (flags & (TCP_SYN | TCP_ACK)) == (TCP_SYN | TCP_ACK) {
                    conn.guest_seq = seq.wrapping_add(1);
                    conn.state = TcpState::Established;
                    let ack = build_tcp_eth(
                        self.guest_mac,
                        GATEWAY_IP,
                        src_ip,
                        conn.host_port,
                        conn.guest_port,
                        conn.host_seq,
                        conn.guest_seq,
                        TCP_ACK,
                        &[],
                    );
                    return vec![ack];
                }
                if conn.state == TcpState::Established {
                    let mut reply = None;
                    if !payload.is_empty() {
                        // Duplicate/retransmitted segment par payload dobara append na ho
                        if seq == conn.guest_seq {
                            conn.rx_from_guest.extend(payload);
                            conn.guest_seq = conn.guest_seq.wrapping_add(payload.len() as u32);
                        }
                        reply = Some(build_tcp_eth(
                            self.guest_mac,
                            GATEWAY_IP,
                            src_ip,
                            conn.host_port,
                            conn.guest_port,
                            conn.host_seq,
                            conn.guest_seq,
                            TCP_ACK,
                            &[],
                        ));
                    }
                    if (flags & TCP_FIN) != 0 {
                        conn.guest_seq = conn.guest_seq.wrapping_add(1);
                        conn.state = TcpState::Closed;
                        reply = Some(build_tcp_eth(
                            self.guest_mac,
                            GATEWAY_IP,
                            src_ip,
                            conn.host_port,
                            conn.guest_port,
                            conn.host_seq,
                            conn.guest_seq,
                            TCP_ACK | TCP_FIN,
                            &[],
                        ));
                    }
                    return reply.into_iter().collect();
                }
            }
        }

        // NAT mode: baaki saare guest flows host sockets par relay (loopback/gateway NAT khud
        // block karta hai).
        if let Some(nat) = self.nat.as_mut() {
            let sink = Sink { guest_mac: self.guest_mac };
            return nat.on_tcp(&sink, dst_ip, tcp, GATEWAY_IP);
        }

        // Unknown / offline outbound TCP: clean RST wapas bhejo taaki guest hang na kare
        if (flags & TCP_RST) == 0 {
            let ack_num = seq.wrapping_add(payload.len() as u32).wrapping_add(u32::from((flags & TCP_SYN) != 0));
            return vec![build_tcp_eth(
                self.guest_mac,
                dst_ip,
                src_ip,
                dport,
                sport,
                0,
                ack_num,
                TCP_RST | TCP_ACK,
                &[],
            )];
        }
        Vec::new()
    }
}

/// Stateless helper (purane callers ke liye compatible).
pub fn handle_guest_frame(frame: &[u8], guest_mac: [u8; 6]) -> Option<Vec<u8>> {
    let mut net = HostNet::new(guest_mac, DnsMode::Sinkhole);
    net.on_guest_frame(frame).into_iter().next()
}

fn parse_dns_qname(dns: &[u8], mut off: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    for _ in 0..64 {
        let len = *dns.get(off)? as usize;
        off += 1;
        if len == 0 {
            return Some((labels.join("."), off));
        }
        if len > 63 || off + len > dns.len() {
            return None;
        }
        labels.push(String::from_utf8_lossy(&dns[off..off + len]).into_owned());
        off += len;
    }
    None
}

#[allow(clippy::too_many_arguments)]
/// TCP frame, optional MSS option (SYN-ACK ke liye; guest phir 1460-byte segments bhejta hai).
#[allow(clippy::too_many_arguments)]
fn build_tcp_eth_opts(
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    mss: bool,
    payload: &[u8],
) -> Vec<u8> {
    let hdr = if mss { 24 } else { 20 };
    let mut tcp = Vec::with_capacity(hdr + payload.len());
    tcp.extend_from_slice(&sport.to_be_bytes());
    tcp.extend_from_slice(&dport.to_be_bytes());
    tcp.extend_from_slice(&seq.to_be_bytes());
    tcp.extend_from_slice(&ack.to_be_bytes());
    tcp.push(((hdr / 4) as u8) << 4);
    tcp.push(flags);
    tcp.extend_from_slice(&65535u16.to_be_bytes()); // window
    tcp.extend_from_slice(&0u16.to_be_bytes()); // checksum placeholder
    tcp.extend_from_slice(&0u16.to_be_bytes()); // urgent pointer
    if mss {
        tcp.extend_from_slice(&[2, 4]);
        tcp.extend_from_slice(&(crate::nat::MSS as u16).to_be_bytes());
    }
    tcp.extend_from_slice(payload);
    let csum = tcp_checksum(src_ip, dst_ip, &tcp);
    tcp[16..18].copy_from_slice(&csum.to_be_bytes());
    wrap_ipv4_eth(dst_mac, src_ip, dst_ip, 6, &tcp)
}

fn build_tcp_eth(
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    payload: &[u8],
) -> Vec<u8> {
    let mut tcp = Vec::with_capacity(20 + payload.len());
    tcp.extend_from_slice(&sport.to_be_bytes());
    tcp.extend_from_slice(&dport.to_be_bytes());
    tcp.extend_from_slice(&seq.to_be_bytes());
    tcp.extend_from_slice(&ack.to_be_bytes());
    tcp.push(0x50); // data offset = 5 (20 bytes)
    tcp.push(flags);
    tcp.extend_from_slice(&65535u16.to_be_bytes()); // window
    tcp.extend_from_slice(&0u16.to_be_bytes()); // checksum placeholder
    tcp.extend_from_slice(&0u16.to_be_bytes()); // urgent pointer
    tcp.extend_from_slice(payload);

    let csum = tcp_checksum(src_ip, dst_ip, &tcp);
    tcp[16..18].copy_from_slice(&csum.to_be_bytes());
    wrap_ipv4_eth(dst_mac, src_ip, dst_ip, 6, &tcp)
}

pub fn udp_checksum(src_ip: [u8; 4], dst_ip: [u8; 4], udp: &[u8]) -> u16 {
    let mut pseudo = Vec::with_capacity(12 + udp.len());
    pseudo.extend_from_slice(&src_ip);
    pseudo.extend_from_slice(&dst_ip);
    pseudo.push(0);
    pseudo.push(17); // UDP proto
    pseudo.extend_from_slice(&(udp.len() as u16).to_be_bytes());
    pseudo.extend_from_slice(udp);
    let csum = internet_checksum(&pseudo);
    if csum == 0 {
        0xFFFF
    } else {
        csum
    }
}

pub fn tcp_checksum(src_ip: [u8; 4], dst_ip: [u8; 4], tcp: &[u8]) -> u16 {
    let mut pseudo = Vec::with_capacity(12 + tcp.len());
    pseudo.extend_from_slice(&src_ip);
    pseudo.extend_from_slice(&dst_ip);
    pseudo.push(0);
    pseudo.push(6); // TCP proto
    pseudo.extend_from_slice(&(tcp.len() as u16).to_be_bytes());
    pseudo.extend_from_slice(tcp);
    internet_checksum(&pseudo)
}

fn handle_arp(arp: &[u8], guest_mac: [u8; 6]) -> Option<Vec<u8>> {
    if arp.len() < 28 {
        return None;
    }
    let oper = u16::from_be_bytes([arp[6], arp[7]]);
    if oper != 1 {
        return None;
    }
    let sha: [u8; 6] = arp[8..14].try_into().ok()?;
    let spa: [u8; 4] = arp[14..18].try_into().ok()?;
    let tpa: [u8; 4] = arp[24..28].try_into().ok()?;
    // Proxy ARP: RIL cellular-style /32 address deta hai aur `default dev eth0` route banta
    // hai, to guest har destination ke liye ARP karta hai. Guest ke apne IP (DAD/gratuitous)
    // aur 0.0.0.0 ko chhod kar sabka jawab gateway MAC se (slirp/passt jaisa).
    // Exception: modem gateway = guest ka apna IP (RIL /32 deta hai, to sirf yahi gateway
    // on-link hota hai). Kernel phir "who-has 10.0.2.15 tell 10.0.2.15" poochta hai — uska
    // jawab gateway MAC se, taaki packets NAT tak jaayen. DAD probes (spa 0.0.0.0) ignore.
    let self_gateway = tpa == GUEST_IP && spa == GUEST_IP;
    if !self_gateway && (tpa == GUEST_IP || tpa == [0, 0, 0, 0] || spa == tpa) {
        return None;
    }

    let mut out = Vec::with_capacity(42);
    out.extend_from_slice(&sha);
    out.extend_from_slice(&GATEWAY_MAC);
    out.extend_from_slice(&ETHERTYPE_ARP.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
    out.push(6);
    out.push(4);
    out.extend_from_slice(&2u16.to_be_bytes());
    out.extend_from_slice(&GATEWAY_MAC);
    out.extend_from_slice(&tpa);
    out.extend_from_slice(&guest_mac);
    out.extend_from_slice(&spa);
    Some(out)
}

fn handle_dhcp(bootp: &[u8], guest_mac: [u8; 6]) -> Option<Vec<u8>> {
    if bootp.len() < 240 || bootp[0] != 1 {
        return None;
    }
    if bootp[236..240] != [99, 130, 83, 99] {
        return None;
    }
    let xid = &bootp[4..8];
    let chaddr = &bootp[28..34];
    let msg_type = find_dhcp_msg_type(&bootp[240..])?;
    let reply_type = match msg_type {
        1 => 2u8, // DISCOVER -> OFFER
        3 => 5u8, // REQUEST -> ACK
        _ => return None,
    };

    let mut dhcp = vec![0u8; 240];
    dhcp[0] = 2;
    dhcp[1] = 1;
    dhcp[2] = 6;
    dhcp[4..8].copy_from_slice(xid);
    dhcp[10..12].copy_from_slice(&bootp[10..12]); // Broadcast flag preserve karo
    dhcp[16..20].copy_from_slice(&GUEST_IP);
    dhcp[20..24].copy_from_slice(&GATEWAY_IP);
    dhcp[28..34].copy_from_slice(chaddr);
    dhcp[236..240].copy_from_slice(&[99, 130, 83, 99]);

    dhcp.extend_from_slice(&[53, 1, reply_type]);
    dhcp.extend_from_slice(&[54, 4]);
    dhcp.extend_from_slice(&GATEWAY_IP);
    dhcp.extend_from_slice(&[51, 4]);
    dhcp.extend_from_slice(&3600u32.to_be_bytes());
    dhcp.extend_from_slice(&[1, 4]);
    dhcp.extend_from_slice(&SUBNET_MASK);
    dhcp.extend_from_slice(&[3, 4]);
    dhcp.extend_from_slice(&GATEWAY_IP);
    dhcp.extend_from_slice(&[6, 4]);
    dhcp.extend_from_slice(&DNS_IP);
    dhcp.push(255);

    let broadcast = (bootp[10] & 0x80) != 0;
    let dst_mac = if broadcast { [0xFF; 6] } else { guest_mac };
    let dst_ip = if broadcast { [255, 255, 255, 255] } else { GUEST_IP };

    let udp_len = (8 + dhcp.len()) as u16;
    let mut udp = Vec::with_capacity(udp_len as usize);
    udp.extend_from_slice(&67u16.to_be_bytes());
    udp.extend_from_slice(&68u16.to_be_bytes());
    udp.extend_from_slice(&udp_len.to_be_bytes());
    udp.extend_from_slice(&0u16.to_be_bytes());
    udp.extend_from_slice(&dhcp);
    let csum = udp_checksum(GATEWAY_IP, dst_ip, &udp);
    udp[6..8].copy_from_slice(&csum.to_be_bytes());

    Some(wrap_ipv4_eth(dst_mac, GATEWAY_IP, dst_ip, 17, &udp))
}

fn find_dhcp_msg_type(mut opts: &[u8]) -> Option<u8> {
    while !opts.is_empty() {
        let code = opts[0];
        if code == 255 {
            break;
        }
        if code == 0 {
            opts = &opts[1..];
            continue;
        }
        if opts.len() < 2 {
            break;
        }
        let len = opts[1] as usize;
        if opts.len() < 2 + len {
            break;
        }
        if code == 53 && len >= 1 {
            return Some(opts[2]);
        }
        opts = &opts[2 + len..];
    }
    None
}

fn wrap_ipv4_eth(dst_mac: [u8; 6], src_ip: [u8; 4], dst_ip: [u8; 4], proto: u8, body: &[u8]) -> Vec<u8> {
    let total = (20 + body.len()) as u16;
    let mut ip = [0u8; 20];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&total.to_be_bytes());
    ip[8] = 64;
    ip[9] = proto;
    ip[12..16].copy_from_slice(&src_ip);
    ip[16..20].copy_from_slice(&dst_ip);
    let csum = internet_checksum(&ip);
    ip[10..12].copy_from_slice(&csum.to_be_bytes());

    let mut eth = Vec::with_capacity(14 + 20 + body.len());
    eth.extend_from_slice(&dst_mac);
    eth.extend_from_slice(&GATEWAY_MAC);
    eth.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
    eth.extend_from_slice(&ip);
    eth.extend_from_slice(body);
    eth
}

pub fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u16::from_be_bytes([data[i], data[i + 1]]) as u32;
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arp_request(gmac: [u8; 6], spa: [u8; 4], tpa: [u8; 4]) -> Vec<u8> {
        let mut arp = Vec::new();
        arp.extend_from_slice(&[0xFF; 6]);
        arp.extend_from_slice(&gmac);
        arp.extend_from_slice(&ETHERTYPE_ARP.to_be_bytes());
        arp.extend_from_slice(&1u16.to_be_bytes());
        arp.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
        arp.extend_from_slice(&[6, 4, 0, 1]);
        arp.extend_from_slice(&gmac);
        arp.extend_from_slice(&spa);
        arp.extend_from_slice(&[0; 6]);
        arp.extend_from_slice(&tpa);
        arp
    }

    #[test]
    fn proxy_arp_answers_remote_and_self_gateway_but_not_dad() {
        let gmac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        // Any remote IP (point-to-point default route) -> gateway MAC.
        let r = handle_guest_frame(&arp_request(gmac, GUEST_IP, [8, 8, 8, 8]), gmac).unwrap();
        assert_eq!(&r[22..28], &GATEWAY_MAC);
        // Self-gateway resolution (default via 10.0.2.15) -> gateway MAC.
        let r = handle_guest_frame(&arp_request(gmac, GUEST_IP, GUEST_IP), gmac).unwrap();
        assert_eq!(&r[22..28], &GATEWAY_MAC);
        // DAD probe (spa 0.0.0.0) for our IP must stay unanswered (no false conflict).
        assert!(handle_guest_frame(&arp_request(gmac, [0; 4], GUEST_IP), gmac).is_none());
        // Gratuitous announcement for another address: ignored.
        assert!(handle_guest_frame(&arp_request(gmac, [10, 0, 2, 9], [10, 0, 2, 9]), gmac).is_none());
    }

    #[test]
    fn responds_to_arp_and_icmp_ping() {
        let gmac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let mut arp = Vec::new();
        arp.extend_from_slice(&[0xFF; 6]);
        arp.extend_from_slice(&gmac);
        arp.extend_from_slice(&ETHERTYPE_ARP.to_be_bytes());
        arp.extend_from_slice(&1u16.to_be_bytes());
        arp.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
        arp.extend_from_slice(&[6, 4, 0, 1]);
        arp.extend_from_slice(&gmac);
        arp.extend_from_slice(&GUEST_IP);
        arp.extend_from_slice(&[0; 6]);
        arp.extend_from_slice(&GATEWAY_IP);

        let reply = handle_guest_frame(&arp, gmac).unwrap();
        assert_eq!(&reply[0..6], &gmac);
        assert_eq!(&reply[6..12], &GATEWAY_MAC);
        assert_eq!(u16::from_be_bytes([reply[20], reply[21]]), 2);

        let mut icmp = vec![8, 0, 0, 0, 0, 1, 0, 1, b'h', b'i'];
        let c = internet_checksum(&icmp);
        icmp[2..4].copy_from_slice(&c.to_be_bytes());
        let ping = wrap_ipv4_eth(GATEWAY_MAC, GUEST_IP, GATEWAY_IP, 1, &icmp);
        let pong = handle_guest_frame(&ping, gmac).unwrap();
        assert_eq!(pong[34], 0);
    }

    #[test]
    fn logs_dns_query_and_returns_sinkhole_ip() {
        let gmac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let mut host = HostNet::new(gmac, DnsMode::Sinkhole);

        // DNS query for "c2.evil.test" (type A)
        let mut dns = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
        dns.extend_from_slice(b"\x02c2\x04evil\x04test\x00");
        dns.extend_from_slice(&[0, 1, 0, 1]); // Type A, Class IN

        let udp_len = (8 + dns.len()) as u16;
        let mut udp = Vec::new();
        udp.extend_from_slice(&50000u16.to_be_bytes());
        udp.extend_from_slice(&53u16.to_be_bytes());
        udp.extend_from_slice(&udp_len.to_be_bytes());
        udp.extend_from_slice(&0u16.to_be_bytes());
        udp.extend_from_slice(&dns);

        let frame = wrap_ipv4_eth(GATEWAY_MAC, GUEST_IP, DNS_IP, 17, &udp);
        let replies = host.on_guest_frame(&frame);
        assert_eq!(host.dns_queries, vec!["c2.evil.test"]);
        assert_eq!(replies.len(), 1);
        // Last 4 bytes of DNS A answer = GATEWAY_IP (10.0.2.2)
        let r = &replies[0];
        assert_eq!(&r[r.len() - 4..], &GATEWAY_IP);
    }

    #[test]
    fn tcp_adbd_bridge_handshake_and_data_exchange() {
        let gmac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let mut host = HostNet::new(gmac, DnsMode::Sinkhole);
        let (cid, syn_eth) = host.connect_guest(5555);
        assert_eq!(host.tcp_state(cid), Some(TcpState::SynSent));
        let host_port = u16::from_be_bytes([syn_eth[34], syn_eth[35]]);
        assert_eq!(u16::from_be_bytes([syn_eth[36], syn_eth[37]]), 5555);

        // Guest replies with SYN-ACK
        let syn_ack = build_tcp_eth(
            GATEWAY_MAC,
            GUEST_IP,
            GATEWAY_IP,
            5555,
            host_port,
            0x2000_0000,
            0x1000_1001,
            TCP_SYN | TCP_ACK,
            &[],
        );
        let acks = host.on_guest_frame(&syn_ack);
        assert_eq!(acks.len(), 1);
        assert_eq!(host.tcp_state(cid), Some(TcpState::Established));

        // Host sends CNXN payload, guest sends OKAY
        assert!(host.send_tcp(cid, b"CNXN").is_some());
        let guest_data = build_tcp_eth(
            GATEWAY_MAC,
            GUEST_IP,
            GATEWAY_IP,
            5555,
            host_port,
            0x2000_0001,
            0x1000_1005,
            TCP_ACK | TCP_PSH,
            b"OKAY",
        );
        let _ = host.on_guest_frame(&guest_data);
        assert_eq!(host.poll_tcp(cid).as_deref(), Some(b"OKAY".as_slice()));
    }

    #[test]
    fn dhcp_discover_and_request_return_offer_and_ack() {
        let gmac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let mut host = HostNet::new(gmac, DnsMode::Sinkhole);

        for (req_type, expected_reply) in [(1u8, 2u8), (3u8, 5u8)] {
            let mut bootp = vec![0u8; 240];
            bootp[0] = 1; // BOOTREQUEST
            bootp[1] = 1;
            bootp[2] = 6;
            bootp[4..8].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
            bootp[28..34].copy_from_slice(&gmac);
            bootp[236..240].copy_from_slice(&[99, 130, 83, 99]);
            bootp.extend_from_slice(&[53, 1, req_type, 255]);

            let udp_len = (8 + bootp.len()) as u16;
            let mut udp = Vec::new();
            udp.extend_from_slice(&68u16.to_be_bytes());
            udp.extend_from_slice(&67u16.to_be_bytes());
            udp.extend_from_slice(&udp_len.to_be_bytes());
            udp.extend_from_slice(&0u16.to_be_bytes());
            udp.extend_from_slice(&bootp);

            let frame = wrap_ipv4_eth([0xFF; 6], [0, 0, 0, 0], [255, 255, 255, 255], 17, &udp);
            let replies = host.on_guest_frame(&frame);
            assert_eq!(replies.len(), 1);
            let r = &replies[0];
            // Eth(14) + IP(20) + UDP(8) = 42, BOOTP yiaddr at +16..+20, DHCP opt 53 at 42+240+2
            assert_eq!(&r[42 + 16..42 + 20], &GUEST_IP);
            assert_eq!(r[42 + 240 + 2], expected_reply);
            // Non-zero UDP checksum
            assert_ne!(&r[40..42], &[0, 0]);
        }
    }

    #[test]
    fn tcp_adbd_rst_and_retransmit_handling() {
        let gmac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let mut host = HostNet::new(gmac, DnsMode::Sinkhole);
        let (cid1, syn1) = host.connect_guest(5555);
        let hp1 = u16::from_be_bytes([syn1[34], syn1[35]]);
        let rst = build_tcp_eth(
            GATEWAY_MAC,
            GUEST_IP,
            GATEWAY_IP,
            5555,
            hp1,
            0,
            0x1000_1001,
            TCP_RST | TCP_ACK,
            &[],
        );
        assert!(host.on_guest_frame(&rst).is_empty());
        assert_eq!(host.tcp_state(cid1), Some(TcpState::Closed));

        // Duplicate segment in Established should not duplicate payload
        let (cid2, syn2) = host.connect_guest(5555);
        let hp2 = u16::from_be_bytes([syn2[34], syn2[35]]);
        let syn_ack = build_tcp_eth(
            GATEWAY_MAC,
            GUEST_IP,
            GATEWAY_IP,
            5555,
            hp2,
            0x3000_0000,
            0x1000_2001,
            TCP_SYN | TCP_ACK,
            &[],
        );
        assert_eq!(host.on_guest_frame(&syn_ack).len(), 1);
        let data = build_tcp_eth(
            GATEWAY_MAC,
            GUEST_IP,
            GATEWAY_IP,
            5555,
            hp2,
            0x3000_0001,
            0x1000_2001,
            TCP_ACK | TCP_PSH,
            b"PING",
        );
        assert_eq!(host.on_guest_frame(&data).len(), 1);
        assert_eq!(host.on_guest_frame(&data).len(), 1); // duplicate
        assert_eq!(host.poll_tcp(cid2).as_deref(), Some(b"PING".as_slice()));
    }
}
