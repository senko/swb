//! A simulated live stream server for the media tests (M16 step 2b): the
//! page of a case, and one stream that a script of steps serves as a station
//! does: a burst of bytes, a wait at a named gate (a network pause, or no
//! byte at all), more bytes, and the close of the connection. It answers as
//! Icecast and Shoutcast servers do (`200`, no `Content-Length`, no
//! `Accept-Ranges`, `Range` ignored). The page opens a gate with
//! `fetch('__open/NAME')`, so the order of the stream and of the page's events
//! does not depend on timing. The bytes are a committed test stream
//! (`fixtures/media/live-mp3.mp3`, `live-aac.aac`).

// Test helpers unwrap too.
#![allow(clippy::unwrap_used)]

use std::collections::HashSet;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use swb_net::{Fetcher, Headers, NetError, Request, Response, StreamResponse};

use super::repo_root;

/// A step of the stream.
#[derive(Clone, Debug)]
pub(crate) enum Step {
    /// Send the next `n` bytes of the file at once (in reads of the
    /// reader's size).
    Send(usize),
    /// Wait until the page opens the gate `name`.
    Gate(&'static str),
    /// A slow link: `times` pieces of `bytes` bytes, each `every` (real
    /// time) after the one before.
    Trickle {
        bytes: usize,
        every: Duration,
        times: usize,
    },
    /// Close the connection (the end of the body).
    Close,
    /// The connection is reset: the next read fails (M16 step 3b1; what the
    /// loader's transport gives for a TCP reset, which `ureq` alone took for
    /// the end of a body without a length). The real transport is tested in
    /// `swb-net` and by the probe case `lost-connection`.
    Reset,
}

/// The gates that the page opened, and whether the site shut down.
#[derive(Default)]
struct Gates {
    open: Mutex<HashSet<String>>,
    cv: Condvar,
    shutdown: AtomicBool,
}

/// What the bodies of the site did (M16 step 3a): the bytes that the client
/// read, and the bodies that it dropped (a closed connection).
#[derive(Default)]
struct Counters {
    bytes: AtomicUsize,
    closed: AtomicUsize,
}

/// The server of one case.
pub(crate) struct LiveSite {
    folder: String,
    html: String,
    stream: Arc<Vec<u8>>,
    steps: Vec<Step>,
    content_type: &'static str,
    gates: Arc<Gates>,
    /// The requests of the stream so far.
    requests: AtomicUsize,
    counters: Arc<Counters>,
}

/// The body of one response: the steps, played on.
struct Body {
    stream: Arc<Vec<u8>>,
    steps: Vec<Step>,
    at: usize,
    pos: usize,
    left: usize,
    /// The pieces of the current `Trickle` step that were sent.
    trickled: usize,
    gates: Arc<Gates>,
    counters: Arc<Counters>,
}

impl Drop for Body {
    fn drop(&mut self) {
        self.counters.closed.fetch_add(1, Ordering::Relaxed);
    }
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.read_step(buf)?;
        self.counters.bytes.fetch_add(n, Ordering::Relaxed);
        Ok(n)
    }
}

impl Body {
    fn read_step(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            match self.steps.get(self.at).cloned() {
                None | Some(Step::Close) => return Ok(0),
                Some(Step::Reset) => {
                    return Err(std::io::Error::other("the connection was lost"));
                }
                Some(Step::Send(n)) => {
                    if self.left == 0 {
                        self.left = n;
                    }
                    let rest = self.stream.get(self.pos..).unwrap_or_default();
                    let take = self.left.min(buf.len()).min(rest.len());
                    if take == 0 {
                        // The file is used up: the body ends.
                        return Ok(0);
                    }
                    buf[..take].copy_from_slice(&rest[..take]);
                    self.pos += take;
                    self.left -= take;
                    if self.left == 0 {
                        self.at += 1;
                    }
                    return Ok(take);
                }
                Some(Step::Trickle {
                    bytes,
                    every,
                    times,
                }) => {
                    if self.trickled >= times {
                        self.trickled = 0;
                        self.at += 1;
                        continue;
                    }
                    let deadline = std::time::Instant::now() + every;
                    while std::time::Instant::now() < deadline {
                        if self.gates.shutdown.load(Ordering::Relaxed) {
                            return Ok(0);
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let rest = self.stream.get(self.pos..).unwrap_or_default();
                    let take = bytes.min(buf.len()).min(rest.len());
                    if take == 0 {
                        return Ok(0);
                    }
                    buf[..take].copy_from_slice(&rest[..take]);
                    self.pos += take;
                    self.trickled += 1;
                    return Ok(take);
                }
                Some(Step::Gate(name)) => {
                    let mut open = self.gates.open.lock().unwrap();
                    while !open.contains(name) {
                        if self.gates.shutdown.load(Ordering::Relaxed) {
                            return Ok(0);
                        }
                        open = self
                            .gates
                            .cv
                            .wait_timeout(open, Duration::from_millis(50))
                            .unwrap()
                            .0;
                    }
                    self.at += 1;
                }
            }
        }
    }
}

impl LiveSite {
    /// A site for `html` whose stream `/FOLDER/live` serves the file `path`
    /// (relative to the repository), `repeat` times one after the other (an
    /// MP3 or ADTS stream continues across the joint, as a station's does),
    /// by `steps`.
    pub(crate) fn new(
        folder: &str,
        html: &str,
        path: &str,
        repeat: usize,
        steps: Vec<Step>,
    ) -> LiveSite {
        let file = std::fs::read(Path::new(&repo_root()).join(path))
            .unwrap_or_else(|e| panic!("{path}: {e}"));
        let stream = file.repeat(repeat.max(1));
        let content_type = if Path::new(path)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("aac"))
        {
            "audio/aac"
        } else {
            "audio/mpeg"
        };
        LiveSite {
            folder: folder.to_owned(),
            html: html.to_owned(),
            stream: Arc::new(stream),
            steps,
            content_type,
            gates: Arc::new(Gates::default()),
            requests: AtomicUsize::new(0),
            counters: Arc::new(Counters::default()),
        }
    }

    /// The number of requests that the stream got.
    pub(crate) fn requests(&self) -> usize {
        self.requests.load(Ordering::Relaxed)
    }

    /// The bytes of the stream that the client has read so far.
    pub(crate) fn bytes_read(&self) -> usize {
        self.counters.bytes.load(Ordering::Relaxed)
    }

    /// The responses that the client has dropped (closed connections).
    pub(crate) fn closed(&self) -> usize {
        self.counters.closed.load(Ordering::Relaxed)
    }

    /// Opens the gate `name` from the test.
    pub(crate) fn open_gate(&self, name: &str) {
        self.gates.open.lock().unwrap().insert(name.to_owned());
        self.gates.cv.notify_all();
    }

    fn reply(request: &Request, status: u16, content_type: &str, body: &[u8]) -> Response {
        let mut headers = Headers::default();
        headers.set("content-type", content_type);
        headers.set("content-length", body.len().to_string());
        Response {
            url: request.url.clone(),
            status,
            headers,
            body: body.to_vec().into(),
            redirected: false,
        }
    }
}

impl Drop for LiveSite {
    /// The bodies that wait at a gate end (the job threads of the loader
    /// return).
    fn drop(&mut self) {
        self.gates.shutdown.store(true, Ordering::Relaxed);
        self.gates.cv.notify_all();
    }
}

impl Fetcher for LiveSite {
    fn fetch(&self, request: &Request) -> Result<Response, NetError> {
        let path = request.url.path().to_owned();
        let Some(name) = path.strip_prefix(&format!("/{}/", self.folder)) else {
            return Err(NetError::NotInFixture(request.url.clone()));
        };
        if name == format!("{}.html", self.folder) {
            return Ok(LiveSite::reply(
                request,
                200,
                "text/html",
                self.html.as_bytes(),
            ));
        }
        if let Some(gate) = name.strip_prefix("__open/") {
            self.open_gate(gate);
            return Ok(LiveSite::reply(request, 200, "text/plain", b"ok"));
        }
        if name == "__wait" {
            // Real time passes while the page's request is in flight, and
            // virtual time waits for it: the data that the page has just
            // released reaches the pipeline (a poll loop of the page).
            std::thread::sleep(Duration::from_millis(25));
            return Ok(LiveSite::reply(request, 200, "text/plain", b"ok"));
        }
        if name == "file" {
            // The same bytes as a plain file (a whole 200 with a length).
            return Ok(LiveSite::reply(
                request,
                200,
                self.content_type,
                &self.stream,
            ));
        }
        Ok(LiveSite::reply(request, 404, "text/plain", b""))
    }

    fn fetch_stream(&self, request: &Request) -> Result<StreamResponse, NetError> {
        let path = request.url.path().to_owned();
        if path != format!("/{}/live", self.folder) {
            return Ok(StreamResponse::buffered(self.fetch(request)?));
        }
        self.requests.fetch_add(1, Ordering::Relaxed);
        let mut headers = Headers::default();
        headers.set("content-type", self.content_type);
        headers.set("cache-control", "no-cache");
        let head = Response {
            url: request.url.clone(),
            status: 200,
            headers,
            body: Vec::new().into(),
            redirected: false,
        };
        Ok(StreamResponse {
            head,
            body: Box::new(Body {
                stream: Arc::clone(&self.stream),
                steps: self.steps.clone(),
                at: 0,
                pos: 0,
                left: 0,
                trickled: 0,
                gates: Arc::clone(&self.gates),
                counters: Arc::clone(&self.counters),
            }),
        })
    }
}
