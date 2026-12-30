//! Who is on the other end of a connection to one of this app's private loopback ports.
//!
//! The built-in browser and the system desktop client reach the remote network through
//! an unauthenticated local port. Other accounts on the same computer can connect to it
//! as well, and must not get into the user's SSH session that way.
use std::net::SocketAddr;

/// `false` only when the client is known to belong to another user. The lookup itself
/// can fail on an unusual system, which a client cannot influence.
pub fn may_use_private_port(listener: SocketAddr, client: SocketAddr) -> bool {
    if !client.ip().is_loopback() {
        return false;
    }
    platform::same_user(listener, client).unwrap_or(true)
}

#[cfg(target_os = "linux")]
mod platform {
    use std::net::{IpAddr, SocketAddr};

    pub(super) fn same_user(listener: SocketAddr, client: SocketAddr) -> Option<bool> {
        let table = std::fs::read_to_string("/proc/net/tcp").ok()?;
        let uid = owner(&table, client, listener)?;
        Some(uid == rustix::process::geteuid().as_raw())
    }

    pub(super) fn owner(table: &str, local: SocketAddr, remote: SocketAddr) -> Option<u32> {
        let encode = |address: SocketAddr| match address.ip() {
            IpAddr::V4(ip) => {
                Some(format!("{:08X}:{:04X}", u32::from_ne_bytes(ip.octets()), address.port()))
            }
            IpAddr::V6(_) => None,
        };
        let (local, remote) = (encode(local)?, encode(remote)?);
        table.lines().skip(1).find_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            (fields.len() > 7 && fields[1] == local && fields[2] == remote)
                .then(|| fields[7].parse().ok())
                .flatten()
        })
    }
}

#[cfg(windows)]
mod platform {
    use std::net::{IpAddr, SocketAddr};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::{ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, GetLastError},
        NetworkManagement::IpHelper::{
            GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
        },
        Networking::WinSock::AF_INET,
        Security::{
            EqualSid, GetTokenInformation, SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        System::RemoteDesktop::ProcessIdToSessionId,
        System::Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    };

    pub(super) fn same_user(listener: SocketAddr, client: SocketAddr) -> Option<bool> {
        let pid = owner(client, listener)?;
        if pid == std::process::id() {
            return Some(true);
        }
        same_user_process(pid)
    }

    fn owner(local: SocketAddr, remote: SocketAddr) -> Option<u32> {
        let (IpAddr::V4(local_ip), IpAddr::V4(remote_ip)) = (local.ip(), remote.ip()) else {
            return None;
        };
        // The table can grow between the two calls.
        let mut size = 16 * 1024u32;
        for _ in 0..4 {
            let mut buffer = vec![0u32; (size as usize).div_ceil(4)];
            size = (buffer.len() * 4) as u32;
            // SAFETY: the buffer is writable, aligned and `size` bytes long.
            let status = unsafe {
                GetExtendedTcpTable(
                    buffer.as_mut_ptr().cast(),
                    &mut size,
                    0,
                    u32::from(AF_INET),
                    TCP_TABLE_OWNER_PID_CONNECTIONS,
                    0,
                )
            };
            if status == ERROR_INSUFFICIENT_BUFFER {
                size = size.saturating_add(4 * 1024);
                continue;
            }
            if status != 0 {
                return None;
            }
            // The rows follow the count. Both consist of u32 fields only.
            let fields = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
            let count = buffer[0] as usize;
            return buffer[1..].chunks_exact(fields).take(count).find_map(|row| {
                // state, local address, local port, remote address, remote port, pid
                let port = |value: u32| u16::from_be(value as u16);
                (row[1] == u32::from_ne_bytes(local_ip.octets())
                    && port(row[2]) == local.port()
                    && row[3] == u32::from_ne_bytes(remote_ip.octets())
                    && port(row[4]) == remote.port())
                .then_some(row[5])
            });
        }
        None
    }

    #[repr(C)]
    #[derive(Default)]
    struct User {
        info: TOKEN_USER,
        // The SID pointer returned by GetTokenInformation points into this buffer.
        sid: [u32; SECURITY_MAX_SID_SIZE as usize / 4],
    }

    fn same_user_process(pid: u32) -> Option<bool> {
        // SAFETY: owned handles close once, and neither output buffer moves until
        // EqualSid has consumed both embedded pointers.
        unsafe {
            let peer = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if peer.is_null() {
                // Processes of the same user can always be queried.
                return (GetLastError() == ERROR_ACCESS_DENIED).then_some(false);
            }
            let peer = OwnedHandle::from_raw_handle(peer);
            let mut own = User::default();
            let mut other = User::default();
            for (process, user) in [
                (GetCurrentProcess(), &mut own),
                (peer.as_raw_handle(), &mut other),
            ] {
                let mut token = std::ptr::null_mut();
                if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
                    // The browser's own sandboxed processes may refuse this, and so do
                    // services. Only the browser runs in this desktop session.
                    let (mut ours, mut theirs) = (0, 0);
                    return (ProcessIdToSessionId(std::process::id(), &mut ours) != 0
                        && ProcessIdToSessionId(pid, &mut theirs) != 0)
                        .then_some(ours == theirs);
                }
                let token = OwnedHandle::from_raw_handle(token);
                let mut length = 0;
                if GetTokenInformation(
                    token.as_raw_handle(),
                    TokenUser,
                    std::ptr::from_mut(user).cast(),
                    size_of::<User>() as u32,
                    &mut length,
                ) == 0
                {
                    return None;
                }
            }
            Some(EqualSid(own.info.User.Sid, other.info.User.Sid) != 0)
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    pub(super) fn same_user(_: std::net::SocketAddr, _: std::net::SocketAddr) -> Option<bool> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn own_clients_are_accepted_and_remote_addresses_are_not() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let _client = tokio::net::TcpStream::connect(address).await.unwrap();
        let (_server, peer) = listener.accept().await.unwrap();
        assert_eq!(platform::same_user(address, peer), cfg!(any(target_os = "linux", windows)).then_some(true));
        assert!(may_use_private_port(address, peer));
        assert!(!may_use_private_port(address, "192.0.2.1:4000".parse().unwrap()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_owner_is_read_from_the_client_side_of_the_connection() {
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100007F:1F90 0100007F:C350 01 00000000:00000000 00:00000000 00000000  1000        0 1 1\n\
   1: 0100007F:C350 0100007F:1F90 01 00000000:00000000 00:00000000 00000000  1001        0 2 1\n";
        let listener = "127.0.0.1:8080".parse().unwrap();
        let client = "127.0.0.1:50000".parse().unwrap();
        #[cfg(target_endian = "little")]
        assert_eq!(platform::owner(table, client, listener), Some(1001));
        assert_eq!(platform::owner(table, "127.0.0.1:50001".parse().unwrap(), listener), None);
    }
}
