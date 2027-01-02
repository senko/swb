//! Work on the responses of scripts and style sheets before the page sees them (ADR 0081).
//!
//! When a response is complete, the network thread that read it decodes the text and queues the
//! parse for the threads of [`Background`] ([`OnArrival`]). So the parse goes on while the page is
//! in a long task, or waits for the scripts before this one. The page gets the completion as
//! always, makes the same checks of the status and the MIME type, and finds the text here
//! ([`Arrived`]). It asks for the result of the parse only at the place where it would parse the text
//! itself.
//!
//! The network thread does nothing for a response that the page will refuse, and for a request
//! whose document has gone (it holds the place of the result weakly).

use std::sync::{Arc, Mutex, PoisonError, Weak};

use encoding_rs::Encoding;
use swb_css::Stylesheet;
use swb_net::{OnArrival, Response};
use swb_web::{Background, BackgroundResult, PrepareSettings, PreparedScript};

/// The bytes of text below which the page parses itself: the parse takes less than a
/// millisecond, and the start of a thread and its memory cost about as much.
const MIN_TEXT: usize = 8 << 10;

/// The bytes of text above which the page parses itself: no thread is busy for much longer than a
/// second with the script of a page that may have gone.
const MAX_TEXT: usize = 16 << 20;

/// The bytes of a prepared script for each byte of its text: the tree has about 16, the text and
/// the code the rest (measured with the scripts of the target pages).
const SCRIPT_BYTES: usize = 20;

/// The decoded text of a response and the parse of it, if that was started.
#[derive(Debug)]
pub(crate) struct Arrived<T: Send + 'static> {
    pub(crate) text: Arc<String>,
    /// The bytes of the body of the response.
    pub(crate) body: usize,
    pub(crate) parsed: Option<BackgroundResult<T>>,
}

/// Where the network thread puts the [`Arrived`] for the page.
#[derive(Debug)]
pub(crate) struct ArrivedSlot<T: Send + 'static>(Arc<Mutex<Option<Arrived<T>>>>);

impl<T: Send + 'static> ArrivedSlot<T> {
    fn new() -> Self {
        ArrivedSlot(Arc::new(Mutex::new(None)))
    }

    fn take(&self) -> Option<Arrived<T>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// The text of `response`, which `decode` makes if the network thread did not.
    pub(crate) fn text_or(
        slot: Option<Self>,
        response: &Response,
        decode: impl FnOnce() -> String,
    ) -> Arrived<T> {
        slot.and_then(|slot| slot.take())
            .unwrap_or_else(|| Arrived {
                text: Arc::new(decode()),
                body: response.body.len(),
                parsed: None,
            })
    }
}

/// A style sheet that another thread parsed.
#[derive(Debug)]
pub(crate) struct ParsedSheet {
    pub(crate) sheet: Stylesheet,
    /// The bound of its bytes, which counts until the page takes it.
    bytes: usize,
}

/// What `make` gives for the responses of a request, unless the page has no background threads.
fn on_arrival<T: Send + 'static>(
    background: &Background,
    make: impl Fn(&Background, &mut Response) -> Option<Arrived<T>> + Send + Sync + 'static,
) -> Option<(OnArrival, ArrivedSlot<T>)> {
    if background.is_off() {
        return None;
    }
    let slot = ArrivedSlot::new();
    let weak: Weak<Mutex<Option<Arrived<T>>>> = Arc::downgrade(&slot.0);
    let background = background.clone();
    let function = OnArrival::new(move |response| {
        // Without the slot the document does not wait for the response any more.
        if let Some(slot) = weak.upgrade()
            && response.is_success()
        {
            let arrived = make(&background, response);
            *slot.lock().unwrap_or_else(PoisonError::into_inner) = arrived;
        }
    });
    Some((function, slot))
}

/// The handler of the request of a classic script or a `module`, whose text has the encoding
/// `fallback` if nothing else names one.
pub(crate) fn script(
    background: &Background,
    module: bool,
    fallback: &'static Encoding,
) -> Option<(OnArrival, ArrivedSlot<PreparedScript>)> {
    on_arrival(background, move |background, response| {
        if !super::scripts::runs_any_type(response, module)
            && super::scripts::refused_script_type(response, module).is_some()
        {
            return None;
        }
        let charset = response.content_type().and_then(|c| c.charset);
        let body = std::mem::take(&mut response.body);
        let text = Arc::new(super::decode_script(&body, charset.as_deref(), fallback));
        let settings = if module {
            PrepareSettings::module()
        } else {
            PrepareSettings::script()
        };
        let parsed = has_parse_size(&text).then(|| {
            let text = Arc::clone(&text);
            background.start(
                text.len().saturating_mul(SCRIPT_BYTES),
                PreparedScript::byte_size,
                move || PreparedScript::new(&text, settings),
            )
        });
        Some(Arrived {
            text,
            body: body.len(),
            parsed: parsed.flatten(),
        })
    })
}

/// The handler of the request of a style sheet, which the document uses (its media match): the page
/// does not parse another one before a script reads it.
pub(crate) fn style_sheet(
    background: &Background,
) -> Option<(OnArrival, ArrivedSlot<ParsedSheet>)> {
    on_arrival(background, |background, response| {
        let charset = response.content_type().and_then(|c| c.charset);
        let body = std::mem::take(&mut response.body);
        let text = Arc::new(super::loads::decode_css(&body, charset.as_deref()));
        let bytes = swb_style::cssom::sheet::parsed_bytes_bound(&text);
        let parsed = has_parse_size(&text).then(|| {
            let text = Arc::clone(&text);
            background.start(
                bytes,
                |parsed: &ParsedSheet| parsed.bytes,
                move || ParsedSheet {
                    sheet: swb_css::parse_stylesheet(&text),
                    bytes,
                },
            )
        });
        Some(Arrived {
            text,
            body: body.len(),
            parsed: parsed.flatten(),
        })
    })
}

fn has_parse_size(text: &str) -> bool {
    (MIN_TEXT..=MAX_TEXT).contains(&text.len())
}
