//! Builds small ISO BMFF init and media segments for the tests: one track
//! (track id 1), `default-base-is-moof`, a `tfdt` of version 1, and a
//! `trun` with every per-sample field.

#![allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "the box types are written as byte string literals"
)]

/// The bytes of the file `name` of the test streams in
/// `fixtures/media/mse/`. This is the one in-crate copy of the setup of the
/// tests on these streams (`mse/tests/`, `decode.rs`, `feed.rs`);
/// `tests/common/feed.rs` has the same helpers for the integration tests,
/// which cannot use `cfg(test)` items. The helpers after it are used by the
/// tests of `decode.rs` and `feed.rs`, which need FFmpeg.
pub(crate) fn stream_bytes(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/media/mse")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// A buffer for the stream `stream` (`v`, `a`, `av`: the kinds of tracks
/// follow from the name).
#[cfg(feature = "ffmpeg")]
pub(crate) fn core_for(stream: &str) -> crate::mse::SourceBufferCore {
    use std::sync::Arc;

    use crate::mse::{ByteLease, NoLease, SourceBufferCore, TypeKinds};

    let kinds = TypeKinds {
        video: stream.contains('v'),
        audio: stream.contains('a'),
    };
    SourceBufferCore::new(kinds, Arc::new(NoLease) as Arc<dyn ByteLease>)
}

/// Appends `bytes` to `core` with the playhead at 0 and runs the append to
/// its end.
#[cfg(feature = "ffmpeg")]
pub(crate) fn append_bytes(core: &mut crate::mse::SourceBufferCore, bytes: &[u8]) {
    use crate::mse::AppendStep;

    core.prepare_append(bytes.len(), 0).expect("fits");
    core.begin_append(bytes.to_vec());
    while core.run(100_000) == AppendStep::More {}
}

/// A buffer of `stream` with its init segment and the segments 0 to
/// `segments - 1` appended.
#[cfg(feature = "ffmpeg")]
pub(crate) fn stream_core(stream: &str, segments: usize) -> crate::mse::SourceBufferCore {
    let mut core = core_for(stream);
    append_bytes(&mut core, &stream_bytes(&format!("{stream}-init.mp4")));
    for i in 0..segments {
        append_bytes(&mut core, &stream_bytes(&format!("{stream}-{i}.m4s")));
    }
    core
}

/// One frame of a built segment.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sample {
    pub(crate) duration: u32,
    pub(crate) key: bool,
    pub(crate) cts: i32,
    /// The bytes of the frame (a video frame needs at least 5: one NAL
    /// unit with a 4-byte length).
    pub(crate) size: u32,
}

/// One track fragment.
#[derive(Clone, Debug)]
pub(crate) struct Traf {
    pub(crate) track: u32,
    pub(crate) tfdt: u64,
    pub(crate) samples: Vec<Sample>,
}

fn bx(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn full(kind: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut p = ((u32::from(version) << 24) | flags).to_be_bytes().to_vec();
    p.extend_from_slice(payload);
    bx(kind, &p)
}

fn moov(trak: Vec<u8>) -> Vec<u8> {
    let mut mvhd = vec![0; 8];
    mvhd.extend_from_slice(&1000u32.to_be_bytes());
    mvhd.extend_from_slice(&0u32.to_be_bytes());
    mvhd.extend_from_slice(&[0; 80]);
    let mut trex = 1u32.to_be_bytes().to_vec();
    trex.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    let mvex = bx(b"mvex", &full(b"trex", 0, 0, &trex));
    let mut payload = full(b"mvhd", 0, 0, &mvhd);
    payload.extend(trak);
    payload.extend(mvex);
    let mut out = bx(b"ftyp", b"isom\0\0\0\x01isomiso6");
    out.extend(bx(b"moov", &payload));
    out
}

fn trak(handler: &[u8; 4], timescale: u32, entry: Vec<u8>) -> Vec<u8> {
    let mut tkhd = vec![0; 8];
    tkhd.extend_from_slice(&1u32.to_be_bytes());
    tkhd.extend_from_slice(&[0; 72]);
    let mut mdhd = vec![0; 8];
    mdhd.extend_from_slice(&timescale.to_be_bytes());
    mdhd.extend_from_slice(&[0; 8]);
    let mut hdlr = vec![0; 4];
    hdlr.extend_from_slice(handler);
    hdlr.extend_from_slice(&[0; 13]);
    let mut stsd = 1u32.to_be_bytes().to_vec();
    stsd.extend(entry);
    let stbl = bx(b"stbl", &full(b"stsd", 0, 0, &stsd));
    let minf = bx(b"minf", &stbl);
    let mut mdia = full(b"mdhd", 0, 0, &mdhd);
    mdia.extend(full(b"hdlr", 0, 0, &hdlr));
    mdia.extend(minf);
    let mut payload = full(b"tkhd", 0, 3, &tkhd);
    payload.extend(bx(b"mdia", &mdia));
    bx(b"trak", &payload)
}

/// An init segment with one H.264 track of `width` x `height`.
pub(crate) fn init_video(timescale: u32, width: u16, height: u16) -> Vec<u8> {
    init_video_full(timescale, width, height, &[1, 0x64, 0, 0x1e, 0xff, 0xe0, 0])
}

/// An init segment with one H.264 track whose `avcC` payload is `config`.
pub(crate) fn init_video_with_config(config: &[u8]) -> Vec<u8> {
    init_video_full(90_000, 320, 240, config)
}

fn init_video_full(timescale: u32, width: u16, height: u16, config: &[u8]) -> Vec<u8> {
    let mut avc1 = vec![0; 24];
    avc1.extend_from_slice(&width.to_be_bytes());
    avc1.extend_from_slice(&height.to_be_bytes());
    avc1.extend_from_slice(&[0; 50]);
    avc1.extend(bx(b"avcC", config));
    moov(trak(b"vide", timescale, bx(b"avc1", &avc1)))
}

/// An init segment with two H.264 tracks.
pub(crate) fn init_two_videos() -> Vec<u8> {
    let mut avc1 = vec![0; 24];
    avc1.extend_from_slice(&320u16.to_be_bytes());
    avc1.extend_from_slice(&240u16.to_be_bytes());
    avc1.extend_from_slice(&[0; 50]);
    avc1.extend(bx(b"avcC", &[1, 0x64, 0, 0x1e, 0xff, 0xe0, 0]));
    let one = trak(b"vide", 90_000, bx(b"avc1", &avc1));
    moov([one.clone(), one].concat())
}

/// An init segment with one AAC-LC track at 48 kHz.
pub(crate) fn init_audio() -> Vec<u8> {
    let mut mp4a = vec![0; 16];
    mp4a.extend_from_slice(&2u16.to_be_bytes());
    mp4a.extend_from_slice(&[0, 16, 0, 0, 0, 0]);
    mp4a.extend_from_slice(&(48_000u32 << 16).to_be_bytes());
    let dsi = [5, 2, 0x11, 0x90];
    let mut dc = vec![0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    dc.extend_from_slice(&dsi);
    let mut es = vec![0, 1, 0, 4, dc.len() as u8];
    es.extend(dc);
    es.extend_from_slice(&[6, 1, 2]);
    let mut esds = vec![3, es.len() as u8];
    esds.extend(es);
    mp4a.extend(full(b"esds", 0, 0, &esds));
    moov(trak(b"soun", 48_000, bx(b"mp4a", &mp4a)))
}

fn sample_bytes(size: u32) -> Vec<u8> {
    let mut v = vec![0x21u8; size as usize];
    if size >= 5 {
        v[..4].copy_from_slice(&(size - 4).to_be_bytes());
        v[4] = 0x65;
    }
    v
}

fn trun(samples: &[Sample], data_offset: u32) -> Vec<u8> {
    let mut p = (samples.len() as u32).to_be_bytes().to_vec();
    p.extend_from_slice(&data_offset.to_be_bytes());
    for s in samples {
        p.extend_from_slice(&s.duration.to_be_bytes());
        p.extend_from_slice(&s.size.to_be_bytes());
        let flags: u32 = if s.key { 0x0200_0000 } else { 0x0101_0000 };
        p.extend_from_slice(&flags.to_be_bytes());
        p.extend_from_slice(&s.cts.to_be_bytes());
    }
    full(b"trun", 1, 0x01 | 0xf00, &p)
}

fn traf(t: &Traf, data_offset: u32) -> Vec<u8> {
    let mut p = full(b"tfhd", 0, 0x02_0000, &t.track.to_be_bytes());
    p.extend(full(b"tfdt", 1, 0, &t.tfdt.to_be_bytes()));
    p.extend(trun(&t.samples, data_offset));
    bx(b"traf", &p)
}

fn moof(trafs: &[Traf], offsets: &[u32]) -> Vec<u8> {
    let mut p = full(b"mfhd", 0, 0, &1u32.to_be_bytes());
    for (t, &o) in trafs.iter().zip(offsets) {
        p.extend(traf(t, o));
    }
    bx(b"moof", &p)
}

/// A media segment (`moof` + `mdat`) whose frames lie in the `mdat` in the
/// order of the trafs.
pub(crate) fn segment(trafs: &[Traf]) -> Vec<u8> {
    let sizes: Vec<u32> = trafs
        .iter()
        .map(|t| t.samples.iter().map(|s| s.size).sum())
        .collect();
    let moof_len = moof(trafs, &vec![0; trafs.len()]).len() as u32;
    let mut offsets = Vec::new();
    let mut at = moof_len + 8;
    for size in &sizes {
        offsets.push(at);
        at += size;
    }
    let mut out = moof(trafs, &offsets);
    let mut data = Vec::new();
    for t in trafs {
        for s in &t.samples {
            data.extend(sample_bytes(s.size));
        }
    }
    out.extend(bx(b"mdat", &data));
    out
}

/// The `moof` of a segment only (for the limits that its parse checks).
pub(crate) fn segment_table_only(trafs: &[Traf]) -> Vec<u8> {
    let moof_len = moof(trafs, &vec![0; trafs.len()]).len() as u32;
    moof(trafs, &vec![moof_len + 8; trafs.len()])
}

/// The boxes of `data` with `new_box` put into the container at `path`
/// (after its child of type `after`, or first with `None`); the sizes of
/// the containers on the path grow with it.
fn insert(data: &[u8], path: &[&[u8; 4]], after: Option<&[u8; 4]>, new_box: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if path.is_empty() && after.is_none() {
        out.extend_from_slice(new_box);
    }
    let mut o = 0;
    while o + 8 <= data.len() {
        let size = u32::from_be_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]) as usize;
        let kind = &data[o + 4..o + 8];
        let whole = &data[o..o + size];
        match path.split_first() {
            Some((first, rest)) if kind == first.as_slice() => {
                out.extend(bx(first, &insert(&whole[8..], rest, after, new_box)));
            }
            _ => {
                out.extend_from_slice(whole);
                if path.is_empty() && after.is_some_and(|a| kind == a.as_slice()) {
                    out.extend_from_slice(new_box);
                }
            }
        }
        o += size;
    }
    out
}

/// `init` with an edit list in its first track: one entry that shows media
/// from `media_time`.
pub(crate) fn with_edit_list(init: &[u8], media_time: u32) -> Vec<u8> {
    let mut entry = 1u32.to_be_bytes().to_vec();
    entry.extend_from_slice(&0u32.to_be_bytes());
    entry.extend_from_slice(&media_time.to_be_bytes());
    entry.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    let edts = bx(b"edts", &full(b"elst", 0, 0, &entry));
    insert(init, &[b"moov", b"trak"], Some(b"tkhd"), &edts)
}

/// `init` with a `mehd` of `duration` (movie time scale) in its `mvex`.
pub(crate) fn with_mehd(init: &[u8], duration: u32) -> Vec<u8> {
    let mehd = full(b"mehd", 0, 0, &duration.to_be_bytes());
    insert(init, &[b"moov", b"mvex"], None, &mehd)
}

/// A `moof` whose traf has `n` truns of one frame each.
pub(crate) fn segment_with_truns(n: usize) -> Vec<u8> {
    let sample = Sample {
        duration: 1024,
        key: true,
        cts: 0,
        size: 4,
    };
    let mut p = full(b"tfhd", 0, 0x02_0000, &1u32.to_be_bytes());
    p.extend(full(b"tfdt", 1, 0, &0u64.to_be_bytes()));
    for _ in 0..n {
        p.extend(trun(&[sample], 0));
    }
    let mut m = full(b"mfhd", 0, 0, &1u32.to_be_bytes());
    m.extend(bx(b"traf", &p));
    bx(b"moof", &m)
}

/// A segment whose one `traf` has `truns` `trun`s of `per` frames of `size`
/// bytes each, all with the data offset of the first byte of the `mdat`
/// (the frames of the runs overlap), and an `mdat` of `payload_frames`
/// frames of bytes. `declared` replaces the size of the `mdat` payload in
/// its header when it is given (the bytes that follow are those of
/// `payload_frames`).
pub(crate) fn segment_shared(
    truns: usize,
    per: usize,
    size: u32,
    payload_frames: usize,
    declared: Option<usize>,
) -> Vec<u8> {
    let sample = Sample {
        duration: 1024,
        key: true,
        cts: 0,
        size,
    };
    let moof_with = |offset: u32| {
        let mut p = full(b"tfhd", 0, 0x02_0000, &1u32.to_be_bytes());
        p.extend(full(b"tfdt", 1, 0, &0u64.to_be_bytes()));
        for _ in 0..truns {
            p.extend(trun(&vec![sample; per], offset));
        }
        let mut m = full(b"mfhd", 0, 0, &1u32.to_be_bytes());
        m.extend(bx(b"traf", &p));
        bx(b"moof", &m)
    };
    let moof_len = moof_with(0).len() as u32;
    let mut out = moof_with(moof_len + 8);
    let payload = vec![0x21u8; payload_frames * size as usize];
    let mut mdat = bx(b"mdat", &payload);
    if let Some(n) = declared {
        mdat[..4].copy_from_slice(&((n + 8) as u32).to_be_bytes());
    }
    out.extend(mdat);
    out
}

/// A `moof` header that claims `claimed` bytes, with `delivered` bytes of
/// it (the header included).
pub(crate) fn partial_moof(claimed: u32, delivered: usize) -> Vec<u8> {
    let mut out = claimed.to_be_bytes().to_vec();
    out.extend_from_slice(b"moof");
    out.resize(delivered, 0);
    out
}
