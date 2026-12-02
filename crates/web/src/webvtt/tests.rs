//! Tests of the WebVTT parser: the cases of the probe `vtt-tracks.json`
//! (`parser-*`, Chromium's answers in `docs/player-diagnosis.md` 9.7), the
//! limits, and hostile input.

use std::fmt::Write as _;

use super::*;

/// The cues of `text`, each as `id|start|end|text`.
fn cues(text: &str) -> Vec<String> {
    parse(text)
        .expect("a valid file")
        .cues
        .iter()
        .map(|c| format!("{}|{}|{}|{}", c.id, c.start, c.end, c.text))
        .collect()
}

fn first(text: &str) -> Cue {
    parse(text)
        .expect("a valid file")
        .cues
        .into_iter()
        .next()
        .expect("a cue")
}

fn file(timing: &str) -> String {
    format!("WEBVTT\n\n{timing}\nx\n")
}

/// A time is the double nearest to its decimal, as Chromium's (the storyboard
/// of videojs.org: `startTime` 6.972 and 18.923; adding `972 / 1000` to 6
/// gave 6.9719999999999995).
#[test]
fn a_timestamp_is_the_double_nearest_to_its_decimal() {
    let start = |t: &str| first(&file(&format!("{t} --> 99:00:00.000"))).start;
    assert_eq!(start("00:06.972"), 6.972);
    assert_eq!(start("00:18.923"), 18.923);
    assert_eq!(start("01:02.003"), 62.003);
    assert_eq!(start("100:00:00.001"), 360_000.001);
}

#[test]
fn the_header_needs_webvtt_alone_or_with_a_space_or_tab() {
    let body = "\n\n00:00.000 --> 00:01.000\nhello\n";
    for ok in ["WEBVTT", "WEBVTT - a title", "WEBVTT\ttitle"] {
        assert_eq!(cues(&format!("{ok}{body}")).len(), 1, "{ok}");
    }
    assert_eq!(parse("WEBVTTx\n"), Err(ParseError::BadHeader));
    assert_eq!(parse("webvtt\n"), Err(ParseError::BadHeader));
    assert_eq!(parse(""), Err(ParseError::BadHeader));
    assert_eq!(
        parse("00:00.000 --> 00:01.000\nhello\n"),
        Err(ParseError::BadHeader)
    );
    assert_eq!(parse("WEBVTT").unwrap().cues.len(), 0);
    assert_eq!(parse("WEBVTT\n\n").unwrap().cues.len(), 0);
}

#[test]
fn one_byte_order_mark_is_skipped_and_two_are_an_error() {
    let body = "WEBVTT\n\n00:00.000 --> 00:01.000\nhello\n";
    assert_eq!(cues(&format!("\u{feff}{body}")).len(), 1);
    assert_eq!(
        parse(&format!("\u{feff}\u{feff}{body}")),
        Err(ParseError::BadHeader)
    );
}

#[test]
fn line_ends_are_cr_lf_and_crlf() {
    assert_eq!(
        cues("WEBVTT\r\n\r\n00:00.000 --> 00:01.000\r\nhello\r\nworld\r\n"),
        ["|0|1|hello\nworld"]
    );
    assert_eq!(
        cues("WEBVTT\r\r00:00.000 --> 00:01.000\rhello\r"),
        ["|0|1|hello"]
    );
    assert_eq!(
        cues("WEBVTT\r\n\n00:00.000 --> 00:01.000\rhello\n\r\n00:01.000 --> 00:02.000\nsecond\n"),
        ["|0|1|hello", "|1|2|second"]
    );
}

#[test]
fn a_nul_becomes_the_replacement_character() {
    assert_eq!(
        cues("WEBVTT\n\n00:00.000 --> 00:01.000\nhel\0lo\n"),
        ["|0|1|hel\u{fffd}lo"]
    );
}

#[test]
fn ids_and_blocks() {
    assert_eq!(
        cues(
            "WEBVTT\n\n1\n00:00.000 --> 00:01.000\none\n\nsecond-id\n00:01.000 --> 00:02.000\ntwo\n\n00:02.000 --> 00:03.000\nno id\n"
        ),
        ["1|0|1|one", "second-id|1|2|two", "|2|3|no id"]
    );
    // A first line with `-->` is no id.
    assert_eq!(
        cues("WEBVTT\n\nbad --> id\n00:00.000 --> 00:01.000\none\n"),
        ["|0|1|one"]
    );
    // An id and a bad timing line: the block is dropped, later cues load.
    assert_eq!(
        cues("WEBVTT\n\nid\nnot a timing\nhello\n\n00:01.000 --> 00:02.000\nok\n"),
        ["|1|2|ok"]
    );
    assert_eq!(
        cues(
            "WEBVTT\n\nNOTE this is a comment\nover two lines\n\n00:00.000 --> 00:01.000\nhello\n"
        ),
        ["|0|1|hello"]
    );
    assert_eq!(
        cues("WEBVTT\nNOTE comment\n\n00:00.000 --> 00:01.000\nhello\n"),
        ["|0|1|hello"]
    );
    assert_eq!(
        cues("WEBVTT\n\nNOTE a --> b\n\n00:00.000 --> 00:01.000\nhello\n"),
        ["|0|1|hello"]
    );
    // `NOTEx` is an id.
    assert_eq!(
        cues("WEBVTT\n\nNOTEx\n00:00.000 --> 00:01.000\nhello\n"),
        ["NOTEx|0|1|hello"]
    );
    assert_eq!(
        cues("WEBVTT\n\nSTYLE\n::cue { color: red }\n\n00:00.000 --> 00:01.000\nhello\n"),
        ["|0|1|hello"]
    );
    assert_eq!(
        cues(
            "WEBVTT\n\n00:00.000 --> 00:01.000\nhello\n\nSTYLE\n::cue { color: red }\n\n00:01.000 --> 00:02.000\nworld\n"
        ),
        ["|0|1|hello", "|1|2|world"]
    );
    assert_eq!(
        cues(
            "WEBVTT\n\nREGION\nid:fred\nwidth:40%\nscroll:up\n\n00:00.000 --> 00:01.000 region:fred\nhello\n"
        ),
        ["|0|1|hello"]
    );
    assert_eq!(
        cues("WEBVTT\nRegion: id=fred width=40%\n\n00:00.000 --> 00:01.000 region:fred\nhello\n"),
        ["|0|1|hello"]
    );
}

#[test]
fn text_blocks() {
    assert_eq!(
        cues("WEBVTT\n00:00.000 --> 00:01.000\nhello\n"),
        ["|0|1|hello"],
        "no blank line after the header"
    );
    assert_eq!(
        cues(
            "WEBVTT\n\n\n\n00:00.000 --> 00:01.000\nhello\n\n\n\n00:01.000 --> 00:02.000\nworld\n"
        ),
        ["|0|1|hello", "|1|2|world"]
    );
    // A line of spaces is text.
    assert_eq!(
        cues("WEBVTT\n\n00:00.000 --> 00:01.000\nhello\n \n00:01.000 --> 00:02.000\nworld\n"),
        ["|0|1|hello\n ", "|1|2|world"]
    );
    assert_eq!(
        cues("WEBVTT\n\n00:00.000 --> 00:01.000\n\n00:01.000 --> 00:02.000\nworld\n"),
        ["|0|1|", "|1|2|world"]
    );
    assert_eq!(
        cues("WEBVTT\n\n00:00.000 --> 00:01.000\nline one\nline two\n  indented\n"),
        ["|0|1|line one\nline two\n  indented"]
    );
    // A text ends at a line with `-->` too.
    assert_eq!(
        cues("WEBVTT\n\n00:00.000 --> 00:01.000\nhello\n00:01.000 --> 00:02.000\nworld\n"),
        ["|0|1|hello", "|1|2|world"]
    );
    assert_eq!(
        cues("WEBVTT\n\n00:00.000 --> 00:01.000\nthis --> is text\n"),
        ["|0|1|"]
    );
    assert_eq!(
        cues("WEBVTT\n\n00:00.000 --> 00:01.000\nhello"),
        ["|0|1|hello"]
    );
}

#[test]
fn timings() {
    let ok = |t: &str| parse(&file(t)).unwrap().cues.len() == 1;
    assert!(ok("00:00.000 --> 00:01.000"));
    assert!(ok("00:00:00.000 --> 00:00:01.000"));
    assert!(ok("00:00.000-->00:01.000"));
    assert!(ok("00:00.000\t-->\t00:01.000"));
    assert!(ok("100:00:00.000 --> 100:00:01.000"));
    assert_eq!(
        first(&file("100:00:00.000 --> 100:00:01.000")).start,
        360_000.0
    );
    assert!(ok("00:01.000 --> 00:00.000"), "end before start is kept");
    assert!(ok("00:01.000 --> 00:01.000"));
    for bad in [
        "1:00.000 --> 1:01.000",
        "00:1.000 --> 00:2.000",
        "00:00.00 --> 00:01.00",
        "00:00.0000 --> 00:01.0000",
        "00:00 --> 00:01",
        "00:00,000 --> 00:01,000",
        "99:00.000 --> 99:01.000",
        "00:99.000 --> 00:99.999",
        "00:00.000 -> 00:01.000",
        "-00:00.000 --> 00:01.000",
        "00:00.000 --> ",
        "--> 00:01.000",
    ] {
        assert!(!ok(bad), "{bad}");
    }
    let c = first(&file("01:02:03.004 --> 10:20.500"));
    assert_eq!(c.start, 3723.004);
    assert_eq!(c.end, 620.5);
}

#[test]
fn cues_are_sorted_by_start_time_with_file_order_for_equal_starts() {
    let text = "WEBVTT\n\n00:02.000 --> 00:03.000\nc\n\n00:01.000 --> 00:02.000\nb1\n\n00:01.000 --> 00:05.000\nb2\n\n00:00.000 --> 00:01.000\na\n";
    assert_eq!(cues(text), ["|0|1|a", "|1|2|b1", "|1|5|b2", "|2|3|c"]);
}

#[test]
fn settings() {
    let c = first(&file(
        "00:00.000 --> 00:01.000 line:3 position:10% size:80% align:end vertical:rl",
    ));
    assert_eq!(c.line, Line::Number(3.0));
    assert!(c.snap_to_lines);
    assert_eq!(c.position, Some(10.0));
    assert_eq!(c.size, 80.0);
    assert_eq!(c.align, Align::End);
    assert_eq!(c.vertical, Vertical::Rl);
    let line = |s: &str| {
        let c = first(&file(&format!("00:00.000 --> 00:01.000 {s}")));
        (c.line, c.snap_to_lines)
    };
    assert_eq!(line("line:-2"), (Line::Number(-2.0), true));
    assert_eq!(line("line:50%"), (Line::Number(50.0), false));
    assert_eq!(line("line:2.5"), (Line::Number(2.5), true));
    assert_eq!(line("line:150%"), (Line::Auto, true));
    assert_eq!(line("line:3,middle"), (Line::Auto, true));
    assert_eq!(line("line:3,center"), (Line::Auto, true));
    assert_eq!(line("line:x"), (Line::Auto, true));
    assert_eq!(line("line:3 line:50%"), (Line::Number(50.0), false));
    assert_eq!(line("line:50% line:3"), (Line::Number(3.0), true));
    let pos = |s: &str| first(&file(&format!("00:00.000 --> 00:01.000 {s}"))).position;
    assert_eq!(pos("position:10"), None);
    assert_eq!(pos("position:101%"), None);
    assert_eq!(pos("position:10%,line-left"), None);
    assert_eq!(pos("position:0%"), Some(0.0));
    let size = |s: &str| first(&file(&format!("00:00.000 --> 00:01.000 {s}"))).size;
    assert_eq!(size("size:150%"), 100.0);
    assert_eq!(size("size:80"), 100.0);
    let align = |s: &str| first(&file(&format!("00:00.000 --> 00:01.000 {s}"))).align;
    assert_eq!(align("align:middle"), Align::Center);
    assert_eq!(align("align:left"), Align::Left);
    assert_eq!(align("align:bogus"), Align::Center);
    let vertical = |s: &str| first(&file(&format!("00:00.000 --> 00:01.000 {s}"))).vertical;
    assert_eq!(vertical("vertical:lr"), Vertical::Lr);
    assert_eq!(vertical("vertical:tb"), Vertical::Horizontal);
    // Unknown settings, settings without a colon, `region`.
    let c = first(&file(
        "00:00.000 --> 00:01.000 foo:bar baz region:fred :x y: size:50%",
    ));
    assert_eq!(c.size, 50.0);
}

/// The HTML that the DOM construction makes of `nodes` (`text_tracks.rs`),
/// as `innerHTML` writes it, except the processing instruction.
fn write_html(nodes: &[CueNode], out: &mut String) {
    for node in nodes {
        match node {
            CueNode::Text(t) => out.push_str(t),
            CueNode::Timestamp(s) => {
                let _ = write!(out, "<?timestamp {}?>", format_timestamp(*s));
            }
            CueNode::Element {
                tag,
                classes,
                annotation,
                children,
            } => {
                let name = match tag {
                    Tag::C | Tag::V | Tag::Lang => "span",
                    Tag::I => "i",
                    Tag::B => "b",
                    Tag::U => "u",
                    Tag::Ruby => "ruby",
                    Tag::Rt => "rt",
                };
                let _ = write!(out, "<{name}");
                match (tag, annotation) {
                    (Tag::V, Some(a)) => {
                        let _ = write!(out, " title=\"{a}\"");
                    }
                    (Tag::Lang, Some(a)) => {
                        let _ = write!(out, " lang=\"{a}\"");
                    }
                    _ => {}
                }
                if !classes.is_empty() {
                    let _ = write!(out, " class=\"{}\"", classes.join(" "));
                }
                out.push('>');
                write_html(children, out);
                let _ = write!(out, "</{name}>");
            }
        }
    }
}

fn html(text: &str) -> String {
    let mut out = String::new();
    write_html(&parse_cue_text(text), &mut out);
    out
}

#[test]
fn cue_text_tags() {
    assert_eq!(
        html("<b>bold</b> <i>it</i> <u>un</u> plain"),
        "<b>bold</b> <i>it</i> <u>un</u> plain"
    );
    assert_eq!(
        html("<c.red.big>colored</c> <c>noclass</c>"),
        "<span class=\"red big\">colored</span> <span>noclass</span>"
    );
    assert_eq!(
        html("<v Bob>hello</v> <v.loud Alice>hi"),
        "<span title=\"Bob\">hello</span> <span title=\"Alice\" class=\"loud\">hi</span>"
    );
    assert_eq!(
        html("<lang en-GB>colour</lang>"),
        "<span lang=\"en-GB\">colour</span>"
    );
    assert_eq!(
        html("<ruby>base<rt>text</rt></ruby>"),
        "<ruby>base<rt>text</rt></ruby>"
    );
    assert_eq!(
        html("one <00:01.000>two <00:02.000>three"),
        "one <?timestamp 00:00:01.000?>two <?timestamp 00:00:02.000?>three"
    );
    assert_eq!(html("<b>never closed"), "<b>never closed</b>");
    assert_eq!(html("<foo>x</foo> <span>y</span>"), "x y");
    assert_eq!(html("<b><i>a</b></i>"), "<b><i>a</i></b>");
    assert_eq!(html("1 < 2 > 0"), "1  0");
    assert_eq!(html("<00:01.000x>t"), "t");
}

#[test]
fn cue_text_entities() {
    assert_eq!(
        html("&amp; &lt; &gt; &nbsp; &lrm; &rlm; &copy; &#65; &#x42;"),
        "& < > \u{a0} \u{200e} \u{200f} \u{a9} A B"
    );
    assert_eq!(html("a & b &unknown; &amp"), "a & b &unknown; &");
    assert_eq!(
        html("&#0; &#xD800; &#x110000;"),
        "\u{fffd} \u{fffd} \u{fffd}"
    );
    assert_eq!(
        html("&eacute;&Agrave;&yuml;&times;"),
        "\u{e9}\u{c0}\u{ff}\u{d7}"
    );
}

fn depth(nodes: &[CueNode]) -> usize {
    nodes
        .iter()
        .map(|n| match n {
            CueNode::Element { children, .. } => 1 + depth(children),
            _ => 0,
        })
        .max()
        .unwrap_or(0)
}

#[test]
fn a_cue_text_has_a_bounded_nesting() {
    let text = "<b>".repeat(10_000);
    assert_eq!(depth(&parse_cue_text(&text)), MAX_NESTING);
}

#[test]
fn a_file_of_only_arrow_lines_makes_no_cue() {
    let text = format!("WEBVTT\n\n{}", "-->\n".repeat(100_000));
    assert_eq!(parse(&text).unwrap().cues.len(), 0);
    let text = format!("WEBVTT\n\n{}", "--> --> -->\n\n".repeat(10_000));
    assert_eq!(parse(&text).unwrap().cues.len(), 0);
}

#[test]
fn a_huge_timestamp_is_no_panic() {
    let digits = "9".repeat(10_000);
    let text = format!("WEBVTT\n\n{digits}:00:00.000 --> 00:01.000\nx\n");
    assert_eq!(
        parse(&text).unwrap().cues.len(),
        0,
        "an infinite time is a bad timing"
    );
    let text = format!("WEBVTT\n\n{}:00:00.000 --> 00:01.000\nx\n", "9".repeat(20));
    assert_eq!(parse(&text).unwrap().cues.len(), 1);
    assert_eq!(format_timestamp(f64::MAX), format_timestamp(f64::MAX));
}

#[test]
fn a_file_without_line_ends_and_a_long_line() {
    let text = format!("WEBVTT {}", "x".repeat(MAX_FILE_BYTES - 7));
    assert_eq!(parse(&text).unwrap().cues.len(), 0);
    let text = format!(
        "WEBVTT\n\n00:00.000 --> 00:01.000 {}",
        "a:b ".repeat(1_000_000)
    );
    assert_eq!(parse(&text).unwrap().cues.len(), 1);
}

#[test]
fn the_limits() {
    // More cues than the limit: the first ones stay, the others are counted.
    let mut text = String::from("WEBVTT\n\n");
    for i in 0..MAX_CUES + 5 {
        let _ = write!(text, "{}\n00:00.000 --> 00:01.000\nx\n\n", i % 7);
    }
    let parsed = parse(&text).unwrap();
    assert_eq!((parsed.cues.len(), parsed.dropped), (MAX_CUES, 5));
    // A cue text is cut at 64 KiB, on a character boundary.
    let long = "é".repeat(MAX_CUE_TEXT);
    let c = first(&format!("WEBVTT\n\n00:00.000 --> 00:01.000\n{long}\n"));
    assert_eq!(c.text.len(), MAX_CUE_TEXT);
    // Short lines past the cap add no line ends either.
    let lines = "a\n".repeat(MAX_CUE_TEXT * 2);
    let c = first(&format!("WEBVTT\n\n00:00.000 --> 00:01.000\n{lines}"));
    assert!(c.text.len() <= MAX_CUE_TEXT, "{}", c.text.len());
    // A file over 4 MiB is refused.
    assert_eq!(
        parse_bytes(&vec![b'x'; MAX_FILE_BYTES + 1]),
        Err(ParseError::TooLarge)
    );
}

/// The cost of a parse of a file of the largest size, for cues of a typical
/// shape and for the smallest cues. `--nocapture` prints it; measure with
/// `--release` (the `dev` profile builds the workspace's crates at
/// `opt-level = 1`): 18 ms and 21 ms in release (M15 step 4a).
#[test]
fn the_parse_of_the_largest_file_takes_bounded_time() {
    let typical = |i: usize| {
        format!(
            "{i}\n00:00:{:02}.000 --> 00:00:{:02}.500 line:{}% align:start\n<b>cue {i}</b> text &amp; more\n\n",
            i % 60,
            i % 60,
            i % 100
        )
    };
    let tiny = |_: usize| "00:00.000 --> 00:00.001\nx\n\n".to_owned();
    let mut worst = std::time::Duration::ZERO;
    for (name, shape) in [
        ("typical", &typical as &dyn Fn(usize) -> String),
        ("tiny", &tiny),
    ] {
        let mut text = String::from("WEBVTT\n\n");
        let mut i = 0;
        while text.len() < MAX_FILE_BYTES - 200 {
            text.push_str(&shape(i));
            i += 1;
        }
        let started = std::time::Instant::now();
        let parsed = parse(&text).unwrap();
        let elapsed = started.elapsed();
        eprintln!(
            "{} MiB of {name} cues: {} cues, {} dropped, {elapsed:?}",
            MAX_FILE_BYTES >> 20,
            parsed.cues.len(),
            parsed.dropped
        );
        worst = worst.max(elapsed);
    }
    assert!(worst.as_secs() < 5, "{worst:?}");
}
