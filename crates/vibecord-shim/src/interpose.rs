use std::{
    ffi::{CStr, c_char, c_int, c_void},
    mem::size_of,
    net::{Ipv4Addr, SocketAddrV4},
    sync::OnceLock,
};

use libc::{AF_INET, AF_INET6, AF_UNSPEC, addrinfo, sockaddr, sockaddr_in, socklen_t};

use crate::redirect::Redirect;

type GetAddrInfo = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    *const addrinfo,
    *mut *mut addrinfo,
) -> c_int;
type Connect = unsafe extern "C" fn(c_int, *const sockaddr, socklen_t) -> c_int;

const SENTINEL_HOST: &CStr = c"127.86.67.1";

fn redirect() -> Option<&'static Redirect> {
    static REDIRECT: OnceLock<Option<Redirect>> = OnceLock::new();
    REDIRECT
        .get_or_init(|| {
            Redirect::from_environment().filter(|redirect| !is_refused(redirect.proxy_port()))
        })
        .as_ref()
}

pub fn proxy_is_gone() -> bool {
    Redirect::from_environment().is_some_and(|redirect| is_refused(redirect.proxy_port()))
}

fn socket_address(destination: SocketAddrV4) -> sockaddr_in {
    sockaddr_in {
        sin_family: AF_INET as libc::sa_family_t,
        sin_port: destination.port().to_be(),
        sin_addr: libc::in_addr {
            s_addr: u32::from_ne_bytes(destination.ip().octets()),
        },
        sin_zero: [0; 8],
    }
}

fn is_refused(port: u16) -> bool {
    let Some(real) = real_connect() else {
        return false;
    };

    let address = socket_address(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
    let length = size_of::<sockaddr_in>() as socklen_t;

    unsafe {
        let probe = libc::socket(AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);

        if probe < 0 {
            return false;
        }

        let refused = real(probe, (&raw const address).cast::<sockaddr>(), length) != 0
            && *libc::__errno_location() == libc::ECONNREFUSED;

        libc::close(probe);

        refused
    }
}

fn next_symbol(name: &CStr) -> Option<*mut c_void> {
    let symbol = unsafe { libc::dlsym(libc::RTLD_NEXT, name.as_ptr()) };
    (!symbol.is_null()).then_some(symbol)
}

fn real_getaddrinfo() -> Option<GetAddrInfo> {
    static REAL: OnceLock<Option<usize>> = OnceLock::new();

    let address =
        (*REAL.get_or_init(|| next_symbol(c"getaddrinfo").map(|symbol| symbol as usize)))?;
    Some(unsafe { std::mem::transmute::<usize, GetAddrInfo>(address) })
}

fn real_connect() -> Option<Connect> {
    static REAL: OnceLock<Option<usize>> = OnceLock::new();

    let address = (*REAL.get_or_init(|| next_symbol(c"connect").map(|symbol| symbol as usize)))?;
    Some(unsafe { std::mem::transmute::<usize, Connect>(address) })
}

fn should_redirect(node: *const c_char) -> bool {
    if node.is_null() {
        return false;
    }

    let Some(redirect) = redirect() else {
        return false;
    };

    unsafe { CStr::from_ptr(node) }
        .to_str()
        .is_ok_and(|host| redirect.intercepts(host))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getaddrinfo(
    node: *const c_char,
    service: *const c_char,
    hints: *const addrinfo,
    result: *mut *mut addrinfo,
) -> c_int {
    let Some(real) = real_getaddrinfo() else {
        return libc::EAI_SYSTEM;
    };

    if !should_redirect(node) {
        return unsafe { real(node, service, hints, result) };
    }

    if hints.is_null() || unsafe { (*hints).ai_family } != AF_INET6 {
        return unsafe { real(SENTINEL_HOST.as_ptr(), service, hints, result) };
    }

    let mut widened = unsafe { *hints };

    widened.ai_family = AF_UNSPEC;

    unsafe { real(SENTINEL_HOST.as_ptr(), service, &widened, result) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn connect(
    socket: c_int,
    address: *const sockaddr,
    length: socklen_t,
) -> c_int {
    let Some(real) = real_connect() else {
        unsafe { *libc::__errno_location() = libc::ENOSYS };
        return -1;
    };

    let is_ipv4 = !address.is_null()
        && usize::try_from(length).is_ok_and(|length| length >= size_of::<sockaddr_in>())
        && c_int::from(unsafe { (*address).sa_family }) == AF_INET;

    if let Some(redirect) = redirect().filter(|_| is_ipv4) {
        let original = unsafe { address.cast::<sockaddr_in>().read_unaligned() };
        let destination = SocketAddrV4::new(
            Ipv4Addr::from(original.sin_addr.s_addr.to_ne_bytes()),
            u16::from_be(original.sin_port),
        );

        if let Some(target) = redirect.rewrite(destination) {
            let mut rewritten = original;

            rewritten.sin_addr.s_addr = u32::from_ne_bytes(target.ip().octets());
            rewritten.sin_port = target.port().to_be();

            let length = socklen_t::try_from(size_of::<sockaddr_in>())
                .expect("sockaddr_in fits in socklen_t");

            return unsafe { real(socket, (&raw const rewritten).cast::<sockaddr>(), length) };
        }
    }

    unsafe { real(socket, address, length) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_that_stopped_listening_is_refused() {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();

        let while_listening = is_refused(port);

        drop(listener);

        assert!(!while_listening);
        assert!(is_refused(port));
    }

    #[test]
    fn sentinel_literal_matches_the_shared_constant() {
        assert_eq!(
            SENTINEL_HOST.to_str().unwrap(),
            vibecord_surface::SHIM_SENTINEL_HOST
        );
    }
}
