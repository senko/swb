//! The WebVTT parser (M15 step 4a, ADR 0048 section 9;
//! <https://w3c.github.io/webvtt/>): the file parser ([`parse`]) and the cue
//! text parser ([`parse_cue_text`]), with the departures that Chromium has
//! (`docs/player-diagnosis.md` section 9.7, measured on 98 inputs):
//!
//! - `align:middle` is `center`;
//! - a `line` or `position` setting whose value has an alignment (`3,center`)
//!   is ignored as a whole;
//! - `REGION` blocks and `region:` settings are ignored (there is no
//!   `VTTRegion`), as are `STYLE` blocks (a block that is not a cue is dropped);
//! - the cue text tokenizer drops raw `<`...`>` that is no known tag, and
//!   decodes the HTML named references that the table knows.
//!
//! The parser is plain Rust without the DOM: [`parse_cue_text`] gives a tree
//! that `text_tracks.rs` turns into a `DocumentFragment`.
//!
//! **Limits** (ADR 0048 section 9; the parse runs on the page thread): a file
//! of at most [`MAX_FILE_BYTES`] (4 MiB: ADR 0048 said 16 MiB, but the parse
//! of 4 MiB takes 18 to 26 ms in a release build and 16 MiB would take about
//! 75 ms, past the 50 ms of one task; see `tests.rs`), at most [`MAX_CUES`]
//! cues (the rest are counted and dropped), at most [`MAX_CUE_TEXT`] bytes of
//! text per cue (cut at a character boundary), and cue text nesting up to
//! [`MAX_NESTING`] levels.
//! Every step reads each byte of the file a bounded number of times: a file
//! of only `-->` lines, with no line ends, or with a huge timestamp costs
//! time linear in its size.

use std::borrow::Cow;

/// The largest WebVTT file that a `track` element loads.
pub(crate) const MAX_FILE_BYTES: usize = 4 << 20;
/// The most cues that one track keeps (the cues of a file past it are dropped).
pub(crate) const MAX_CUES: usize = 100_000;
/// The most bytes of text that one cue keeps.
pub(crate) const MAX_CUE_TEXT: usize = 64 * 1024;
/// The deepest nesting of the elements that the cue text parser makes.
pub(crate) const MAX_NESTING: usize = 64;

/// The writing direction of a cue (`VTTCue.vertical`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Vertical {
    /// Horizontal (the empty string).
    Horizontal,
    /// `rl`.
    Rl,
    /// `lr`.
    Lr,
}

impl Vertical {
    /// The IDL value.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Vertical::Horizontal => "",
            Vertical::Rl => "rl",
            Vertical::Lr => "lr",
        }
    }

    /// The value of an IDL string, or `None` for a string that the setter ignores.
    pub(crate) fn from_str(value: &str) -> Option<Vertical> {
        match value {
            "" => Some(Vertical::Horizontal),
            "rl" => Some(Vertical::Rl),
            "lr" => Some(Vertical::Lr),
            _ => None,
        }
    }
}

/// The text alignment of a cue (`VTTCue.align`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Align {
    /// `start`.
    Start,
    /// `center`.
    Center,
    /// `end`.
    End,
    /// `left`.
    Left,
    /// `right`.
    Right,
}

impl Align {
    /// The IDL value.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Align::Start => "start",
            Align::Center => "center",
            Align::End => "end",
            Align::Left => "left",
            Align::Right => "right",
        }
    }

    /// The alignment that a string names; `middle` is `center` (Chromium).
    pub(crate) fn from_str(value: &str) -> Option<Align> {
        match value {
            "start" => Some(Align::Start),
            "center" | "middle" => Some(Align::Center),
            "end" => Some(Align::End),
            "left" => Some(Align::Left),
            "right" => Some(Align::Right),
            _ => None,
        }
    }
}

/// The `line` of a cue.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Line {
    /// `auto`.
    Auto,
    /// A line number, or a percentage with `snap_to_lines` false.
    Number(f64),
}

/// A cue: the data of a `VTTCue`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Cue {
    /// `id`.
    pub(crate) id: String,
    /// `startTime`.
    pub(crate) start: f64,
    /// `endTime`.
    pub(crate) end: f64,
    /// `pauseOnExit`.
    pub(crate) pause_on_exit: bool,
    /// `text`: the raw text.
    pub(crate) text: String,
    /// `vertical`.
    pub(crate) vertical: Vertical,
    /// `snapToLines`.
    pub(crate) snap_to_lines: bool,
    /// `line`.
    pub(crate) line: Line,
    /// `position`: `None` is `auto`.
    pub(crate) position: Option<f64>,
    /// `size`.
    pub(crate) size: f64,
    /// `align`.
    pub(crate) align: Align,
}

impl Cue {
    /// A cue with the defaults of `new VTTCue(start, end, text)`.
    pub(crate) fn new(start: f64, end: f64, text: String) -> Cue {
        Cue {
            id: String::new(),
            start,
            end,
            pause_on_exit: false,
            text,
            vertical: Vertical::Horizontal,
            snap_to_lines: true,
            line: Line::Auto,
            position: None,
            size: 100.0,
            align: Align::Center,
        }
    }
}

/// Why a file is not a WebVTT file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParseError {
    /// The first line is not `WEBVTT`, alone or followed by a space or tab.
    BadHeader,
    /// The file is larger than [`MAX_FILE_BYTES`].
    TooLarge,
}

/// The result of parsing a file.
#[derive(Debug, PartialEq)]
pub(crate) struct Parsed {
    /// The cues, sorted by start time (file order for equal starts).
    pub(crate) cues: Vec<Cue>,
    /// The cues past [`MAX_CUES`] that were dropped.
    pub(crate) dropped: usize,
}

/// Parses a WebVTT file (WebVTT "WebVTT parser algorithm",
/// <https://w3c.github.io/webvtt/#file-parsing>). `bytes` are UTF-8 (the
/// text of the file is decoded as UTF-8 with replacement; one leading byte
/// order mark is skipped).
pub(crate) fn parse_bytes(bytes: &[u8]) -> Result<Parsed, ParseError> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(ParseError::TooLarge);
    }
    parse(&String::from_utf8_lossy(bytes))
}

/// [`parse_bytes`] for decoded text.
pub(crate) fn parse(text: &str) -> Result<Parsed, ParseError> {
    if text.len() > MAX_FILE_BYTES {
        return Err(ParseError::TooLarge);
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // Preprocessing (WebVTT "WebVTT parser algorithm" step 1): NUL becomes
    // U+FFFD; CR LF and CR become LF.
    let input: Cow<'_, str> = if text.contains(['\r', '\0']) {
        Cow::Owned(
            text.replace("\r\n", "\n")
                .replace('\r', "\n")
                .replace('\0', "\u{fffd}"),
        )
    } else {
        Cow::Borrowed(text)
    };
    let mut parser = FileParser {
        input: &input,
        pos: 0,
    };
    parser.header()?;
    // The block loop.
    let mut cues = Vec::new();
    let mut dropped = 0;
    while !parser.at_end() {
        let before = parser.pos;
        if let Some(cue) = parser.block(false) {
            if cues.len() < MAX_CUES {
                cues.push(cue);
            } else {
                dropped += 1;
            }
        }
        parser.skip_line_feeds();
        if parser.pos == before {
            // A block always consumes its first line; this keeps a bug from
            // becoming a loop.
            parser.pos = (before + 1).min(input.len());
        }
    }
    cues.sort_by(|a, b| a.start.total_cmp(&b.start));
    Ok(Parsed { cues, dropped })
}

/// The cursor of a file.
struct FileParser<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> FileParser<'a> {
    fn at_end(&self) -> bool {
        self.pos >= self.input.len()
    }

    fn skip_line_feeds(&mut self) {
        while self.input.as_bytes().get(self.pos) == Some(&b'\n') {
            self.pos += 1;
        }
    }

    /// The next line, without its line feed; the cursor moves past the line
    /// feed. The flag is true when the line ended at the end of the input.
    fn read_line(&mut self) -> (&'a str, bool) {
        let rest = self.input.get(self.pos..).unwrap_or("");
        if let Some(end) = rest.find('\n') {
            self.pos += end + 1;
            (rest.get(..end).unwrap_or(""), false)
        } else {
            self.pos = self.input.len();
            (rest, true)
        }
    }

    /// The header: `WEBVTT`, then a space, a tab or the end of the line,
    /// then header lines up to a blank line (or a line with `-->`, the start of
    /// a cue).
    fn header(&mut self) -> Result<(), ParseError> {
        let (line, _) = self.read_line();
        let Some(rest) = line.strip_prefix("WEBVTT") else {
            return Err(ParseError::BadHeader);
        };
        if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
            return Err(ParseError::BadHeader);
        }
        if !self.at_end() && self.input.as_bytes().get(self.pos) != Some(&b'\n') {
            self.block(true);
        }
        self.skip_line_feeds();
        Ok(())
    }

    /// WebVTT "collect a WebVTT block": a cue, or `None` for a block that is
    /// not one (a `NOTE`, `STYLE` or `REGION` block, a block whose timing
    /// line is bad, the header's lines).
    /// <https://w3c.github.io/webvtt/#collect-a-webvtt-block>
    fn block(&mut self, in_header: bool) -> Option<Cue> {
        let mut line_count = 0u32;
        let mut previous = self.pos;
        let mut buffer = String::new();
        let mut cue: Option<Cue> = None;
        let mut seen_arrow = false;
        loop {
            let (line, seen_eof) = self.read_line();
            line_count = line_count.saturating_add(1);
            if line.contains("-->") {
                if !in_header && (line_count == 1 || (line_count == 2 && !seen_arrow)) {
                    seen_arrow = true;
                    previous = self.pos;
                    cue = parse_timings(line);
                    if let Some(cue) = cue.as_mut() {
                        cue.id = std::mem::take(&mut buffer);
                    }
                } else {
                    self.pos = previous;
                    break;
                }
            } else if line.is_empty() {
                break;
            } else {
                // The line of an id, a text line, or a line of a block that
                // is no cue. Past the cap, the lines and their line ends are
                // dropped.
                if buffer.len() < MAX_CUE_TEXT {
                    if !buffer.is_empty() {
                        buffer.push('\n');
                    }
                    push_capped(&mut buffer, line);
                }
                previous = self.pos;
            }
            if seen_eof {
                break;
            }
        }
        cue.map(|mut cue| {
            cue.text = buffer;
            cue
        })
    }
}

/// Appends `line` to `buffer` up to [`MAX_CUE_TEXT`] bytes, at a character
/// boundary.
fn push_capped(buffer: &mut String, line: &str) {
    let room = MAX_CUE_TEXT.saturating_sub(buffer.len());
    if line.len() <= room {
        buffer.push_str(line);
        return;
    }
    let mut end = room;
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    buffer.push_str(line.get(..end).unwrap_or(""));
}

/// The ASCII digits at the cursor.
fn digits<'a>(s: &'a str, pos: &mut usize) -> &'a str {
    let rest = s.get(*pos..).unwrap_or("");
    let n = rest.bytes().take_while(u8::is_ascii_digit).count();
    *pos += n;
    rest.get(..n).unwrap_or("")
}

/// The value of a string of ASCII digits, or `None` when it overflows `f64`.
fn digits_value(digits: &str) -> Option<f64> {
    let value: f64 = digits.parse().ok()?;
    value.is_finite().then_some(value)
}

/// WebVTT "collect a WebVTT timestamp": `mm:ss.ttt` or `hh:mm:ss.ttt`
/// (hours of two or more digits).
/// <https://w3c.github.io/webvtt/#collect-a-webvtt-timestamp>
fn timestamp(s: &str, pos: &mut usize) -> Option<f64> {
    let first = digits(s, pos);
    if first.is_empty() {
        return None;
    }
    let value1 = digits_value(first)?;
    let hours = first.len() != 2 || value1 > 59.0;
    let eat = |pos: &mut usize, c: u8| -> bool {
        let ok = s.as_bytes().get(*pos) == Some(&c);
        *pos += usize::from(ok);
        ok
    };
    if !eat(pos, b':') {
        return None;
    }
    let second = digits(s, pos);
    if second.len() != 2 {
        return None;
    }
    let value2 = digits_value(second)?;
    let (h, m, sec) = if hours || s.as_bytes().get(*pos) == Some(&b':') {
        if !eat(pos, b':') {
            return None;
        }
        let third = digits(s, pos);
        if third.len() != 2 {
            return None;
        }
        (value1, value2, digits_value(third)?)
    } else {
        (0.0, value1, value2)
    };
    if !eat(pos, b'.') {
        return None;
    }
    let fraction = digits(s, pos);
    if fraction.len() != 3 {
        return None;
    }
    let millis = digits_value(fraction)?;
    if m > 59.0 || sec > 59.0 {
        return None;
    }
    // Whole milliseconds, then one division: the double nearest to the
    // decimal (Chromium gives 6.972 and 18.923 where `6 + 972 / 1000` gives
    // 6.9719999999999995 and 18.923000000000002; the player log of M15 step
    // 4b showed it).
    let total = ((h * 3600.0 + m * 60.0 + sec) * 1000.0 + millis) / 1000.0;
    total.is_finite().then_some(total)
}

/// Skips spaces and tabs.
fn skip_blanks(s: &str, pos: &mut usize) {
    while matches!(s.as_bytes().get(*pos), Some(b' ' | b'\t')) {
        *pos += 1;
    }
}

/// WebVTT "collect WebVTT cue timings and settings": the cue of a timing
/// line, or `None` if the line is bad.
/// <https://w3c.github.io/webvtt/#collect-webvtt-cue-timings-and-settings>
fn parse_timings(line: &str) -> Option<Cue> {
    let mut pos = 0;
    skip_blanks(line, &mut pos);
    let start = timestamp(line, &mut pos)?;
    skip_blanks(line, &mut pos);
    if !line.get(pos..)?.starts_with("-->") {
        return None;
    }
    pos += 3;
    skip_blanks(line, &mut pos);
    let end = timestamp(line, &mut pos)?;
    skip_blanks(line, &mut pos);
    let mut cue = Cue::new(start, end, String::new());
    parse_settings(line.get(pos..).unwrap_or(""), &mut cue);
    Some(cue)
}

/// WebVTT "parse the WebVTT cue settings".
/// <https://w3c.github.io/webvtt/#parse-the-webvtt-cue-settings>
fn parse_settings(settings: &str, cue: &mut Cue) {
    for setting in settings.split([' ', '\t']) {
        let Some((name, value)) = setting.split_once(':') else {
            continue;
        };
        if name.is_empty() || value.is_empty() {
            continue;
        }
        match name {
            "vertical" => match value {
                "rl" => cue.vertical = Vertical::Rl,
                "lr" => cue.vertical = Vertical::Lr,
                _ => {}
            },
            "line" => {
                if let Some((line, snap)) = parse_line(value) {
                    cue.line = Line::Number(line);
                    cue.snap_to_lines = snap;
                }
            }
            "position" => {
                if let Some(position) = parse_percentage(value) {
                    cue.position = Some(position);
                }
            }
            "size" => {
                if let Some(size) = parse_percentage(value) {
                    cue.size = size;
                }
            }
            "align" => {
                if let Some(align) = Align::from_str(value) {
                    cue.align = align;
                }
            }
            // `region` and the unknown settings.
            _ => {}
        }
    }
}

/// The value of a `line` setting: the number, and `snap_to_lines`. A value
/// with an alignment (`3,center`) is `None`: Chromium ignores it.
fn parse_line(value: &str) -> Option<(f64, bool)> {
    if value.contains(',') || !value.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    let percent = value.ends_with('%');
    let number = value.strip_suffix('%').unwrap_or(value);
    let mut dots = 0;
    for (i, b) in number.bytes().enumerate() {
        match b {
            b'0'..=b'9' => {}
            b'-' if i == 0 => {}
            b'.' => dots += 1,
            _ => return None,
        }
    }
    if dots > 1 {
        return None;
    }
    let n: f64 = number.parse().ok()?;
    if !n.is_finite() {
        return None;
    }
    if percent {
        (!number.starts_with('-') && (0.0..=100.0).contains(&n)).then_some((n, false))
    } else {
        Some((n, true))
    }
}

/// A percentage (`position`, `size`): digits and one dot, then `%`, from 0
/// to 100. A value with an alignment (`10%,line-left`) is `None`.
fn parse_percentage(value: &str) -> Option<f64> {
    let number = value.strip_suffix('%')?;
    if number.is_empty() || number.matches('.').count() > 1 {
        return None;
    }
    if !number.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    if !number.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: f64 = number.parse().ok()?;
    (0.0..=100.0).contains(&n).then_some(n)
}

// ----- The cue text -----

/// The tag of an element of a cue text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tag {
    /// `<c>` (a `span` in the DOM).
    C,
    /// `<i>`.
    I,
    /// `<b>`.
    B,
    /// `<u>`.
    U,
    /// `<ruby>`.
    Ruby,
    /// `<rt>`.
    Rt,
    /// `<v>` (a `span` with `title`).
    V,
    /// `<lang>` (a `span` with `lang`).
    Lang,
}

/// A node of a parsed cue text.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CueNode {
    /// Text.
    Text(String),
    /// A timestamp (`<00:01.000>`), in seconds.
    Timestamp(f64),
    /// An element with its classes, its annotation (`v` and `lang`) and its
    /// children.
    Element {
        tag: Tag,
        classes: Vec<String>,
        annotation: Option<String>,
        children: Vec<CueNode>,
    },
}

/// The tag with this name, if it is one of the cue text's.
fn tag_named(name: &str) -> Option<Tag> {
    Some(match name {
        "c" => Tag::C,
        "i" => Tag::I,
        "b" => Tag::B,
        "u" => Tag::U,
        "ruby" => Tag::Ruby,
        "rt" => Tag::Rt,
        "v" => Tag::V,
        "lang" => Tag::Lang,
        _ => return None,
    })
}

/// A token of the cue text tokenizer.
enum Token {
    Text(String),
    Start {
        name: String,
        classes: Vec<String>,
        annotation: String,
    },
    End(String),
    Timestamp(String),
}

/// The cue text tokenizer (WebVTT "WebVTT cue text tokenizer").
/// <https://w3c.github.io/webvtt/#webvtt-cue-text-tokenizer>
struct Tokenizer<'a> {
    input: &'a str,
    pos: usize,
}

impl Tokenizer<'_> {
    fn next_token(&mut self) -> Option<Token> {
        let rest = self.input.get(self.pos..)?;
        let first = rest.chars().next()?;
        if first == '<' {
            self.pos += 1;
            return Some(self.tag());
        }
        // Data and escape states: text up to the next `<`, entities decoded.
        let end = rest.find('<').unwrap_or(rest.len());
        let chunk = rest.get(..end).unwrap_or("");
        self.pos += end;
        Some(Token::Text(decode_entities(chunk)))
    }

    /// The tag state and the states it leads to; the cursor is past `<`.
    fn tag(&mut self) -> Token {
        let rest = self.input.get(self.pos..).unwrap_or("");
        // The tag ends at `>` or at the end of the input.
        let (body, consumed) = match rest.find('>') {
            Some(end) => (rest.get(..end).unwrap_or(""), end + 1),
            None => (rest, rest.len()),
        };
        self.pos += consumed;
        let Some(first) = body.chars().next() else {
            return Token::Start {
                name: String::new(),
                classes: Vec::new(),
                annotation: String::new(),
            };
        };
        if first == '/' {
            return Token::End(body.get(1..).unwrap_or("").to_owned());
        }
        if first.is_ascii_digit() {
            return Token::Timestamp(body.to_owned());
        }
        // Start tag: the name up to a space, a dot, a tab or a line feed;
        // then classes; then the annotation.
        let is_white = |c: char| matches!(c, ' ' | '\t' | '\n' | '\u{c}');
        let name_end = body
            .find(|c: char| is_white(c) || c == '.')
            .unwrap_or(body.len());
        let name = body.get(..name_end).unwrap_or("").to_owned();
        let mut rest = body.get(name_end..).unwrap_or("");
        let mut classes = Vec::new();
        while let Some(after) = rest.strip_prefix('.') {
            let end = after
                .find(|c: char| is_white(c) || c == '.')
                .unwrap_or(after.len());
            let class = after.get(..end).unwrap_or("");
            if !class.is_empty() {
                classes.push(class.to_owned());
            }
            rest = after.get(end..).unwrap_or("");
        }
        // The annotation: the rest, white space collapsed and trimmed.
        let annotation = rest
            .split(is_white)
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        Token::Start {
            name,
            classes,
            annotation,
        }
    }
}

/// The named references that cue text decodes, beyond the six of WebVTT
/// (`amp`, `lt`, `gt`, `lrm`, `rlm`, `nbsp`): the Latin-1 set of HTML 4 and a
/// few typographic ones. Chromium decodes every HTML named reference; the
/// rest stay as text here (backlog).
const NAMED: &[(&str, char)] = &[
    ("amp", '&'),
    ("lt", '<'),
    ("gt", '>'),
    ("quot", '"'),
    ("apos", '\''),
    ("nbsp", '\u{a0}'),
    ("lrm", '\u{200e}'),
    ("rlm", '\u{200f}'),
    ("iexcl", '\u{a1}'),
    ("cent", '\u{a2}'),
    ("pound", '\u{a3}'),
    ("curren", '\u{a4}'),
    ("yen", '\u{a5}'),
    ("brvbar", '\u{a6}'),
    ("sect", '\u{a7}'),
    ("uml", '\u{a8}'),
    ("copy", '\u{a9}'),
    ("ordf", '\u{aa}'),
    ("laquo", '\u{ab}'),
    ("not", '\u{ac}'),
    ("shy", '\u{ad}'),
    ("reg", '\u{ae}'),
    ("macr", '\u{af}'),
    ("deg", '\u{b0}'),
    ("plusmn", '\u{b1}'),
    ("sup2", '\u{b2}'),
    ("sup3", '\u{b3}'),
    ("acute", '\u{b4}'),
    ("micro", '\u{b5}'),
    ("para", '\u{b6}'),
    ("middot", '\u{b7}'),
    ("cedil", '\u{b8}'),
    ("sup1", '\u{b9}'),
    ("ordm", '\u{ba}'),
    ("raquo", '\u{bb}'),
    ("frac14", '\u{bc}'),
    ("frac12", '\u{bd}'),
    ("frac34", '\u{be}'),
    ("iquest", '\u{bf}'),
    ("times", '\u{d7}'),
    ("divide", '\u{f7}'),
    ("hellip", '\u{2026}'),
    ("ndash", '\u{2013}'),
    ("mdash", '\u{2014}'),
    ("lsquo", '\u{2018}'),
    ("rsquo", '\u{2019}'),
    ("ldquo", '\u{201c}'),
    ("rdquo", '\u{201d}'),
    ("bull", '\u{2022}'),
    ("trade", '\u{2122}'),
    ("euro", '\u{20ac}'),
];

/// The names of the Latin-1 letters `U+00C0` to `U+00FF` in order (`Agrave`
/// to `yuml`); `-` stands for the two signs `times` and `divide`, which
/// `NAMED` has.
const LATIN1_LETTERS: &str = "Agrave Aacute Acirc Atilde Auml Aring AElig Ccedil Egrave Eacute Ecirc Euml Igrave Iacute Icirc Iuml ETH Ntilde Ograve Oacute Ocirc Otilde Ouml - Oslash Ugrave Uacute Ucirc Uuml Yacute THORN szlig agrave aacute acirc atilde auml aring aelig ccedil egrave eacute ecirc euml igrave iacute icirc iuml eth ntilde ograve oacute ocirc otilde ouml - oslash ugrave uacute ucirc uuml yacute thorn yuml";

/// The character of the named reference `name` (without `&` and `;`).
fn named_reference(name: &str) -> Option<char> {
    if let Some(&(_, c)) = NAMED.iter().find(|(n, _)| *n == name) {
        return Some(c);
    }
    let index = LATIN1_LETTERS.split(' ').position(|n| n == name)?;
    char::from_u32(0xc0 + u32::try_from(index).ok()?)
}

/// The character of a numeric reference (`#65`, `#x41`), as the HTML parser
/// maps it: `U+FFFD` for zero, a surrogate and a value past `U+10FFFF`.
fn numeric_reference(body: &str) -> Option<char> {
    let digits = body.strip_prefix('#')?;
    let value = match digits.strip_prefix(['x', 'X']) {
        Some(hex) => (!hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| u32::from_str_radix(hex, 16).unwrap_or(u32::MAX))?,
        None => (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
            .then(|| digits.parse::<u32>().unwrap_or(u32::MAX))?,
    };
    Some(
        char::from_u32(value)
            .filter(|&c| c != '\0')
            .unwrap_or('\u{fffd}'),
    )
}

/// The escape state of the tokenizer: the text with its character references
/// decoded. A reference with a semicolon that the table does not know, and a
/// bare `&`, stay as written; `&amp`, `&lt` and `&gt` without a semicolon
/// decode too (measured: `&amp` at the end gives `&`).
fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(rest.get(..at).unwrap_or(""));
        let after = rest.get(at + 1..).unwrap_or("");
        let len = after
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'#')
            .count();
        let body = after.get(..len).unwrap_or("");
        let has_semicolon = after.get(len..).is_some_and(|r| r.starts_with(';'));
        let decoded = if body.starts_with('#') {
            has_semicolon.then(|| numeric_reference(body)).flatten()
        } else if has_semicolon {
            named_reference(body)
        } else {
            matches!(body, "amp" | "lt" | "gt")
                .then(|| named_reference(body))
                .flatten()
        };
        if let Some(c) = decoded {
            out.push(c);
            rest = after.get(len + usize::from(has_semicolon)..).unwrap_or("");
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// An open element of the tree construction.
struct Open {
    tag: Tag,
    classes: Vec<String>,
    annotation: Option<String>,
    children: Vec<CueNode>,
}

impl Open {
    fn finish(self) -> CueNode {
        CueNode::Element {
            tag: self.tag,
            classes: self.classes,
            annotation: self.annotation,
            children: self.children,
        }
    }
}

/// Appends `node` to the open element on top of `stack`, or to the root.
fn append(root: &mut Vec<CueNode>, stack: &mut [Open], node: CueNode) {
    match stack.last_mut() {
        Some(open) => open.children.push(node),
        None => root.push(node),
    }
}

/// WebVTT "WebVTT cue text parsing rules": the nodes of a cue's text.
/// <https://w3c.github.io/webvtt/#webvtt-cue-text-parsing-rules>
pub(crate) fn parse_cue_text(text: &str) -> Vec<CueNode> {
    let mut tokenizer = Tokenizer {
        input: text,
        pos: 0,
    };
    // The stack of open elements; the root's children are `root`.
    let mut root: Vec<CueNode> = Vec::new();
    let mut stack: Vec<Open> = Vec::new();
    while let Some(token) = tokenizer.next_token() {
        match token {
            Token::Text(s) => {
                // Adjacent text joins (a dropped tag between two texts).
                let target = match stack.last_mut() {
                    Some(open) => &mut open.children,
                    None => &mut root,
                };
                match target.last_mut() {
                    Some(CueNode::Text(last)) => last.push_str(&s),
                    _ => target.push(CueNode::Text(s)),
                }
            }
            Token::Start {
                name,
                classes,
                annotation,
            } => {
                let Some(tag) = tag_named(&name) else {
                    continue;
                };
                let current = stack.last().map(|o| o.tag);
                // `rt` only inside `ruby`.
                if tag == Tag::Rt && current != Some(Tag::Ruby) {
                    continue;
                }
                if stack.len() >= MAX_NESTING {
                    continue;
                }
                let annotation = matches!(tag, Tag::V | Tag::Lang).then_some(annotation);
                stack.push(Open {
                    tag,
                    classes,
                    annotation,
                    children: Vec::new(),
                });
            }
            Token::End(name) => {
                let Some(tag) = tag_named(&name) else {
                    continue;
                };
                let current = stack.last().map(|o| o.tag);
                if current == Some(tag) {
                    if let Some(open) = stack.pop() {
                        append(&mut root, &mut stack, open.finish());
                    }
                } else if tag == Tag::Ruby && current == Some(Tag::Rt) && stack.len() >= 2 {
                    // `</ruby>` closes an open `rt` too.
                    for _ in 0..2 {
                        if let Some(open) = stack.pop() {
                            append(&mut root, &mut stack, open.finish());
                        }
                    }
                }
            }
            Token::Timestamp(body) => {
                let mut pos = 0;
                if let Some(seconds) = timestamp(&body, &mut pos)
                    && pos == body.len()
                {
                    append(&mut root, &mut stack, CueNode::Timestamp(seconds));
                }
            }
        }
    }
    // The end: the open elements close.
    while let Some(open) = stack.pop() {
        append(&mut root, &mut stack, open.finish());
    }
    root
}

/// The text of a timestamp node: `hh:mm:ss.ttt`.
pub(crate) fn format_timestamp(seconds: f64) -> String {
    let millis = (seconds * 1000.0).round().max(0.0) as u64;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        millis / 3_600_000,
        millis / 60_000 % 60,
        millis / 1000 % 60,
        millis % 1000
    )
}

#[cfg(test)]
mod tests;
