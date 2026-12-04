//! Helpers that the tests of the stream transports share (`icy.rs`,
//! `lost.rs`).

use std::io::Read as _;
use std::net::TcpStream;

use ureq::unversioned::transport::NextTimeout;

/// A one-second timeout for the calls of a scripted transport.
pub(super) fn timeout() -> NextTimeout {
    NextTimeout {
        after: std::time::Duration::from_secs(1).into(),
        reason: ureq::Timeout::Global,
    }
}

/// Reads the request head (up to the empty line) of a connection, byte by
/// byte, so that nothing of what follows it is consumed.
pub(super) fn read_request_head(stream: &mut TcpStream) {
    let mut seen = Vec::new();
    let mut byte = [0u8; 1];
    while !seen.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n > 0) {
        seen.push(byte[0]);
    }
}
