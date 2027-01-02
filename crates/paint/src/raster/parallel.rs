//! Work on many rows of a pixmap, divided among threads.
//!
//! A frame of a video on a screen with 2 device pixels per CSS pixel is a
//! bilinear scale of millions of pixels, and often the composite of a layer
//! of the same size (a rounded clip). Both are independent for each row.

use std::num::NonZeroUsize;
use std::sync::{Mutex, OnceLock, PoisonError};

/// The rows of a chunk: a thread takes one chunk of a draw at a time.
const CHUNK_ROWS: u32 = 32;

/// The least number of pixels for which threads are worth their start (about
/// 30 µs for each).
const MIN_ROW_THREAD_PIXELS: usize = 192 * 1024;

/// The most threads. More do not help: the memory is the limit.
const MAX_ROW_THREADS: usize = 6;

#[cfg(test)]
thread_local! {
    /// The number of threads in the tests of this thread, for any amount of
    /// work: several threads also on a machine with one core.
    pub(super) static TEST_THREADS: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

thread_local! {
    /// True while this thread draws a band of a raster (`bands.rs`): the
    /// other threads are busy with the other bands.
    static WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// True if this thread draws a band of a raster.
pub(super) fn is_worker() -> bool {
    WORKER.with(std::cell::Cell::get)
}

/// Runs `work`, the bands of a raster that this thread draws: the work in it
/// starts no threads.
pub(super) fn as_worker(work: impl FnOnce()) {
    /// Sets the state back, also after a panic.
    struct Before(bool);
    impl Drop for Before {
        fn drop(&mut self) {
            WORKER.with(|w| w.set(self.0));
        }
    }
    let _before = Before(WORKER.with(|w| w.replace(true)));
    work();
}

/// The threads that a raster may use: the cores that the process may run
/// on, at most [`MAX_ROW_THREADS`].
pub(super) fn cores() -> usize {
    static CORES: OnceLock<usize> = OnceLock::new();
    let cores =
        *CORES.get_or_init(|| std::thread::available_parallelism().map_or(1, NonZeroUsize::get));
    cores.clamp(1, MAX_ROW_THREADS)
}

/// The threads to use for work on `pixels` pixels.
fn threads(pixels: usize) -> usize {
    #[cfg(test)]
    if let Some(count) = TEST_THREADS.with(std::cell::Cell::get) {
        return count;
    }
    if pixels < MIN_ROW_THREAD_PIXELS || is_worker() {
        return 1;
    }
    cores()
}

/// Runs `work` for each of `parts`, on several threads for `pixels` pixels of
/// work. Each thread takes the next part when it is done with one, so the
/// calling thread does not wait for threads that start late.
fn for_each<T: Send>(parts: Vec<T>, pixels: usize, work: impl Fn(T) + Sync) {
    let count = threads(pixels).min(parts.len());
    if count <= 1 {
        parts.into_iter().for_each(work);
        return;
    }
    let queue = Mutex::new(parts.into_iter());
    let run = || {
        // The lock is free again before `work` runs.
        let next = || queue.lock().unwrap_or_else(PoisonError::into_inner).next();
        while let Some(part) = next() {
            work(part);
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..count {
            // Without another thread the calling one does its work too.
            let _ = std::thread::Builder::new().spawn_scoped(scope, run);
        }
        run();
    });
}

/// Calls `chunk(k, rows)` for the chunks of [`CHUNK_ROWS`] rows of `data`
/// (`stride` values each; the last chunk can have fewer rows), on several
/// threads for `pixels` pixels of work. `k`: the first row of the chunk.
pub(super) fn for_row_chunks<T: Send>(
    data: &mut [T],
    stride: usize,
    pixels: usize,
    chunk: impl Fn(usize, &mut [T]) + Sync,
) {
    let rows = CHUNK_ROWS as usize;
    let chunks: Vec<(usize, &mut [T])> = data
        .chunks_mut((stride * rows).max(1))
        .enumerate()
        .collect();
    for_each(chunks, pixels, |(k, data)| chunk(k * rows, data));
}

/// Calls `row(k, line)` for the rows `line` of `data` (`stride` values each,
/// `k` from 0), on several threads for `pixels` pixels of work.
pub(super) fn for_rows<T: Send>(
    data: &mut [T],
    stride: usize,
    pixels: usize,
    row: impl Fn(usize, &mut [T]) + Sync,
) {
    for_row_chunks(data, stride, pixels, |first, chunk| {
        for (i, line) in chunk.chunks_mut(stride.max(1)).enumerate() {
            row(first + i, line);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_is_visited_once() {
        let mut data = vec![0_usize; 7 * 1000];
        for_rows(&mut data, 7, usize::MAX, |k, line| {
            for v in line {
                *v += k + 1;
            }
        });
        for (k, line) in data.chunks(7).enumerate() {
            assert_eq!(line, [k + 1; 7]);
        }
        for_rows(&mut data, 0, 0, |_, _| {});
        for_rows(&mut [0_u8; 0], 5, 0, |_, _| panic!("no rows"));
    }
}
