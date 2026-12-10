//! AVIF images (ADR 0055): every file of `tests/data/avif/` against the pixels
//! that Chromium draws for it (the probe `tools/probes/avif-images.json`; the
//! answers are in `tests/data/avif-chromium.json`), the size limits and
//! damaged files.
//!
//! The encoders and the commands that made the files are in docs/testing.md,
//! "AVIF images (M20 step 4a)".

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::Value;

/// The largest difference of a channel from Chromium's pixel, in levels of
/// 0 to 255. Chromium converts with libyuv, swb with its own fixed-point
/// code: the rounding differs by 1 or 2, and by 3 at 10 and 12 bits.
const TOLERANCE: i32 = 3;

/// The files whose result differs from Chromium's, with the reason.
const DEPARTURES: &[(&str, &str)] = &[
    (
        "variant-brand-avis",
        "Chromium shows nothing for the brand avis without a track; swb shows the primary item",
    ),
    (
        "variant-grid-too-large",
        "the tiles do not cover the grid: Chromium gives a transparent 140 x 128 image, swb an error",
    ),
    (
        "variant-grid-tile-outside",
        "a tile of the grid starts outside the output: Chromium gives a transparent 64 x 64 image, swb an error",
    ),
    (
        "variant-identity-420",
        "the identity matrix with a 4:2:0 picture: Chromium gives a transparent image, swb an error",
    ),
    (
        "variant-identity-420-full",
        "the identity matrix with a 4:2:0 picture: Chromium gives a transparent image, swb an error",
    ),
    (
        "variant-ispe-mismatch",
        "ispe is 40 x 30 and the AV1 frame 47 x 33: Chromium shows a 40 x 30 image, swb an error",
    ),
];

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data")
}

fn file(name: &str) -> Vec<u8> {
    std::fs::read(data_dir().join("avif").join(format!("{name}.avif"))).unwrap()
}

/// Chromium's pixels of a file: width, height and the RGBA bytes
/// (not premultiplied), or `None` if Chromium could not decode it.
fn answers() -> BTreeMap<String, Option<(u32, u32, Vec<u8>)>> {
    let text = std::fs::read_to_string(data_dir().join("avif-chromium.json")).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    value
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, answer)| (name.clone(), parse_answer(answer)))
        .collect()
}

fn parse_answer(answer: &Value) -> Option<(u32, u32, Vec<u8>)> {
    let object = answer.as_object()?;
    let size = |key: &str| u32::try_from(object[key].as_u64().unwrap()).unwrap();
    let mut pixels = Vec::new();
    for word in object["d"].as_str().unwrap().split_whitespace() {
        let (color, count) = word.split_once('*').unwrap_or((word, "1"));
        let rgba: Vec<u8> = (0..4)
            .map(|i| u8::from_str_radix(&color[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        for _ in 0..count.parse::<usize>().unwrap() {
            pixels.extend_from_slice(&rgba);
        }
    }
    Some((size("w"), size("h"), pixels))
}

/// The largest channel difference between swb's premultiplied pixels and
/// Chromium's pixels premultiplied (the canvas gives them straight).
fn difference(ours: &[u8], theirs: &[u8]) -> i32 {
    ours.as_chunks::<4>()
        .0
        .iter()
        .zip(theirs.as_chunks::<4>().0)
        .flat_map(|(a, b)| {
            let alpha = i32::from(b[3]);
            let premultiplied = |c: u8| (i32::from(c) * alpha + 127) / 255;
            [
                i32::from(a[0]) - premultiplied(b[0]),
                i32::from(a[1]) - premultiplied(b[1]),
                i32::from(a[2]) - premultiplied(b[2]),
                i32::from(a[3]) - alpha,
            ]
        })
        .map(i32::abs)
        .max()
        .unwrap_or(0)
}

#[test]
fn every_file_matches_chromium() {
    let mut checked = 0;
    for (name, answer) in answers() {
        let departure = DEPARTURES.iter().any(|(n, _)| *n == name);
        let decoded = swb_paint::decode(&file(&name));
        match (answer, decoded) {
            (Some((w, h, theirs)), Ok(image)) if !departure => {
                let pixmap = image.raster().unwrap();
                assert_eq!((pixmap.width(), pixmap.height()), (w, h), "{name}: size");
                let worst = difference(pixmap.data(), &theirs);
                assert!(
                    worst <= TOLERANCE,
                    "{name}: differs from Chromium by {worst}"
                );
                checked += 1;
            }
            (None, Err(_)) if !departure => checked += 1,
            (_, result) => {
                assert!(departure, "{name}: swb gives {:?}", result.map(|_| ()));
            }
        }
    }
    assert!(checked >= 36, "only {checked} files checked");
}

#[test]
fn the_departures_are_still_departures() {
    let answers = answers();
    for (name, reason) in DEPARTURES {
        let theirs = &answers[*name];
        let ours = swb_paint::decode(&file(name));
        // A departure is a file where exactly one browser fails, or both
        // decode a different size.
        let same = match (theirs, &ours) {
            (None, Err(_)) => true,
            (Some((w, h, _)), Ok(image)) => {
                let pixmap = image.raster().unwrap();
                (pixmap.width(), pixmap.height()) == (*w, *h)
            }
            _ => false,
        };
        assert!(!same, "{name} no longer differs: {reason}");
    }
}

#[test]
fn colr_decides_the_range_and_the_matrix_as_in_chromium() {
    // `every_file_matches_chromium` compares the pixels of these four files,
    // whose `colr` disagrees with the AV1 sequence header. Here: the
    // files differ from the ones whose header agrees with `colr`.
    let pixels = |name: &str| {
        let image = swb_paint::decode(&file(name)).unwrap();
        image.raster().unwrap().data().to_vec()
    };
    let base = pixels("8bit-420-limited-709");
    assert_ne!(
        pixels("variant-colr-full-seq-limited"),
        base,
        "range of colr"
    );
    assert_ne!(
        pixels("variant-colr-matrix-601-seq-709"),
        base,
        "matrix of colr"
    );
    let full = pixels("8bit-420-full-601");
    assert_ne!(
        pixels("variant-colr-limited-seq-full"),
        full,
        "range of colr"
    );
    assert_ne!(
        pixels("variant-colr-matrix-709-seq-601"),
        full,
        "matrix of colr"
    );
}

#[test]
fn a_grid_tile_outside_the_output_is_refused_before_it_decodes() {
    // The decode of a tile is the cost; the file errors at once.
    assert!(swb_paint::decode(&file("variant-grid-tile-outside")).is_err());
    assert!(swb_paint::raster_size(&file("variant-grid-tile-outside")).is_some());
}

#[test]
fn every_file_has_an_answer() {
    let answers = answers();
    for entry in std::fs::read_dir(data_dir().join("avif")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
        // The tiles are parts of the grids.
        if !name.starts_with("grid-tile-") {
            assert!(answers.contains_key(&name), "{name} has no answer");
        }
    }
}

#[test]
fn the_size_is_known_before_the_decode() {
    let data = file("variant-irot-1");
    assert_eq!(swb_paint::raster_size(&data), Some((33, 47)));
    let data = file("variant-grid-2x2");
    assert_eq!(swb_paint::raster_size(&data), Some((120, 100)));
    assert_eq!(swb_paint::raster_size(&file("variant-no-pitm")), None);
}

#[test]
fn avif_is_recognized_by_its_content() {
    // The type of the response does not matter, as for the other formats.
    let data = file("8bit-444-full-601");
    for mime in [
        None,
        Some("image/png"),
        Some("text/html"),
        Some("image/avif"),
    ] {
        let image = swb_paint::decode_with_type(&data, mime).unwrap();
        assert_eq!(image.natural_size().width, Some(47.0));
    }
    assert!(swb_paint::is_supported_image_type("image/avif"));
    assert!(swb_paint::is_supported_image_type("IMAGE/AVIF"));
}

#[test]
fn a_truncated_file_is_an_error_at_every_length() {
    for name in [
        "8bit-420-limited-709",
        "12bit-420-alpha",
        "variant-grid-2x2",
    ] {
        let data = file(name);
        for len in 0..data.len() {
            // Most prefixes are errors; the point is that none panics or
            // hangs. The whole file is the only one that must decode.
            let _ = swb_paint::decode(&data[..len]);
            let _ = swb_paint::raster_size(&data[..len]);
        }
        assert!(swb_paint::decode(&data).is_ok(), "{name}");
    }
}

#[test]
fn damaged_files_end_cleanly() {
    // A deterministic damage of single bytes over the container and the
    // AV1 data; none may panic.
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    // `SWB_AVIF_DAMAGE=n` runs more of them (a one-off stress run).
    let rounds: u32 = std::env::var("SWB_AVIF_DAMAGE")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(300);
    for name in [
        "8bit-420-limited-709",
        "12bit-420-alpha",
        "variant-grid-2x2",
        "variant-irot-1-imir-0",
    ] {
        let original = file(name);
        for _ in 0..rounds {
            let mut data = original.clone();
            for _ in 0..=next() % 3 {
                let at = usize::try_from(next()).unwrap() % data.len();
                data[at] = u8::try_from(next() & 0xff).unwrap();
            }
            let started = std::time::Instant::now();
            let _ = swb_paint::decode(&data);
            assert!(
                started.elapsed().as_secs() < 5,
                "{name}: a damaged file took too long"
            );
        }
    }
}
