use std::{
    io,
    net::{SocketAddr, SocketAddrV4, TcpStream},
};

/// Whether the process at the other end of `stream`, a loopback TCP
/// connection this process accepted, runs as the same user. Linux lists each
/// connection's owner in `/proc/net/tcp`; other Unix systems are not
/// supported (the bridge uses a Unix socket there).
pub fn tcp_peer_is_this_user(stream: &TcpStream) -> io::Result<bool> {
    let (SocketAddr::V4(local), SocketAddr::V4(peer)) = (stream.local_addr()?, stream.peer_addr()?)
    else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "only IPv4 loopback connections are checked",
        ));
    };
    if !peer.ip().is_loopback() {
        return Ok(false);
    }
    if !cfg!(target_os = "linux") {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the owner of a TCP connection is known only on Linux",
        ));
    }
    let table = std::fs::read_to_string("/proc/net/tcp")?;
    // SAFETY: getuid cannot fail.
    let ours = unsafe { libc::getuid() };
    Ok(owner_in_table(&table, peer, local) == Some(ours))
}

/// The uid that owns the connection from `from` to `to` in a
/// `/proc/net/tcp` listing.
fn owner_in_table(table: &str, from: SocketAddrV4, to: SocketAddrV4) -> Option<u32> {
    let (from, to) = (proc_address(from), proc_address(to));
    table.lines().skip(1).find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (local, remote, uid) = (fields.get(1)?, fields.get(2)?, fields.get(7)?);
        (local.eq_ignore_ascii_case(&from) && remote.eq_ignore_ascii_case(&to))
            .then(|| uid.parse().ok())
            .flatten()
    })
}

/// An address as `/proc/net/tcp` writes it: the IPv4 address as the
/// kernel's 32-bit value in hex, a colon, the port in hex.
fn proc_address(address: SocketAddrV4) -> String {
    format!(
        "{:08X}:{:04X}",
        u32::from_ne_bytes(address.ip().octets()),
        address.port()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener};

    fn at(port: u16) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)
    }

    #[test]
    fn should_find_the_owner_of_one_direction_of_a_connection_in_the_table() {
        let loopback = format!("{:08X}", u32::from_ne_bytes([127, 0, 0, 1]));
        let table = format!(
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
             \x20  0: {loopback}:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1 1 0 100 0 0 10 0\n\
             \x20  1: {loopback}:D431 {loopback}:1F90 01 00000000:00000000 00:00000000 00000000  1000        0 2 1 0 20 4 30 10 -1\n\
             \x20  2: {loopback}:1F90 {loopback}:D431 01 00000000:00000000 00:00000000 00000000  1001        0 3 1 0 20 4 30 10 -1\n"
        );
        assert_eq!(owner_in_table(&table, at(0xD431), at(8080)), Some(1000));
        assert_eq!(owner_in_table(&table, at(8080), at(0xD431)), Some(1001));
        assert_eq!(owner_in_table(&table, at(1), at(8080)), None);
        assert_eq!(owner_in_table("", at(1), at(2)), None);
        assert_eq!(owner_in_table("header\n garbage\n", at(1), at(2)), None);
    }

    #[test]
    fn should_know_a_connection_from_this_process_is_this_user_on_linux() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        let checked = tcp_peer_is_this_user(&accepted);
        if cfg!(target_os = "linux") {
            assert!(checked.unwrap());
        } else {
            assert_eq!(checked.unwrap_err().kind(), io::ErrorKind::Unsupported);
        }
    }
}
