//! The helpers of the guard tests of the exit tests (`m16_exit.rs`,
//! `m17_exit.rs`, `m18_exit.rs`): each map of tests and files is checked
//! against the sources. `swb-automation` includes this file with `#[path]`
//! (`crates/automation/tests/common/mod.rs`); it needs `crate::common::repo_root`.

use serde_json::Value;

use crate::common::repo_root;

/// The text of the file `path` (relative to the repository root).
pub(crate) fn read(path: &str) -> String {
    std::fs::read_to_string(repo_root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// Whether `source` defines the function `name` (Rust `fn NAME(` or Python `def NAME(`),
/// after its indent and the qualifiers `pub`, `pub(crate)`, `pub(super)`, `async`, `const`
/// and `unsafe`; the name in a comment or a string does not count. For a Rust function,
/// `ignored` says whether the attributes and comments right above it must have `#[ignore]`
/// (the ignored test) or not (a test that runs); both need `#[test]`. A test that lost its
/// attribute would leave its map pointing at nothing that runs.
pub(crate) fn defines(file: &str, source: &str, name: &str, ignored: bool) -> bool {
    let python = std::path::Path::new(file)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("py"));
    let lines: Vec<&str> = source.lines().collect();
    lines.iter().enumerate().any(|(i, line)| {
        heads(line, name, python) && (python || runs_as_test(&lines[..i], ignored))
    })
}

/// Whether the attributes and comments at the end of `above` mark a function as `#[test]`
/// with (`ignored`) or without `#[ignore]`.
fn runs_as_test(above: &[&str], ignored: bool) -> bool {
    let marks: Vec<&str> = above
        .iter()
        .rev()
        .map(|l| l.trim())
        .take_while(|l| l.starts_with("#[") || l.starts_with("//"))
        .collect();
    marks.iter().any(|l| l.starts_with("#[test]"))
        && marks.iter().any(|l| l.starts_with("#[ignore")) == ignored
}

/// Whether `line` starts the definition of `name` (`fn NAME(`, or `def NAME(` in Python).
fn heads(line: &str, name: &str, python: bool) -> bool {
    const QUALIFIERS: [&str; 6] = [
        "pub(crate) ",
        "pub(super) ",
        "pub ",
        "async ",
        "const ",
        "unsafe ",
    ];
    let head = if python {
        format!("def {name}(")
    } else {
        format!("fn {name}(")
    };
    let mut rest = line.trim_start();
    while let Some(stripped) = QUALIFIERS.iter().find_map(|q| rest.strip_prefix(q)) {
        rest = stripped;
    }
    rest.starts_with(&head)
}

/// The names of the cases of a probe file (`{"cases": [{"name": ...}]}`).
pub(crate) fn probe_cases(path: &str) -> Vec<String> {
    let parsed: Value = serde_json::from_str(&read(path)).expect("a probe file is JSON");
    parsed["cases"]
        .as_array()
        .expect("a probe file has a list of cases")
        .iter()
        .map(|c| c["name"].as_str().expect("a case has a name").to_owned())
        .collect()
}

/// The names of the functions of a Python file of hostile cases that start with `prefix`
/// (sorted), with the number of `@case(` decorators.
pub(crate) fn hostile_functions(path: &str, prefix: &str) -> (Vec<String>, usize) {
    let source = read(path);
    let mut names: Vec<String> = source
        .lines()
        .filter_map(|l| l.strip_prefix("def "))
        .filter_map(|l| l.split('(').next())
        .filter(|n| n.starts_with(prefix))
        .map(str::to_owned)
        .collect();
    names.sort_unstable();
    (names, source.matches("\n@case(").count())
}
