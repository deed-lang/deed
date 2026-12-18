//! The `deed` command line tool.

mod args;
mod lock;
mod scaffold;

use std::collections::{HashMap, HashSet};
use std::fmt::Write as FmtWrite;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use deed_ast::Item;
use deed_diagnostics::{Diagnostic, FileId, SourceMap, render_human, render_json};
use deed_driver::review::{PolicyVerdict, ReviewPolicy, ReviewReceipt};
use deed_driver::{Checked, ObligationReport};
use deed_interp::{PropertyAttempt, PropertyConfig, PropertyInterpreter, RuntimeProfile};
use deed_typeck::Tier;

use crate::args::{CheckArgs, Command, Format, Mode, ReviewArgs, USAGE};

/// Something went wrong with the invocation rather than with the code.
const EXIT_USAGE: u8 = 2;

/// How much stack the work gets.
///
/// Every pass walks the syntax tree by recursion, and so does the interpreter,
/// so the depth a Deed program can reach is bounded by the host stack rather
/// than by anything in the language. The interpreter has its own limit and
/// reports hitting it, but that limit is only meaningful if there is room to
/// reach it. The main thread's stack is whatever the platform felt like.
const STACK: usize = 64 * 1024 * 1024;

fn main() -> ExitCode {
    // Everything runs here, and nothing crosses back, so none of the values
    // the compiler builds have to be shared between threads.
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(run)
        .and_then(|worker| worker.join().map_err(|_| io::Error::other("worker died")))
        .unwrap_or_else(|error| {
            eprintln!("error: {error}");
            ExitCode::from(EXIT_USAGE)
        })
}

fn run() -> ExitCode {
    let command = match args::parse(std::env::args().skip(1)) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("error: {message}");
            eprintln!("\n{USAGE}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    match command {
        Command::Help => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Command::Version => {
            println!("deed {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Command::Explain(code) => run_explain(&code),
        Command::New(name) => run_new(&name),
        Command::Check(check) => run_check(check),
        Command::Review(review) => run_review(review),
        Command::Lsp => run_lsp(),
        Command::Debug => run_debug(),
        Command::Mcp => run_mcp(),
    }
}

mod build;
mod checks;
mod commands;
mod compiled;
mod component;
mod format;
mod inputs;
mod run;

use build::*;
use checks::*;
use commands::*;
use compiled::*;
use component::*;
use format::*;
use inputs::*;
use run::*;

struct ResolvedModuleSet {
    files: Vec<PathBuf>,
    subject: usize,
    shipped: Vec<&'static str>,
    manifests: Vec<(String, String, Vec<Diagnostic>)>,
}

struct CheckedModuleSet {
    sources: SourceMap,
    checks: Vec<Checked>,
    subjects: usize,
    manifest_diagnostics: Vec<Vec<Diagnostic>>,
}

/// Every exported function as it appears on the boundary, or why one of them
/// cannot appear there at all.
///
/// A component's caller passes a string as a pointer and a length into memory
/// it asked the callee to allocate, and takes one back through a return area.
/// This backend passes one address in its own layout. The two agree exactly on
/// the scalars, and `deed_codegen::adapter` is what stands between them for
/// text.
///
/// What is left over is everything else: a list, a record, a choice, a
/// closure, a capability. Those are refused rather than lifted, because a
/// component that answers wrongly is worse than one that is not written, and
/// `design/decisions/2026-08-07-a-wit-world-is-not-a-component.md` turned that
/// down in as many words when the question was whether to emit one early.
type Crossings = Vec<(
    String,
    Vec<deed_codegen::adapter::Cross>,
    Option<deed_codegen::adapter::Cross>,
)>;

/// What the host hands a run, as opposed to what the program is.
///
/// One type rather than three parameters because these three are one decision:
/// how much of the outside a program gets. Read together they are the answer
/// to "what could this do", and read apart the next one gets appended to a
/// list of arguments nobody is counting.
struct Grants<'a> {
    /// What `sys.files` is rooted at. `None` means the working directory.
    dir: Option<&'a Path>,
    /// The hosts `sys.net` may reach. Empty means none.
    allow: &'a [String],
    /// The environment variables `Io.env` may read. Empty means none.
    env: &'a [String],
    /// What `Io.args` answers with.
    arguments: &'a [String],
}

#[cfg(test)]
mod compiled_tests;
#[cfg(test)]
mod component_tests;
#[cfg(test)]
mod crossing_tests;
#[cfg(test)]
mod input_tests;
#[cfg(test)]
mod main_signature_tests;
#[cfg(test)]
mod manifest_tests;
#[cfg(test)]
mod stdin_tests;
