//! The crates whose tables a page fills use the tables of `swb-hash`, and not
//! those of the standard library with its slower hash (ADR 0083). The tests of
//! these crates outside `src/` may use either.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

/// The crates that follow the rule.
const CRATES: [&str; 12] = [
    "css",
    "dom",
    "engine",
    "js",
    "js-regexp",
    "js-syntax",
    "js-text",
    "layout",
    "paint",
    "style",
    "text",
    "web",
];

fn rust_files(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

/// The names of the standard library that `text` uses against the rule: after
/// `collections::` or `std::hash::`, one name, a list up to `;`, or all.
fn found(text: &str) -> Option<&str> {
    ["collections::", "std::hash::"]
        .iter()
        .flat_map(|module| text.split(module).skip(1))
        .filter_map(|rest| {
            let end = if rest.starts_with(['{', 'h', '*']) {
                rest.find(';')
            } else {
                rest.find(|c: char| !c.is_alphanumeric())
            };
            rest.get(..end?)
        })
        .find(|names| {
            ["HashMap", "HashSet", "DefaultHasher", "*"]
                .iter()
                .any(|name| names.contains(name))
        })
}

#[test]
fn the_tables_of_pages_have_the_keyed_hash() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for name in CRATES {
        rust_files(&crates.join(name).join("src"), &mut files);
    }
    assert!(files.len() > 500, "{} files", files.len());
    let wrong: Vec<String> = files
        .iter()
        .filter_map(|path| {
            let text = std::fs::read_to_string(path).unwrap();
            found(&text).map(|names| format!("{}: {names}", path.display()))
        })
        .collect();
    assert!(wrong.is_empty(), "use `swb_hash`: {wrong:#?}");
}

#[test]
fn the_search_finds_each_form() {
    for text in [
        "use std::collections::HashMap;",
        "use std::collections::{BTreeMap, HashSet};",
        "use std::collections::{\n    BTreeMap,\n    HashMap,\n};",
        "let a: std::collections::HashSet<u32> = f();",
        "use std::collections::hash_map::{DefaultHasher, Entry};",
        "use std::hash::{DefaultHasher, Hash};",
        "use std::{collections::HashMap, fmt};",
        "use std::collections;\nlet a = collections::HashMap::new();",
        "use std::collections::*;",
    ] {
        assert!(found(text).is_some(), "{text}");
    }
    for text in [
        "use std::collections::hash_map::Entry;",
        "use std::collections::VecDeque; use swb_hash::HashMap;",
        "use std::hash::{Hash, Hasher};",
    ] {
        assert_eq!(found(text), None, "{text}");
    }
}
