//! `swb-js test262`: the test262 runner (ADR 0026 section 13).
//!
//! It reads the frontmatter of each test (INTERPRETING.md of test262),
//! skips the tests that need more than the engine supports, runs the others
//! in strict and sloppy mode with the harness files `sta.js` and
//! `assert.js` and the `includes` of the test (the files of
//! [`run::HARNESS_INCLUDES`], loaded after those two in the test's order),
//! and sums the results per group (the first four components
//! of a test's directory, for example
//! `test/language/expressions/addition`). Each test gets a fresh runtime
//! on a thread with an 8 MiB stack. A scores file records the pass count
//! per group; a run fails if a count goes down.
//!
//! `--parse-only` runs only the front end ([`parse`]): over
//! `test/language/`, `test/built-ins/` and `test/annexB/`, with its own
//! scores file.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use swb_hash::HashMap;

use crate::shell::STACK_SIZE;

const HELP: &str = "\
swb-js test262: run test262 tests (just test262)

Usage: swb-js test262 [OPTIONS] [PATH...]

  PATH               run only the tests under these paths (relative to the
                     test262 directory, e.g. test/language/statements/if);
                     without PATH: the directories of the subset file
  --dir DIR          the test262 directory (default: $TEST262_DIR or out/test262)
  --all              run all of test/language/ (to choose the subset)
  --parse-only       run only the parser, the early errors and the scope
                     analysis, over test/language, test/built-ins and
                     test/annexB (scores: crates/js/test262/parse-scores.json)
  --config FILE      the subset file (default: crates/js/test262/subset.txt)
  --scores FILE      the scores file (default: crates/js/test262/scores.json)
  --update           write the pass counts of the subset's groups to the scores
                     file (needs a run of whole groups: no file or inner path)
  --stress           GC stress mode (slow; looks for rooting bugs)
  --eager            compile every function with its script (ADR 0054)
  --jobs N           threads (default: the number of CPUs)
  --time-limit MS    per run (default 10000; 300000 with --stress, where
                     the collections make loops of a million calls slow)
  --heap-limit MIB   per run (default 256)
  --report FILE      write one line per test and mode (TSV) to FILE
  --top N            show the N most common failure messages (default 10)
  --help             this text

Exit code 1 if a pass count is below the scores file, a test panicked, no
test was found or the scores file is corrupt; 64 if --update cannot apply.
";

/// The subset file compiled in (the default of `--config`).
const DEFAULT_CONFIG: &str = include_str!("../../test262/subset.txt");
/// The scores file in the repository (the default of `--scores`).
const DEFAULT_SCORES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/test262/scores.json");
/// The scores file of the parse-only mode.
const DEFAULT_PARSE_SCORES: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/test262/parse-scores.json");

mod meta;
mod parse;
mod report;
mod run;

use meta::{Meta, Subset, parse_meta, parse_subset};
use report::{read_scores, summarise};
use run::{Limits, Status, collect_tests, group_of, run_mode, run_test};

/// The command line of the runner.
struct Args {
    dir: PathBuf,
    all: bool,
    parse_only: bool,
    config: Option<String>,
    scores: String,
    update: bool,
    jobs: usize,
    limits: Limits,
    report: Option<String>,
    top: usize,
    paths: Vec<String>,
}

fn parse_args(args: &[String]) -> Result<Option<Args>, String> {
    let mut parsed = Args {
        dir: PathBuf::from(std::env::var("TEST262_DIR").unwrap_or_else(|_| "out/test262".into())),
        all: false,
        parse_only: false,
        config: None,
        scores: DEFAULT_SCORES.to_owned(),
        update: false,
        jobs: std::thread::available_parallelism().map_or(4, usize::from),
        limits: Limits {
            time: Duration::from_millis(10_000),
            heap: 256 << 20,
            stress: false,
            eager: false,
        },
        report: None,
        top: 10,
        paths: Vec::new(),
    };
    let mut scores_given = false;
    let mut time_given = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let mut value = |name: &str| iter.next().cloned().ok_or(format!("{name} needs a value"));
        let number = |text: String, name: &str| {
            text.parse::<u64>()
                .map_err(|_| format!("{name} needs a number"))
        };
        match arg.as_str() {
            "--help" | "-h" => return Ok(None),
            "--dir" => parsed.dir = PathBuf::from(value(arg)?),
            "--all" => parsed.all = true,
            "--parse-only" => parsed.parse_only = true,
            "--config" => parsed.config = Some(value(arg)?),
            "--scores" => {
                parsed.scores = value(arg)?;
                scores_given = true;
            }
            "--update" => parsed.update = true,
            "--stress" => parsed.limits.stress = true,
            "--eager" => parsed.limits.eager = true,
            "--jobs" => parsed.jobs = number(value(arg)?, arg)?.max(1) as usize,
            "--time-limit" => {
                parsed.limits.time = Duration::from_millis(number(value(arg)?, arg)?);
                time_given = true;
            }
            "--heap-limit" => parsed.limits.heap = (number(value(arg)?, arg)? as usize) << 20,
            "--report" => parsed.report = Some(value(arg)?),
            "--top" => parsed.top = number(value(arg)?, arg)? as usize,
            other if other.starts_with('-') => return Err(format!("unknown option {other}")),
            path => parsed.paths.push(path.trim_end_matches('/').to_owned()),
        }
    }
    if parsed.limits.stress && !time_given {
        parsed.limits.time *= 30;
    }
    if parsed.parse_only && !scores_given {
        DEFAULT_PARSE_SCORES.clone_into(&mut parsed.scores);
    }
    Ok(Some(parsed))
}

/// One test's outcome for the report.
struct Done {
    path: String,
    modes: Vec<(&'static str, Status)>,
}

/// Runs the subcommand. Returns the exit code.
pub(crate) fn main(args: &[String]) -> u8 {
    let args = match parse_args(args) {
        Ok(Some(args)) => args,
        Ok(None) => {
            print!("{HELP}");
            return 0;
        }
        Err(message) => {
            eprintln!("swb-js test262: {message}\n\n{HELP}");
            return 64;
        }
    };
    let config = match &args.config {
        Some(path) => match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) => {
                eprintln!("swb-js test262: cannot read {path}: {error}");
                return 66;
            }
        },
        None => DEFAULT_CONFIG.to_owned(),
    };
    let mut subset = parse_subset(&config);
    if args.parse_only {
        return parse_only_main(&args, &mut subset);
    }
    let Some(harness) = Harness::load(&args.dir) else {
        eprintln!(
            "swb-js test262: no harness in {} (set TEST262_DIR, or run `just test262`)",
            args.dir.display()
        );
        return 66;
    };
    if let Some(error) = check_harness(&harness.base, args.limits) {
        eprintln!("swb-js test262: the harness files do not run: {error}");
        return 1;
    }
    let roots: Vec<String> = if !args.paths.is_empty() {
        args.paths.clone()
    } else if args.all {
        vec!["test/language".to_owned()]
    } else {
        subset.dirs.clone()
    };
    let mut tests = Vec::new();
    for root in &roots {
        collect_tests(&args.dir, root, &mut tests);
    }
    tests.sort();
    tests.dedup();
    let whole_subset = args.paths.is_empty() && !args.all;
    if whole_subset {
        // A `dir` line names one group, not the groups below it, or a part
        // of a group.
        tests.retain(|test| subset.selects(test));
    }
    if tests.is_empty() {
        eprintln!(
            "swb-js test262: no tests found under {} in {}",
            roots.join(", "),
            args.dir.display()
        );
        return 1;
    }
    let scores = match read_scores(&args.scores) {
        Ok(scores) => scores,
        Err(message) => {
            eprintln!("swb-js test262: {message}");
            return 1;
        }
    };
    let done = run_all(&args, &subset, &harness, &tests);
    // A run of the subset covers its groups, also those of which only the
    // selected part ran (their scores count that part).
    let covered = if whole_subset { subset.groups() } else { roots };
    summarise(&args, &subset, &covered, &scores, &done)
}

/// The parse-only mode: its roots, skip list and scores file; `--update`
/// writes the counts of all groups that ran.
fn parse_only_main(args: &Args, subset: &mut Subset) -> u8 {
    subset.features = parse::parse_skip_list(parse::DEFAULT_SKIP);
    let roots: Vec<String> = if args.paths.is_empty() {
        parse::ROOTS.iter().map(|&root| root.to_owned()).collect()
    } else {
        args.paths.clone()
    };
    let mut tests = Vec::new();
    for root in &roots {
        collect_tests(&args.dir, root, &mut tests);
    }
    tests.sort();
    tests.dedup();
    if tests.is_empty() {
        eprintln!(
            "swb-js test262: no tests found under {} in {}",
            roots.join(", "),
            args.dir.display()
        );
        return 1;
    }
    subset.dirs = tests.iter().map(|test| group_of(test)).collect();
    subset.dirs.sort();
    subset.dirs.dedup();
    let scores = match read_scores(&args.scores) {
        Ok(scores) => scores,
        Err(message) => {
            eprintln!("swb-js test262: {message}");
            return 1;
        }
    };
    let done = run_all(args, subset, &Harness::empty(), &tests);
    summarise(args, subset, &roots, &scores, &done)
}

/// The harness files of a run: `sta.js` and `assert.js` for every test
/// (in this order of dependency: `sta.js` first), then the `includes` of
/// a test in its order. The contents of the included files are read once.
struct Harness {
    dir: PathBuf,
    base: String,
    included: Mutex<HashMap<String, Arc<String>>>,
}

impl Harness {
    /// No harness files (the parse-only mode does not run code).
    fn empty() -> Harness {
        Harness {
            dir: PathBuf::new(),
            base: String::new(),
            included: Mutex::new(HashMap::default()),
        }
    }

    fn load(dir: &Path) -> Option<Harness> {
        let sta = std::fs::read_to_string(dir.join("harness/sta.js")).ok()?;
        let assert = std::fs::read_to_string(dir.join("harness/assert.js")).ok()?;
        Some(Harness {
            dir: dir.to_owned(),
            base: format!("{sta}\n{assert}"),
            included: Mutex::new(HashMap::default()),
        })
    }

    /// The text of an included harness file (cached).
    fn file(&self, name: &str) -> Result<Arc<String>, String> {
        let mut cache = self
            .included
            .lock()
            .map_err(|_| "the harness cache is poisoned".to_owned())?;
        if let Some(text) = cache.get(name) {
            return Ok(Arc::clone(text));
        }
        let path = self.dir.join("harness").join(name);
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let text = Arc::new(text);
        cache.insert(name.to_owned(), Arc::clone(&text));
        Ok(text)
    }

    /// The harness text of a test: the base files, then the includes that
    /// the base does not have, once each, in the order of the test.
    fn text_for(&self, includes: &[String]) -> Result<String, String> {
        let mut text = self.base.clone();
        let mut seen: Vec<&str> = Vec::new();
        for name in includes {
            if matches!(name.as_str(), "assert.js" | "sta.js") || seen.contains(&name.as_str()) {
                continue;
            }
            seen.push(name);
            text.push('\n');
            text.push_str(&self.file(name)?);
        }
        Ok(text)
    }
}

/// Runs the harness files alone; the error if they fail.
fn check_harness(harness: &str, limits: Limits) -> Option<String> {
    let meta = Meta::default();
    match run_mode(harness, &meta, ("", None), false, limits) {
        Status::Pass => None,
        other => Some(format!("{other:?}")),
    }
}

/// Reads a test file. A file that cannot be read is a failed test with the
/// I/O message, not an empty source (which would pass).
fn read_test(dir: &Path, path: &str) -> Result<String, String> {
    std::fs::read(dir.join(path))
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(|error| format!("cannot read {path}: {error}"))
}

/// Reads and runs one test file.
fn run_file(
    args: &Args,
    subset: &Subset,
    harness: &Harness,
    path: &str,
) -> Vec<(&'static str, Status)> {
    match read_test(&args.dir, path) {
        Ok(source) if args.parse_only => {
            let meta = parse_meta(&source);
            parse::run_test(&meta, &source, &subset.features)
        }
        Ok(source) => {
            let meta = parse_meta(&source);
            let mut includes = meta.includes.clone();
            if meta.flags.iter().any(|flag| flag == "async") {
                includes.insert(0, run::ASYNC_HARNESS.to_owned());
            }
            let text = match harness.text_for(&includes) {
                Ok(text) => text,
                // A file the plan accepts but that is missing: the test
                // fails (the plan skips the others).
                Err(message) => return vec![("-", Status::Fail(message))],
            };
            let file = run::TestFile {
                dir: &args.dir,
                path,
            };
            run_test(
                &text,
                &meta,
                &source,
                &subset.features,
                args.limits,
                Some(file),
            )
        }
        Err(message) => vec![("-", Status::Fail(message))],
    }
}

/// Runs the tests on worker threads (8 MiB stacks).
fn run_all(args: &Args, subset: &Subset, harness: &Harness, tests: &[String]) -> Vec<Done> {
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<Done>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..args.jobs {
            let worker = || {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(path) = tests.get(index) else {
                        return;
                    };
                    let modes = run_file(args, subset, harness, path);
                    if let Ok(mut done) = done.lock() {
                        done.push(Done {
                            path: path.clone(),
                            modes,
                        });
                    }
                }
            };
            let spawned = std::thread::Builder::new()
                .stack_size(STACK_SIZE)
                .spawn_scoped(scope, worker);
            if let Err(error) = spawned {
                eprintln!("swb-js test262: cannot start a thread: {error}");
            }
        }
    });
    let mut done = done.into_inner().unwrap_or_default();
    done.sort_by(|a, b| a.path.cmp(&b.path));
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn unreadable_test_files_fail() {
        let error = read_test(Path::new("/nonexistent-dir"), "test/a.js").expect_err("missing");
        assert!(error.starts_with("cannot read test/a.js: "), "{error}");
    }
}
