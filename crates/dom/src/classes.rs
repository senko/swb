//! The classes of an element: the tokens of its `class` attribute
//! (<https://html.spec.whatwg.org/multipage/dom.html#classes>), and the test
//! for one of them.
//!
//! The test runs for most of the class selectors that the cascade tries, and
//! the answer is "no" for many of them. Each element keeps 64 bits for it
//! ([`name_bits`]: two bits per class, without ASCII case, so that they serve
//! quirks mode too). They change with the attribute, in the functions of
//! [`ElementData`] that change attributes. An element without the bits of a name does
//! not have the class; else the attribute is read.

use html5ever::local_name;
use html5ever::ns;

use crate::tree::{Attribute, ElementData};

/// The bits of the class `name`: the same for names that differ in ASCII case
/// only. They come from the length and the first and last eight bytes, so the
/// cost does not depend on the length. Names that a page makes equal there
/// cost the read of the attribute, as all names did before.
#[inline]
fn name_bits(name: &[u8]) -> u64 {
    /// Sets the bit that ASCII case changes in letters.
    const LOWER: u64 = 0x2020_2020_2020_2020;
    let (head, tail) =
        if let (Some(head), Some(tail)) = (name.first_chunk::<8>(), name.last_chunk::<8>()) {
            (u64::from_le_bytes(*head), u64::from_le_bytes(*tail))
        } else if let (Some(head), Some(tail)) = (name.first_chunk::<4>(), name.last_chunk::<4>()) {
            (
                u64::from(u32::from_le_bytes(*head)),
                u64::from(u32::from_le_bytes(*tail)),
            )
        } else {
            // Up to three bytes: the first, the middle and the last one are all.
            let at = |i: usize| name.get(i).copied().map_or(0, u64::from);
            let last = name.len().saturating_sub(1);
            (at(0) | at(name.len() / 2) << 8 | at(last) << 16, 0)
        };
    let mixed = (head | LOWER).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (tail | LOWER)
            .wrapping_add(name.len() as u64)
            .wrapping_mul(0xc2b2_ae3d_27d4_eb4f)
            .rotate_left(32);
    let mixed = mixed.wrapping_mul(0xff51_afd7_ed55_8ccd);
    1 << (mixed >> 58) | 1 << (mixed >> 52 & 63)
}

/// True for the whitespace that separates classes ([`crate::is_html_whitespace`]).
#[inline]
fn is_space(byte: u8) -> bool {
    // The first comparison answers for nearly all bytes.
    byte <= b' ' && matches!(byte, b' ' | b'\t' | b'\n' | b'\x0C' | b'\r')
}

/// The end of the token of `text` that `from` is in: the index of the next
/// whitespace, or the length.
#[inline]
fn token_end(text: &[u8], from: usize) -> usize {
    let mut at = from;
    while let Some(word) = text.get(at..).and_then(<[u8]>::first_chunk) {
        // A byte below 0x21 has its high bit here (the whitespace, and control
        // characters, which the loop below tells apart). A borrow can only set
        // the bit of a later byte, and the first one counts.
        let word = u64::from_le_bytes(*word);
        let found = word.wrapping_sub(0x2121_2121_2121_2121) & !word & 0x8080_8080_8080_8080;
        if found == 0 {
            at += 8;
            continue;
        }
        at += (found.trailing_zeros() / 8) as usize;
        if is_space(text[at]) {
            return at;
        }
        at += 1;
    }
    while at < text.len() && !is_space(text[at]) {
        at += 1;
    }
    at
}

/// True if `same` holds for a token of `text` and for `name`; it compares
/// strings of one length. A token is compared where it starts, so a match does
/// not look for its end first.
#[inline]
fn has_token(text: &str, name: &str, same: impl Fn(&[u8], &[u8]) -> bool) -> bool {
    let (text, name) = (text.as_bytes(), name.as_bytes());
    let mut at = 0;
    loop {
        while text.get(at).is_some_and(|&b| is_space(b)) {
            at += 1;
        }
        let Some((head, tail)) = text.get(at..).and_then(|t| t.split_at_checked(name.len())) else {
            // What is left is shorter than the name.
            return false;
        };
        if tail.first().is_none_or(|&b| is_space(b)) && same(head, name) {
            // No token is empty or has whitespace, as a selector can name it
            // with an escape.
            return !name.is_empty() && token_end(name, 0) == name.len();
        }
        at = token_end(text, at);
    }
}

/// The tokens of a `class` attribute, in order.
#[derive(Clone, Debug)]
struct Tokens<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Iterator for Tokens<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let bytes = self.text.as_bytes();
        while bytes.get(self.at).is_some_and(|&b| is_space(b)) {
            self.at += 1;
        }
        let start = self.at;
        self.at = token_end(bytes, start);
        // (Whitespace is ASCII: both ends are character boundaries.)
        self.text.get(start..self.at).filter(|t| !t.is_empty())
    }
}

/// The bits of all classes of the attribute value `value`.
pub(crate) fn value_bits(value: &str) -> u64 {
    Tokens { text: value, at: 0 }.fold(0, |bits, token| bits | name_bits(token.as_bytes()))
}

/// True if `attribute` is the `class` attribute (without a namespace).
pub(crate) fn is_class(attribute: &Attribute) -> bool {
    attribute.name.local == local_name!("class") && attribute.name.ns == ns!()
}

impl ElementData {
    /// The value of the `class` attribute; empty without one.
    fn class_value(&self) -> &str {
        self.attributes()
            .iter()
            .find(|a| is_class(a))
            .map_or("", |a| a.value.as_str())
    }

    /// The tokens of the `class` attribute.
    pub fn classes(&self) -> impl Iterator<Item = &str> {
        Tokens {
            text: if self.class_bits() == 0 {
                ""
            } else {
                self.class_value()
            },
            at: 0,
        }
    }

    /// True if the `class` attribute contains `name` (case-sensitive).
    #[inline]
    pub fn has_class(&self, name: &str) -> bool {
        self.may_have_class(name) && has_token(self.class_value(), name, |a, b| a == b)
    }

    /// True if the `class` attribute contains `name`, with ASCII letters
    /// of any case (documents in quirks mode).
    #[inline]
    pub fn has_class_ignore_ascii_case(&self, name: &str) -> bool {
        self.may_have_class(name)
            && has_token(self.class_value(), name, <[u8]>::eq_ignore_ascii_case)
    }

    /// False only if the element does not have the class `name` in any case.
    #[inline]
    fn may_have_class(&self, name: &str) -> bool {
        let own = self.class_bits();
        own != 0 && {
            let bits = name_bits(name.as_bytes());
            own & bits == bits
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::{Document, NodeId};
    use crate::{LocalName, QualName};

    fn attribute(name: &str, value: &str) -> Attribute {
        Attribute {
            name: QualName::new(None, ns!(), LocalName::from(name)),
            value: value.to_owned(),
        }
    }

    fn element(class: &str) -> ElementData {
        let name = QualName::new(None, ns!(html), LocalName::from("p"));
        ElementData::new(name, vec![attribute("class", class)])
    }

    /// The tokens by the definition.
    fn split(text: &str) -> Vec<&str> {
        text.split(crate::is_html_whitespace)
            .filter(|t| !t.is_empty())
            .collect()
    }

    #[test]
    fn tokens_of_values() {
        for value in [
            "",
            " ",
            "a",
            " a  b ",
            "one\ttwo\nthree\x0Cfour\rfive",
            "a\u{b}b \u{1}x\u{1f}",
            "a-long-class-name another-long-class-name  x",
            "12345678 12345678",
            "1234567 123456789 \n12345678\n",
            "\u{e9}t\u{e9} \u{1F600}\u{a0}x \u{2003}y",
            "aaaaaaa\u{1}bbbbbbbbb \u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1} c",
        ] {
            let e = element(value);
            assert_eq!(e.classes().collect::<Vec<_>>(), split(value), "{value:?}");
            for token in split(value) {
                assert!(e.has_class(token), "{value:?} has {token:?}");
                assert!(e.has_class_ignore_ascii_case(&token.to_ascii_uppercase()));
            }
            assert!(!e.has_class(""));
            assert!(!e.has_class("12345"));
            assert!(!e.has_class("a b"));
        }
    }

    /// The search without the bits: names that are close to a token of a value,
    /// against the definition.
    #[test]
    fn search_of_tokens() {
        let values = [
            "",
            "a",
            " a",
            "a ",
            "ab a",
            "aa ab\ta",
            "abc abcd\nabcdefgh abcdefghi",
            "abcdefghi abcdefgh",
            "a\u{b}b a",
            "\u{e9}a \u{e9}",
        ];
        let names = "|a|b|ab|aa|abc|abcd| |a b|a | a|ab a|abcdefgh|abcdefghi|bcdefghi|\u{b}|\
                     a\u{b}b|\u{e9}|\u{e9}a|A|ABCD|ABCDEFGHI";
        for value in values {
            let e = element(value);
            for name in names.split('|') {
                let expected = split(value).contains(&name);
                let found = has_token(value, name, |a, b| a == b);
                assert_eq!(found, expected, "{name:?} in {value:?}");
                assert_eq!(e.has_class(name), expected);
                let expected = split(value).iter().any(|t| t.eq_ignore_ascii_case(name));
                let found = has_token(value, name, <[u8]>::eq_ignore_ascii_case);
                assert_eq!(found, expected, "{name:?} in {value:?} without case");
                assert_eq!(e.has_class_ignore_ascii_case(name), expected);
            }
        }
    }

    #[test]
    fn case_of_names() {
        let e = element("Main nav-Item-With-A-Long-Name [x]");
        assert!(e.has_class("Main") && !e.has_class("main"));
        assert!(e.has_class_ignore_ascii_case("mAIN"));
        assert!(!e.has_class("nav-item-with-a-long-name"));
        assert!(e.has_class_ignore_ascii_case("NAV-ITEM-WITH-A-LONG-NAME"));
        // `[` and `{` differ by the bit of the case, but are no letters.
        assert!(!e.has_class_ignore_ascii_case("{x}"));
    }

    /// The bits of `node` are those of its attribute now.
    fn assert_bits(doc: &Document, node: NodeId) {
        let e = doc.element(node).unwrap();
        assert_eq!(e.class_bits(), value_bits(e.attr("class").unwrap_or("")));
        assert_eq!(
            e.classes().collect::<Vec<_>>(),
            split(e.attr("class").unwrap_or(""))
        );
    }

    #[test]
    fn the_bits_follow_the_attribute() {
        let mut doc =
            crate::parse_html("<body class=one><p id=p class='a b'>x</p><body class=two>");
        let body = doc.body().unwrap();
        assert!(doc.element(body).unwrap().has_class("one"));
        assert_bits(&doc, body);
        let p = doc.element_by_id("p").unwrap();
        assert_bits(&doc, p);
        doc.set_attr(p, "class", "c d").unwrap();
        assert!(doc.element(p).unwrap().has_class("d"));
        assert!(!doc.element(p).unwrap().has_class("a"));
        assert_bits(&doc, p);
        let copy = doc.clone_node(p, NodeId::DOCUMENT, true).unwrap().root;
        assert!(doc.element(copy).unwrap().has_class("c"));
        assert!(doc.remove_attr(p, "class"));
        assert!(!doc.element(p).unwrap().has_class("c"));
        assert_bits(&doc, p);
        assert!(doc.element(copy).unwrap().has_class("c"));
        doc.set_attr(p, "class", "e").unwrap();
        doc.remove_attr(p, "id");
        doc.set_attr(p, "title", "f").unwrap();
        assert!(doc.element(p).unwrap().has_class("e"));
        assert_bits(&doc, p);
        // An attribute `class` in a namespace is not the class of the element.
        let other = QualName::new(None, ns!(svg), LocalName::from("class"));
        doc.set_attribute(p, &other, "g").unwrap();
        assert!(!doc.element(p).unwrap().has_class("g"));
        doc.remove_attribute(p, &other);
        assert_bits(&doc, p);
        // A second `body` tag adds the attributes that are missing.
        let doc = crate::parse_html("<body id=b><body class=two>");
        let body = doc.body().unwrap();
        assert!(doc.element(body).unwrap().has_class("two"));
        assert_bits(&doc, body);
    }
}
