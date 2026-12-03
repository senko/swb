# M16 step 1a: why live audio stutters in swb

The report of the first half of the diagnosis that plans M16 (docs/roadmap.md, "M16"), written on
2026-12-03. Base 299bacc plus the tools of this step. Step 1b adds Chromium's numbers (section
"Chromium (step 1b)" at the end).

Machine: the development machine (20 cores, idle except for the parallel runs that the text names).
swb: the release build with media (`cargo build --release -p swb --features media`, FFmpeg 9.0.2) plus
debug lines that change no behaviour. Sound: only through the private PipeWire daemon of `swbtools
pw-private` (a null sink, no device; docs/testing.md "Audio output"), no audible sound. Tools and
commands: docs/testing.md "Live streams (M16 step 1a)". Raw numbers and files: the notes file of the
step and `out/m16-s1a/` (local).

## Summary

- **The stutter is reproduced and has one cause.** swb plays the 1.fm stream (and the recording of it,
  served as the station served it) at 0.49 to 0.57 of real time: it plays about 1 s, is silent for about
  1 s, and repeats this every 2 s. In the GUI on the private daemon, 180 s of the local live server give
  **75 silent runs (median 1,005 ms, longest 1,880 ms), 77.6 s of silence in 180.5 s (43 %)**; the media
  time reached 102.0 s after 179.6 s of wall time; 76 `waiting` events. In every run the content goes on
  where it stopped (`content_ms` 0): no jump, no dropped or repeated sample. Headless (silent output,
  real time) gives the same pattern: media time 58.5 s after 119.8 s (rate 0.488), 59 `waiting`. The
  owner hears the same pattern on the live page with built-in speakers (about 1 s of sound, about 1 s of
  silence; 2026-12-03).
- **The cause: the demux thread blocks in the byte source while the audio that it already read waits in
  its backlog and the sample ring (1 s) is empty.** The demux thread reads packets from the demuxer as fast
  as the byte source gives them, as long as the audio backlog is below its bound (4,096 packets or 4 MiB:
  107 s of this stream by packets, 131 s by bytes). The first 33.5 s of the stream come in the first 0.7 s, so the thread reads all of
  them into the backlog in the first second and arrives at the live edge. From then on every `read` waits
  for the next 64 KiB block of the byte source (one block is 2.05 s of audio and arrives every 2 s). While
  the thread waits, **nothing refills the ring**, which holds 1 s: the ring runs dry 1 s after each block,
  the mixer plays silence and the clock stops (`underrun`), the block arrives, the ring refills, and the
  cycle repeats. The log shows it: `the demuxer waited 1753 ms for data (ring 0 ms, backlog 1197 packets
  1000594 B)`: 31 s of audio in the backlog, 0 ms in the ring, the thread waiting for 64 KiB.
- **The proof by experiment** (a one-line change, kept out of the patch, section 6): with the audio
  backlog of an audio-only stream bounded at 64 KiB (2 s), the same runs have **no stall**: the media time
  follows the wall time (rate 1.000 in 120 s headless; 0.9999 in 180 s in the GUI), and the record of the
  null sink has **0 silent runs and 0 jumps**, 356 blocks matched (the gap finder: segments 2, clean). A
  pause of the server of 5 s at 30 s: no stall either.
- **A second defect that the same runs show** (not the cause of the stutter): a stream whose data does not
  come for 10 s while the element needs it **fails with a media error** (`decode error: no progress for
  10000 ms`, `error` event, `pause`). The pause of 40 s at 30 s gives it 10 s after the data ran out
  (with the fix: at 69.5 s; the server resumed at 70 s). Chromium waits (to be measured in step 1b). The
  rule (ADR 0047 section 11) is meant for hostile files, not for a station whose network pauses.
- **Amplifiers, not causes:** the byte source hands out only complete 64 KiB blocks (a read at the live
  edge waits up to 2 s for data that has partly arrived; without the burst the first sound comes after 1.5 s
  and, with the fix, two stalls (1.25 s and 0.75 s) and four short `waiting` events remain in the first
  16 s); the ring holds 1 s only.
- **No cause in:** the resampler (no jump in 180 s of the continuous parts), the mixer's underrun and
  clock rules (they work as designed: silence, clock stopped, content continues), the page thread (headless
  and the GUI give the same numbers; the page does nothing in the audio path), PipeWire's cycle (section 4:
  1024 to 8192 frames change the length of the gaps by no more than the cycle).
- **Not fixed here.** Fixes and their sizes: section 6. The step changes no behaviour of swb.

## 1. The recording

`swbtools live-record https://strm112.1.fm/chilloutlounge_mobile_mp3 --seconds 600` (2026-12-03 08:37,
one recording of three that the step may make; a request with `Range: bytes=0-` and `Accept-Encoding:
identity`). Local only: `fixtures/js/onefm-live/` (git-ignored).

- **Head:** `HTTP/1.0 200 OK`, `Server: DAS`, `Content-Type: audio/mpeg`, `Connection: close`,
  `Cache-Control: no-cache`, `Accept-Ranges: none`, `icy-br: 256` and the other `icy-*` names, `Access-Control-*`
  (origin `*`), `X-Loudness`, a `Set-Cookie` of `DASSessionId` for the domain `strm112.1.fm`, `X-DAS-SessionId`,
  `P3P`. No `Content-Length`, no `icy-metaint`. (The server answers a `Range` request in the same way, as the
  roadmap found.)
- **Stream** (`ffprobe`): MP3, MPEG-1 Layer III, 44,100 Hz, stereo, 256 kbit/s (format bit rate 255,999),
  `start_time` 0; 24,196 packets, 632.04 s of audio in 20,225,378 bytes.
- **Timeline** (1,264 reads of up to 64 KiB, in the order that `recv` returned them): 418,460 bytes by 0.5 s,
  1,073,151 by 1.0 s, 1,105,919 by 1.5 s. **The burst:** the first 1,073,151 bytes (33.5 s of audio) arrive in
  0.73 s, in reads of 16,384 bytes, at about 1.4 MB/s; then 16 KiB reads at 31,928 bytes/s (255.4 kbit/s):
  median interval 0.668 s, 5th percentile 0.002 s, 95th percentile 0.999 s, so the reads come in pairs
  every second. After 60 s the stream is **31.6 s of audio ahead of real time**, and stays so to 600 s
  (30.9 to 31.6 s). 15 gaps of 1.0 to 1.17 s between reads at 427 to 587 s (the network of the recording).

## 2. The tools

`live-record`, `live-serve` (the plan: the recorded burst and timeline, no burst, a slower link, pauses
that shift or catch up, a loop at a frame boundary), `live-headless`, `media-gui live:playing:full:N`,
`audio-gaps` and the levels in the debug log: docs/testing.md "Live streams (M16 step 1a)". The page is the
1.fm page's own sequence: `new Audio(url)`, `volume = 0.8`, `play()` after a click (the 1.fm bundle; the page
listens to no event). The click is the user activation, because swb refuses `play()` without it, as Chromium
(`NotAllowedError`; the first headless run showed it).

## 3. swb headless

Release media binary, `--headless --js`, real time (headless runs the page clock in real time unless
`--virtual-time`; a test of the tool: a 500 ms timer fires at 500 ms of the wall clock). The silent output
consumes the samples at the rate of the page clock, so these runs separate the byte source and the pipeline
from the audio output. 120 s each; the four runs ran in parallel.

| Plan | `ct_rate` (media s per wall s) | media time at the end | stalls ≥ 0.4 s (total) | `waiting` | first `playing` |
|---|---|---|---|---|---|
| burst (recorded) | 0.488 | 58.5 s of 119.8 s | 58 (63.8 s) | 59 | 241 ms |
| no burst (bit rate from the start) | 0.489 | 58.0 s of 118.3 s | 58 (64.0 s) | 59 | 1,536 ms |
| burst, pause 5 s at 30 s | 0.472 | 56.5 s of 119.8 s | 55 (65.3 s) | 57 | 240 ms |
| burst, pause 40 s at 30 s | 0.387 | 15.5 s of 40.0 s, then `error` | 15 | 16 | 241 ms |

- The pattern is the same in all four: the media time stands still for 0.75 to 1.75 s (mostly 1.0 s) every
  2.05 s, with `waiting` and `canplay`, `playing` after each stall: `waiting` at 1,742, 3,496, 5,497, 7,615 ms.
  The stalls are at media times 1.485, 2.485, 3.485 s and so on: after each block the thread gives the ring 1 s
  of audio (its size) and the media time reaches the end of it 1.0 s later.
- `buffered` ends at 32.8 s at 0.75 s (the whole burst was read), then grows by 2.04 s (one block) at each
  arrival, 91.9 s at the end of the burst run: the demux thread is at the live edge, 91 s ahead of the media
  time. `readyState` goes 4, 2, 4. `duration` is `Infinity`, `seekable` has one empty range `[0, 0]`,
  `networkState` 2 (LOADING).
- Without the burst the first sound comes after 1.5 s (the first block needs 64 KiB: 4 sends of 16 KiB); the
  stalls are the same.
- **The pause of 40 s** (the server stops at 30 s, and sends again at 70 s): at 40.4 s (10 s after the data
  stopped) the pipeline fails: `swb_media::pipeline::shared] media pipeline: decode error: no progress for
  10000 ms`, then the events `suspend`, `error`, `pause`. The element had 31 s of audio in its backlog (the
  thread was blocked in the read) and was at media time 15.5 s. The pause of 5 s changes nothing.
- The server's view: the client read everything that was sent (no late send): the byte source keeps the
  connection reading.

With the fix of section 6 (the experiment), the same four runs:

| Plan | `ct_rate` | stalls | `waiting` | first `playing` |
|---|---|---|---|---|
| burst | 1.000 | 0 | 1 (at the start) | 241 ms |
| no burst | 0.983 | 2 (1,250 ms at 2.75 s, 750 ms at 5.0 s) | 7 | 1,536 ms |
| burst, pause 5 s | 1.000 | 0 | 1 | 241 ms |
| burst, pause 40 s | 0.859 | 1 (9.5 s at 60.0 s), then `error` at 69.5 s | 2 | 241 ms |

`buffered` is then 2 to 3 s ahead of the media time (the demux thread's own position). In the pause of 40
s the media time reaches 59.5 s, the end of the 63 s of audio that the server had sent by the pause (the 33.5 s
burst plus 30 s), and the stall begins there; the watchdog fires 10 s later, 0.5 s before the server sends
again. Without the burst 7 `waiting` events remain, all in the first 16 s: the start, two stalls (1.25 s at
2.75 s, 0.75 s at 5.0 s) and four short ones (9.7 to 15.8 s). The lead that the burst gives is not there, and
a read waits for a whole 64 KiB block (2.05 s of audio) while the ring and the backlog hold 3 s.

## 4. swb in the GUI

`swbtools media-gui live:playing:full:SECONDS --audio pw-private` (release media binary, a private Xvfb, the
private daemon, 512 frames per cycle, null sink; the null sink's monitor recorded and compared with the
recording by the gap finder). A click starts the page.

| Run | seconds | silent runs (total, longest) | jumps | `ct_rate` | `waiting` |
|---|---|---|---|---|---|
| local server, burst, swb as built | 180 | 75 (77.6 s, 1,880 ms; median 1,005 ms) | 0 | 0.568 | 76 |
| local server, burst, with the experiment | 180 | 0 | 0 | 0.9999 | 1 |
| **the real stream** (`strm112.1.fm`, network), swb as built | 120 | 53 of 100 ms or more (67.4 s; median 1,005 ms), see below | no reference | 0.490 | 59 |
| **the real 1.fm page** (`--js`, network, a click on its play button), swb as built | 120 | 57 of 100 ms or more (62.3 s, 52 %; median 1,003 ms; longest 2,577 ms) | no reference | not measured (the page is not ours) | 60 `demuxer waited` lines |

The two runs against the real station show the same pattern as the local server: the first gaps are 760 to
770 ms, then 1,005 to 1,120 ms and 1,870 to 1,880 ms (the real page: 769, 1,008, 1,120, 1,867; the local server:
760, 1,005, 1,112, 1,879), then 1.0 s every 2.0 s. The local server reproduces what the real stream does. In the run against the stream
alone the record has one silent run of 12.2 s at 34.3 s that is not in swb's output log (the stream kept
running, `ran 1547 ms`, the page's marks show a stall of 2 s at the most): it ran while four other daemons
started and is the recorder's, not swb's; without it the run has 52 runs and 55.1 s of silence in 120.5 s
(46 %). Records without a reference list every run of exact zeros of 100 ms or more (the stream has
zeros of a few milliseconds between beats: 258 runs of 2 ms or more in the first run, 205 of them
shorter than 100 ms).

**The cycle of the daemon** (1024, 2048, 4096 and 8192 frames, the stream's own `cycle N frames` line
confirms each; 60 s each, the local server with the burst, swb as built, four runs in parallel; the first 60 s
of the run at 512 frames for comparison):

| Cycle (frames) | silent runs | silence | longest | median | `ct_rate` | `waiting` |
|---|---|---|---|---|---|---|
| 512 (first 60 s of the 180 s run) | 29 | 30.9 s | 1,880 ms | 1,005 ms | 0.494 | 30 |
| 1024 | 28 | 29.9 s | 1,901 ms | 1,005 ms | 0.493 | 30 |
| 2048 | 28 | 29.9 s | 1,860 ms | 1,006 ms | 0.493 | 30 |
| 4096 | 28 | 29.9 s | 1,902 ms | 1,047 ms | 0.492 | 30 |
| 8192 | 28 | 30.0 s | 1,899 ms | 1,048 ms | 0.490 | 30 |

A larger cycle changes nothing that matters: the same 28 gaps of about a second, `content_ms` 0 in all of them,
no jump. The null sink reports a delay of 0 at every size (the clock's one-cycle floor, ADR 0047 feature 8,
moves the media time by a cycle at the most: 8192 frames are 171 ms).

The output log of the baseline: the stream runs 1,518 to 1,950 ms between underruns
(`ran 1519 ms, 73216 frames (48200 a second), delay 0 frames, cycle 512 frames`), restarts at each resume
(`streaming 0 ms after the restart`), and the owner's `underrun` and `resumed` lines carry the levels:
`underrun at 1473605 us (ring starved true, ring 0 frames, decoded to Some(1484270) us)`, `resumed at
1473605 us (ring 11494 frames, ...)`. The silence of each run is the wait of the byte source plus the 250 ms
of decoded audio that a resume needs (`RESUME_AHEAD_US`) plus the restart of the stream and its 10 ms
fade-in.

## 5. The candidates

| Candidate | Verdict | Evidence |
|---|---|---|
| **The demux thread blocks in the byte source with audio in its backlog and the ring empty** | **The cause.** | The log line `the demuxer waited N ms for data (ring 0 ms, backlog 1197 packets 1000594 B)` at each underrun (headless and GUI); the experiment that bounds the backlog removes every stall and every silent run (3 plans, 2 modes). |
| The byte source's 64 KiB blocks (a read waits for a whole block) | **Amplifier.** The cause cannot be this alone, as the roadmap saw: the data is 31 s ahead. With the experiment the blocks no longer matter for the burst; without a burst they cost up to 2 s of audio. | Reads wait 1.75 to 2.9 s for the block at the live edge; the blocks are 2.05 s of audio; no-burst plan with the fix: 2 stalls and 4 short `waiting` events. |
| The demuxer and the pipeline on a stream that cannot seek and has no duration (FFmpeg's mp3 demuxer without a seek callback; unknown duration, `ended`, the clock) | **Not a cause.** | `duration` is `Infinity`, `seekable` is one empty range (Chromium's values to be measured: step 1b); the stream opens, plays 120 to 180 s without `ended` or an error; the clock follows the audio. The no-progress limit is a separate defect (section 6, fix C). |
| The resampler (44.1 to 48 kHz) | **Not a cause.** | The gap finder aligns 129 blocks of the baseline record and 356 of the fixed one with the same decoded stream (FFmpeg's own 48 kHz resampling): no jump in any continuous part (tolerance 16 samples); a drift or a gap in the resampler would show as a jump. |
| The mixer's underrun and clock rules (feature 8) | **Not a cause; they make the gap longer.** | `content_ms` 0 at all 75 runs: the mixer played silence, stopped the clock and continued the content; the resume waits for 250 ms decoded and the stream restarts (stops after the ring empties: 0.5 s). |
| The demux thread's waits on the ring | **Not a cause.** | The timed wait (20 to 500 ms) works: with the experiment the ring is at 1,000 ms in every `media levels` line of 120 s. |
| The page thread | **Not a cause.** | Headless (no window, no raster) and the GUI give the same pattern; the page's script is a 250 ms timer; the audio path does not wait for the page thread (M14 feature 8). |
| PipeWire's cycle (512 frames measured) | **Not a cause; no change at 1024 to 8192.** | Cycles of 1024, 2048, 4096 and 8192 frames (section 4): 28 gaps of about 1 s in 60 s at each size, as at 512. |
| The ring (1 s) | **Amplifier.** | A ring of 3 s would hide a 2 s block; it does not remove the cause. |

## 6. Proposed fixes (not implemented)

- **Fix A (the cause).** Bound the audio backlog of a pipeline without a video track by time, not by
  4,096 packets: the demux thread then waits for room in the ring (`DemuxWait::Ring`, which services the
  ring) and does not read the demuxer to the live edge. `crates/media/src/pipeline/demux.rs`, the bound
  of `AudioBacklog::new` (the experiment is one expression, `experiment-backlog.patch` in the notes:
  `64 << 10` for `video_stream.is_none()`); a time bound (about 2 s of packets, so that a high bit rate
  gets as many bytes as it needs) is cleaner than bytes. One file and a test on the fake device (a byte
  source that gives 33 s at once and then a block every 2 s: no underrun). Risk: low; a file with video
  keeps the large backlog (its audio can lie far ahead of its video in the file). Size: small. The
  general form is that a read of the demuxer must not happen while the ring is below a threshold and
  the cache does not hold the bytes: a `ByteSource` method that says whether the next read would block;
  medium, and not needed for the stutter.
- **Fix B (amplifier).** The byte source hands out the bytes of a block as they arrive (a block that is
  still filled is readable up to its fill point), so that a read at the live edge waits for the next
  16 KiB, not for 64 KiB, and the first sound of a stream without a burst comes after the first read (0.1 to
  0.4 s, not 1.5 s). `crates/net/src/media/job.rs`, `cache.rs`, `mod.rs` (`Inner::read`): the cache entry
  is shared and grows, a read returns the part that is there; tests with the live server. Medium; risk
  moderate (the cache's rules about complete blocks: eviction, the end of the file by a short block).
- **Fix C (the pause).** The no-progress limit (ADR 0047 section 11, 10 s) must not fail a stream that
  waits for the network: the element goes on in `waiting` until data or a connection error comes (what
  Chromium does is for step 1b to measure: when it gives up, `stalled`, `error`). `Shared::check_progress`
  and the pipeline's `needs_data` flag: a stream (not seekable, size unknown) whose byte source reports an
  open connection is not a hang. Small to medium; an ADR 0047 update (section 11).
- **Fix D (margin).** A longer sample ring for streams (2 to 3 s; 384 KB per second, per element)
  absorbs the jitter that fix A leaves (a block of 2 s, a pair of reads a second). Tiny
  (`RING_FRAMES`), after fixes A and B decide whether it is needed.
- **Fix E.** `buffered` of a stream shows the demux thread's position (2 to 3 s ahead after fix A, 91 s
  before it), not the data that the byte source holds (34 s ahead with the burst). Step 3 (the element on
  live streams) compares with Chromium's `buffered` (step 1b).

## 7. What step 1b must measure in Chromium

With the tools of this step (the live server, `live-headless`' page; Chromium through the probe tool):

- The same plans in Chromium: the burst, no burst, a pause of 5 s and of 40 s (shifting and catching up),
  a slower link; per plan the events with times (`loadstart`, `loadedmetadata`, `loadeddata`, `canplay`,
  `canplaythrough`, `playing`, `waiting`, `stalled`, `suspend`, `progress`, `error`), `readyState`,
  `networkState`, `currentTime` against the wall clock every 250 ms, `buffered` (the cache or the read
  position?), `duration` (`Infinity`), `seekable`.
- **The time from the click to `playing`** with and without the burst (swb: 241 ms with, 1,536 ms without);
  how much audio Chromium buffers before `canplay` and before `playing` on a stream without the burst.
- **A pause longer than the buffer** (swb gives up after 10 s without data): when does Chromium fire
  `stalled`, `waiting`, `error`; does it reconnect; what `readyState` and `currentTime` do; the end of the
  stream and a closed connection (`ended`? `error`? `networkState`).
- A seek on a live stream (`currentTime = 0`, `= 100`): the result and the events; `seekable`.
- CPU and memory over 5 minutes (swb: not measured here); how much the cache keeps behind the playback
  position.
- What tunein.com's player plays (formats, Icecast ICY or HLS or HTTP progressive; the audio element or
  Web Audio); the budgets.

## 8. Open questions

- Chromium's `buffered`, `duration`, `seekable` and the events on a live stream (step 1b).
- Whether swb should wait for more data before the first `playing` of a stream without a burst (a
  lead), or play at once as it does (Chromium's choice is for step 1b).
- The device's delay on a real card or a Bluetooth sink (the private daemon's null sink reports 0): the
  clock's lag is the delay that PipeWire reports.
- The real station may send ICY metadata when asked (`Icy-MetaData: 1`); swb does not ask, as Chromium
  does not (M16 "Not in M16").
- `Set-Cookie` of the station for another domain is rejected with a `warn!` line (the local server replays
  the recorded head): harmless, and not the cause.

## Chromium (step 1b)

Written by step 1b.
