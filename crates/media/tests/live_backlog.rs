//! A live audio stream does not stutter (M16 step 2a, ADR 0047 "Implementation
//! notes (M16 step 2a)"): a station sends 33 s of audio at once and then one
//! block at a time, and a read of the byte source at the live edge waits for
//! the next block. Without a bound of the audio backlog the demux thread had
//! read all of the burst into the backlog by then, and while it waited
//! nothing moved audio from the backlog into the 1 s ring: 1 s of sound, 1 s
//! of silence. The tests use a byte source that gives the burst and then
//! waits at a gate, and an external consumer of the ring (the audio mixer's
//! way).
#![cfg(feature = "ffmpeg")]

mod common;

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use common::driver::{HANG, TestWaker, options, wait_until};
use common::fixture_bytes;
use swb_media::pipeline::{AudioOutput, Pipeline, SourceOpener};
use swb_media::{ByteSource, SampleRing};

/// A gate that the reads past the burst wait at; a cancelled gate fails the
/// waiting read (the pipeline closes).
#[derive(Default)]
struct Gate {
    /// (open, cancelled).
    state: Mutex<(bool, bool)>,
    cv: Condvar,
    reached: AtomicBool,
}

impl Gate {
    fn open(&self) {
        self.state.lock().expect("lock").0 = true;
        self.cv.notify_all();
    }

    fn cancel(&self) {
        self.state.lock().expect("lock").1 = true;
        self.cv.notify_all();
    }

    /// Whether a read has waited at the gate.
    fn reached(&self) -> bool {
        self.reached.load(Ordering::SeqCst)
    }

    fn pass(&self) -> io::Result<()> {
        self.reached.store(true, Ordering::SeqCst);
        let guard = self.state.lock().expect("lock");
        let guard = self
            .cv
            .wait_while(guard, |(open, cancelled)| !*open && !*cancelled)
            .expect("lock");
        if guard.1 {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "cancelled",
            ));
        }
        Ok(())
    }
}

/// A stream (no size, no seek) that gives `burst` bytes at once and then
/// waits at the gate.
struct GatedStream {
    data: Arc<[u8]>,
    pos: usize,
    burst: usize,
    gate: Arc<Gate>,
}

impl ByteSource for GatedStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.burst {
            self.gate.pass()?;
            self.burst = self.data.len();
        }
        let rest = self.data.get(self.pos..self.burst).unwrap_or_default();
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        self.pos += n;
        Ok(n)
    }

    fn seek(&mut self, _pos: u64) -> io::Result<u64> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "a stream"))
    }

    fn size(&mut self) -> Option<u64> {
        None
    }
}

/// `fixtures/media/mp3-long.mp3` (10 s, 48 kbit/s) four times: 40 s. The
/// stream gives 33 s of it at once.
fn burst_opener(gate: &Arc<Gate>) -> SourceOpener {
    let one = fixture_bytes("mp3-long.mp3");
    let data: Arc<[u8]> = one.repeat(4).into();
    let burst = data.len() * 33 / 40;
    let open_gate = Arc::clone(gate);
    let cancel_gate = Arc::clone(gate);
    SourceOpener::new(
        move || {
            Ok(Box::new(GatedStream {
                data: Arc::clone(&data),
                pos: 0,
                burst,
                gate: Arc::clone(&open_gate),
            }) as Box<dyn ByteSource>)
        },
        Some(Arc::new(move || cancel_gate.cancel())),
    )
}

/// Takes `seconds` of audio out of `ring` as the audio mixer does, as fast
/// as it comes; fails when the ring stays empty for 2 s. Returns the frames.
fn consume(ring: &SampleRing, seconds: u64, gate: &Gate) -> u64 {
    let target = seconds * 48_000;
    let mut buf = vec![0f32; 2 * 4_800];
    let mut taken = 0;
    let mut last_data = Instant::now();
    while taken < target {
        let n = ring.pop(&mut buf) as u64;
        if n > 0 {
            taken += n;
            last_data = Instant::now();
        } else {
            assert!(
                last_data.elapsed() < Duration::from_secs(2),
                "the ring stays empty after {} ms of audio: the read of the byte source \
                 waits at the live edge (gate reached: {}) and nothing refills the ring",
                taken * 1000 / 48_000,
                gate.reached()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    taken
}

/// The cause of the stutter: with the burst read and the source waiting, the
/// ring is refilled from the backlog. The thread waits for room in the ring
/// when the backlog holds 2 s, so it does not reach the gate while 8 s of
/// the burst of 33 s are taken out (the ring and the backlog hold 3 s, the
/// demuxer's own buffer a few more). Without the bound the thread has read
/// the whole burst after milliseconds, waits at the gate, and the ring is
/// empty after 1 s.
#[test]
fn the_ring_is_refilled_from_the_backlog_while_the_stream_has_no_data() {
    let gate = Arc::new(Gate::default());
    let waker = Arc::new(TestWaker::default());
    let mut p = Pipeline::open(burst_opener(&gate), options(&waker));
    p.set_output(AudioOutput::External);
    wait_until("the ring", || p.samples().is_some());
    let ring = p.samples().expect("an audio track");
    wait_until("the ring is full", || ring.free() == 0);
    let taken = consume(&ring, 8, &gate);
    assert!(taken >= 8 * 48_000);
    assert!(
        !gate.reached(),
        "the thread read to the live edge while 8 s of audio were taken out"
    );
    // The station's next blocks come: the audio goes on to the end of the
    // 40 s (the last frames of the decoder's delay aside).
    gate.open();
    let started = Instant::now();
    let more = consume(&ring, 6, &gate);
    assert!(more >= 6 * 48_000);
    assert!(started.elapsed() < HANG);
}
