//! The parse and the code generation of a script or a module before the runtime needs them (ADR
//! 0081): [`PreparedScript`] is plain data, so a host can make it on another thread and hand it to
//! [`Runtime::eval_prepared_at`](crate::Runtime::eval_prepared_at) or
//! [`Runtime::parse_prepared_module`](crate::Runtime::parse_prepared_module).
//!
//! The runtime compiles every script with the same two steps, on its own thread if it has no
//! prepared one: [`ParsedText::parse`] (the tree with all early errors) and [`ParsedText::compile`]
//! (the instructions). What is left for the runtime are the heap things: the atoms and the code
//! objects, in the same order. So the results are the same by construction, if the settings are
//! ([`PrepareSettings`]): the runtime compares them and compiles itself when they differ. It also
//! does that when a limit of the recursion stopped the prepared compile
//! ([`PreparedScript::fits`]).

use std::time::{Duration, Instant};

use swb_js_syntax::{ErrorKind, FunctionId, ParseError};
use swb_js_text::{RecursionBudget, Str16, String16};

use crate::compiler::{CResult, CompileError, CompileMode, Compiled, ParsedScript, compile_parsed};
use crate::error::ThrowKind;
use crate::runtime::Goal;
use crate::source_text::SourceText;
use crate::vm::REENTRY_WEIGHT;

/// The most bytes of trees that a runtime keeps for the first calls of functions
/// (`vm/kept_trees.rs`), and the largest tree that a prepared script brings along.
pub(crate) const MAX_KEPT_TREES: usize = 12 << 20;

/// What the compile of a script depends on besides its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrepareSettings {
    pub(crate) goal: Goal,
    /// Whether the runtime has module hooks (`import()` compiles).
    pub(crate) imports: bool,
    /// Whether functions can wait for their first call (ADR 0054).
    pub(crate) lazy: bool,
    /// The recursion budget at the start of the parse.
    pub(crate) budget: RecursionBudget,
}

impl PrepareSettings {
    /// The settings of a classic script that the event loop runs in a runtime with the default
    /// budget, stubs and module hooks: a page's.
    pub fn script() -> Self {
        let mut budget = RecursionBudget::DEFAULT;
        // `Runtime::eval_named_at` charges its own level first.
        let _ = budget.enter(REENTRY_WEIGHT);
        PrepareSettings {
            goal: Goal::Script,
            imports: true,
            lazy: true,
            budget,
        }
    }

    /// The settings of a module that the event loop parses in the runtime of a page.
    pub fn module() -> Self {
        PrepareSettings {
            goal: Goal::Module,
            budget: RecursionBudget::DEFAULT,
            ..PrepareSettings::script()
        }
    }

    fn mode(self) -> CompileMode {
        CompileMode {
            imports: self.imports,
            lazy: self.lazy,
        }
    }
}

/// A parsed script with its text.
pub(crate) struct ParsedText {
    settings: PrepareSettings,
    text: String16,
    parsed: ParsedScript,
    parse_time: Duration,
}

impl ParsedText {
    pub(crate) fn parse(text: String16, settings: PrepareSettings) -> Result<Self, ParseError> {
        let started = Instant::now();
        let mut budget = settings.budget;
        let script = match settings.goal {
            Goal::Script => swb_js_syntax::parse_script(text.as_str16(), &mut budget)?,
            Goal::Module => swb_js_syntax::parse_module(text.as_str16(), &mut budget)?,
        };
        let parse_time = started.elapsed();
        Ok(ParsedText {
            settings,
            parsed: ParsedScript::new(script, settings.lazy),
            text,
            parse_time,
        })
    }

    /// The bytes of the tree.
    pub(crate) fn tree_size(&self) -> usize {
        self.parsed.heap_size()
    }

    /// Makes the instructions of the functions that cannot wait.
    pub(crate) fn compile(self) -> ReadyScript {
        let ParsedText {
            settings,
            text,
            mut parsed,
            parse_time,
        } = self;
        let started = Instant::now();
        let compiled = compile_parsed(&parsed, text.as_str16(), settings.budget, settings.mode());
        let tree_size = parsed.heap_size();
        // A module needs its tree for its records.
        let module = settings.goal == Goal::Module;
        let top = parsed.script.top;
        // A tree loses less than half of its bytes.
        let mut kept_size = 0;
        if module || (settings.lazy && tree_size <= 2 * MAX_KEPT_TREES) {
            kept_size = parsed.script.trim();
        }
        let keep = module || (1..=MAX_KEPT_TREES).contains(&kept_size);
        ReadyScript {
            top,
            tree: keep.then_some(parsed),
            tree_size,
            kept_size: if keep { kept_size } else { 0 },
            wide: matches!(text.as_str16(), Str16::Wide(_)),
            text: SourceText::from_string(text),
            compiled,
            parse_time,
            compile_time: started.elapsed(),
        }
    }
}

/// A script with its instructions, for the runtime to finish.
#[derive(Debug)]
pub(crate) struct ReadyScript {
    pub(crate) text: SourceText,
    /// Whether the text has units of 256 or above.
    pub(crate) wide: bool,
    pub(crate) top: FunctionId,
    /// The tree, for the records of a module and for the first calls of functions. `None` for a
    /// script whose tree is too large to keep.
    pub(crate) tree: Option<ParsedScript>,
    /// The bytes of the tree during the compile.
    pub(crate) tree_size: usize,
    /// The bytes of `tree`.
    pub(crate) kept_size: usize,
    /// The error is one of the compiler: early errors come from the parse.
    pub(crate) compiled: CResult<Compiled>,
    pub(crate) parse_time: Duration,
    pub(crate) compile_time: Duration,
}

/// A script or a module that is parsed and compiled as far as that needs no runtime.
#[derive(Debug)]
pub struct PreparedScript {
    settings: PrepareSettings,
    pub(crate) result: Result<ReadyScript, ParseError>,
}

/// A host can send it between threads.
const _: fn() = || {
    fn is_send<T: Send + 'static>() {}
    is_send::<PreparedScript>();
};

impl PreparedScript {
    /// Parses and compiles `source`. The thread needs a stack for the recursion budget: 8 MiB or
    /// more ([`RecursionBudget::DEFAULT`]).
    pub fn new(source: &str, settings: PrepareSettings) -> PreparedScript {
        PreparedScript {
            settings,
            result: ParsedText::parse(String16::from(source), settings).map(ParsedText::compile),
        }
    }

    /// About how many bytes it holds.
    pub fn byte_size(&self) -> usize {
        let Ok(ready) = &self.result else {
            return size_of::<PreparedScript>();
        };
        size_of::<PreparedScript>()
            + ready.text.byte_size()
            + ready.kept_size
            + ready.compiled.as_ref().map_or(0, Compiled::heap_size)
    }

    /// Whether a runtime with `settings` can take it. Not if a limit ended it (a `RangeError`, for
    /// example of the recursion): the runtime then finds out itself.
    pub(crate) fn fits(&self, settings: PrepareSettings) -> bool {
        let limit = match &self.result {
            Err(error) => error.kind == ErrorKind::Range,
            Ok(ready) => match &ready.compiled {
                Err(CompileError::Script { kind, .. }) => *kind == ThrowKind::RangeError,
                Err(CompileError::Heap(_)) => true,
                Ok(_) => false,
            },
        };
        self.settings == settings && !limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{Runtime, RuntimeConfig};
    use crate::vm::kept_trees::{KeptTrees, TreeBudget};

    /// Runs `test` on a thread with the stack of a page.
    fn on_page_stack(test: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(test)
            .expect("a thread")
            .join()
            .expect("no panic");
    }

    fn runtime() -> Runtime {
        let mut rt = Runtime::new(RuntimeConfig::default()).expect("a runtime");
        // As with the module hooks of a page.
        rt.force_imports = true;
        rt
    }

    /// The value of the global `log` after `source` ran, with the result.
    fn run(source: &str, prepared: Option<PreparedScript>) -> String {
        let mut rt = runtime();
        let result = rt.eval_prepared_at(0, (source, prepared), "t.js", (7, 3), None);
        let result = result.map(|_| ());
        let log = rt.eval("String(globalThis.log)").expect("the log");
        format!("{result:?} {}", rt.display(log))
    }

    fn nested(depth: usize) -> String {
        format!("log = {}1{}", "[".repeat(depth), "]".repeat(depth))
    }

    #[test]
    fn a_prepared_script_gives_what_the_text_gives() {
        on_page_stack(|| {
            let long = nested(200_000);
            let cases = [
                "log = (() => { function f(a) { return () => a + 1; } return f(2)(); })()",
                "log = 1; null.x",
                "log = new Error('e').stack",
                "log = (function g() { return g.toString() + '\u{11f}'; })()",
                // Early errors of the parser and an error of the compiler.
                "log = 1;\n\n  let a; let a;",
                "log = ;",
                "\u{11f} = = 1",
                "log = 1; }",
                // The recursion limit.
                &long,
            ];
            for source in cases {
                let prepared = PreparedScript::new(source, PrepareSettings::script());
                let shown: String = source.chars().take(60).collect();
                assert_eq!(run(source, Some(prepared)), run(source, None), "{shown}");
            }
        });
    }

    #[test]
    fn the_runtime_takes_a_prepared_script_only_with_its_settings() {
        on_page_stack(|| {
            let other = |settings| Some(PreparedScript::new("log = 'prepared'", settings));
            // The text differs only to show which one runs.
            let prepared = run("log = 'text'", other(PrepareSettings::script()));
            assert_eq!(prepared, "Ok(()) prepared");
            for settings in [
                PrepareSettings::module(),
                PrepareSettings {
                    imports: false,
                    ..PrepareSettings::script()
                },
                PrepareSettings {
                    lazy: false,
                    ..PrepareSettings::script()
                },
                PrepareSettings {
                    budget: RecursionBudget::DEFAULT,
                    ..PrepareSettings::script()
                },
            ] {
                assert_eq!(run("log = 'text'", other(settings)), "Ok(()) text");
            }
        });
    }

    #[test]
    fn a_limit_of_the_recursion_is_found_again_by_the_runtime() {
        on_page_stack(|| {
            let settings = PrepareSettings::script();
            let deep = PreparedScript::new(&nested(200_000), settings);
            assert!(deep.result.is_err());
            assert!(!deep.fits(settings));
            let error = PreparedScript::new("log = ;", settings);
            assert!(error.result.is_err());
            assert!(error.fits(settings));
        });
    }

    #[test]
    fn a_prepared_module_gives_what_the_text_gives() {
        on_page_stack(|| {
            for source in [
                "export const a = 1; export default function () { return import.meta; }",
                "import { b } from './b.js'; export * from './c.js'; await b;",
                "export { missing };",
                "  return 1",
            ] {
                let parse = |prepared| {
                    let mut rt = runtime();
                    let module =
                        rt.parse_prepared_module(0, (source, prepared), "m.js", (0, 0), 5)?;
                    Ok::<_, crate::ScriptError>(format!("{:?}", rt.module_requests(module)))
                };
                let prepared = PreparedScript::new(source, PrepareSettings::module());
                let ready = format!("{:?}", parse(Some(prepared)));
                assert_eq!(ready, format!("{:?}", parse(None)), "{source}");
            }
        });
    }

    #[test]
    fn the_kept_trees_have_a_bound_and_an_end() {
        on_page_stack(|| {
            static BUDGET: TreeBudget = TreeBudget::new(MAX_KEPT_TREES + 1);
            let mut rt = runtime();
            rt.vm.kept_trees = KeptTrees::with_budget(&BUDGET);
            let body = "x + y * z / (x - y);".repeat(6_000);
            let source = format!("var f = function (x, y, z) {{ {body} return 5; }};");
            let size = PreparedScript::new(&source, PrepareSettings::script()).byte_size();
            let scripts = MAX_KEPT_TREES / size + 3;
            for index in 0..scripts {
                let source = source.replace("var f", &format!("var f{index}"));
                rt.eval(&source).expect("the script runs");
                assert!(rt.kept_tree_bytes() <= MAX_KEPT_TREES);
            }
            assert!(rt.kept_tree_bytes() > MAX_KEPT_TREES / 2);
            // The first function has lost its tree, the last one has it.
            let last = format!("f0(1, 2, 3) + f{}(1, 2, 3)", scripts - 1);
            let sum = rt.eval(&last).expect("the functions run");
            assert_eq!(rt.display(sum), "10");
            let now = Instant::now();
            assert!(rt.drop_old_trees(now).is_some_and(|due| due > now));
            assert!(rt.kept_tree_bytes() > 0);
            assert_eq!(rt.drop_old_trees(now + Duration::from_secs(60)), None);
            assert_eq!(rt.kept_tree_bytes(), 0);
            let sum = rt.eval("f1(1, 2, 3)").expect("the function runs");
            assert_eq!(rt.display(sum), "5");
        });
    }

    #[test]
    fn the_runtimes_share_a_bound_of_trees() {
        on_page_stack(|| {
            static BUDGET: TreeBudget = TreeBudget::new(1_000_000);
            let new = || {
                let mut rt = runtime();
                rt.vm.kept_trees = KeptTrees::with_budget(&BUDGET);
                rt
            };
            let body = "x + y * z / (x - y);".repeat(300);
            let source = format!("var f = function (x, y, z) {{ {body} return 5; }};");
            let (mut first, mut second) = (new(), new());
            while first.kept_tree_bytes() < 500_000 {
                first.eval(&source).expect("the script runs");
            }
            second.eval(&source).expect("the script runs");
            let one = second.kept_tree_bytes();
            assert!(one > 0);
            for _ in 0..50 {
                first.eval(&source).expect("the script runs");
                assert!(first.kept_tree_bytes() + one <= 1_000_000);
            }
            // A runtime without trees of its own finds no room, and its functions still run.
            let mut third = new();
            third.eval(&source).expect("the script runs");
            assert_eq!(third.kept_tree_bytes(), 0);
            let sum = third.eval("f(1, 2, 3)").expect("the function runs");
            assert_eq!(third.display(sum), "5");
            // The end of a runtime gives its bytes back.
            drop(first);
            third.eval(&source).expect("the script runs");
            assert!(third.kept_tree_bytes() > 0);
        });
    }
}
