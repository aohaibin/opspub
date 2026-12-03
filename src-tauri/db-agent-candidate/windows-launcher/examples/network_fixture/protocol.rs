use std::time::Duration;

pub(super) const IO_TIMEOUT: Duration = Duration::from_millis(750);
pub(super) const MARKER: &[u8; 7] = b"36B-4B\n";
pub(super) const CONNECT_OK: &[u8] = b"HTTP/1.1 200 Connection Established\r\n\r\n";

// A numeric port tuple for the four listeners this runner owns.
pub(super) type Ports = [u16; 4];
// TokenIsAppContainer followed by (TCP connect status, exchange status) for each case.
pub(super) type Observation = (u32, [[i32; 2]; 3]);

pub(super) fn connect_request(origin: u16) -> String {
    let target = format!("127.0.0.1:{origin}");
    format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n")
}
