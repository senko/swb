//! The Shoutcast status line `ICY 200 OK` (M16 step 3b2).
//!
//! A Shoutcast version 1 server answers a stream request with the status
//! line `ICY 200 OK` instead of `HTTP/1.0 200 OK`, then headers (`icy-name`,
//! `icy-br`, `content-type`, ...), an empty line and the audio, which ends
//! when the connection closes. The HTTP parser of `ureq` (`httparse`) takes
//! only `HTTP/1.0` and `HTTP/1.1` as the version, so such a response is an
//! error ("http parse error"), and the station does not play. Chromium plays
//! it (measured: `tools/probes/live-forms.json`, the cases `icy-*`).
//!
//! [`IcyConnector`] ends the connector chain of the agents of streams
//! ([`super::http`] `fetch_stream`; the agents of pages do not have it). Its
//! transport passes everything through, except the first input of a
//! response: when that starts with `ICY ` it replaces those four bytes by
//! `HTTP/1.0 `, so that the parser sees the status line of a close-delimited
//! HTTP/1.0 response. The rest of the head (lines that end in `\r\n` or
//! `\n`, headers with or without a space after the colon) is what
//! `httparse` reads already.
//!
//! The replacement is five bytes longer than the original. The input buffer
//! of the transport may be full after the first read (a burst), so the
//! bytes that do not fit (at most five, the last of what arrived) wait in
//! [`IcyTransport::pending`] and come with the next [`Transport::await_input`],
//! before any new read of the connection; `ureq` calls it when it has used
//! all its input.

use std::io;

use ureq::unversioned::transport::{Buffers, ConnectionDetails, Connector, NextTimeout, Transport};

/// What a Shoutcast status line starts with.
const ICY: &[u8] = b"ICY ";

/// What replaces it for the parser.
const HTTP10: &[u8] = b"HTTP/1.0 ";

/// Wraps the transport that the rest of the chain made.
#[derive(Debug)]
pub(crate) struct IcyConnector;

impl Connector<Box<dyn Transport>> for IcyConnector {
    // Boxed, so that another connector can follow in the chain.
    type Out = Box<dyn Transport>;

    fn connect(
        &self,
        _details: &ConnectionDetails<'_>,
        chained: Option<Box<dyn Transport>>,
    ) -> Result<Option<Box<dyn Transport>>, ureq::Error> {
        Ok(chained.map(|inner| {
            Box::new(IcyTransport {
                inner,
                started: false,
                pending: Vec::new(),
            }) as Box<dyn Transport>
        }))
    }
}

/// The transport of [`IcyConnector`].
#[derive(Debug)]
pub(crate) struct IcyTransport {
    inner: Box<dyn Transport>,
    /// Input of the response to the last request has arrived.
    started: bool,
    /// Input that did not fit in the buffer after the rewrite, in order.
    pending: Vec<u8>,
}

impl IcyTransport {
    /// Waits until the input holds the four bytes that tell an `ICY ` status
    /// line from another (or ends, or is not a prefix of it) and rewrites it.
    /// Called after the first input of a response.
    fn rewrite_status_line(&mut self, timeout: NextTimeout) -> Result<(), ureq::Error> {
        loop {
            let input = self.inner.buffers().input();
            let seen = input.len().min(ICY.len());
            if input[..seen] != ICY[..seen] {
                return Ok(());
            }
            if seen == ICY.len() {
                break;
            }
            // A prefix of `ICY ` (the first packet was cut): read on. The
            // connection that closes here leaves the bytes to the parser.
            if !self.inner.await_input(timeout)? {
                return Ok(());
            }
        }
        let buffers = self.inner.buffers();
        let mut rewritten = HTTP10.to_vec();
        rewritten.extend_from_slice(&buffers.input()[ICY.len()..]);
        let all = buffers.input().len();
        buffers.input_consume(all);
        let room = buffers.input_append_buf();
        let fits = rewritten.len().min(room.len());
        room[..fits].copy_from_slice(&rewritten[..fits]);
        buffers.input_appended(fits);
        self.pending = rewritten.split_off(fits);
        Ok(())
    }

    /// Hands the bytes that did not fit to the buffer.
    fn deliver_pending(&mut self) -> Result<bool, ureq::Error> {
        let buffers = self.inner.buffers();
        let room = buffers.input_append_buf();
        let fits = self.pending.len().min(room.len());
        if fits == 0 {
            // Not reachable through `ureq` (3.4.2): `maybe_await_input` calls
            // `await_input` only when the input cannot be used, and it reads
            // the unconsumed input first, in the head and in the body. A full
            // buffer with the head still unparsed would need a head of 128
            // KiB; `ureq` stops at 64 KiB (`max_response_header_size`). The
            // error stays so that a change of `ureq` cannot make this loop.
            return Err(ureq::Error::Io(io::Error::other(
                "the input buffer is full of an ICY response head",
            )));
        }
        room[..fits].copy_from_slice(&self.pending[..fits]);
        buffers.input_appended(fits);
        self.pending.drain(..fits);
        Ok(true)
    }
}

impl Transport for IcyTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        // A new request on a pooled connection: its response has not begun.
        self.started = false;
        self.pending.clear();
        self.inner.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        if !self.pending.is_empty() {
            return self.deliver_pending();
        }
        let progress = self.inner.await_input(timeout)?;
        if progress && !self.started {
            self.started = true;
            self.rewrite_status_line(timeout)?;
        }
        Ok(progress)
    }

    fn is_open(&mut self) -> bool {
        self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    use ureq::unversioned::transport::LazyBuffers;
    use url::Url;

    use super::*;
    use crate::fetch::Fetcher;
    use crate::network::NetworkFetcher;
    use crate::request::{Destination, Request};
    use crate::test_server::pattern_byte;

    /// A transport whose input comes from a script of chunks, one per
    /// `await_input` (what a socket returns for each read), into a buffer of
    /// `capacity` bytes.
    #[derive(Debug)]
    struct Chunks {
        buffers: LazyBuffers,
        script: VecDeque<Vec<u8>>,
    }

    impl Transport for Chunks {
        fn buffers(&mut self) -> &mut dyn Buffers {
            &mut self.buffers
        }

        fn transmit_output(&mut self, _: usize, _: NextTimeout) -> Result<(), ureq::Error> {
            Ok(())
        }

        fn await_input(&mut self, _: NextTimeout) -> Result<bool, ureq::Error> {
            let Some(chunk) = self.script.pop_front() else {
                return Ok(false);
            };
            let room = self.buffers.input_append_buf();
            let n = chunk.len().min(room.len());
            room[..n].copy_from_slice(&chunk[..n]);
            self.buffers.input_appended(n);
            if n < chunk.len() {
                self.script.push_front(chunk[n..].to_vec());
            }
            Ok(n > 0)
        }

        fn is_open(&mut self) -> bool {
            true
        }
    }

    fn icy(capacity: usize, script: Vec<Vec<u8>>) -> IcyTransport {
        IcyTransport {
            inner: Box::new(Chunks {
                buffers: LazyBuffers::new(capacity, 1024),
                script: script.into(),
            }),
            started: false,
            pending: Vec::new(),
        }
    }

    fn timeout() -> NextTimeout {
        NextTimeout {
            after: std::time::Duration::from_secs(1).into(),
            reason: ureq::Timeout::Global,
        }
    }

    /// Reads everything that the transport delivers, consuming it as `ureq`
    /// does.
    fn drain(transport: &mut IcyTransport) -> Vec<u8> {
        let mut all = Vec::new();
        while transport.await_input(timeout()).unwrap() {
            let buffers = transport.buffers();
            let got = buffers.input().to_vec();
            buffers.input_consume(got.len());
            all.extend_from_slice(&got);
        }
        all
    }

    /// The status line `ICY ` becomes `HTTP/1.0 `, however the packets cut
    /// the head and whether the rewrite fits in the buffer.
    #[test]
    fn the_status_line_is_rewritten_for_any_cut_and_buffer_size() {
        let head = b"ICY 200 OK\r\nicy-name:Test\r\ncontent-type:audio/mpeg\r\n\r\n";
        let body: Vec<u8> = (0..3000).map(pattern_byte).collect();
        let whole: Vec<u8> = [&head[..], &body[..]].concat();
        let expected: Vec<u8> = [&b"HTTP/1.0 "[..], &whole[4..]].concat();
        for capacity in [
            64,
            1024,
            whole.len() - 3,
            whole.len() - 1,
            whole.len(),
            8192,
        ] {
            for cut in [1, 2, 3, 4, 5, 20, whole.len()] {
                let script = whole.chunks(cut).map(<[u8]>::to_vec).collect();
                let mut t = icy(capacity.max(16), script);
                assert_eq!(drain(&mut t), expected, "capacity {capacity}, cut {cut}");
            }
        }
    }

    /// Other status lines (and short or empty input) pass unchanged.
    #[test]
    fn other_responses_pass_through() {
        for first in [
            &b"HTTP/1.1 200 OK\r\n\r\nICY 200 OK"[..],
            b"IC",
            b"ICX 200",
            b"I",
            b"",
        ] {
            let mut t = icy(1024, vec![first.to_vec()]);
            assert_eq!(drain(&mut t), first);
        }
        // `ICY ` after the first input of a response is body.
        let mut t = icy(
            1024,
            vec![b"HTTP/1.0 200 OK\r\n\r\n".to_vec(), b"ICY 200".to_vec()],
        );
        assert_eq!(drain(&mut t), b"HTTP/1.0 200 OK\r\n\r\nICY 200");
    }

    /// Serves `response` to one connection, the first `head` bytes in pieces
    /// of `piece` bytes with a pause after each, then the rest at once, then
    /// closes. Returns the URL.
    fn serve(response: Vec<u8>, head: usize, piece: usize) -> Url {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut seen = Vec::new();
            let mut byte = [0u8; 1];
            while !seen.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n > 0) {
                seen.push(byte[0]);
            }
            let (first, rest) = response.split_at(head.min(response.len()));
            for part in first.chunks(piece) {
                if stream.write_all(part).is_err() {
                    return;
                }
                let _ = stream.flush();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let _ = stream.write_all(rest);
        });
        url
    }

    fn read_all(body: &mut dyn io::Read) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        body.read_to_end(&mut data)?;
        Ok(data)
    }

    /// A stream request gets the response of a Shoutcast v1 server: the
    /// status 200, the headers and the whole body, for a head that ends in
    /// `\r\n` and in `\n`, with a burst larger than the input buffer behind
    /// it. It does not make sure that the first read of the transport fills
    /// the whole buffer (TCP decides how much arrives at once), so it does not
    /// catch a lost `pending` tail: that is the test of the transport,
    /// `the_status_line_is_rewritten_for_any_cut_and_buffer_size`, which
    /// sets the buffer size.
    #[test]
    fn a_shoutcast_response_is_a_stream_response() {
        let body: Vec<u8> = (0..300_000).map(pattern_byte).collect();
        let fetcher = NetworkFetcher::without_proxy();
        for (what, end, piece) in [
            ("CRLF, one write", "\r\n", usize::MAX),
            ("LF, one write", "\n", usize::MAX),
            ("CRLF, the head cut at 3 bytes", "\r\n", 3),
            ("LF, the head cut at 1 byte", "\n", 1),
        ] {
            let head = format!(
                "ICY 200 OK{end}icy-name:Test{end}icy-br:96{end}content-type:audio/mpeg{end}{end}"
            );
            let response = [head.as_bytes(), &body].concat();
            // The body follows the head at once: a burst larger than the
            // input buffer of the transport (128 KiB).
            let url = serve(response, head.len(), piece);
            let mut stream = fetcher
                .fetch_stream(&Request::get(url, Destination::Audio))
                .unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(stream.head.status, 200, "{what}");
            assert_eq!(stream.head.headers.get("icy-name"), Some("Test"), "{what}");
            assert_eq!(
                stream.head.headers.get("content-type"),
                Some("audio/mpeg"),
                "{what}"
            );
            let data = read_all(&mut stream.body).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(data.len(), body.len(), "{what}");
            assert!(data == body, "{what}");
        }
    }

    /// The media byte source opens a Shoutcast stream and reads it to its
    /// end: no size, no ranges, as for any stream (the probe cases `icy-*`).
    #[test]
    fn a_shoutcast_stream_opens_as_a_media_resource() {
        use std::sync::Arc;

        use crate::loader::Loader;

        let body: Vec<u8> = (0..200_000).map(pattern_byte).collect();
        let head = b"ICY 200 OK\r\nicy-name:Test\r\ncontent-type:audio/mpeg\r\n\r\n";
        let url = serve([&head[..], &body].concat(), head.len(), usize::MAX);
        let loader = Loader::new(
            Arc::new(NetworkFetcher::without_proxy()),
            1,
            Arc::new(|| {}),
        );
        let mut resource = loader.open_media(Request::get(url, Destination::Audio));
        assert_eq!(resource.size(), None);
        let mut data = Vec::new();
        let mut buf = vec![0; 40_000];
        loop {
            match resource.read(&mut buf).unwrap() {
                0 => break,
                n => data.extend_from_slice(&buf[..n]),
            }
        }
        assert!(data == body, "the stream's bytes differ");
        assert!(!resource.handle().stats().seekable);
    }

    /// A page (not a stream) keeps what `ureq` does with the status line:
    /// the response is an error. Only the agents of streams have the
    /// transport.
    #[test]
    fn a_page_does_not_accept_an_icy_status_line() {
        let url = serve(
            b"ICY 200 OK\r\ncontent-type:text/html\r\n\r\nx".to_vec(),
            usize::MAX,
            1000,
        );
        let result =
            NetworkFetcher::without_proxy().fetch(&Request::get(url, Destination::Document));
        assert!(result.is_err(), "{result:?}");
    }
}
