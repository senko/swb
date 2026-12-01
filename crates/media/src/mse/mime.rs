//! The type strings of `MediaSource.isTypeSupported`, `addSourceBuffer` and
//! `changeType` (ADR 0048 section 1, with Chromium's syntax measured in
//! diagnosis 9.3, probe `is-type-supported-syntax`): the type and the
//! parameter names are case-insensitive; white space around the type, `;`,
//! `=` and inside the quotes is ignored; empty parameters (`;;`, a trailing
//! `;`) are accepted; `codecs` is required and its list must not be empty
//! or have an empty item; the quotes are optional and a missing closing
//! quote is accepted; other parameters are ignored. A NUL or a byte that is
//! not ASCII anywhere fails.
//!
//! The answer is true exactly for `video/mp4` and `audio/mp4` whose every
//! codec is one that swb's byte stream parser and FFmpeg build handle:
//! `avc1.XXXXXX` and `avc3.XXXXXX` (six hex digits of any case; the prefix
//! is case-sensitive) and `mp4a.40.2`, `mp4a.40.5`, `mp4a.40.29`,
//! `mp4a.67`.

use super::TypeKinds;

/// A type string that swb supports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedType {
    /// The kinds of its codecs.
    pub kinds: TypeKinds,
}

/// `isTypeSupported(type)`: false without media support (the Cargo feature
/// `ffmpeg`).
pub fn is_type_supported(type_: &str) -> bool {
    crate::ENABLED && parse_type(type_).is_some()
}

/// The kinds of the codecs of `type_` if swb's parser supports every one
/// of them (whatever the build); `None` otherwise.
pub fn parse_type(type_: &str) -> Option<ParsedType> {
    if !type_.is_ascii() || type_.contains('\0') {
        return None;
    }
    let mut parts = type_.split(';');
    let essence = parts.next()?.trim_matches(is_space).to_ascii_lowercase();
    if essence != "video/mp4" && essence != "audio/mp4" {
        return None;
    }
    let mut codecs = None;
    for part in parts {
        let part = part.trim_matches(is_space);
        if part.is_empty() {
            continue;
        }
        let (name, value) = part.split_once('=')?;
        if name.trim_matches(is_space).eq_ignore_ascii_case("codecs") && codecs.is_none() {
            codecs = Some(unquote(value.trim_matches(is_space)));
        }
    }
    let codecs = codecs?;
    let mut kinds = TypeKinds {
        video: false,
        audio: false,
    };
    for codec in codecs.split(',') {
        match codec_kind(codec.trim_matches(is_space))? {
            // A video codec in `audio/mp4` is not supported (measured,
            // `video-codec-in-audio-type`); an audio codec in `video/mp4` is.
            Kind::Video if essence == "audio/mp4" => return None,
            Kind::Video => kinds.video = true,
            Kind::Audio => kinds.audio = true,
        }
    }
    Some(ParsedType { kinds })
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c')
}

/// A value without its double quotes (the closing one may be missing).
fn unquote(value: &str) -> &str {
    match value.strip_prefix('"') {
        Some(inner) => inner.strip_suffix('"').unwrap_or(inner),
        None => value,
    }
}

enum Kind {
    Video,
    Audio,
}

/// The kind of a codec that swb supports.
fn codec_kind(codec: &str) -> Option<Kind> {
    if let Some(digits) = codec
        .strip_prefix("avc1.")
        .or_else(|| codec.strip_prefix("avc3."))
    {
        return (digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()))
            .then_some(Kind::Video);
    }
    matches!(codec, "mp4a.40.2" | "mp4a.40.5" | "mp4a.40.29" | "mp4a.67").then_some(Kind::Audio)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(s: &str) -> Option<(bool, bool)> {
        parse_type(s).map(|t| (t.kinds.video, t.kinds.audio))
    }

    #[test]
    fn the_syntax_of_type_strings() {
        assert_eq!(
            kinds("video/mp4; codecs=\"avc1.64001e\""),
            Some((true, false))
        );
        assert_eq!(
            kinds("video/mp4; codecs=\"avc1.64001e, mp4a.40.2\""),
            Some((true, true))
        );
        assert_eq!(kinds("audio/mp4;codecs=mp4a.40.2"), Some((false, true)));
        assert_eq!(
            kinds("video/mp4; codecs=\"avc1.64001e"),
            Some((true, false))
        );
        assert_eq!(
            kinds("video/mp4;;codecs=\"avc1.64001e\";"),
            Some((true, false))
        );
        assert_eq!(kinds("video/mp4; codecs='avc1.64001e'"), None);
        assert_eq!(kinds("video/mp4; codecs=\"AVC1.64001E\""), None);
        assert_eq!(
            kinds("video/mp4; codecs=\"avc1.4D4028\""),
            Some((true, false))
        );
        assert_eq!(kinds("video/mp4; codecs=\"avc1.64001e,\""), None);
        assert_eq!(kinds("video/mp4; codecs=\"\""), None);
        assert_eq!(kinds("video/mp4"), None);
        assert_eq!(kinds("video/mp4; garbage"), None);
        assert_eq!(kinds("video/mp4; codecs=\"é\""), None);
        assert_eq!(kinds("video/webm; codecs=\"vp8\""), None);
        assert_eq!(kinds("audio/mp4; codecs=\"mp4a.40.1\""), None);
        assert_eq!(kinds("audio/mp4; codecs=\"avc1.64001e\""), None);
        assert_eq!(
            kinds("video/mp4; codecs=\"mp4a.40.2\""),
            Some((false, true))
        );
    }
}
