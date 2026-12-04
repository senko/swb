//! What the media element needs from the media crates, behind one interface
//! that has the same shape with and without the Cargo feature `media`
//! (ADR 0047 section 3): a [`Fetch`] starts a load of one resource and
//! tells what happens to it as [`Note`]s, one at a time.
//!
//! With the feature, a [`Fetch`] is a `swb_media::pipeline::Pipeline` over
//! the loader's media byte source (`Loader::open_media`, `SourceOpener::net`;
//! `real.rs`). Without it, nothing is fetched (`stub.rs`): the load fails with
//! code 4 as a failed request does (`MEDIA_ELEMENT_ERROR: Format error`), one
//! step after it started, so that `loadstart` comes first.

#[cfg(feature = "media")]
mod real;
#[cfg(not(feature = "media"))]
#[allow(clippy::unused_self)] // The same interface as the real fetch.
mod stub;

use swb_net::{Destination, Loader, Request};

/// What the media of one page share: the places of open pipelines (the
/// process's 16, ADR 0047 section 6, unless the page has its own) and
/// whether media elements load. One per [`crate::Page`], handed to each of
/// its documents.
#[derive(Clone)]
pub(crate) struct MediaContext {
    /// The places of open pipelines: [`swb_media::pipeline::PipelineSlots::global`]
    /// unless [`MediaContext::isolate`] gave the page its own.
    #[cfg(feature = "media")]
    slots: std::sync::Arc<std::sync::Mutex<swb_media::pipeline::PipelineSlots>>,
    /// The audio output that the elements that play with audio join, if the
    /// page has one ([`crate::Page::set_audio_output`]; the GUI sets it,
    /// headless mode, the automation server and the tests never do: their
    /// pipelines use the silent output).
    #[cfg(feature = "media")]
    output: std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<swb_media::output::Output>>>>,
    /// False: media elements do not start loads ([`crate::Page::set_media`]).
    enabled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// True: only a video near the viewport converts frames (the page paints
    /// frames, the GUI; [`crate::Page::set_paints_frames`]).
    viewport_rule: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// True: the window is hidden (minimized or occluded) and no video
    /// converts frames ([`crate::Page::set_window_hidden`]).
    window_hidden: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The budget of retained frames of each document, in bytes (M14
    /// feature 10a; [`crate::Page::set_retained_frame_budget`] for tests).
    retained_budget: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// The no-progress limit of the pipelines that start from now on, in
    /// milliseconds; 0: the default (10 s, ADR 0047 section 11). With a
    /// source that waits for the network the limit is also the real time
    /// after which virtual time goes on ([`crate::Page::set_media_stall_limit`],
    /// a test hook).
    stall_limit_ms: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// The cache limit of the byte sources that start from now on, in bytes;
    /// 0: the default (64 MiB). A test hook ([`crate::Page::set_media_cache_limit`]):
    /// the eviction of a live stream's start needs 35 minutes at the default.
    cache_limit: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl MediaContext {
    /// A new context: the process's places of open pipelines; media
    /// elements load.
    pub(crate) fn new() -> MediaContext {
        MediaContext {
            #[cfg(feature = "media")]
            slots: std::sync::Arc::new(std::sync::Mutex::new(
                swb_media::pipeline::PipelineSlots::global(),
            )),
            #[cfg(feature = "media")]
            output: std::sync::Arc::new(std::sync::Mutex::new(None)),
            enabled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            viewport_rule: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            window_hidden: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            retained_budget: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(
                super::RETAINED_FRAME_BUDGET,
            )),
            stall_limit_ms: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            cache_limit: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    /// The cache limit of new byte sources, if a test set one.
    #[cfg_attr(not(feature = "media"), allow(dead_code))]
    pub(crate) fn cache_limit(&self) -> Option<usize> {
        match self.cache_limit.load(std::sync::atomic::Ordering::Relaxed) {
            0 => None,
            bytes => Some(bytes),
        }
    }

    /// Sets the cache limit of the byte sources that start from now on
    /// (zero: the default).
    pub(crate) fn set_cache_limit(&self, bytes: usize) {
        self.cache_limit
            .store(bytes, std::sync::atomic::Ordering::Relaxed);
    }

    /// The no-progress limit of new pipelines, if a test set one.
    #[cfg_attr(not(feature = "media"), allow(dead_code))]
    pub(crate) fn stall_limit(&self) -> Option<std::time::Duration> {
        match self
            .stall_limit_ms
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            0 => None,
            ms => Some(std::time::Duration::from_millis(ms)),
        }
    }

    /// Sets the no-progress limit of the pipelines that start from now on
    /// (zero: the default).
    pub(crate) fn set_stall_limit(&self, limit: std::time::Duration) {
        let ms = u64::try_from(limit.as_millis()).unwrap_or(u64::MAX);
        self.stall_limit_ms
            .store(ms, std::sync::atomic::Ordering::Relaxed);
    }

    /// The budget of retained frames of each document, in bytes.
    pub(crate) fn retained_budget(&self) -> u64 {
        self.retained_budget
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Sets the budget of retained frames of each document.
    pub(crate) fn set_retained_budget(&self, bytes: u64) {
        self.retained_budget
            .store(bytes, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether only a video near the viewport converts frames.
    pub(crate) fn viewport_rule(&self) -> bool {
        self.viewport_rule
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Turns the viewport rule on or off.
    pub(crate) fn set_viewport_rule(&self, on: bool) {
        self.viewport_rule
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether the window is hidden.
    pub(crate) fn window_hidden(&self) -> bool {
        self.window_hidden
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Tells that the window is hidden or shown.
    pub(crate) fn set_window_hidden(&self, hidden: bool) {
        self.window_hidden
            .store(hidden, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether media elements start loads.
    pub(crate) fn enabled(&self) -> bool {
        self.enabled.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Turns the loads of media elements on or off.
    pub(crate) fn set_enabled(&self, enabled: bool) {
        self.enabled
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// Gives the page places of its own (16), for the pipelines that start
    /// from now on ([`crate::Page::isolate_media`]); the last thread of a
    /// run that ended waits `handover_delay` before it hands its place on
    /// (a test hook).
    #[cfg_attr(not(feature = "media"), allow(clippy::unused_self))]
    pub(crate) fn isolate(&self, handover_delay: std::time::Duration) {
        #[cfg(feature = "media")]
        {
            let slots =
                swb_media::pipeline::PipelineSlots::new(swb_media::pipeline::MAX_OPEN_PIPELINES);
            slots.set_handover_delay(handover_delay);
            *self
                .slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = slots;
        }
        #[cfg(not(feature = "media"))]
        let _ = handover_delay;
    }

    /// Sets (or removes) the audio output of the page's media elements.
    #[cfg(feature = "media")]
    pub(crate) fn set_output(&self, output: Option<std::sync::Arc<swb_media::output::Output>>) {
        *self
            .output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = output;
    }

    /// The audio output, if the page has one.
    #[cfg(feature = "media")]
    pub(crate) fn output(&self) -> Option<std::sync::Arc<swb_media::output::Output>> {
        self.output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Whether a pipeline waits for a place among the open pipelines.
    #[cfg_attr(not(feature = "media"), allow(clippy::unused_self))]
    pub(crate) fn others_wait(&self) -> bool {
        #[cfg(feature = "media")]
        {
            self.slots().waiting_count() > 0
        }
        #[cfg(not(feature = "media"))]
        {
            false
        }
    }

    /// The places that a new pipeline uses.
    #[cfg(feature = "media")]
    fn slots(&self) -> swb_media::pipeline::PipelineSlots {
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl Default for MediaContext {
    fn default() -> MediaContext {
        MediaContext::new()
    }
}

/// How much to read ahead of the playback position (`preload`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Preload {
    /// `none` (after a load that was asked for) and `metadata`: 3 s.
    Metadata,
    /// `auto`: 15 s.
    Auto,
}

/// What a fetch tells the element, one note at a time. Without the feature
/// `media` only a failure comes.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(not(feature = "media"), allow(dead_code))]
pub(crate) enum Note {
    /// The container opened: `loadedmetadata`.
    Metadata(Meta),
    /// The first data at the position is decoded: `loadeddata`.
    FirstData,
    /// The load failed before the metadata, or the pipeline failed later
    /// (the element decides which it is).
    Failed(Failure),
    /// A seek ended at this media time (seconds).
    SeekDone(f64),
    /// A `timeupdate` point of the playback.
    TimeUpdate,
    /// Playback ran out of decoded data.
    Underrun,
    /// Playback went on after an underrun.
    Resumed,
    /// Playback reached the end of the media.
    Ended,
    /// A stream that had no duration ended: its duration in seconds
    /// (`durationchange`; M16 step 2b).
    Duration(f64),
    /// A frame of this natural size became current (a `MediaSource`: the
    /// size can change at a new initialization segment; M15 step 3b2).
    Resize((u32, u32)),
}

/// What the demuxer found, in seconds.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Meta {
    /// `duration`: infinity when the file does not tell.
    pub(crate) duration: f64,
    /// The media time where playback starts (`currentTime` after the load).
    pub(crate) start: f64,
    /// `videoWidth` and `videoHeight`, when the file has a video track.
    pub(crate) size: Option<(u32, u32)>,
    /// Whether `seekable` is the whole timeline.
    pub(crate) seekable: bool,
    /// Whether the media has an audio track that this build decodes (the
    /// default mute button needs one).
    pub(crate) has_audio: bool,
}

/// A failed load or a failed pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Failure {
    /// `MediaError.code`.
    pub(crate) code: u16,
    /// `MediaError.message`.
    pub(crate) message: String,
    /// True when bytes arrived (the request itself succeeded): `progress`
    /// and `suspend` come before the `error`.
    pub(crate) bytes_arrived: bool,
    /// For a failure of the pipeline after the metadata: the media time
    /// (microseconds) where the playback fails (`Pipeline::failed_at`), when
    /// the failing thread knows: the playback goes on to it, then fails.
    pub(crate) at_us: Option<i64>,
}

/// What the video pipelines of a page counted (M14 feature 7b; the GUI's
/// frame log and the measurements). All zero without the feature `media`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MediaCounters {
    /// Frames that were shown (made current).
    pub shown: u64,
    /// Frames that were dropped, because their successor was due as well
    /// or because they were late when decoded (the number that
    /// `getVideoPlaybackQuality().droppedVideoFrames` would give).
    pub dropped: u64,
    /// Frames decoded.
    pub decoded: u64,
    /// Frames converted to pixels.
    pub converted: u64,
}

/// One look at the synchronization of a playing, painted video (M14 feature
/// 8, ADR 0047 section 7): the frame that is current and the element's media
/// time, as the GUI's frame log records them at a present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaSync {
    /// The presentation time of the frame that is current (microseconds).
    pub pts_us: i64,
    /// The media time of the element at the look, on its clock: the audio
    /// clock while the element is in the audio mixer (microseconds).
    pub media_us: i64,
    /// Whether the element's clock is the audio clock.
    pub audio_clock: bool,
}

impl std::ops::AddAssign for MediaCounters {
    fn add_assign(&mut self, other: MediaCounters) {
        self.shown += other.shown;
        self.dropped += other.dropped;
        self.decoded += other.decoded;
        self.converted += other.converted;
    }
}

/// The message of a failed request or a bad URL (Chromium's).
pub(crate) const FORMAT_ERROR: &str = "MEDIA_ELEMENT_ERROR: Format error";

/// A `MediaSource`'s duration in seconds as the pipeline's (`None` for
/// +Infinity or NaN).
#[cfg(feature = "media")]
fn duration_us(seconds: f64) -> Option<i64> {
    seconds
        .is_finite()
        .then(|| swb_media::mse::seconds_to_us(seconds))
        .flatten()
}

#[cfg(feature = "media")]
pub(crate) use real::Fetch;
#[cfg(not(feature = "media"))]
pub(crate) use stub::Fetch;

/// The request for the media resource at `url`: the destination, the
/// credentials and the CORS mode of the element's `crossorigin` attribute
/// (HTML "potentially CORS-enabled fetch": without the attribute the
/// request is `no-cors` with credentials `include`; `anonymous` is `cors`
/// with `same-origin` credentials; `use-credentials` `cors` with `include`).
pub(crate) fn request_for(
    url: swb_net::Url,
    video: bool,
    crossorigin: Option<&str>,
    initiator: Option<swb_net::Origin>,
    site_for_cookies: Option<swb_net::Origin>,
) -> Request {
    use swb_net::{CredentialsMode, RequestMode};
    let destination = if video {
        Destination::Video
    } else {
        Destination::Audio
    };
    let mut request = Request::get(url, destination)
        .with_initiator(initiator)
        .with_site_for_cookies(site_for_cookies);
    if let Some(value) = crossorigin {
        request.mode = RequestMode::Cors;
        request.credentials = if value.eq_ignore_ascii_case("use-credentials") {
            CredentialsMode::Include
        } else {
            CredentialsMode::SameOrigin
        };
    }
    request
}

#[cfg(all(test, feature = "media"))]
mod tests {
    use super::MediaContext;
    use swb_media::pipeline::PipelineSlots;

    /// ADR 0047 section 6: the pipelines of all pages share the process's
    /// 16 places; a page that is isolated (tests) has its own.
    #[test]
    fn pages_share_the_process_places_unless_isolated() {
        let a = MediaContext::new();
        let b = MediaContext::new();
        assert!(a.slots() == PipelineSlots::global());
        assert!(b.slots() == a.slots());
        let shared = a.clone();
        a.isolate(std::time::Duration::ZERO);
        assert!(a.slots() != PipelineSlots::global());
        // The documents of the page (clones of its context) follow.
        assert!(shared.slots() == a.slots());
        assert!(b.slots() == PipelineSlots::global());
    }
}
