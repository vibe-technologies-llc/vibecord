use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
};

use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS},
    NetworkManagement::IpHelper::{GetTcpTable2, MIB_TCP_STATE_ESTAB, MIB_TCPROW2, MIB_TCPTABLE2},
};

pub(super) fn owner(peer: SocketAddr, port: u16) -> io::Result<Option<u32>> {
    if peer.ip() != Ipv4Addr::LOCALHOST {
        return Ok(None);
    }

    let mut buffer = vec![0u32; 1024];

    loop {
        let mut bytes = size_of_val(buffer.as_slice()) as u32;
        let table = buffer.as_mut_ptr().cast::<MIB_TCPTABLE2>();

        let result = unsafe { GetTcpTable2(table, &mut bytes, 0) };

        match result {
            ERROR_INSUFFICIENT_BUFFER => {
                buffer.resize((bytes as usize).div_ceil(size_of::<u32>()), 0);
            }

            ERROR_SUCCESS => {
                let count = buffer[0] as usize;
                let start = std::mem::offset_of!(MIB_TCPTABLE2, table);
                let capacity = (size_of_val(buffer.as_slice()) - start) / size_of::<MIB_TCPROW2>();

                if count > capacity {
                    return Err(io::ErrorKind::InvalidData.into());
                }

                let rows = unsafe {
                    std::slice::from_raw_parts(
                        buffer.as_ptr().byte_add(start).cast::<MIB_TCPROW2>(),
                        count,
                    )
                };
                let localhost = u32::from_ne_bytes(Ipv4Addr::LOCALHOST.octets());

                return Ok(rows
                    .iter()
                    .find(|row| {
                        row.dwState == MIB_TCP_STATE_ESTAB as u32
                            && row.dwLocalAddr == localhost
                            && row.dwRemoteAddr == localhost
                            && u16::from_be(row.dwLocalPort as u16) == peer.port()
                            && u16::from_be(row.dwRemotePort as u16) == port
                    })
                    .map(|row| row.dwOwningPid));
            }

            other => return Err(io::Error::from_raw_os_error(other as i32)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};

    use super::*;

    #[test]
    fn the_owner_of_exactly_this_loopback_connection_is_found() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let client = TcpStream::connect(address).unwrap();
        let (_server, peer) = listener.accept().unwrap();

        assert_eq!(client.local_addr().unwrap(), peer);
        assert_eq!(
            owner(peer, address.port()).unwrap(),
            Some(std::process::id())
        );
        assert_eq!(owner(peer, 0).unwrap(), None);
    }
}
