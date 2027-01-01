use std::{
    ffi::{CStr, c_char, c_int, c_void},
    mem::size_of,
    net::{Ipv4Addr, SocketAddrV4},
    slice,
    sync::OnceLock,
};

use libc::{
    AF_INET, AF_INET6, AF_UNSPEC, addrinfo, sockaddr, sockaddr_in, sockaddr_storage, socklen_t,
};

use crate::{redirect::Redirect, refusal::Refusal};

type GetAddrInfo = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    *const addrinfo,
    *mut *mut addrinfo,
) -> c_int;
type Connect = unsafe extern "C" fn(c_int, *const sockaddr, socklen_t) -> c_int;
type Bind = unsafe extern "C" fn(c_int, *const sockaddr, socklen_t) -> c_int;

const SENTINEL_HOST: &CStr = c"127.86.67.1";

fn redirect() -> Option<&'static Redirect> {
    static REDIRECT: OnceLock<Option<Redirect>> = OnceLock::new();
    REDIRECT
        .get_or_init(|| {
            Redirect::from_environment().filter(|redirect| !is_refused(redirect.proxy_port()))
        })
        .as_ref()
}

fn refusal() -> Option<&'static Refusal> {
    static REFUSAL: OnceLock<Option<Refusal>> = OnceLock::new();
    REFUSAL.get_or_init(Refusal::from_environment).as_ref()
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

fn real_bind() -> Option<Bind> {
    static REAL: OnceLock<Option<usize>> = OnceLock::new();

    let address = (*REAL.get_or_init(|| next_symbol(c"bind").map(|symbol| symbol as usize)))?;
    Some(unsafe { std::mem::transmute::<usize, Bind>(address) })
}

unsafe fn address_bytes<'a>(address: *const sockaddr, length: socklen_t) -> Option<&'a [u8]> {
    let length = usize::try_from(length)
        .ok()
        .filter(|&length| length <= size_of::<sockaddr_storage>())?;

    (!address.is_null()).then(|| unsafe { slice::from_raw_parts(address.cast::<u8>(), length) })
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
pub unsafe extern "C" fn bind(socket: c_int, address: *const sockaddr, length: socklen_t) -> c_int {
    let Some(real) = real_bind() else {
        unsafe { *libc::__errno_location() = libc::ENOSYS };
        return -1;
    };

    let refused = refusal().is_some_and(|refusal| {
        unsafe { address_bytes(address, length) }.is_some_and(|bytes| refusal.refuses(bytes))
    });

    if refused {
        unsafe { *libc::__errno_location() = libc::EADDRINUSE };
        return -1;
    }

    unsafe { real(socket, address, length) }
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
    use std::{io::ErrorKind, os::unix::net::UnixListener, path::PathBuf, process::Command};

    use super::*;

    const CHILD_DIRECTORY_ENV: &str = "VIBECORD_TEST_BIND_DIRECTORY";
    const BIND_TEST: &str = "interpose::tests::the_exported_bind_refuses_only_rpc_sockets";

    fn bind_in_a_child(directory: &PathBuf, target_root: Option<&str>) {
        let mut command = Command::new(std::env::current_exe().unwrap());

        command
            .args(["--exact", BIND_TEST])
            .env(CHILD_DIRECTORY_ENV, directory)
            .env(
                vibecord_surface::SHIM_REFUSE_SOCKET_PREFIX_ENV,
                "discord-ipc-",
            )
            .env_remove(vibecord_surface::SHIM_REFUSE_PORTS_ENV)
            .env_remove(vibecord_surface::SHIM_TARGET_ROOT_ENV);

        if let Some(root) = target_root {
            command.env(vibecord_surface::SHIM_TARGET_ROOT_ENV, root);
        }

        let output = command.output().unwrap();

        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }

    fn bind_as_the_child(directory: PathBuf) {
        let rpc = UnixListener::bind(directory.join("discord-ipc-0"));
        let other = UnixListener::bind(directory.join("other"));

        if std::env::var_os(vibecord_surface::SHIM_TARGET_ROOT_ENV).is_some() {
            assert!(rpc.is_ok());
        } else {
            assert_eq!(rpc.unwrap_err().kind(), ErrorKind::AddrInUse);
            assert!(!directory.join("discord-ipc-0").exists());
        }

        assert!(other.is_ok());
    }

    #[test]
    fn the_exported_bind_refuses_only_rpc_sockets() {
        if let Some(directory) = std::env::var_os(CHILD_DIRECTORY_ENV) {
            bind_as_the_child(directory.into());
            return;
        }

        let directory = std::env::temp_dir().join(format!("vibecord-bind-{}", std::process::id()));

        for target_root in [None, Some("/nonexistent/phoenix-1.0.0")] {
            std::fs::create_dir_all(&directory).unwrap();
            bind_in_a_child(&directory, target_root);
            std::fs::remove_dir_all(&directory).unwrap();
        }
    }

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
