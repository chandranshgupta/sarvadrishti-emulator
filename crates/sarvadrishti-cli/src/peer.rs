//! Loopback TCP ke doosre sire par kaunsa Windows user hai.
//!
//! adb bridge aur "phone chal raha hai" check isse use karte hain: doosre user account ka process
//! na bridge se guest me ghus sake, na adb port pakad kar phone ban sake. Same user ke processes
//! ek hi trust domain me hain - unse bachav ka daava nahi. Lookup fail ho to "nahi" (fail closed).

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::net::{SocketAddr, TcpStream};

    type Handle = isize;

    const AF_INET: u32 = 2;
    const TCP_TABLE_OWNER_PID_ALL: u32 = 5;
    const STATE_LISTEN: u32 = 2;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const TOKEN_QUERY: u32 = 0x8;
    const TOKEN_USER: u32 = 1;

    /// `MIB_TCPROW_OWNER_PID`; ports network byte order me hote hain.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Row {
        state: u32,
        local_addr: u32,
        local_port: u32,
        remote_addr: u32,
        remote_port: u32,
        pid: u32,
    }

    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetExtendedTcpTable(table: *mut c_void, size: *mut u32, order: i32, family: u32, class: u32, reserved: u32) -> u32;
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
        fn GetTokenInformation(token: Handle, class: u32, info: *mut c_void, len: u32, needed: *mut u32) -> i32;
        fn EqualSid(a: *const c_void, b: *const c_void) -> i32;
    }
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn GetCurrentProcess() -> Handle;
        fn CloseHandle(h: Handle) -> i32;
    }

    fn rows() -> Vec<Row> {
        let mut size = 0u32;
        // Table badal sakti hai: size poochho, phir bharo; kuch baar koshish.
        for _ in 0..4 {
            // u32 buffer = sahi alignment.
            let mut buf = vec![0u32; (size as usize).div_ceil(4).max(1)];
            // SAFETY: buffer `size` bytes ka hai; API zyada chahiye to 122 lautata hai.
            let rc = unsafe {
                GetExtendedTcpTable(buf.as_mut_ptr().cast(), &mut size, 0, AF_INET, TCP_TABLE_OWNER_PID_ALL, 0)
            };
            if rc == 0 {
                let n = (buf[0] as usize).min((buf.len() - 1) / 6);
                return buf[1..1 + n * 6]
                    .chunks_exact(6)
                    .map(|r| Row { state: r[0], local_addr: r[1], local_port: r[2], remote_addr: r[3], remote_port: r[4], pid: r[5] })
                    .collect();
            }
        }
        Vec::new()
    }

    fn port(raw: u32) -> u16 {
        u16::from_be(raw as u16)
    }

    /// Process token ka `TOKEN_USER` blob (pehla field SID pointer hai).
    fn token_user(process: Handle) -> Option<Vec<u64>> {
        let mut token: Handle = 0;
        // SAFETY: out pointer valid; token neeche band hota hai.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return None;
        }
        let mut buf = vec![0u64; 32];
        let mut needed = 0u32;
        // SAFETY: buffer 256 bytes, TOKEN_USER + max SID usme aa jata hai.
        let ok = unsafe { GetTokenInformation(token, TOKEN_USER, buf.as_mut_ptr().cast(), 256, &mut needed) };
        // SAFETY: token hamara khola hua hai.
        unsafe { CloseHandle(token) };
        (ok != 0).then_some(buf)
    }

    fn pid_is_same_user(pid: u32) -> bool {
        // SAFETY: fail hone par null; handle neeche band hota hai.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process == 0 {
            return false;
        }
        let theirs = token_user(process);
        // SAFETY: handle hamara hai.
        unsafe { CloseHandle(process) };
        // SAFETY: pseudo handle, band nahi karna.
        let mine = token_user(unsafe { GetCurrentProcess() });
        match (theirs, mine) {
            // SAFETY: dono blobs zinda hain aur pehla word unke andar ke SID ka pointer hai.
            (Some(a), Some(b)) => unsafe { EqualSid(a[0] as usize as *const c_void, b[0] as usize as *const c_void) != 0 },
            _ => false,
        }
    }

    /// Accept hue loopback stream ka client process isi user ka hai?
    pub fn client_is_same_user(stream: &TcpStream) -> bool {
        let (Ok(SocketAddr::V4(client)), Ok(SocketAddr::V4(server))) = (stream.peer_addr(), stream.local_addr()) else {
            return false;
        };
        rows()
            .iter()
            .find(|r| {
                port(r.local_port) == client.port()
                    && port(r.remote_port) == server.port()
                    && r.local_addr == u32::from_ne_bytes(client.ip().octets())
                    && r.remote_addr == u32::from_ne_bytes(server.ip().octets())
            })
            .is_some_and(|r| pid_is_same_user(r.pid))
    }

    /// `127.0.0.1:<port>` par jo sun raha hai, kya woh isi user ka hai?
    pub fn listener_is_same_user(wanted: u16) -> bool {
        rows()
            .iter()
            .filter(|r| r.state == STATE_LISTEN && port(r.local_port) == wanted)
            .any(|r| pid_is_same_user(r.pid))
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn client_is_same_user(_stream: &std::net::TcpStream) -> bool {
        true
    }
    pub fn listener_is_same_user(_port: u16) -> bool {
        true
    }
}

pub use imp::{client_is_same_user, listener_is_same_user};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_loopback_connection_is_recognised() {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let _client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (server_side, _) = l.accept().unwrap();
        assert!(client_is_same_user(&server_side));
        assert!(listener_is_same_user(port));
    }
}
