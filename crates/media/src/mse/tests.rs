//! Tests of the segment parser and the coded frame processing on the test
//! streams of `fixtures/media/mse/` (their frame tables against
//! `tests/data/mse-frames.txt`, recorded once from
//! `tools/media/mp4info.py --packets`) and on streams that the tests build
//! (Mux's time stamps, limits, layouts that the test streams lack). The
//! expected ranges are Chromium 148's (diagnosis 9.3 and the probe files
//! `mse-*.json`).
//!
//! The tests are in the child modules: `parser` (the segment parser),
//! `buffer` (the coded frame processing), `limit_cases` (quotas, leases,
//! eviction and hostile segments; not `limits`, which would hide
//! `mse::limits` here) and `work` (the work of the track buffers). This
//! file has the helpers that they share.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use super::lease::test_lease::Counting;
use super::*;

mod buffer;
pub(crate) mod build;
mod limit_cases;
mod parser;
mod work;

use build::stream_bytes as fixture;
use build::{Sample, Traf};

/// Parses `parts` one after the other (each a separate call).
fn parse_all(parts: &[&[u8]]) -> (Vec<Parsed>, Result<(), ParseError>, SegmentParser) {
    let mut parser = SegmentParser::new();
    let mut out = Vec::new();
    for part in parts {
        let mut rest: &[u8] = part;
        loop {
            match parser.parse(rest, usize::MAX, &mut out) {
                Ok(n) => {
                    rest = &rest[n..];
                    if rest.is_empty() && !parser.has_ready_frames() {
                        break;
                    }
                }
                Err(e) => return (out, Err(e), parser),
            }
        }
    }
    (out, Ok(()), parser)
}

const VIDEO: TypeKinds = TypeKinds {
    video: true,
    audio: false,
};
const AUDIO: TypeKinds = TypeKinds {
    video: false,
    audio: true,
};
const MUXED: TypeKinds = TypeKinds {
    video: true,
    audio: true,
};

fn core(kinds: TypeKinds) -> SourceBufferCore {
    SourceBufferCore::new(kinds, Arc::new(NoLease))
}

/// Appends `bytes` with the playhead at 0: the step that the append ended
/// with.
fn append(core: &mut SourceBufferCore, bytes: &[u8]) -> AppendStep {
    append_at(core, bytes, 0).unwrap()
}

fn append_at(
    core: &mut SourceBufferCore,
    bytes: &[u8],
    current_time: i64,
) -> Result<AppendStep, QuotaExceeded> {
    core.prepare_append(bytes.len(), current_time)?;
    core.begin_append(bytes.to_vec());
    loop {
        let step = core.run(limits::FRAMES_PER_TASK);
        if step != AppendStep::More {
            return Ok(step);
        }
    }
}

fn audio_core_with_lease(limit: usize) -> (SourceBufferCore, Arc<Counting>) {
    let lease = Arc::new(Counting::new(limit));
    let mut c = SourceBufferCore::new(AUDIO, Arc::clone(&lease) as Arc<dyn ByteLease>);
    append(&mut c, &build::init_audio());
    (c, lease)
}

fn feed(core: &mut SourceBufferCore, names: &[&str]) {
    for name in names {
        assert_eq!(append(core, &fixture(name)), AppendStep::Done, "{name}");
    }
}

/// Ranges in seconds rounded to ms, as the probes print them.
fn secs(ranges: &[(i64, i64)]) -> Vec<(f64, f64)> {
    let r = |us: i64| (us as f64 / 1000.0).round() / 1000.0;
    ranges.iter().map(|&(a, b)| (r(a), r(b))).collect()
}

fn buffered(core: &SourceBufferCore) -> Vec<(f64, f64)> {
    secs(&core.buffered(false))
}
