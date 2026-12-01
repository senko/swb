//! The segment parser of a `SourceBuffer` for the ISO BMFF byte stream
//! (MSE "segment parser loop", <https://w3c.github.io/media-source/#sourcebuffer-segment-parser-loop>,
//! and the ISO BMFF byte stream format; ADR 0048 section 2).
//!
//! It scans top-level boxes. `moov` (an initialization segment) and `moof`
//! are held until they are complete (at most [`limits::MAX_HELD_BOX`]
//! bytes); the boxes that are accepted and skipped (`ftyp`, `styp`, `sidx`,
//! `free`, ...) are skipped as their bytes come, without holding them; any
//! other type is an error as soon as its header is read. In an `mdat`, each
//! frame of the last `moof` is given out as soon as its bytes are there, in
//! the order of the frame table; only the bytes from the lowest offset of a
//! frame not given out yet are kept. Complete boxes are parsed from the
//! appended bytes in place: only an incomplete tail is copied.
//!
//! [`SegmentParser::parse`] stops after a number of frames, so that the
//! caller can split a large append over several tasks (ADR 0048 section 4).

use std::sync::Arc;

use super::boxes::{FourCc, Header, MAX_HEADER, header};
use super::init::{EntryDetail, InitSegment, parse_moov};
use super::moof::{Sample, parse_moof};
use super::{ParseError, TrackKind, limits, ticks_to_us};

/// A frame that the parser gives out: times in microseconds (each converted
/// from its own tick count), before `timestampOffset`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedFrame {
    /// The kind of its track.
    pub kind: TrackKind,
    /// The decode time.
    pub dts: i64,
    /// The presentation time.
    pub pts: i64,
    /// The duration (the end of the frame in decode time minus `dts`).
    pub duration: i64,
    /// A random access point.
    pub key: bool,
    /// The bytes.
    pub data: Vec<u8>,
}

/// What the parser gives out, in the order of the byte stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parsed {
    /// An initialization segment.
    Init(Arc<InitSegment>),
    /// A media segment starts: the lowest presentation time of its frames
    /// (microseconds, before the offset).
    SegmentStart(i64),
    /// A coded frame.
    Frame(ParsedFrame),
    /// The media segment ends (its `mdat` is complete).
    SegmentEnd,
}

/// The skipped top-level boxes (ADR 0048 section 2).
const SKIPPED: [&FourCc; 12] = [
    b"ftyp", b"styp", b"sidx", b"ssix", b"prft", b"emsg", b"free", b"skip", b"uuid", b"udta",
    b"meta", b"pdin",
];

/// Where the parser is.
#[derive(Debug)]
enum State {
    /// At the start of a box (with `held` the first bytes of its header).
    Header,
    /// In a `moov` or a `moof` that is held until it is complete.
    Held(Header),
    /// In a skipped box: the bytes that are left.
    Skip(u64),
    /// In the payload of an `mdat`.
    Mdat(Mdat),
}

/// The frames of the last `moof` that wait for their bytes.
#[derive(Debug)]
struct Moof {
    samples: Vec<Sample>,
    /// The next frame to give out.
    next: usize,
    /// `lowest[i]`: the lowest offset of the frames from `i` on.
    lowest: Vec<u64>,
    /// The init segment that the frames belong to.
    init: Arc<InitSegment>,
}

impl Moof {
    /// The lowest offset of a frame that is not given out yet.
    fn keep_from(&self) -> u64 {
        self.lowest.get(self.next).copied().unwrap_or(u64::MAX)
    }
}

/// The payload of an `mdat`, in offsets from the start of the `moof`.
#[derive(Debug)]
struct Mdat {
    /// The end of the payload.
    end: u64,
    /// The offset of the next byte to come.
    received: u64,
    /// The bytes from `buf_start` to `received` that frames still need.
    buf: Vec<u8>,
    buf_start: u64,
}

/// The segment parser of one `SourceBuffer`.
#[derive(Debug)]
pub struct SegmentParser {
    state: State,
    /// The bytes of a box header, or of a held box, that came so far.
    held: Vec<u8>,
    /// The last initialization segment.
    init: Option<Arc<InitSegment>>,
    /// The frame table of the current media segment.
    moof: Option<Moof>,
    /// The bytes since the start of the current `moof` (the base of the
    /// data offsets).
    since_moof: u64,
    /// The bytes of the frames that the current [`SegmentParser::parse`]
    /// call gave out.
    task_bytes: usize,
}

impl Default for SegmentParser {
    fn default() -> Self {
        SegmentParser::new()
    }
}

impl SegmentParser {
    /// A parser that waits for the first box.
    pub fn new() -> SegmentParser {
        SegmentParser {
            state: State::Header,
            held: Vec::new(),
            init: None,
            moof: None,
            since_moof: 0,
            task_bytes: 0,
        }
    }

    /// The last initialization segment.
    pub fn init(&self) -> Option<&Arc<InitSegment>> {
        self.init.as_ref()
    }

    /// The bytes that the parser holds between appends: an incomplete box
    /// header or held box, and the bytes of an `mdat` that frames still
    /// need.
    pub fn held_bytes(&self) -> usize {
        let mdat = match &self.state {
            State::Mdat(m) => m.buf.len(),
            _ => 0,
        };
        self.held.len() + mdat
    }

    /// True while a media segment is parsed in part (MSE append state
    /// `PARSING_MEDIA_SEGMENT`): a `moof` that is held, or frames that
    /// wait for their bytes.
    pub fn in_media_segment(&self) -> bool {
        self.moof.is_some() || matches!(&self.state, State::Held(h) if &h.kind == b"moof")
    }

    /// MSE "reset parser state": the held bytes and the current media
    /// segment go; the initialization segment stays. The next bytes must
    /// start a box.
    pub fn reset(&mut self) {
        self.state = State::Header;
        self.held = Vec::new();
        self.moof = None;
        self.since_moof = 0;
    }

    /// Forgets the initialization segment too (`changeType`: the next
    /// media segment needs a new one).
    pub fn forget_init(&mut self) {
        self.reset();
        self.init = None;
    }

    /// Parses `data`, appending what it finds to `out`, and stops after
    /// `max_frames` frames. Returns the number of bytes of `data` that it
    /// took: all of them (an incomplete tail is held), or fewer when it
    /// stopped at the frame limit. After an error the parser is in an
    /// undefined state: the caller resets it (the append error algorithm).
    pub fn parse(
        &mut self,
        data: &[u8],
        max_frames: usize,
        out: &mut Vec<Parsed>,
    ) -> Result<usize, ParseError> {
        let mut pos = 0;
        let mut frames = 0;
        self.task_bytes = 0;
        loop {
            // The frames copy their bytes: stop after a number of bytes too,
            // so that the frames that the caller has not charged yet stay
            // few (the caller calls again).
            if frames >= max_frames || self.task_bytes >= limits::PARSE_CALL_BYTES {
                return Ok(pos);
            }
            let rest = data.get(pos..).unwrap_or(&[]);
            // The frames of a complete mdat that a frame limit held back
            // need no bytes.
            let ready = self.has_ready_frames();
            if rest.is_empty() && !ready {
                return Ok(pos);
            }
            let taken = match &mut self.state {
                State::Header => self.at_header(rest, out)?,
                State::Held(h) => {
                    let h = *h;
                    self.in_held(h, rest, out)?
                }
                State::Skip(left) => {
                    let n = usize::try_from(*left).unwrap_or(usize::MAX).min(rest.len());
                    *left -= n as u64;
                    if *left == 0 {
                        self.state = State::Header;
                    }
                    n
                }
                State::Mdat(_) => {
                    let (n, given) = self.in_mdat(rest, max_frames - frames, out)?;
                    frames += given;
                    n
                }
            };
            pos += taken;
            self.since_moof = self.since_moof.saturating_add(taken as u64);
        }
    }

    /// True if frames whose bytes are all here wait to be given out (a
    /// frame or byte limit stopped the parser): a call of
    /// [`SegmentParser::parse`] with no bytes gives them.
    pub fn has_ready_frames(&self) -> bool {
        match (&self.state, &self.moof) {
            (State::Mdat(m), Some(moof)) => {
                m.received >= m.end
                    || moof
                        .samples
                        .get(moof.next)
                        .is_some_and(|s| s.end() <= m.received)
            }
            _ => false,
        }
    }

    /// At the start of a box: reads its header (holding an incomplete
    /// one) and starts the box. Returns the bytes taken.
    fn at_header(&mut self, rest: &[u8], out: &mut Vec<Parsed>) -> Result<usize, ParseError> {
        if self.held.is_empty() {
            let Some(h) = header(rest)? else {
                self.held.extend_from_slice(rest);
                return Ok(rest.len());
            };
            let len = usize::try_from(h.header_len).unwrap_or(usize::MAX);
            self.start_box(h)?;
            if let State::Held(_) = self.state {
                // A held box whose whole bytes are here is parsed in place.
                if let Some(whole) = usize::try_from(h.size).ok().and_then(|s| rest.get(..s)) {
                    self.held.clear();
                    self.state = State::Header;
                    self.box_done(h, whole, out)?;
                    return Ok(whole.len());
                }
                self.held.extend_from_slice(rest.get(..len).unwrap_or(&[]));
            }
            Ok(len)
        } else {
            // Complete the header one byte at a time (at most 32), so that
            // no byte after it is taken.
            let mut taken = 0;
            while self.held.len() < MAX_HEADER && taken < rest.len() {
                if header(&self.held)?.is_some() {
                    break;
                }
                self.held.push(rest[taken]);
                taken += 1;
            }
            if let Some(h) = header(&self.held)? {
                // The bytes of the header that came with an earlier append
                // were counted then: the box starts before them.
                let counted = (self.held.len() - taken) as u64;
                self.since_moof = self.since_moof.saturating_sub(counted);
                self.start_box(h)?;
                self.since_moof = self.since_moof.saturating_add(counted);
                if !matches!(self.state, State::Held(_)) {
                    self.held.clear();
                } else if h.size as usize == self.held.len() {
                    let whole = std::mem::take(&mut self.held);
                    self.state = State::Header;
                    self.box_done(h, &whole, out)?;
                }
            }
            Ok(taken)
        }
    }

    /// The header `h` was read: enters the state of the box.
    fn start_box(&mut self, h: Header) -> Result<(), ParseError> {
        match &h.kind {
            b"moov" | b"moof" => {
                if h.size > limits::MAX_HELD_BOX {
                    return Err(ParseError::Limit("the bytes of a moov or moof box"));
                }
                if &h.kind == b"moov" && self.moof.is_some() {
                    return Err(ParseError::Invalid(
                        "an initialization segment inside a media segment".to_owned(),
                    ));
                }
                if &h.kind == b"moof" {
                    if self.moof.is_some() {
                        return Err(ParseError::Invalid(
                            "a moof before the mdat of the previous moof".to_owned(),
                        ));
                    }
                    if self.init.is_none() {
                        return Err(ParseError::MediaBeforeInit);
                    }
                    self.since_moof = 0;
                }
                self.state = State::Held(h);
            }
            b"mdat" => {
                let Some(moof) = &self.moof else {
                    return Err(ParseError::Invalid("an mdat without a moof".to_owned()));
                };
                // The payload in offsets from the start of the moof.
                let start = self.since_moof.saturating_add(h.header_len);
                let end = self.since_moof.saturating_add(h.size);
                if let Some(s) = moof
                    .samples
                    .iter()
                    .find(|s| s.offset < start || s.end() > end)
                {
                    return Err(ParseError::Invalid(format!(
                        "the bytes of a frame ({}..{}) lie outside the mdat ({start}..{end})",
                        s.offset,
                        s.end()
                    )));
                }
                // Samples may overlap (no real stream has them), but their
                // sizes together must fit the payload: this bounds the bytes
                // that the frames copy to the payload (ADR 0048 section 8).
                let total = moof
                    .samples
                    .iter()
                    .fold(0u64, |t, s| t.saturating_add(u64::from(s.size)));
                if total > end.saturating_sub(start) {
                    return Err(ParseError::Invalid(format!(
                        "the frames of the moof ({total} bytes) are larger than its mdat ({} bytes)",
                        end.saturating_sub(start)
                    )));
                }
                self.state = State::Mdat(Mdat {
                    end,
                    received: start,
                    buf: Vec::new(),
                    buf_start: start,
                });
            }
            kind if SKIPPED.contains(&kind) || kind == b"mfra" => {
                let left = h.size - h.header_len;
                self.state = if left == 0 {
                    State::Header
                } else {
                    State::Skip(left)
                };
            }
            kind => return Err(ParseError::UnknownBox(*kind)),
        }
        Ok(())
    }

    /// In a held box: collects its bytes; parses it when complete.
    fn in_held(
        &mut self,
        h: Header,
        rest: &[u8],
        out: &mut Vec<Parsed>,
    ) -> Result<usize, ParseError> {
        let size = usize::try_from(h.size).unwrap_or(usize::MAX);
        let need = size.saturating_sub(self.held.len());
        let take = need.min(rest.len());
        self.held.extend_from_slice(rest.get(..take).unwrap_or(&[]));
        if self.held.len() == size {
            let whole = std::mem::take(&mut self.held);
            self.state = State::Header;
            self.box_done(h, &whole, out)?;
        }
        Ok(take)
    }

    /// A held box is complete.
    fn box_done(
        &mut self,
        h: Header,
        whole: &[u8],
        out: &mut Vec<Parsed>,
    ) -> Result<(), ParseError> {
        let payload = whole.get(h.header_len as usize..).unwrap_or(&[]);
        match &h.kind {
            b"moov" => {
                let init = Arc::new(parse_moov(payload)?);
                self.init = Some(Arc::clone(&init));
                out.push(Parsed::Init(init));
            }
            b"moof" => {
                let init = self
                    .init
                    .as_ref()
                    .map(Arc::clone)
                    .ok_or(ParseError::MediaBeforeInit)?;
                let samples = parse_moof(payload, &init)?;
                let mut lowest = vec![u64::MAX; samples.len() + 1];
                for i in (0..samples.len()).rev() {
                    lowest[i] = lowest[i + 1].min(samples[i].offset);
                }
                let start = samples
                    .iter()
                    .filter_map(|s| {
                        let track = init.track_by_id(s.track)?;
                        ticks_to_us(i128::from(s.dts) + i128::from(s.cts), track.timescale)?
                            .checked_add(track.edit_shift_us)
                    })
                    .min();
                if let Some(start) = start {
                    out.push(Parsed::SegmentStart(start));
                }
                self.moof = Some(Moof {
                    samples,
                    next: 0,
                    lowest,
                    init,
                });
            }
            _ => {}
        }
        Ok(())
    }

    /// In an `mdat`: takes bytes up to the end of the next frame to give
    /// out, gives out the frames whose bytes are complete (at most
    /// `budget`), and keeps the bytes that the other frames need. Returns
    /// the bytes taken and the frames given out.
    fn in_mdat(
        &mut self,
        rest: &[u8],
        budget: usize,
        out: &mut Vec<Parsed>,
    ) -> Result<(usize, usize), ParseError> {
        let (State::Mdat(mdat), Some(moof)) = (&mut self.state, &mut self.moof) else {
            return Ok((rest.len(), 0));
        };
        let target = match moof.samples.get(moof.next) {
            Some(s) => s.end().max(mdat.received),
            None => mdat.end,
        };
        let n = usize::try_from(target.min(mdat.end) - mdat.received)
            .unwrap_or(usize::MAX)
            .min(rest.len());
        let chunk = rest.get(..n).unwrap_or(&[]);
        let before = mdat.received;
        let after = before + n as u64;
        let mut given = 0;
        while given < budget && self.task_bytes < limits::PARSE_CALL_BYTES {
            let Some(s) = moof.samples.get(moof.next).copied() else {
                break;
            };
            if s.end() > after {
                break;
            }
            let data = frame_bytes(mdat, before, chunk, s.offset, s.end());
            self.task_bytes = self.task_bytes.saturating_add(data.len());
            out.push(Parsed::Frame(frame(&moof.init, &s, data)?));
            moof.next += 1;
            given += 1;
        }
        // Keep the bytes that the frames not given out need.
        let keep = moof.keep_from();
        if keep >= before {
            mdat.buf.clear();
        } else if keep > mdat.buf_start {
            let drop = usize::try_from(keep - mdat.buf_start).unwrap_or(usize::MAX);
            mdat.buf.drain(..drop.min(mdat.buf.len()));
            mdat.buf_start = keep;
        }
        if keep < after {
            let from = keep.max(before);
            if mdat.buf.is_empty() {
                mdat.buf_start = from;
            }
            let skip = usize::try_from(from - before).unwrap_or(usize::MAX);
            mdat.buf.extend_from_slice(chunk.get(skip..).unwrap_or(&[]));
        }
        mdat.received = after;
        // Every frame lies inside the mdat (checked at its header): when
        // the mdat is complete and all frames are given out, the media
        // segment ends. Frames that a frame limit held back wait in the
        // complete mdat.
        if mdat.received >= mdat.end && moof.next >= moof.samples.len() {
            self.state = State::Header;
            self.moof = None;
            out.push(Parsed::SegmentEnd);
        }
        Ok((n, given))
    }
}

/// The bytes `a..b` of the mdat from the kept bytes and the new chunk,
/// which starts at offset `before`.
fn frame_bytes(mdat: &Mdat, before: u64, chunk: &[u8], a: u64, b: u64) -> Vec<u8> {
    let mut data = Vec::with_capacity(usize::try_from(b - a).unwrap_or(0));
    if a < before {
        let from = usize::try_from(a.saturating_sub(mdat.buf_start)).unwrap_or(usize::MAX);
        let to = usize::try_from(b.min(before).saturating_sub(mdat.buf_start)).unwrap_or(0);
        data.extend_from_slice(mdat.buf.get(from..to).unwrap_or(&[]));
    }
    if b > before {
        let from = usize::try_from(a.max(before) - before).unwrap_or(usize::MAX);
        let to = usize::try_from(b - before).unwrap_or(0);
        data.extend_from_slice(chunk.get(from..to).unwrap_or(&[]));
    }
    data
}

/// The frame of `sample` with its bytes: the times in microseconds and the
/// checks of an append (ADR 0048 section 2).
fn frame(init: &InitSegment, sample: &Sample, data: Vec<u8>) -> Result<ParsedFrame, ParseError> {
    let track = init
        .track_by_id(sample.track)
        .ok_or(ParseError::Truncated("a frame of an unknown track"))?;
    let scale = track.timescale;
    let dts_ticks = i128::from(sample.dts);
    // Each time from its own tick count, then the edit list's shift.
    let us = |ticks: i128| {
        ticks_to_us(ticks, scale)
            .and_then(|t| t.checked_add(track.edit_shift_us))
            .ok_or(ParseError::TimeOverflow)
    };
    let dts = us(dts_ticks)?;
    let pts = us(dts_ticks + i128::from(sample.cts))?;
    let end = us(dts_ticks + i128::from(sample.duration))?;
    match &track.detail {
        EntryDetail::Video {
            nal_length_size, ..
        } => check_nal_units(&data, usize::from(*nal_length_size))?,
        EntryDetail::Audio { .. } => {
            if data.is_empty() {
                return Err(ParseError::BadSample(TrackKind::Audio));
            }
        }
    }
    Ok(ParsedFrame {
        kind: track.kind,
        dts,
        pts,
        duration: end - dts,
        key: sample.is_sync(),
        data,
    })
}

/// An H.264 sample is a sequence of NAL units whose length fields
/// (`length_size` bytes, from the `avcC`) fill it exactly, each with a
/// forbidden zero bit of 0 (ADR 0048 section 2: Chromium fails these at the
/// append).
pub(crate) fn check_nal_units(data: &[u8], length_size: usize) -> Result<(), ParseError> {
    let bad = || ParseError::BadSample(TrackKind::Video);
    if data.is_empty() {
        return Err(bad());
    }
    let mut rest = data;
    while !rest.is_empty() {
        let field = rest.get(..length_size).ok_or_else(bad)?;
        let len = field.iter().fold(0usize, |n, &b| (n << 8) | usize::from(b));
        let unit = rest
            .get(length_size..length_size.saturating_add(len))
            .ok_or_else(bad)?;
        match unit.first() {
            Some(first) if first & 0x80 == 0 => {}
            _ => return Err(bad()),
        }
        rest = rest.get(length_size + len..).unwrap_or(&[]);
    }
    Ok(())
}
