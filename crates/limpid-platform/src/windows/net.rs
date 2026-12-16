use std::{
    io,
    net::{IpAddr, SocketAddr, TcpStream},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
        TCP_TABLE_OWNER_PID_CONNECTIONS,
    },
    Networking::WinSock::AF_INET,
    Security::{EqualSid, TOKEN_USER},
    System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
};

use super::ipc::token_user_of;

/// Whether the process at the other end of `stream`, a loopback TCP
/// connection this process accepted, runs as the same user. Windows keeps
/// each connection's owning process; that process's token names its user.
pub fn tcp_peer_is_this_user(stream: &TcpStream) -> io::Result<bool> {
    let (SocketAddr::V4(local), SocketAddr::V4(peer)) = (stream.local_addr()?, stream.peer_addr()?)
    else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "only IPv4 loopback connections are checked",
        ));
    };
    if !IpAddr::V4(*peer.ip()).is_loopback() {
        return Ok(false);
    }
    let rows = tcp_connections()?;
    // The peer's row: its local end is our remote end, and the other way round.
    let Some(row) = rows.iter().find(|row| {
        row.dwLocalAddr == u32::from_ne_bytes(peer.ip().octets())
            && port(row.dwLocalPort) == peer.port()
            && row.dwRemoteAddr == u32::from_ne_bytes(local.ip().octets())
            && port(row.dwRemotePort) == local.port()
    }) else {
        return Ok(false);
    };
    same_user_as_process(row.dwOwningPid)
}

/// A port as the TCP table holds it: network order in the low 16 bits.
fn port(raw: u32) -> u16 {
    u16::from_be(raw as u16)
}

/// Every IPv4 TCP connection on this machine with its owning process.
fn tcp_connections() -> io::Result<Vec<MIB_TCPROW_OWNER_PID>> {
    let mut size = 0u32;
    let mut buffer: Vec<u64> = Vec::new();
    // The table can grow between the size query and the read; try again.
    for _ in 0..5 {
        // SAFETY: `buffer` holds `size` bytes (none on the first call, which
        // only asks for the size).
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
            buffer = vec![0u64; (size as usize).div_ceil(8)];
            continue;
        }
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        if buffer.is_empty() {
            return Ok(Vec::new());
        }
        let table = buffer.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
        // SAFETY: the call filled `buffer` with a table of `dwNumEntries`
        // rows; the u64 buffer is aligned for it.
        let rows = unsafe {
            let count = (*table).dwNumEntries as usize;
            std::slice::from_raw_parts((*table).table.as_ptr(), count).to_vec()
        };
        return Ok(rows);
    }
    Err(io::Error::other("the TCP table kept growing"))
}

/// Whether process `pid` runs as the user this process runs as.
fn same_user_as_process(pid: u32) -> io::Result<bool> {
    // SAFETY: a plain open; the handle is closed below.
    let process: HANDLE = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        // A process of another user (or one that has gone) cannot be opened.
        return Ok(false);
    }
    let theirs = token_user_of(process);
    // SAFETY: opened above, closed once.
    unsafe { CloseHandle(process) };
    let theirs = theirs?;
    let ours = super::ipc::token_user()?;
    // SAFETY: both buffers hold a TOKEN_USER whose SID points into them.
    let equal = unsafe {
        EqualSid(
            (*theirs.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            (*ours.as_ptr().cast::<TOKEN_USER>()).User.Sid,
        )
    };
    Ok(equal != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn should_know_a_connection_from_this_process_is_this_user() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        assert!(tcp_peer_is_this_user(&accepted).unwrap());
    }

    #[test]
    fn should_read_a_port_in_network_order() {
        assert_eq!(port(u32::from(8080u16.to_be())), 8080);
        assert_eq!(port(u32::from(1u16.to_be())), 1);
        assert_eq!(port(u32::from(65535u16.to_be())), 65535);
    }
}
