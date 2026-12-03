use std::{
    ffi::c_void,
    io,
    mem::{size_of, MaybeUninit},
    net::{Ipv4Addr, Ipv6Addr, TcpListener},
    os::windows::io::{FromRawSocket, OwnedSocket, RawSocket},
    ptr::null,
};

const AF_INET: u16 = 2;
const AF_INET6: u16 = 23;
const SOCK_STREAM: i32 = 1;
const IPPROTO_TCP: i32 = 6;
const SOL_SOCKET: i32 = 65535;
const SO_EXCLUSIVEADDRUSE: i32 = -5;
const IPPROTO_IPV6: i32 = 41;
const IPV6_V6ONLY: i32 = 27;
const WSA_FLAG_OVERLAPPED: u32 = 1;
const WSA_FLAG_NO_HANDLE_INHERIT: u32 = 128;

// These Winsock declarations are local to the standalone example.
#[repr(C)]
struct WsaData {
    version: u16,
    high_version: u16,
    #[cfg(target_pointer_width = "32")]
    description: [u8; 257],
    #[cfg(target_pointer_width = "32")]
    system_status: [u8; 129],
    max_sockets: u16,
    max_udp_datagram: u16,
    vendor_info: *mut u8,
    #[cfg(target_pointer_width = "64")]
    description: [u8; 257],
    #[cfg(target_pointer_width = "64")]
    system_status: [u8; 129],
}

#[repr(C)]
struct SockAddrV4 {
    family: u16,
    port: u16,
    ip: u32,
    padding: [u8; 8],
}

#[repr(C)]
struct SockAddrV6 {
    family: u16,
    port: u16,
    flow: u32,
    ip: [u8; 16],
    scope: u32,
}

#[link(name = "ws2_32")]
extern "system" {
    fn WSAStartup(version: u16, data: *mut WsaData) -> i32;
    fn WSACleanup() -> i32;
    fn WSAGetLastError() -> i32;
    fn WSASocketW(
        family: i32,
        kind: i32,
        protocol: i32,
        info: *const c_void,
        group: u32,
        flags: u32,
    ) -> usize;
    fn setsockopt(socket: usize, level: i32, option: i32, value: *const i32, len: i32) -> i32;
    fn bind(socket: usize, addr: *const c_void, len: i32) -> i32;
    fn listen(socket: usize, backlog: i32) -> i32;
}

pub(super) struct Winsock;

impl Winsock {
    pub(super) fn start() -> io::Result<Self> {
        let mut data = MaybeUninit::uninit();
        // SAFETY: The output buffer has the Windows WSADATA layout.
        let code = unsafe { WSAStartup(0x0202, data.as_mut_ptr()) };
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code));
        }
        Ok(Self)
    }
}

impl Drop for Winsock {
    fn drop(&mut self) {
        // SAFETY: Balances this fixture's successful startup after its listeners are dropped.
        unsafe { WSACleanup() };
    }
}

pub(super) fn exclusive_loopback(ipv6: bool) -> io::Result<TcpListener> {
    let family = if ipv6 { AF_INET6 } else { AF_INET };
    // SAFETY: Use a fresh non-inheritable TCP socket with no provider override.
    let socket = unsafe {
        WSASocketW(
            i32::from(family),
            SOCK_STREAM,
            IPPROTO_TCP,
            null(),
            0,
            WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
        )
    };
    if socket == usize::MAX {
        return Err(socket_error());
    }
    // SAFETY: The successful socket is owned by this function and is transferred once.
    let owned = unsafe { OwnedSocket::from_raw_socket(socket as RawSocket) };
    let enabled = 1;
    let option = |level, name| {
        // SAFETY: The live socket takes a Win32 BOOL of four bytes for these options.
        check(unsafe { setsockopt(socket, level, name, &enabled, size_of::<i32>() as i32) })
    };
    option(SOL_SOCKET, SO_EXCLUSIVEADDRUSE)?;
    if ipv6 {
        option(IPPROTO_IPV6, IPV6_V6ONLY)?;
        let addr = SockAddrV6 {
            family,
            port: 0,
            flow: 0,
            ip: Ipv6Addr::LOCALHOST.octets(),
            scope: 0,
        };
        // SAFETY: Pointer and size describe the live IPv6 loopback address.
        check(unsafe {
            bind(
                socket,
                (&addr as *const SockAddrV6).cast(),
                size_of::<SockAddrV6>() as i32,
            )
        })?;
    } else {
        let addr = SockAddrV4 {
            family,
            port: 0,
            ip: u32::from_ne_bytes(Ipv4Addr::LOCALHOST.octets()),
            padding: [0; 8],
        };
        // SAFETY: Pointer and size describe the live IPv4 loopback address.
        check(unsafe {
            bind(
                socket,
                (&addr as *const SockAddrV4).cast(),
                size_of::<SockAddrV4>() as i32,
            )
        })?;
    }
    // SAFETY: The socket is bound and owned, with a bounded queue for the synthetic test.
    check(unsafe { listen(socket, 4) })?;
    let listener = TcpListener::from(owned);
    listener.set_nonblocking(true)?;
    Ok(listener)
}

fn check(code: i32) -> io::Result<()> {
    if code == 0 {
        return Ok(());
    }
    Err(socket_error())
}

fn socket_error() -> io::Error {
    // SAFETY: On this thread, query the error immediately after the failed Winsock call.
    io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
}
