//! `swb-js`: the shell of the JavaScript engine (ADR 0026 section 13).
//! It runs script files and `-e CODE`, prints the parse tree with
//! `--dump-ast FILE`, and has two subcommands for the test tools:
//! `test262` (the test262 runner) and `bench-compile` (parse and compile
//! time and memory for a directory of scripts).

mod bench_compile;
mod shell;
mod test262;

use std::cell::RefCell;
use std::io::{BufWriter, Read};
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;

use swb_js::TimeZone;
use swb_js_syntax::{LineIndex, dump};
use swb_js_text::{RecursionBudget, String16};

use shell::{Options, STACK_SIZE};

/// The global allocator (ADR 0029). Windows with MSVC keeps the system allocator.
#[cfg(not(target_env = "msvc"))]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

const HELP: &str = "\
swb-js: the shell of swb's JavaScript engine

Usage:
  swb-js [OPTIONS] FILE...        run script files in one global scope
  swb-js [OPTIONS] --module FILE  run FILE as a module (with the other files)
  swb-js [OPTIONS] -e CODE        run CODE
  swb-js [OPTIONS] -              read the script from standard input
  swb-js test262 [--help]         the test262 runner (just test262)
  swb-js bench-compile DIR        parse and compile the scripts of DIR
  swb-js bench-compile --check-lazy DIR
                                  compare the code of compiled stubs with
                                  the code of a compile at once (ADR 0054)
  swb-js --dump-ast FILE          print the syntax tree, scopes and references

Options:
  -e CODE               run CODE (before the files, if both are given)
  --heap-limit MIB      heap limit in MiB (default 1024)
  --stress              collect garbage at the safepoints (stress mode)
  --eager               compile every function with its script (default: the
                        functions that can wait compile at their first call)
  --time-zone ZONE      the local time zone of Date: UTC, an IANA name such as
                        Europe/Zagreb, or a POSIX rule such as
                        EST5EDT,M3.2.0,M11.1.0 (default: the system zone)
  --now MS              a fixed clock for Date.now(): MS milliseconds since
                        the epoch (default: the system clock)
  --time-limit MS       end a run after MS milliseconds
  --disassemble         print the bytecode of each script before it runs
  --compile-only        compile only (with --disassemble: list, do not run)
  --module FILE         run FILE as a module: its imports are files relative to
                        the importing module, inside FILE's directory
  -h, --help            this text

print(...) and console.log(...) write to stdout. $262 has evalScript(src),
gc() and global; createRealm, detachArrayBuffer and agent are not available.
import() in a script file loads files relative to that file, inside its
directory; import.meta.url is the file URL of a module.

The promise jobs run after each script, then the cleanup callbacks of the
FinalizationRegistry objects whose targets the collector found dead (each
followed by its promise jobs). A promise rejected without a handler is
reported as Uncaught (in promise) Name: message on stderr.

Exit codes: 0 success; 1 uncaught error (Uncaught Name: message and the
position on stderr) or unhandled rejection; 2 compile error; 3 termination
(time or heap limit); 64 bad command line.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Scripts run on a thread with a fixed stack size (ADR 0026 section 9).
    let handle = std::thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(move || dispatch(&args));
    match handle.map(std::thread::JoinHandle::join) {
        Ok(Ok(code)) => ExitCode::from(code),
        Ok(Err(_)) => {
            eprintln!("swb-js: internal panic");
            ExitCode::from(70)
        }
        Err(error) => {
            eprintln!("swb-js: cannot start the thread: {error}");
            ExitCode::from(70)
        }
    }
}

fn dispatch(args: &[String]) -> u8 {
    match args.first().map(String::as_str) {
        Some("test262") => test262::main(&args[1..]),
        Some("bench-compile") => bench_compile::main(&args[1..]),
        Some("--dump-ast") => dump_ast_main(&args[1..]),
        _ => shell_main(args),
    }
}

/// `--dump-ast FILE`: parses the file and prints the dumps of
/// `swb_js_syntax::dump` (S-expressions, scopes, references).
fn dump_ast_main(args: &[String]) -> u8 {
    let [file] = args else {
        return usage_error("--dump-ast needs one file");
    };
    let bytes = match std::fs::read(file) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("swb-js: cannot read {file}: {error}");
            return 66;
        }
    };
    let source = String16::from(String::from_utf8_lossy(&bytes).as_ref());
    let mut budget = RecursionBudget::default();
    match swb_js_syntax::parse_script(source.as_str16(), &mut budget) {
        Ok(script) => {
            println!("{}", dump::dump_ast(&script));
            println!("{}", dump::dump_scopes(&script));
            println!("{}", dump::dump_references(&script));
            0
        }
        Err(error) => {
            let location = LineIndex::new(source.as_str16()).location(error.offset);
            eprintln!("{file}:{}:{}: {error}", location.line, location.column);
            2
        }
    }
}

/// The parsed command line of the shell.
#[derive(Default)]
struct Command {
    options: Options,
    code: Option<String>,
    /// The files in order, each with whether it is a module.
    files: Vec<(String, bool)>,
    disassemble: bool,
    compile_only: bool,
}

fn usage_error(message: &str) -> u8 {
    eprintln!("swb-js: {message}\n\n{HELP}");
    64
}

fn number(value: Option<&String>, option: &str) -> Result<u64, String> {
    value
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("{option} needs a number"))
}

fn parse_command(args: &[String]) -> Result<Option<Command>, String> {
    let mut command = Command::default();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "-e" => {
                command.code = Some(iter.next().ok_or("-e needs code")?.clone());
            }
            "--heap-limit" => {
                let mib = number(iter.next(), arg)?;
                command.options.heap_limit = Some((mib as usize) << 20);
            }
            "--time-limit" => {
                command.options.time_limit = Some(Duration::from_millis(number(iter.next(), arg)?));
            }
            "--time-zone" => {
                let spec = iter.next().ok_or("--time-zone needs a name")?;
                command.options.time_zone =
                    Some(TimeZone::from_spec(spec).map_err(|e| e.to_string())?);
            }
            "--now" => {
                let ms = iter.next().and_then(|v| v.parse::<f64>().ok());
                command.options.now = Some(ms.ok_or("--now needs a number")?.floor());
            }
            "--stress" => command.options.stress = true,
            "--eager" => command.options.eager = true,
            "--disassemble" => command.disassemble = true,
            "--compile-only" => command.compile_only = true,
            "--module" => {
                let file = iter.next().ok_or("--module needs a file")?;
                command.files.push((file.clone(), true));
            }
            other if other.starts_with('-') && other != "-" => {
                return Err(format!("unknown option {other}"));
            }
            file => command.files.push((file.to_owned(), false)),
        }
    }
    Ok(Some(command))
}

fn shell_main(args: &[String]) -> u8 {
    let command = match parse_command(args) {
        Ok(Some(command)) => command,
        Ok(None) => {
            print!("{HELP}");
            return 0;
        }
        Err(message) => return usage_error(&message),
    };
    if command.code.is_none() && command.files.is_empty() {
        return usage_error("no file and no -e");
    }
    let out: shell::Output = Rc::new(RefCell::new(BufWriter::new(std::io::stdout())));
    let code = run_command(&command, &out);
    let _ = out.borrow_mut().flush();
    code
}

/// Runs `-e` code and the files in order; stops at the first error.
fn run_command(command: &Command, out: &shell::Output) -> u8 {
    let mut rt = match shell::new_runtime(&command.options, Rc::clone(out)) {
        Ok(rt) => rt,
        Err(error) => {
            eprintln!("swb-js: cannot create the runtime: {error}");
            return 70;
        }
    };
    let mut scripts: Vec<(String, String, bool)> = Vec::new();
    if let Some(code) = &command.code {
        scripts.push(("<eval>".to_owned(), code.clone(), false));
    }
    for (file, module) in &command.files {
        let read = if file == "-" {
            // `-` is the standard input.
            let mut bytes = Vec::new();
            std::io::stdin().read_to_end(&mut bytes).map(|_| bytes)
        } else {
            std::fs::read(file)
        };
        match read {
            Ok(bytes) => {
                let name = if file == "-" { "<stdin>" } else { file };
                scripts.push((
                    name.to_owned(),
                    String::from_utf8_lossy(&bytes).into_owned(),
                    *module,
                ));
            }
            Err(error) => {
                eprintln!("swb-js: cannot read {file}: {error}");
                return 66;
            }
        }
    }
    for (name, source, module) in &scripts {
        let result = if *module {
            run_module(&mut rt, command, name, source, out)
        } else {
            run_script(&mut rt, command, name, source, out)
        };
        if let Err(code) = result {
            return code;
        }
    }
    0
}

fn run_script(
    rt: &mut swb_js::Runtime,
    command: &Command,
    name: &str,
    source: &str,
    out: &shell::Output,
) -> Result<(), u8> {
    let fail = |error: &swb_js::ScriptError| {
        let _ = out.borrow_mut().flush();
        eprintln!("{}", shell::describe_error(error, name, source));
        shell::exit_code(error)
    };
    if command.disassemble || command.compile_only {
        match rt.disassemble(source) {
            Ok(listing) if command.disassemble => {
                let _ = write!(out.borrow_mut(), "{listing}");
            }
            Ok(_) => {}
            Err(error) => return Err(fail(&error)),
        }
    }
    if command.compile_only {
        return Ok(());
    }
    // A script file's `import()` loads files of its directory; `-e` code
    // and the standard input load from the working directory.
    let path = std::path::Path::new(name);
    let file = (!name.starts_with('<')).then(|| match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => (path, parent),
        _ => (path, std::path::Path::new(".")),
    });
    match shell::run(rt, &command.options, (source, name), file) {
        Ok(_) => {}
        Err(error) => return Err(fail(&error)),
    }
    report_rejections(rt, out)
}

/// Runs a file as a module (`--module FILE`, ADR 0034 section 7): its
/// imports are files relative to the importing module, inside the file's
/// directory.
fn run_module(
    rt: &mut swb_js::Runtime,
    command: &Command,
    name: &str,
    source: &str,
    out: &shell::Output,
) -> Result<(), u8> {
    if let Err(failure) = shell::run_module(rt, &command.options, name, source) {
        let _ = out.borrow_mut().flush();
        let (report, code) = shell::loader::describe_failure(rt, &failure, name, source);
        eprintln!("{report}");
        return Err(code);
    }
    report_rejections(rt, out)
}

/// An unhandled rejection ends the run like an uncaught error (exit code
/// 1; Node.js does the same), after all of them are reported.
fn report_rejections(rt: &mut swb_js::Runtime, out: &shell::Output) -> Result<(), u8> {
    let rejections = shell::unhandled_rejections(rt);
    if rejections.is_empty() {
        return Ok(());
    }
    let _ = out.borrow_mut().flush();
    for report in rejections {
        eprintln!("{report}");
    }
    Err(1)
}
