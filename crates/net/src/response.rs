//! Responses and their content type.

use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use url::Url;

use crate::headers::Headers;
use crate::mime::{self, MimeType};

/// The bytes of a response. A clone shares them: the HTTP cache, a preload and the requests that
/// share a download have one copy. Who needs bytes of its own takes them with [`Body::into_vec`].
#[derive(Clone, Default)]
pub struct Body(Arc<Shared>);

#[derive(Default)]
struct Shared {
    bytes: Arc<Vec<u8>>,
    /// See [`Body::text`].
    text: Mutex<Option<(String, Weak<String>)>>,
}

impl Body {
    /// The bytes, without a copy if nobody else has them.
    pub fn into_vec(self) -> Vec<u8> {
        let bytes = match Arc::try_unwrap(self.0) {
            Ok(own) => own.bytes,
            Err(shared) => Arc::clone(&shared.bytes),
        };
        Arc::try_unwrap(bytes).unwrap_or_else(|shared| shared.as_ref().clone())
    }

    /// The text that `decode` makes of the bytes, as long as somebody has it the same one for each
    /// clone that asks with the same `encoding`: many scripts of a page with one file have one
    /// text. (Two threads at the same time can make two.)
    pub fn text(&self, encoding: &str, decode: impl FnOnce(&[u8]) -> String) -> Arc<String> {
        let slot = || self.0.text.lock().unwrap_or_else(PoisonError::into_inner);
        let known = slot().as_ref().and_then(|(name, text)| {
            let text = (name == encoding).then(|| text.upgrade());
            text.flatten()
        });
        if let Some(text) = known {
            return text;
        }
        // Not under the lock: another thread may wait for it.
        let text = Arc::new(decode(&self.0.bytes));
        *slot() = Some((encoding.to_owned(), Arc::downgrade(&text)));
        text
    }
}

impl Deref for Body {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0.bytes
    }
}

impl AsRef<[u8]> for Body {
    fn as_ref(&self) -> &[u8] {
        &self.0.bytes
    }
}

impl From<Vec<u8>> for Body {
    fn from(bytes: Vec<u8>) -> Body {
        Arc::new(bytes).into()
    }
}

impl From<Arc<Vec<u8>>> for Body {
    fn from(bytes: Arc<Vec<u8>>) -> Body {
        Body(Arc::new(Shared {
            bytes,
            text: Mutex::default(),
        }))
    }
}

impl<T: AsRef<[u8]> + ?Sized> PartialEq<T> for Body {
    fn eq(&self, other: &T) -> bool {
        **self == *other.as_ref()
    }
}

impl Eq for Body {}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.bytes.fmt(f)
    }
}

/// The response to one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The URL of the request that produced this response. After
    /// [`fetch_following_redirects`](crate::fetch_following_redirects), this
    /// is the final URL after all redirects. It keeps the fragment of the
    /// request URL.
    pub url: Url,
    /// The HTTP status code. Fetchers set 200 for successful `file:`,
    /// `data:` and `about:` responses and 404 for missing files.
    pub status: u16,
    /// The response headers. For HTTP, these are the headers as received,
    /// including `Content-Encoding`, although the body is already decoded.
    pub headers: Headers,
    /// The response body, decompressed.
    pub body: Body,
    /// True if the response came after one or more redirects (Fetch's
    /// response "URL list" has more than one URL). Fetchers set false;
    /// [`fetch_following_redirects`](crate::fetch_following_redirects)
    /// sets it.
    pub redirected: bool,
}

impl Response {
    /// Returns true for status codes 200 to 299.
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Returns true for the redirect status codes 301, 302, 303, 307 and 308.
    ///
    /// <https://fetch.spec.whatwg.org/#redirect-status>
    pub fn is_redirect(&self) -> bool {
        matches!(self.status, 301 | 302 | 303 | 307 | 308)
    }

    /// Returns the content type from the `Content-Type` headers, or `None`
    /// if there is no valid one.
    ///
    /// <https://fetch.spec.whatwg.org/#concept-header-extract-mime-type>
    pub fn content_type(&self) -> Option<ContentType> {
        mime::extract_mime_type(&self.headers).map(ContentType::from)
    }
}

/// The parts of a MIME type that the browser uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentType {
    /// `type/subtype` in ASCII lowercase, for example `text/html`.
    pub essence: String,
    /// The value of the `charset` parameter, in its original case.
    pub charset: Option<String>,
}

impl ContentType {
    /// Parses one MIME type string, for example `text/html; charset=utf-8`.
    /// Returns `None` if it is not a valid MIME type.
    ///
    /// <https://mimesniff.spec.whatwg.org/#parse-a-mime-type>
    pub fn parse(value: &str) -> Option<Self> {
        MimeType::parse(value).map(ContentType::from)
    }
}

impl From<MimeType> for ContentType {
    fn from(mime_type: MimeType) -> Self {
        ContentType {
            charset: mime_type.parameter("charset").map(str::to_string),
            essence: mime_type.essence(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(status: u16, content_type: &[&str]) -> Response {
        Response {
            url: Url::parse("https://example.com/").unwrap(),
            status,
            headers: content_type.iter().map(|v| ("content-type", *v)).collect(),
            body: Vec::new().into(),
            redirected: false,
        }
    }

    #[test]
    fn the_clones_of_a_body_share_bytes_and_text() {
        let body = Body::from(b"ab".to_vec());
        let clone = body.clone();
        assert_eq!(body.as_ptr(), clone.as_ptr());
        let decode = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let text = body.text("utf-8", decode);
        assert!(Arc::ptr_eq(&text, &clone.text("utf-8", |_| unreachable!())));
        assert_eq!(*clone.text("x", |_| "other".to_owned()), "other");
        // Nothing keeps a text that nobody has.
        drop(text);
        assert_eq!(*body.text("utf-8", |_| "again".to_owned()), "again");
        // The last owner gets the bytes themselves.
        let bytes = body.as_ptr();
        drop(body);
        let own = clone.into_vec();
        assert_eq!(own.as_ptr(), bytes);
    }

    #[test]
    fn content_type_from_header() {
        let ct = response(200, &["Text/HTML; Charset=\"UTF-8\""]).content_type();
        assert_eq!(
            ct,
            Some(ContentType {
                essence: "text/html".to_string(),
                charset: Some("UTF-8".to_string())
            })
        );
        assert_eq!(response(200, &[]).content_type(), None);
        assert_eq!(response(200, &["nonsense"]).content_type(), None);
        let ct = response(200, &["image/png"]).content_type().unwrap();
        assert_eq!(ct.essence, "image/png");
        assert_eq!(ct.charset, None);
    }

    #[test]
    fn status_classes() {
        assert!(response(200, &[]).is_success());
        assert!(response(204, &[]).is_success());
        assert!(!response(304, &[]).is_success());
        assert!(!response(404, &[]).is_success());
        for status in [301, 302, 303, 307, 308] {
            assert!(response(status, &[]).is_redirect());
        }
        for status in [200, 300, 304, 305, 306] {
            assert!(!response(status, &[]).is_redirect());
        }
    }

    #[test]
    fn parse_content_type_string() {
        let ct = ContentType::parse("text/css;charset=windows-1250").unwrap();
        assert_eq!(ct.essence, "text/css");
        assert_eq!(ct.charset.as_deref(), Some("windows-1250"));
        assert_eq!(ContentType::parse("text"), None);
    }
}
