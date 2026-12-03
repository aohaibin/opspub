//! Inert, loopback-only TCP probe driven by the installed fixture's private stdin.

#[cfg(not(windows))]
fn main() {
    eprintln!("This fixture requires Windows");
    std::process::exit(1);
}

#[cfg(windows)]
#[path = "network_fixture/protocol.rs"]
mod protocol;

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    probe::run()
}

#[cfg(windows)]
mod probe {
    use std::{
        env,
        io::{self, Read, Write},
        net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Security::{GetTokenInformation, TokenIsAppContainer, TOKEN_QUERY},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    use super::protocol::{connect_request, Observation, Ports, CONNECT_OK, IO_TIMEOUT, MARKER};

    pub(super) fn run() -> io::Result<()> {
        if env::args_os().count() != 1 {
            return Err(io::Error::other("the probe accepts no arguments"));
        }
        let mut input = [0; 8];
        let mut stdin = io::stdin().lock();
        stdin.read_exact(&mut input)?;
        if stdin.read(&mut [0])? != 0 {
            return Err(io::Error::other("unexpected bytes after the fixture ports"));
        }
        let ports: Ports =
            std::array::from_fn(|i| u16::from_le_bytes([input[2 * i], input[2 * i + 1]]));
        if ports.contains(&0) {
            return Err(io::Error::other("missing fixture port"));
        }
        let [ipv4, ipv6, proxy, origin] = ports;
        let reading: Observation = (
            appcontainer()?,
            [
                attempt((Ipv4Addr::LOCALHOST, ipv4).into(), None),
                attempt((Ipv6Addr::LOCALHOST, ipv6).into(), None),
                attempt((Ipv4Addr::LOCALHOST, proxy).into(), Some(origin)),
            ],
        );
        writeln!(io::stdout().lock(), "{}", serde_json::to_string(&reading)?)
    }

    fn attempt(address: SocketAddr, origin: Option<u16>) -> [i32; 2] {
        let mut stream = match TcpStream::connect_timeout(&address, IO_TIMEOUT) {
            Ok(stream) => stream,
            Err(error) => return [status(&error), -2],
        };
        let exchange = (|| {
            stream.set_read_timeout(Some(IO_TIMEOUT))?;
            stream.set_write_timeout(Some(IO_TIMEOUT))?;
            if let Some(origin) = origin {
                stream.write_all(connect_request(origin).as_bytes())?;
                let mut response = [0; CONNECT_OK.len()];
                stream.read_exact(&mut response)?;
                if response != CONNECT_OK {
                    return Err(io::Error::other("unexpected CONNECT response"));
                }
            }
            let mut marker = [0; MARKER.len()];
            stream.read_exact(&mut marker)?;
            if &marker != MARKER {
                return Err(io::Error::other("unexpected fixture marker"));
            }
            Ok(())
        })();
        [0, exchange.as_ref().err().map_or(0, status)]
    }

    fn status(error: &io::Error) -> i32 {
        if error.kind() == io::ErrorKind::TimedOut {
            return error.raw_os_error().unwrap_or(-3);
        }
        error.raw_os_error().unwrap_or(-1)
    }

    fn appcontainer() -> io::Result<u32> {
        let mut token = null_mut();
        // SAFETY: A successful call returns a new query handle for this process.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: The query handle is valid and has not been transferred.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let mut value = 0u32;
        let mut length = 0;
        // SAFETY: TokenIsAppContainer writes one DWORD into the provided buffer.
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenIsAppContainer,
                (&mut value as *mut u32).cast(),
                size_of::<u32>() as u32,
                &mut length,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(value)
    }
}
