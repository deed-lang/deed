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

fn run_review(args: ReviewArgs) -> ExitCode {
    let before = match load_review_side(&args.before) {
        Ok(checked) => checked,
        Err(error) => {
            eprintln!("error: before: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let after = match load_review_side(&args.after) {
        Ok(checked) => checked,
        Err(error) => {
            eprintln!("error: after: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    let before_invalid = report_review_diagnostics("before", &before);
    let after_invalid = report_review_diagnostics("after", &after);
    if before_invalid || after_invalid {
        return ExitCode::FAILURE;
    }

    let receipt = ReviewReceipt::between(
        &before.checks[..before.subjects],
        &after.checks[..after.subjects],
    );
    let policy = ReviewPolicy {
        deny_new_authority: args.deny_new_authority,
        deny_weaker_promises: args.deny_weaker_promises,
        deny_new_guarded: args.deny_new_guarded,
    };
    let verdict = receipt.evaluate(policy);
    let enforced = !policy.is_empty();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let result = match args.format {
        Format::Human => report_review_human(&mut out, &receipt, enforced.then_some(&verdict)),
        Format::Json if enforced => writeln!(out, "{}", receipt.to_json_with_policy(&verdict)),
        Format::Json => writeln!(out, "{}", receipt.to_json()),
    };
    match result {
        Ok(()) if verdict.passed() => ExitCode::SUCCESS,
        Ok(()) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

fn load_review_side(paths: &[PathBuf]) -> Result<CheckedModuleSet, String> {
    let files = collect_module_files(paths)?;
    let mut resolved = resolve_module_set(files)?;
    check_module_set(&mut resolved)
}

fn report_review_diagnostics(label: &str, checked: &CheckedModuleSet) -> bool {
    let manifest_has_errors = checked
        .manifest_diagnostics
        .iter()
        .flatten()
        .any(Diagnostic::is_error);
    let compiler_has_errors = checked
        .checks
        .iter()
        .flat_map(|file| &file.diagnostics)
        .any(Diagnostic::is_error);

    for diagnostic in checked.manifest_diagnostics.iter().flatten() {
        eprintln!("{label}: {}", render_human(&checked.sources, diagnostic));
    }
    for file in &checked.checks {
        if file.module.name.is_none() {
            eprintln!(
                "error: {label}: `{}` needs a module declaration for a stable review identity",
                checked.sources.file(file.file).name()
            );
        }
        for diagnostic in &file.diagnostics {
            eprintln!("{label}: {}", render_human(&checked.sources, diagnostic));
        }
    }
    manifest_has_errors || compiler_has_errors
}

fn report_review_human(
    out: &mut impl Write,
    receipt: &ReviewReceipt,
    verdict: Option<&PolicyVerdict>,
) -> io::Result<()> {
    writeln!(
        out,
        "receipt: {}",
        if receipt.is_clean() {
            "clean"
        } else {
            "review required"
        }
    )?;
    writeln!(out, "authority added ({})", receipt.authority_added.len())?;
    for change in &receipt.authority_added {
        writeln!(
            out,
            "  + {}/{}: {}",
            change.module, change.declaration, change.authority
        )?;
    }
    writeln!(
        out,
        "obligation tier regressions ({})",
        receipt.tier_regressions.len()
    )?;
    for change in &receipt.tier_regressions {
        let occurrence = match change.occurrence {
            0 => String::new(),
            at => format!(" #{}", at + 1),
        };
        writeln!(
            out,
            "  ! {}/{}: {}{} {} -> {}",
            change.module,
            change.declaration,
            change.subject,
            occurrence,
            change.before.name(),
            change.after.name()
        )?;
    }
    writeln!(
        out,
        "guarded obligations added ({})",
        receipt.guarded_added.len()
    )?;
    for change in &receipt.guarded_added {
        let occurrence = match change.occurrence {
            0 => String::new(),
            at => format!(" #{}", at + 1),
        };
        writeln!(
            out,
            "  ? {}/{}: {}{}",
            change.module, change.declaration, change.subject, occurrence
        )?;
    }
    if let Some(verdict) = verdict {
        writeln!(
            out,
            "policy: {}",
            if verdict.passed() { "passed" } else { "failed" }
        )?;
        for violation in &verdict.violations {
            writeln!(
                out,
                "  {}: {}",
                violation.rule.name(),
                plural(violation.findings, "finding")
            )?;
        }
    }
    Ok(())
}

/// Writes a new project into a directory named after it.
///
/// Refuses an existing directory rather than merging into it. "New" is the
/// whole of what this command claims, and the way a scaffold destroys work is
/// by writing over a file somebody had already started.
fn run_new(name: &str) -> ExitCode {
    if let Err(message) = scaffold::check_name(name) {
        eprintln!("error: {message}");
        return ExitCode::from(EXIT_USAGE);
    }

    let root = PathBuf::from(name);
    if root.exists() {
        eprintln!("error: `{name}` is already there, and `deed new` does not write into it");
        return ExitCode::from(EXIT_USAGE);
    }
    if let Err(error) = std::fs::create_dir(&root) {
        eprintln!("error: could not create `{name}`: {error}");
        return ExitCode::from(EXIT_USAGE);
    }

    let written = scaffold::files(name);
    for (file, contents) in &written {
        let path = root.join(file);
        if let Err(error) = std::fs::write(&path, contents) {
            eprintln!("error: could not write `{}`: {error}", display_path(&path));
            return ExitCode::from(EXIT_USAGE);
        }
    }

    for (file, _) in &written {
        println!("{}", display_path(&root.join(file)));
    }
    println!("\nnext: cd {name} && deed test .");
    ExitCode::SUCCESS
}

/// Prints the generated page for one diagnostic code.
///
/// The argument may be the code identifier (`DEED4025`) or the constant name
/// (`BROKEN_PRECONDITION`).  The content comes from the build-generated data
/// in `deed-explain`, which in turn comes from the doc-comment lines already
/// above each `pub const` in a `codes.rs` file and from an example extracted
/// from the test corpus.
fn run_explain(query: &str) -> ExitCode {
    let Some(p) = deed_explain::page(query) else {
        eprintln!("error: no page for `{query}`");
        eprintln!("       use the code identifier (e.g. DEED4025) or the constant name");
        return ExitCode::from(EXIT_USAGE);
    };

    println!("{} {}", p.code, p.name);
    println!();

    if !p.text.is_empty() {
        println!("{}", p.text);
    }

    if let (Some(example), Some(source)) = (p.example, p.example_source) {
        println!();
        println!("Example (from {source}):");
        println!();
        for line in example.lines() {
            println!("    {line}");
        }
    }

    ExitCode::SUCCESS
}

/// Speaks the language server protocol until the editor stops.
///
/// Nothing is printed to stdout that is not a protocol message, because stdout
/// is the protocol. A stray `println!` anywhere in this path would desync the
/// editor and the failure would look like the server hanging.
fn run_lsp() -> ExitCode {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let stdout = io::stdout();
    let mut output = stdout.lock();

    match deed_lsp::serve(&mut input, &mut output) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

/// Speaks the debug adapter protocol until the client disconnects.
///
/// The same rule as `deed lsp`: stdout is the protocol, so nothing else may go
/// there. The program being debugged writes through a `Console`, and that
/// output reaches the client as `output` events rather than as lines on this
/// stream, which is what keeps a program that prints from breaking the framing.
fn run_debug() -> ExitCode {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let stdout = io::stdout();
    let mut output = stdout.lock();

    match deed_dap::serve(&mut input, &mut output) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

/// Speaks the Model Context Protocol on stdin and stdout.
///
/// Started by an agent host rather than typed, the same way `deed lsp` is
/// started by an editor. Errors go to stderr for the same reason they do
/// there: stdout carries the protocol, and a stray line on it is a client
/// that stops being able to read anything.
fn run_mcp() -> ExitCode {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let stdout = io::stdout();
    let mut output = stdout.lock();

    match deed_mcp::serve(&mut input, &mut output) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

fn collect_module_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    for path in paths {
        if let Err(error) = collect(path, &mut files) {
            return Err(format!("{}: {error}", path.display()));
        }
    }

    if files.is_empty() {
        return Err("no `.deed` files found".to_string());
    }

    // Deterministic order, so output can be diffed between runs. Deduplicate
    // by the file each path resolves to, not by its spelling: `a.deed` and
    // `./a.deed` are one file, and handing both to the checker reports a
    // module declared twice by a file declared once.
    files.sort();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    files.retain(|path| {
        let key = path.canonicalize().unwrap_or_else(|_| path.clone());
        seen.insert(key)
    });
    Ok(files)
}

struct ResolvedModuleSet {
    files: Vec<PathBuf>,
    subject: usize,
    shipped: Vec<&'static str>,
    manifests: Vec<(String, String, Vec<Diagnostic>)>,
}

fn resolve_module_set(mut files: Vec<PathBuf>) -> Result<ResolvedModuleSet, String> {
    // What was named is the subject; what an import needed is context. So the
    // library a program uses is compiled alongside it and checked, and its
    // tests and its `main` are not the ones you asked about.
    let subject = files.len();
    let mut shipped = Vec::new();
    let mut manifests = Vec::new();
    resolve_imports(&mut files, &mut shipped, &mut manifests).map_err(|error| error.to_string())?;
    Ok(ResolvedModuleSet {
        files,
        subject,
        shipped,
        manifests,
    })
}

struct CheckedModuleSet {
    sources: SourceMap,
    checks: Vec<Checked>,
    subjects: usize,
    manifest_diagnostics: Vec<Vec<Diagnostic>>,
}

fn check_module_set(resolved: &mut ResolvedModuleSet) -> Result<CheckedModuleSet, String> {
    let mut sources = SourceMap::new();
    let mut ids = Vec::new();

    for path in &resolved.files {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        ids.push(sources.add(display_path(path), text));
    }

    // Last, so that the subject is still the first `subject` of them. A module
    // that came out of the compiler is context by definition: nobody named it.
    for module in &resolved.shipped {
        let Some(text) = deed_driver::shipped_source(module) else {
            continue;
        };
        ids.push(sources.add(format!("<shipped>/{module}.deed"), text.to_string()));
    }

    // Register manifest files in the source map so their text appears in
    // diagnostics, then re-anchor each diagnostic to the registered file id.
    let manifest_diagnostics = std::mem::take(&mut resolved.manifests)
        .into_iter()
        .map(|(name, text, diagnostics)| {
            let file = sources.add(name, text);
            diagnostics
                .into_iter()
                .map(|mut diagnostic| {
                    diagnostic.file = file;
                    diagnostic
                })
                .collect()
        })
        .collect();

    // Every file at once, so a `use` has something to point at.
    let checks = deed_driver::check_all(&sources, &ids);
    Ok(CheckedModuleSet {
        sources,
        checks,
        subjects: resolved.subject,
        manifest_diagnostics,
    })
}

fn run_check(args: CheckArgs) -> ExitCode {
    let files = match collect_module_files(&args.paths) {
        Ok(files) => files,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    if args.mode == Mode::Fmt {
        return run_fmt(&files, args.check_only);
    }
    if args.mode == Mode::Fix {
        return run_fix(&files, args.check_only);
    }
    if args.mode == Mode::Doc {
        return run_doc(&files);
    }
    if args.runtime_profile && args.mode != Mode::Run {
        eprintln!("error: `--profile-runtime` is only for `deed run`");
        return ExitCode::from(EXIT_USAGE);
    }

    let mut resolved = match resolve_module_set(files) {
        Ok(resolved) => resolved,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    // If --locked was given, verify every input matches the recorded hash
    // before touching anything. A changed or missing file exits here rather
    // than producing an artifact whose provenance is unknown.
    if let Some(lock_path) = &args.locked {
        match lock::read(lock_path) {
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::from(EXIT_USAGE);
            }
            Ok(entries) => {
                if let Err(e) = lock::verify(&entries) {
                    eprintln!("error: {e}");
                    return ExitCode::FAILURE;
                }
                let current = build_lock_entries(&resolved.files, &resolved.shipped);
                if let Err(e) = lock::verify_inputs(&entries, &current) {
                    eprintln!("error: {e}");
                    return ExitCode::FAILURE;
                }
            }
        }
    }

    let CheckedModuleSet {
        sources,
        checks,
        manifest_diagnostics,
        ..
    } = match check_module_set(&mut resolved) {
        Ok(checked) => checked,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let ResolvedModuleSet {
        files,
        subject,
        shipped,
        ..
    } = resolved;

    let stdout = io::stdout();
    let mut out = stdout.lock();

    // Manifest diagnostics first, in source order within each manifest file.
    let manifest_has_errors = manifest_diagnostics
        .iter()
        .flatten()
        .any(Diagnostic::is_error);
    for diagnostics in &manifest_diagnostics {
        for diagnostic in diagnostics {
            let line = match args.format {
                Format::Human => render_human(&sources, diagnostic),
                Format::Json => format!(
                    "{{\"kind\":\"diagnostic\",\"diagnostic\":{}}}",
                    render_json(&sources, diagnostic)
                ),
            };
            if let Err(error) = writeln!(out, "{line}") {
                eprintln!("error: {error}");
                return ExitCode::from(EXIT_USAGE);
            }
        }
    }

    let result = match args.format {
        Format::Human => report_human(&mut out, &sources, &checks, args.obligations, args.timings),
        Format::Json => report_json(&mut out, &sources, &checks, args.obligations, args.timings),
    };

    if let Err(error) = result {
        eprintln!("error: {error}");
        return ExitCode::from(EXIT_USAGE);
    }

    let errors: usize = checks.iter().map(Checked::error_count).sum();
    if errors > 0 || manifest_has_errors {
        return ExitCode::FAILURE;
    }

    if args.mode == Mode::Test {
        // Running code that does not check would be answering a question
        // nobody asked, and the failure would be about the wrong thing.
        let test_result = if args.compiled {
            run_compiled_tests(&mut out, &sources, &checks, subject)
        } else {
            run_tests(&mut out, &sources, &checks, subject)
        };
        match test_result {
            Ok(true) => {}
            Ok(false) => return ExitCode::FAILURE,
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::from(EXIT_USAGE);
            }
        }
    }

    if args.mode == Mode::Run {
        let grants = Grants {
            dir: args.dir.as_deref(),
            allow: &args.allow,
            env: &args.env,
            arguments: &args.arguments,
        };
        match if args.compiled {
            run_compiled_main(&mut out, &sources, &checks, subject, &grants)
        } else {
            run_main(
                &mut out,
                &sources,
                &checks,
                subject,
                &grants,
                args.runtime_profile,
            )
        } {
            Ok(Some(true)) => {}
            Ok(Some(false)) => return ExitCode::FAILURE,
            Ok(None) => return ExitCode::from(EXIT_USAGE),
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::from(EXIT_USAGE);
            }
        }
    }

    if args.mode == Mode::Build {
        match build(
            &mut out,
            &files,
            &checks,
            subject,
            args.component,
            args.reuse,
        ) {
            Ok(true) => {}
            Ok(false) => return ExitCode::FAILURE,
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::from(EXIT_USAGE);
            }
        }
    }

    // After a successful build/check, write the lock file if requested.
    // Written last so the lock records what actually compiled, not what was
    // planned to compile but may have failed.
    if let Some(lock_path) = &args.lock {
        let entries = build_lock_entries(&files, &shipped);
        if let Err(error) = lock::write(lock_path, &entries) {
            eprintln!("error: {}: {error}", lock_path.display());
            return ExitCode::from(EXIT_USAGE);
        }
    }

    ExitCode::SUCCESS
}

/// The other files a lowering may need to reach into.
///
/// A call into another module is lowered from that module's own syntax with
/// that module's own tables, so the backend needs the files that came in
/// because an import wanted them and not only the one somebody named.
fn alongside(checks: &[Checked], subject: usize) -> Vec<deed_mir::Alongside<'_>> {
    checks
        .iter()
        .enumerate()
        .filter(|(at, _)| *at != subject)
        .map(|(_, checked)| deed_mir::Alongside {
            module: &checked.module,
            resolutions: &checked.resolutions,
            types: &checked.types,
        })
        .collect()
}

/// Compiles each named file to a WebAssembly module beside it, or to a
/// component (module plus WIT world) when `component` is true.
/// Only the files somebody named. A module that came in because an import
/// wanted it is context, and compiling it would write a file nobody asked
/// for next to somebody else's source.
///
/// What it cannot compile it says, by function and by what it found, and
/// answers with a failure. The interpreter still runs all of it, which is
/// what `design/05-backend.md` means by the interpreter staying.
fn build(
    out: &mut impl Write,
    files: &[PathBuf],
    checks: &[Checked],
    subject: usize,
    component: bool,
    reuse: bool,
) -> io::Result<bool> {
    if component {
        return build_component(out, files, checks, subject);
    }

    let mut wrote = false;

    for (at, (path, checked)) in files.iter().zip(checks).take(subject).enumerate() {
        let lowered = match deed_mir::lower_alongside(
            &checked.module,
            &checked.resolutions,
            &checked.types,
            &alongside(checks, at),
        ) {
            Ok(lowered) => lowered,
            Err(why) => {
                writeln!(out, "{}: {why}", path.display())?;
                continue;
            }
        };

        if reuse {
            write!(
                out,
                "{}",
                deed_mir::reuse::summarise(&lowered).print(&lowered)
            )?;
        }

        let module = match deed_codegen::compile(&lowered) {
            Ok(module) => module,
            Err(why) => {
                writeln!(out, "{}: {why}", path.display())?;
                continue;
            }
        };

        let target = path.with_extension("wasm");
        std::fs::write(&target, module.encode())?;
        writeln!(out, "{}", target.display())?;
        wrote = true;
    }

    if !wrote {
        writeln!(out, "nothing was compiled")?;
        return Ok(false);
    }
    Ok(true)
}

/// Compiles each named file to a WebAssembly module and a WIT world file.
///
/// A component has an interface rather than a `main`. Every function the
/// module declares is part of that interface; tests are not. A module that
/// declares `main` is a program, not a component, and is refused here with
/// a message pointing at `deed build` instead.
///
/// Functions whose signatures include a capability have no world-level type
/// in WIT and are refused too, with a per-function explanation. Anything the
/// regular backend cannot compile is refused on the same terms as `deed build`.
///
/// On success, two files are written beside the source: `<name>.wasm` holds
/// the module, `<name>.wit` holds the WIT world that describes its interface.
fn build_component(
    out: &mut impl Write,
    files: &[PathBuf],
    checks: &[Checked],
    subject: usize,
) -> io::Result<bool> {
    let mut wrote = false;

    for (at, (path, checked)) in files.iter().zip(checks).take(subject).enumerate() {
        // Step 1: Lower to MIR. The same pass `deed build` does; refusing here
        // rather than after avoids writing a WIT for a module that cannot compile.
        let lowered = match deed_mir::lower_alongside(
            &checked.module,
            &checked.resolutions,
            &checked.types,
            &alongside(checks, at),
        ) {
            Ok(lowered) => lowered,
            Err(why) => {
                writeln!(out, "{}: {why}", path.display())?;
                continue;
            }
        };

        // Step 2: A module with `main` is a program. Components have an
        // interface instead.
        let has_main = checked.module.items.iter().any(|item| {
            if let Item::Function(f) = item {
                f.sig.name.name.as_str() == "main"
            } else {
                false
            }
        });
        if has_main {
            writeln!(
                out,
                "{}: declares `main`, which is a program entry point; \
                 a component has an interface instead of a `main`; \
                 use `deed build` for programs",
                path.display()
            )?;
            continue;
        }

        // The module's own declared functions are the public interface. The
        // MIR also holds functions that were synthesized while lowering
        // (closures, handler operations, monomorphized copies), and those are
        // implementation details with names that are not valid WIT and are
        // not callable from a component at all.
        let exports = match component_exports(checked, &lowered) {
            Ok(exports) => exports,
            Err(why) => {
                writeln!(out, "{}: {why}", path.display())?;
                continue;
            }
        };

        // Step 3: Check every function signature for types that have no
        // world-level counterpart in WIT.
        let mut refused = false;
        for function in &exports {
            for (i, param_ty) in function.params.iter().enumerate() {
                if let Some(why) = wit_incompatible(param_ty, &lowered) {
                    writeln!(
                        out,
                        "{}: `{}` parameter {} is refused because {why}",
                        path.display(),
                        function.name,
                        i,
                    )?;
                    refused = true;
                }
            }
            if let Some(why) = wit_incompatible(&function.ret, &lowered) {
                writeln!(
                    out,
                    "{}: `{}` returns a value that is refused because {why}",
                    path.display(),
                    function.name,
                )?;
                refused = true;
            }
        }
        if refused {
            continue;
        }

        // Step 4: Compile to WebAssembly; the same step as `deed build`.
        let module = match deed_codegen::compile(&lowered) {
            Ok(module) => module,
            Err(why) => {
                writeln!(out, "{}: {why}", path.display())?;
                continue;
            }
        };

        // Step 5: Generate the WIT world.
        let module_name = component_name(&checked.module);
        let wit = generate_wit(&module_name, &lowered, &exports);

        // Step 6: Write both files.
        let wasm_target = path.with_extension("wasm");
        let wit_target = path.with_extension("wit");
        std::fs::write(&wasm_target, module.encode())?;
        std::fs::write(&wit_target, wit.as_bytes())?;
        writeln!(out, "{}", wasm_target.display())?;
        writeln!(out, "{}", wit_target.display())?;

        // Step 7: And the component binary, with the canonical ABI adapters
        // in front of whatever does not cross the boundary unchanged. The core
        // module above is written either way and is what `deed build` writes;
        // the one inside the component is that module with the adapters
        // appended, so every function it had is there under the name it had.
        match lift_all(&lowered, &exports) {
            Ok(crossings) => {
                let mut inside = module.clone();
                let named: Vec<deed_codegen::adapter::Crossing<'_>> = crossings
                    .iter()
                    .map(|(name, params, result)| deed_codegen::adapter::Crossing {
                        name,
                        params,
                        result: *result,
                    })
                    .collect();
                let added = deed_codegen::adapter::adapt(&mut inside, &named);
                let lifted: Vec<deed_codegen::component::Lifted> = crossings
                    .iter()
                    .enumerate()
                    .map(
                        |(at, (name, params, result))| deed_codegen::component::Lifted {
                            name: name.clone(),
                            core: added
                                .as_ref()
                                .and_then(|added| added.wrappers[at].clone())
                                .unwrap_or_else(|| name.clone()),
                            params: params.clone(),
                            result: *result,
                        },
                    )
                    .collect();
                let component_target = path.with_extension("component.wasm");
                std::fs::write(
                    &component_target,
                    deed_codegen::component::encode(&inside, &lifted),
                )?;
                writeln!(out, "{}", component_target.display())?;
            }
            Err(why) => {
                writeln!(
                    out,
                    "{}: no component binary, because {why}; \
                     the core module and the world are still here",
                    path.display()
                )?;
            }
        }
        wrote = true;
    }

    if !wrote {
        writeln!(out, "nothing was compiled")?;
        return Ok(false);
    }
    Ok(true)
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

/// The declared functions a component exports, in declaration order.
///
/// A generic declaration has no one signature to export and WIT has no
/// type parameters on a function export, so it is refused by name rather than
/// leaving its monomorphized copies to appear as nonsense exports.
fn component_exports<'a>(
    checked: &Checked,
    program: &'a deed_mir::Program,
) -> Result<Vec<&'a deed_mir::Function>, String> {
    let mut exports = Vec::new();
    for item in &checked.module.items {
        let Item::Function(function) = item else {
            continue;
        };
        let name = function.sig.name.name.as_str();
        if name == "main" {
            continue;
        }
        if !function.sig.generics.is_empty() {
            return Err(format!(
                "`{name}` is generic, and a component export cannot be generic: a WIT \
                 function has no type parameters"
            ));
        }
        let lowered = program
            .functions
            .iter()
            .find(|candidate| candidate.name == name)
            .ok_or_else(|| format!("`{name}` was not lowered for the component"))?;
        exports.push(lowered);
    }
    Ok(exports)
}

fn lift_all(
    program: &deed_mir::Program,
    functions: &[&deed_mir::Function],
) -> Result<Crossings, String> {
    let mut lifted = Vec::new();
    for function in functions {
        let mut params = Vec::new();
        for (at, param) in function.params.iter().enumerate() {
            params.push(crossing(param).ok_or_else(|| {
                format!(
                    "`{}` parameter {at} is a {} and lifting one needs canonical ABI adapters, \
                     which are written for text and for a list of numbers and nothing wider",
                    function.name,
                    to_wit_type(param, program)
                )
            })?);
        }
        let result = match function.ret {
            deed_mir::Ty::Unit => None,
            ref ty => Some(crossing(ty).ok_or_else(|| {
                format!(
                    "`{}` returns a {} and lifting one needs canonical ABI adapters, \
                     which are written for text and for a list of numbers and nothing wider",
                    function.name,
                    to_wit_type(ty, program)
                )
            })?),
        };
        lifted.push((function.name.to_string(), params, result));
    }
    Ok(lifted)
}

/// The component type this one crosses as, when it can cross at all.
fn crossing(ty: &deed_mir::Ty) -> Option<deed_codegen::adapter::Cross> {
    match ty {
        deed_mir::Ty::Bool => Some(deed_codegen::adapter::Cross::Bool),
        deed_mir::Ty::Int => Some(deed_codegen::adapter::Cross::Signed64),
        deed_mir::Ty::Str => Some(deed_codegen::adapter::Cross::Text),
        // A list of numbers and nothing wider: both sides keep an `s64` in
        // eight bytes, so the elements are already what the boundary reads.
        // A list of anything else needs lowering an element at a time.
        deed_mir::Ty::List(element) if **element == deed_mir::Ty::Int => {
            Some(deed_codegen::adapter::Cross::Numbers)
        }
        _ => None,
    }
}

/// Returns a human-readable description of why this type has no WIT
/// world-level counterpart, or `None` if it maps cleanly.
///
/// Asked of the canonical ABI rather than answered here. This used to be a
/// hand-written list, `Capability`, `Closure`, and a list of either, and it
/// did not look inside a record or a choice: a `record Holder { dir: Dir }`
/// went past it and then hit the `unreachable!` in [`to_wit_type`], so the
/// compiler crashed on the one shape `design/04-capabilities.md` rests on not
/// being able to happen. `deed-codegen`'s `abi` module is the transcription of
/// the component model's own canonical ABI and it walks fields and variants,
/// so the answer comes from there and there is one rule rather than two.
fn wit_incompatible(ty: &deed_mir::Ty, program: &deed_mir::Program) -> Option<String> {
    match deed_codegen::abi::flatten(ty, &program.layouts) {
        Ok(_) => None,
        Err(why) => Some(why.to_string()),
    }
}

/// Maps a MIR type to its WIT spelling.
///
/// Caller must have already checked [`wit_incompatible`] and knows the type
/// is representable; panics on `Capability` and `Closure`.
fn to_wit_type(ty: &deed_mir::Ty, program: &deed_mir::Program) -> String {
    match ty {
        deed_mir::Ty::Unit => "unit".to_string(),
        deed_mir::Ty::Bool => "bool".to_string(),
        deed_mir::Ty::Int => "s64".to_string(),
        deed_mir::Ty::Str => "string".to_string(),
        deed_mir::Ty::List(elem) => format!("list<{}>", to_wit_type(elem, program)),
        deed_mir::Ty::Aggregate(id) => to_kebab(&program.layout(*id).name),
        deed_mir::Ty::Capability | deed_mir::Ty::Closure => {
            unreachable!("incompatible types are caught before this point")
        }
    }
}

/// The same spelling, using the one assigned to each instantiated layout.
///
/// A generic record's layout is named `Pair<Int, Str>` in MIR so two
/// instantiations are different shapes, which is not a WIT identifier. The
/// assigned table keeps sanitized names distinct as well as valid.
fn to_wit_type_named(
    ty: &deed_mir::Ty,
    program: &deed_mir::Program,
    names: &HashMap<deed_mir::LayoutId, String>,
) -> String {
    match ty {
        deed_mir::Ty::List(elem) => format!("list<{}>", to_wit_type_named(elem, program, names)),
        deed_mir::Ty::Aggregate(id) => names
            .get(id)
            .cloned()
            .unwrap_or_else(|| to_kebab(&program.layout(*id).name)),
        _ => to_wit_type(ty, program),
    }
}

/// Converts a Deed name into a WIT kebab-case identifier.
///
/// Underscores and any other non-alphanumeric characters become single
/// hyphens, leading/trailing hyphens are dropped, ASCII letters are lowered,
/// and a leading digit gets a `t` so the result is always one valid WIT word.
fn to_kebab(s: &str) -> String {
    let mut out = String::new();
    let mut separator = false;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            if separator && !out.is_empty() {
                out.push('-');
            }
            separator = false;
            out.push(ch.to_ascii_lowercase());
        } else {
            separator = true;
        }
    }
    if out.is_empty() {
        out.push_str("item");
    }
    if out.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        out.insert(0, 't');
    }
    out
}

/// The module declaration name, or a fallback derived from the first segment.
///
/// WIT package names use `namespace:name`, so `deed` is the namespace and the
/// module path becomes the name. Slashes separate segments in a module path
/// (`my/module`) and become hyphens in the WIT name (`deed:my-module`).
fn component_name(module: &deed_ast::Module) -> String {
    match &module.name {
        Some(path) => to_kebab(&path.to_string_path()),
        None => "unnamed".to_string(),
    }
}

/// Generates a WIT world file describing the module's exported interface.
///
/// Every function the module declares (excluding `main`, which was already
/// refused) becomes an export in the `component` world. Record and choice
/// types that appear in signatures are declared before the world.
fn generate_wit(
    module_name: &str,
    program: &deed_mir::Program,
    functions: &[&deed_mir::Function],
) -> String {
    let mut out = String::new();

    // Package declaration.
    let _ = writeln!(out, "package deed:{module_name};");
    let _ = writeln!(out);

    // Collect layouts that appear in any function signature, in the order
    // they are first encountered, so the output is deterministic.
    let mut needed: Vec<deed_mir::LayoutId> = Vec::new();
    for function in functions {
        for ty in function.params.iter().chain(std::iter::once(&function.ret)) {
            collect_layouts(ty, program, &mut needed);
        }
    }

    // A layout's MIR name can carry type arguments (`Pair<Int, Str>`) which
    // are not WIT identifiers. Assign each needed layout one valid, unique
    // WIT name before printing any of them.
    let mut layout_names: HashMap<deed_mir::LayoutId, String> = HashMap::new();
    let mut used_names: HashSet<String> = HashSet::new();
    for id in &needed {
        let base = to_kebab(&program.layout(*id).name);
        let name = std::iter::once(base.clone())
            .chain((2..).map(|suffix| format!("{base}-{suffix}")))
            .find(|candidate| used_names.insert(candidate.clone()))
            .expect("some suffix is unused");
        layout_names.insert(*id, name);
    }

    // Emit type definitions before the world block that uses them.
    for id in &needed {
        let layout = program.layout(*id);
        let name = layout_names
            .get(id)
            .cloned()
            .unwrap_or_else(|| to_kebab(&layout.name));
        // `choice` is the declaration's own answer. A generic record has a
        // layout name with type arguments while its single variant keeps the
        // bare record name, so comparing the two would turn it into a variant.
        let is_record = !layout.choice;
        if is_record {
            let variant = &layout.variants[0];
            let _ = writeln!(out, "record {name} {{");
            for field in &variant.fields {
                let _ = writeln!(
                    out,
                    "    {}: {},",
                    to_kebab(&field.name),
                    to_wit_type_named(&field.ty, program, &layout_names)
                );
            }
            let _ = writeln!(out, "}}");
        } else {
            // Choice type: emit auxiliary records for variants with multiple
            // fields, then the variant itself.
            for variant in &layout.variants {
                if variant.fields.len() > 1 {
                    let aux = format!("{name}-{}", to_kebab(&variant.name));
                    let _ = writeln!(out, "record {aux} {{");
                    for field in &variant.fields {
                        let _ = writeln!(
                            out,
                            "    {}: {},",
                            to_kebab(&field.name),
                            to_wit_type_named(&field.ty, program, &layout_names)
                        );
                    }
                    let _ = writeln!(out, "}}");
                }
            }
            let _ = writeln!(out, "variant {name} {{");
            for variant in &layout.variants {
                match variant.fields.len() {
                    0 => {
                        let _ = writeln!(out, "    {},", to_kebab(&variant.name));
                    }
                    1 => {
                        let _ = writeln!(
                            out,
                            "    {}({}),",
                            to_kebab(&variant.name),
                            to_wit_type_named(&variant.fields[0].ty, program, &layout_names)
                        );
                    }
                    _ => {
                        let aux = format!("{name}-{}", to_kebab(&variant.name));
                        let _ = writeln!(out, "    {}({aux}),", to_kebab(&variant.name));
                    }
                }
            }
            let _ = writeln!(out, "}}");
        }
        let _ = writeln!(out);
    }

    // World block, with what the component needs before what it offers. A
    // reader deciding whether they can run this wants the first list, and a
    // world that only had the second said the component was self-contained
    // when it was not.
    let _ = writeln!(out, "world component {{");
    for (namespace, operation, _, _) in deed_codegen::escaping_operations(program) {
        let _ = writeln!(out, "    import {namespace}.{operation};");
    }
    for function in functions {
        // Synthetic parameter names: WIT requires names, but the MIR does not
        // preserve them. `p0`, `p1`, ... are unambiguous and stable.
        let params: Vec<String> = function
            .params
            .iter()
            .enumerate()
            .filter(|(_, ty)| !matches!(ty, deed_mir::Ty::Unit))
            .map(|(i, ty)| format!("p{i}: {}", to_wit_type_named(ty, program, &layout_names)))
            .collect();
        let params_str = params.join(", ");

        match &function.ret {
            deed_mir::Ty::Unit => {
                let _ = writeln!(
                    out,
                    "    export {}: func({params_str});",
                    to_kebab(&function.name)
                );
            }
            ret => {
                let ret_str = to_wit_type_named(ret, program, &layout_names);
                let _ = writeln!(
                    out,
                    "    export {}: func({params_str}) -> {ret_str};",
                    to_kebab(&function.name)
                );
            }
        }
    }
    let _ = writeln!(out, "}}");

    out
}

/// Collects [`deed_mir::LayoutId`]s that appear in a type, in encounter order,
/// without duplicates.
fn collect_layouts(
    ty: &deed_mir::Ty,
    program: &deed_mir::Program,
    out: &mut Vec<deed_mir::LayoutId>,
) {
    match ty {
        deed_mir::Ty::Aggregate(id) => {
            if !out.contains(id) {
                // Recurse into field types before adding this layout, so
                // dependencies are declared before the type that uses them.
                let layout = program.layout(*id);
                for variant in &layout.variants {
                    for field in &variant.fields {
                        collect_layouts(&field.ty, program, out);
                    }
                }
                out.push(*id);
            }
        }
        deed_mir::Ty::List(elem) => collect_layouts(elem, program, out),
        _ => {}
    }
}

///
/// Files are rewritten in place only when the content actually changes, so a
/// no-op run does not touch mtimes and trigger every watcher on the machine.
/// Writes the API reference the named modules carry, as Markdown.
///
/// Checked rather than only parsed, because the examples come from the
/// resolver's mention table: a name inside a string or a comment is not an
/// example of anything, and only a checked module can tell the difference. A
/// module with errors still gets a page, since a reader asking what a module
/// offers is not asking whether it compiles, and the diagnostics go to stderr
/// so that the page on stdout can be redirected into a file on its own.
fn run_doc(files: &[PathBuf]) -> ExitCode {
    // Resolve imports the same way `deed check` does. Checking only the named
    // files reported DEED3007 for a sibling module `deed check` finds, and
    // left a module's examples of imported names unresolved.
    let mut resolved = match resolve_module_set(files.to_vec()) {
        Ok(resolved) => resolved,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let subject = resolved.subject;
    let CheckedModuleSet {
        sources,
        checks,
        manifest_diagnostics,
        ..
    } = match check_module_set(&mut resolved) {
        Ok(checked) => checked,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    for diagnostics in &manifest_diagnostics {
        for diagnostic in diagnostics {
            if diagnostic.is_error() {
                eprintln!("{}", render_human(&sources, diagnostic));
            }
        }
    }

    let mut first = true;
    for (at, checked) in checks.iter().enumerate() {
        for diagnostic in &checked.diagnostics {
            if diagnostic.is_error() {
                eprintln!("{}", render_human(&sources, diagnostic));
            }
        }
        // Imported modules are context, not pages the caller asked for; the
        // named files are the first `subject` checks.
        if at >= subject {
            continue;
        }

        let name = sources.file(checked.file).name().to_string();
        let text = sources.file(checked.file).text().to_string();
        let page = deed_driver::docs::ModuleDocs::of(checked, &text);

        if !first {
            println!();
        }
        first = false;
        print!("{}", page.to_markdown(&name));
    }

    ExitCode::SUCCESS
}

fn run_fmt(files: &[PathBuf], check_only: bool) -> ExitCode {
    let mut sources = SourceMap::new();
    let mut unformatted = Vec::new();
    let mut failed = false;
    for path in files {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) => {
                eprintln!("error: {}: {error}", path.display());
                return ExitCode::from(EXIT_USAGE);
            }
        };

        let file = sources.add(display_path(path), text.clone());
        let formatted = match deed_fmt::format(file, &text) {
            Ok(formatted) => formatted,
            Err(diagnostics) => {
                // Reshaping a file that does not parse would be guessing at
                // what was meant, and the guess lands in the working tree.
                for diagnostic in &diagnostics {
                    println!("{}", render_human(&sources, diagnostic));
                }
                failed = true;
                continue;
            }
        };

        if formatted == text {
            continue;
        }
        if check_only {
            unformatted.push(path.clone());
            continue;
        }
        if let Err(error) = std::fs::write(path, &formatted) {
            eprintln!("error: {}: {error}", path.display());
            return ExitCode::from(EXIT_USAGE);
        }
        println!("{}", display_path(path));
    }

    if failed {
        return ExitCode::FAILURE;
    }
    if !unformatted.is_empty() {
        for path in &unformatted {
            println!("{}", display_path(path));
        }
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn compiled_diagnostic(file: FileId, trap: &deed_codegen::Trap) -> Option<Diagnostic> {
    let deed_codegen::Trap::Failed {
        code,
        message,
        span: Some(span),
        ..
    } = trap
    else {
        return None;
    };

    let (code, label) = match code.as_str() {
        deed_mir::codes::ASSERTION_FAILED => {
            (deed_mir::codes::ASSERTION_FAILED, "evaluated to false")
        }
        deed_mir::codes::PRECONDITION_FAILED => {
            (deed_mir::codes::PRECONDITION_FAILED, "precondition not met")
        }
        deed_mir::codes::POSTCONDITION_FAILED => (
            deed_mir::codes::POSTCONDITION_FAILED,
            "postcondition not met",
        ),
        deed_mir::codes::NOT_RUNNABLE => (deed_mir::codes::NOT_RUNNABLE, "not runnable"),
        _ => return None,
    };

    Some(Diagnostic::error(code, file, *span, message.clone()).with_primary_label(label))
}

fn compiled_args(module: &deed_codegen::Module, name: &str) -> Option<Vec<deed_codegen::Value>> {
    let index = module
        .exports
        .iter()
        .find(|(exported, _)| exported == name)
        .map(|(_, index)| *index)?;
    let type_index = match (index as usize).checked_sub(module.imports.len()) {
        None => module.imports[index as usize].type_index,
        Some(at) => module.funcs.get(at)?.type_index,
    };
    let ty = module.types.get(type_index as usize)?;
    Some(
        ty.params
            .iter()
            .map(|param| match param {
                deed_codegen::wasm::ValType::I32 => deed_codegen::Value::I32(0),
                deed_codegen::wasm::ValType::I64 => deed_codegen::Value::I64(0),
            })
            .collect(),
    )
}

fn encode_property_value(
    program: &deed_mir::Program,
    ty: &deed_mir::Ty,
    value: &deed_interp::Value,
    memory: &mut deed_codegen::HostCall<'_>,
) -> Option<deed_codegen::Value> {
    match (ty, value) {
        (deed_mir::Ty::Unit, deed_interp::Value::Unit) => Some(deed_codegen::Value::I64(0)),
        (deed_mir::Ty::Bool, deed_interp::Value::Bool(value)) => {
            Some(deed_codegen::Value::I32(i32::from(*value)))
        }
        (deed_mir::Ty::Int, deed_interp::Value::Int(value)) => {
            Some(deed_codegen::Value::I64(*value))
        }
        (deed_mir::Ty::Str, deed_interp::Value::Str(value)) => memory.write_text(value),
        (deed_mir::Ty::List(element), deed_interp::Value::List(values)) => {
            let values = values
                .iter()
                .map(|value| encode_property_value(program, element, value, memory))
                .collect::<Option<Vec<_>>>()?;
            memory.write_list(&values)
        }
        (deed_mir::Ty::Aggregate(id), value) => {
            let layout = program.layouts.get(id.0)?;
            let variant_name = match value {
                deed_interp::Value::Record(_) => layout.variants.first()?.name.as_str(),
                deed_interp::Value::Variant(value) => value.name.as_str(),
                deed_interp::Value::Result { ok, .. } => {
                    if *ok {
                        "ok"
                    } else {
                        "err"
                    }
                }
                _ => return None,
            };
            let variant_index = layout
                .variants
                .iter()
                .position(|variant| variant.name == variant_name)?;
            let variant = &layout.variants[variant_index];
            let mut fields = Vec::with_capacity(variant.fields.len());
            for field in &variant.fields {
                let value = match value {
                    deed_interp::Value::Record(values) => values.get(&field.name)?,
                    deed_interp::Value::Variant(value) => value.fields.get(&field.name)?,
                    deed_interp::Value::Result { value, .. } => value,
                    _ => return None,
                };
                fields.push(encode_property_value(program, &field.ty, value, memory)?);
            }
            memory.write_aggregate(layout.is_tagged().then_some(variant_index as i64), &fields)
        }
        _ => None,
    }
}

fn encode_property_args(
    program: &deed_mir::Program,
    function: &str,
    values: &[deed_interp::Value],
    memory: &mut deed_codegen::HostCall<'_>,
) -> Option<Vec<deed_codegen::Value>> {
    let function = program.function(program.find(function)?);
    if function.params.len() != values.len() {
        return None;
    }

    let mut args = Vec::new();
    for (ty, value) in function.params.iter().zip(values) {
        if matches!(ty, deed_mir::Ty::Unit) {
            if !matches!(value, deed_interp::Value::Unit) {
                return None;
            }
            continue;
        }
        args.push(encode_property_value(program, ty, value, memory)?);
    }
    Some(args)
}

fn property_word(memory: &[u8], at: usize) -> Option<i64> {
    let bytes = memory.get(at..at.checked_add(deed_codegen::layout::WORD as usize)?)?;
    Some(i64::from_le_bytes(bytes.try_into().ok()?))
}

fn decode_property_word(
    program: &deed_mir::Program,
    ty: &deed_mir::Ty,
    word: i64,
    memory: &[u8],
    expected: Option<&deed_interp::Value>,
    remaining: &[()],
) -> Option<deed_interp::Value> {
    let (_, remaining) = remaining.split_first()?;
    match ty {
        deed_mir::Ty::Unit => Some(deed_interp::Value::Unit),
        deed_mir::Ty::Bool => Some(deed_interp::Value::Bool(word != 0)),
        deed_mir::Ty::Int => Some(deed_interp::Value::Int(word)),
        deed_mir::Ty::Str => {
            let at = usize::try_from(word).ok()?;
            let characters = usize::try_from(property_word(memory, at)?).ok()?;
            let bytes = usize::try_from(property_word(
                memory,
                at.checked_add(deed_codegen::layout::WORD as usize)?,
            )?)
            .ok()?;
            let start = at.checked_add(2 * deed_codegen::layout::WORD as usize)?;
            let text = std::str::from_utf8(memory.get(start..start.checked_add(bytes)?)?).ok()?;
            (text.chars().count() == characters).then(|| deed_interp::Value::str(text))
        }
        deed_mir::Ty::List(element) => {
            let at = usize::try_from(word).ok()?;
            let len = usize::try_from(property_word(memory, at)?).ok()?;
            let elements = at.checked_add(deed_codegen::layout::WORD as usize)?;
            let bytes = len.checked_mul(deed_codegen::layout::WORD as usize)?;
            memory.get(elements..elements.checked_add(bytes)?)?;
            let expected = match expected {
                Some(deed_interp::Value::List(values)) => Some(values.as_slice()),
                _ => None,
            };
            let mut values = Vec::with_capacity(len);
            for index in 0..len {
                let slot = at.checked_add(deed_codegen::layout::element_offset(index) as usize)?;
                values.push(decode_property_word(
                    program,
                    element,
                    property_word(memory, slot)?,
                    memory,
                    expected.and_then(|values| values.get(index)),
                    remaining,
                )?);
            }
            Some(deed_interp::Value::List(std::rc::Rc::new(values)))
        }
        deed_mir::Ty::Aggregate(id) => {
            let layout = program.layouts.get(id.0)?;
            let at = usize::try_from(word).ok()?;
            let variant_index = if layout.is_tagged() {
                usize::try_from(property_word(memory, at)?).ok()?
            } else {
                0
            };
            let variant = layout.variants.get(variant_index)?;
            let expected_fields = match expected {
                Some(deed_interp::Value::Record(fields)) => Some(fields.as_ref()),
                Some(deed_interp::Value::Variant(value)) => Some(&value.fields),
                _ => None,
            };
            let expected_result = match expected {
                Some(deed_interp::Value::Result { value, .. }) => Some(value.as_ref()),
                _ => None,
            };
            let mut fields = deed_interp::Fields::new();
            for (index, field) in variant.fields.iter().enumerate() {
                let slot = at
                    .checked_add(
                        deed_codegen::layout::field_offset(layout.is_tagged(), index) as usize,
                    )?;
                let expected = expected_fields
                    .and_then(|fields| fields.get(&field.name))
                    .or(expected_result);
                fields.insert(
                    field.name.clone(),
                    decode_property_word(
                        program,
                        &field.ty,
                        property_word(memory, slot)?,
                        memory,
                        expected,
                        remaining,
                    )?,
                );
            }

            if layout.name.starts_with("Result<") {
                let payload = fields.remove("value")?;
                return match variant.name.as_str() {
                    "ok" => Some(deed_interp::Value::ok(payload)),
                    "err" => Some(deed_interp::Value::err(payload)),
                    _ => None,
                };
            }
            if layout.choice {
                let origin = match expected? {
                    deed_interp::Value::Variant(value) => std::rc::Rc::clone(&value.origin),
                    _ => return None,
                };
                Some(deed_interp::Value::variant(
                    origin,
                    variant.name.clone(),
                    fields,
                ))
            } else {
                Some(deed_interp::Value::record(fields))
            }
        }
        deed_mir::Ty::Capability | deed_mir::Ty::Closure => None,
    }
}

fn decode_property_result(
    program: &deed_mir::Program,
    function: &str,
    compiled: Option<deed_codegen::Value>,
    memory: &[u8],
    expected: &deed_interp::Value,
) -> Option<deed_interp::Value> {
    let ty = &program.function(program.find(function)?).ret;
    match (ty, compiled) {
        (deed_mir::Ty::Unit, None) => Some(deed_interp::Value::Unit),
        (deed_mir::Ty::Bool, Some(deed_codegen::Value::I32(value))) => {
            Some(deed_interp::Value::Bool(value != 0))
        }
        (ty, Some(deed_codegen::Value::I64(word))) => {
            decode_property_word(program, ty, word, memory, Some(expected), &[(); 65])
        }
        _ => None,
    }
}

fn compiled_property_attempt<'a>(
    file: FileId,
    lowered: &deed_mir::Program,
    compiled: &deed_codegen::Module,
    reference: &mut PropertyInterpreter<'a>,
    function: &'a deed_ast::FnDecl,
    values: &[deed_interp::Value],
) -> PropertyAttempt {
    let interpreted = reference.attempt(function, values);
    if matches!(interpreted, PropertyAttempt::Rejected) {
        return PropertyAttempt::Rejected;
    }

    let compiled_outcome = deed_codegen::call_prepared(compiled, &function.sig.name.name, |call| {
        encode_property_args(lowered, &function.sig.name.name, values, call).ok_or_else(|| {
            deed_codegen::Trap::Unimplemented(format!(
                "the generated inputs to `{}` do not cross the compiled call boundary",
                function.sig.name.name
            ))
        })
    });
    match interpreted {
        PropertyAttempt::Failed(diagnostic) => PropertyAttempt::Failed(diagnostic),
        PropertyAttempt::Passed(value) => match compiled_outcome {
            Ok((answer, memory)) => match decode_property_result(
                lowered,
                &function.sig.name.name,
                answer,
                &memory,
                &value,
            ) {
                Some(decoded) if decoded == value => PropertyAttempt::Passed(value),
                Some(decoded) => PropertyAttempt::Failed(
                    Diagnostic::error(
                        deed_mir::codes::ASSERTION_FAILED,
                        file,
                        function.sig.name.span,
                        format!(
                            "the compiled `{}` answered {decoded:?}, while the interpreter answered {value:?}",
                            function.sig.name.name
                        ),
                    )
                    .with_primary_label("the two runtimes disagreed on this generated input"),
                ),
                None => PropertyAttempt::Failed(
                    Diagnostic::error(
                        deed_mir::codes::NOT_RUNNABLE,
                        file,
                        function.sig.name.span,
                        format!(
                            "the compiled property runner could not read `{}`'s answer",
                            function.sig.name.name
                        ),
                    )
                    .with_primary_label("this compiled answer could not be decoded"),
                ),
            },
            Err(trap) => PropertyAttempt::Failed(
                compiled_diagnostic(file, &trap).unwrap_or_else(|| {
                    Diagnostic::error(
                        deed_mir::codes::NOT_RUNNABLE,
                        file,
                        function.sig.name.span,
                        format!(
                            "the compiled `{}` stopped on a generated input: {trap}",
                            function.sig.name.name
                        ),
                    )
                    .with_primary_label("the compiled property run stopped here")
                }),
            ),
        },
        PropertyAttempt::Rejected => unreachable!("rejected inputs returned above"),
    }
}

fn run_compiled_main(
    out: &mut impl Write,
    sources: &SourceMap,
    checks: &[Checked],
    subject: usize,
    grants: &Grants<'_>,
) -> io::Result<Option<bool>> {
    let mut runs = Vec::new();
    for (at, checked) in checks[..subject.min(checks.len())].iter().enumerate() {
        let has_main = checked.module.items.iter().any(|item| {
            matches!(
                item,
                Item::Function(function) if function.sig.name.name == "main"
            )
        });
        if !has_main {
            continue;
        }
        if let Some(problem) = main_signature_problem(checked) {
            eprintln!("error: {problem}");
            return Ok(None);
        }

        let lowered = match deed_mir::lower_alongside(
            &checked.module,
            &checked.resolutions,
            &checked.types,
            &alongside(checks, at),
        ) {
            Ok(lowered) => lowered,
            Err(why) => {
                writeln!(out, "{}: {why}", sources.file(checked.file).name())?;
                return Ok(Some(false));
            }
        };
        let module = match deed_codegen::compile(&lowered) {
            Ok(module) => module,
            Err(why) => {
                writeln!(out, "{}: {why}", sources.file(checked.file).name())?;
                return Ok(Some(false));
            }
        };
        let args = compiled_args(&module, "main").ok_or_else(|| {
            io::Error::other("compiled `main` should be exported with a known signature")
        })?;
        runs.push((
            checked.file,
            sources.file(checked.file).name().to_string(),
            module,
            args,
            reads_input(checked),
            lowered,
        ));
    }

    if runs.is_empty() {
        eprintln!("error: {}", deed_driver::NOTHING_TO_RUN);
        return Ok(None);
    }
    if runs.len() > 1 {
        let names: Vec<&str> = runs
            .iter()
            .map(|(_, name, _, _, _, _)| name.as_str())
            .collect();
        eprintln!("error: more than one `main`, in {}", names.join(" and "));
        return Ok(None);
    }

    let (file, _, module, args, reads, lowered) = runs.remove(0);

    // What this run grants, and the whole of what the program can do: a
    // compiled module reaches its host and nothing else. These are the same
    // grants `deed run` hands the interpreter, decided the same way -- the
    // directory `--dir` named, the hosts `--allow` named, the variables
    // `--env` named, and standard input only when `main`'s row says the
    // program reads it.
    //
    // What is not here is not answered, and a program whose row asks for it
    // is turned down before it runs rather than at the first call.
    let root = match grants.dir {
        Some(dir) => dir.to_path_buf(),
        None => std::env::current_dir()?,
    };
    let input = if reads {
        read_standard_input()?
    } else {
        Vec::new()
    };
    let granted = deed_codegen::Grants::none()
        .console(|line| println!("{line}"))
        .input(input)
        .clock()
        .files(root)
        .network(deed_rt::Reach::granting(grants.allow))
        .arguments(grants.arguments.to_vec())
        .environment(granted_environment(grants.env))
        .into_host();

    // Every parameter of `main` is the root capability, the same as the
    // interpreter hands it.
    let args: Vec<deed_codegen::Value> = args.iter().map(|_| granted.system).collect();

    let linked = match granted.host.link(&module) {
        Ok(linked) => linked,
        Err(refused) => {
            writeln!(out, "{refused}")?;
            return Ok(Some(false));
        }
    };
    // No instruction budget: the runner's default is the size of a test, and
    // running somebody's program is not one.
    match linked.call_within_with_memory("main", &args, u64::MAX) {
        Ok((answer, memory)) => {
            if let Some(message) = compiled_main_error(&lowered, answer.as_ref(), &memory) {
                writeln!(out, "error: {message}")?;
                Ok(Some(false))
            } else {
                Ok(Some(true))
            }
        }
        Err(trap) => {
            if let Some(diagnostic) = compiled_diagnostic(file, &trap) {
                writeln!(out, "{}", render_human(sources, &diagnostic))?;
            } else {
                writeln!(out, "{trap}")?;
            }
            Ok(Some(false))
        }
    }
}

/// Applies the fixes that are certain and leaves the guesses alone.
///
/// One file at a time, because a fix is a rewrite of the file the diagnostic
/// points at and re-checking the whole set between rounds would multiply the
/// work by the number of files for no gain. The cost is that a fix which only
/// becomes available once another file is fixed needs a second run, which is
/// worth saying rather than hiding.
fn run_fix(files: &[PathBuf], check_only: bool) -> ExitCode {
    let mut changed = Vec::new();
    let mut gave_up = Vec::new();

    for path in files {
        let original = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) => {
                eprintln!("error: {}: {error}", path.display());
                return ExitCode::from(EXIT_USAGE);
            }
        };

        let name = display_path(path);
        // What the file imports, read once. A fix round changes the file and
        // not what it imports, so this is the same context every round.
        //
        // Checking the file on its own was cheaper and wrong: a call into
        // another module has no row when that module is not there, so a
        // function that performs an effect only through such a call looked
        // like one declaring an effect it never performs, and the fix on
        // offer was to delete the row. `examples/tasks.deed` forks tasks that
        // log, and `deed fix` proposed taking `Log.note` off the function that
        // forks them.
        let context = context_for(path);
        let before = diagnose(&name, &original, &context);
        let fixed = deed_driver::fix::fix(&original, |text| diagnose(&name, text, &context));

        if !fixed.changed() {
            continue;
        }

        // A fix that leaves more errors than it found is a wrong fix, not a
        // partial one, so the file is left alone and the run says so.
        let after = diagnose(&name, &fixed.source, &context);
        if deed_driver::fix::error_count(&after) > deed_driver::fix::error_count(&before) {
            eprintln!(
                "error: {name}: fixing made it worse, so nothing was written. \
                 This is a compiler bug, please report it."
            );
            return ExitCode::FAILURE;
        }

        if fixed.gave_up {
            gave_up.push(name.clone());
        }
        changed.push((name, fixed));
    }

    if changed.is_empty() {
        return ExitCode::SUCCESS;
    }

    for (name, fixed) in &changed {
        let plural = if fixed.applied == 1 { "" } else { "es" };
        println!("{name}: {} fix{plural}", fixed.applied);
    }
    for name in &gave_up {
        println!("{name}: still changing after several rounds, run `deed fix` again");
    }

    if check_only {
        return ExitCode::FAILURE;
    }

    for (name, fixed) in &changed {
        let path = files
            .iter()
            .find(|path| display_path(path) == *name)
            .expect("the name came from this list");
        if let Err(error) = std::fs::write(path, &fixed.source) {
            eprintln!("error: {}: {error}", path.display());
            return ExitCode::from(EXIT_USAGE);
        }
    }

    ExitCode::SUCCESS
}

/// Checks one file with the modules it imports beside it.
///
/// Only this file's own diagnostics come back. The context is there so the
/// rows and the types a call crosses into are the ones the program really
/// has, which is the difference between a fix that is right and one that
/// deletes what it could not see.
fn diagnose(
    name: &str,
    text: &str,
    context: &[(String, String)],
) -> Vec<deed_diagnostics::Diagnostic> {
    let mut sources = SourceMap::new();
    let file = sources.add(name.to_string(), text.to_string());
    if context.is_empty() {
        return deed_driver::check(&sources, file).diagnostics;
    }
    let mut ids = vec![file];
    for (name, text) in context {
        ids.push(sources.add(name.clone(), text.clone()));
    }
    deed_driver::check_all(&sources, &ids)
        .into_iter()
        .find(|checked| checked.file == file)
        .map(|checked| checked.diagnostics)
        .unwrap_or_default()
}

/// The modules one file imports, by the name and text a check wants.
///
/// Both halves of where a module can live: a file on disk beside it, and one
/// that ships inside the compiler. Anything that cannot be found is left out,
/// which puts the file back where it was before this existed rather than
/// turning a missing import into a failure of `deed fix`.
fn context_for(path: &Path) -> Vec<(String, String)> {
    let mut files = vec![path.to_path_buf()];
    let mut shipped = Vec::new();
    let mut manifests = Vec::new();
    if resolve_imports(&mut files, &mut shipped, &mut manifests).is_err() {
        return Vec::new();
    }

    let mut context = Vec::new();
    for found in files.iter().skip(1) {
        if let Ok(text) = std::fs::read_to_string(found) {
            context.push((display_path(found), text));
        }
    }
    for module in shipped {
        if let Some(text) = deed_driver::shipped_source(module) {
            context.push((format!("{module}.deed"), text.to_string()));
        }
    }
    context
}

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

/// Whether this program's `main` says it reads what somebody typed.
///
/// Standard input is read only when the answer is yes, and that is the whole
/// rule: no guessing about whether a terminal is attached, no flag to
/// remember. The row is already the list of what a program does with the
/// outside, so it is the thing that decides what the outside hands over, and a
/// program that never says `Io.line` cannot be left waiting for input nobody
/// was going to type.
fn reads_input(checked: &Checked) -> bool {
    checked.module.items.iter().any(|item| match item {
        deed_ast::Item::Function(function) if function.sig.name.name == "main" => {
            function.contract.uses.iter().any(|entry| {
                entry.effect.name == "Io"
                    && match &entry.operation {
                        Some(operation) => operation.name == "line",
                        // `uses Io.*` is every operation, this one included.
                        None => true,
                    }
            })
        }
        _ => false,
    })
}

/// The granted variables that the machine actually has, with their values.
///
/// A name that was granted and is not set is left out rather than handed over
/// empty, so the program cannot tell the two apart and does not have to: both
/// mean there is nothing to read.
fn granted_environment(names: &[String]) -> Vec<(String, String)> {
    names
        .iter()
        .filter_map(|name| std::env::var(name).ok().map(|value| (name.clone(), value)))
        .collect()
}

/// Every line on standard input, without its terminator.
///
/// Read in full before the program starts rather than a line at a time,
/// because a run here is already a batch: what a program prints is collected
/// and written when it finishes, so there was never a conversation to have.
/// A carriage return in front of the newline goes with it, since which one a
/// line ends with is a fact about the machine the input was typed on.
fn read_standard_input() -> io::Result<Vec<String>> {
    let mut text = String::new();
    io::stdin().read_to_string(&mut text)?;
    Ok(lines_of_input(&text))
}

/// Splits complete input into lines without terminators.
///
/// Empty input has no lines, while one newline is a single empty line. The
/// two used to be conflated after stripping the trailing newline, making
/// `Io.line` report no input for a blank line typed on its own.
fn lines_of_input(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    if body.is_empty() {
        return vec![String::new()];
    }
    body.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
        .collect()
}

/// Why `main` cannot be called as the entry point, if its signature is wrong.
///
/// The runner hands every parameter the one `System` capability, so a
/// parameter declared `Int` received a capability. The interpreter then
/// stopped inside a checked program with a "check has a hole" message, and
/// the compiled backend passed the capability's handle as an integer into
/// arithmetic. `main` may therefore take no parameters or one `System`;
/// other parameter lists are refused before either engine runs.
fn main_signature_problem(checked: &Checked) -> Option<String> {
    let function = checked.module.items.iter().find_map(|item| match item {
        Item::Function(function) if function.sig.name.name == "main" => Some(function),
        _ => None,
    })?;
    let params = &function.sig.params;
    if params.is_empty() {
        return None;
    }
    if params.len() != 1 {
        return Some(format!(
            "`main` takes no parameters or one `System`, and this one takes {}",
            params.len()
        ));
    }
    let param = &params[0];
    let is_system = match &param.ty {
        Some(deed_ast::Type::Named { name, args, .. }) if args.is_empty() => checked
            .resolutions
            .resolution(name.span)
            .is_some_and(|def| {
                let data = checked.resolutions.def(def);
                data.kind.describe() == "builtin" && data.name == "System"
            }),
        _ => false,
    };
    if is_system {
        None
    } else {
        Some("`main`'s only parameter must be `System`, and this one is not".to_string())
    }
}

/// Calls `main`, handing it the one `System` there is.
///
/// Exactly one is required. Two entry points in one invocation is not a
/// program with a choice, it is a question about which one was meant, and
/// guessing is worse than asking.
fn run_main(
    out: &mut impl Write,
    sources: &SourceMap,
    checks: &[Checked],
    subject: usize,
    grants: &Grants<'_>,
    runtime_profile: bool,
) -> io::Result<Option<bool>> {
    let root = match grants.dir {
        Some(dir) => dir.to_path_buf(),
        None => std::env::current_dir()?,
    };
    let reach = deed_rt::Reach::granting(grants.allow);
    let arguments = grants.arguments;
    let environment = granted_environment(grants.env);

    // Every checked module, so a call that goes through an import has a body
    // to walk into. The interpreter used to be handed one module and stopped
    // at the first call that left it.
    let program = deed_driver::program_of(checks);

    let mut runs = Vec::new();
    // Only the files that were named. A library pulled in because an import
    // needed it is not an answer to "which program did you mean".
    for checked in &checks[..subject.min(checks.len())] {
        if let Some(problem) = main_signature_problem(checked) {
            eprintln!("error: {problem}");
            return Ok(None);
        }
        let input = if reads_input(checked) {
            read_standard_input()?
        } else {
            Vec::new()
        };
        let given = deed_interp::Given {
            arguments,
            reach: Some(&reach),
            input: &input,
            environment: &environment,
        };
        let run =
            deed_interp::run_main_given(&program, checked.file, &root, &given, runtime_profile);
        if let Some(run) = run {
            runs.push((sources.file(checked.file).name().to_string(), run));
        }
    }

    if runs.is_empty() {
        eprintln!("error: {}", deed_driver::NOTHING_TO_RUN);
        return Ok(None);
    }
    if runs.len() > 1 {
        let names: Vec<&str> = runs.iter().map(|(name, _)| name.as_str()).collect();
        eprintln!("error: more than one `main`, in {}", names.join(" and "));
        return Ok(None);
    }

    let (_, run) = runs.remove(0);
    for line in &run.output {
        writeln!(out, "{line}")?;
    }
    if runtime_profile && let Some(profile) = &run.profile {
        report_runtime_profile(out, profile)?;
    }
    match &run.result {
        Ok(deed_interp::Value::Result { ok: false, value }) => {
            writeln!(out, "error: {}", display_main_error(value))?;
            Ok(Some(false))
        }
        Ok(_) => Ok(Some(true)),
        Err(failure) => {
            writeln!(out, "{}", render_human(sources, failure))?;
            Ok(Some(false))
        }
    }
}

/// How a `main`'s error payload is shown to a person.
fn display_main_error(value: &deed_interp::Value) -> String {
    match value {
        deed_interp::Value::Str(text) => text.to_string(),
        other => other.to_string(),
    }
}

/// Reads a compiled `main`'s `Result` answer, if it returned an `err`.
fn compiled_main_error(
    program: &deed_mir::Program,
    answer: Option<&deed_codegen::Value>,
    memory: &[u8],
) -> Option<String> {
    let id = program.find("main")?;
    let deed_mir::Ty::Aggregate(layout_id) = &program.function(id).ret else {
        return None;
    };
    let layout = program.layouts.get(layout_id.0)?;
    if !layout.name.starts_with("Result<") {
        return None;
    }
    let word = match answer? {
        deed_codegen::Value::I64(word) => *word,
        deed_codegen::Value::I32(word) => *word as i64,
    };
    let at = usize::try_from(word).ok()?;
    let tag = usize::try_from(property_word(memory, at)?).ok()?;
    let variant = layout.variants.get(tag)?;
    if variant.name != "err" {
        return None;
    }
    let field = variant.fields.first()?;
    let slot = at.checked_add(deed_codegen::layout::field_offset(layout.is_tagged(), 0) as usize)?;
    let payload = property_word(memory, slot)?;
    match decode_property_word(program, &field.ty, payload, memory, None, &[(); 65]) {
        Some(value) => Some(display_main_error(&value)),
        None => Some("the program returned an error".to_string()),
    }
}

fn report_runtime_profile(out: &mut impl Write, profile: &RuntimeProfile) -> io::Result<()> {
    writeln!(
        out,
        "runtime profile: {:.2}ms total",
        profile.total.as_secs_f64() * 1000.0
    )?;
    writeln!(
        out,
        "  {:<28} {:>5} {:>10} {:>10} {:>10}",
        "function", "calls", "total", "contract", "handler"
    )?;

    let mut functions: Vec<_> = profile.functions.iter().collect();
    functions.sort_by_key(|function| std::cmp::Reverse(function.total));

    for function in functions {
        let name = format!("{}/{}", function.module, function.function);
        writeln!(
            out,
            "  {:<28} {:>5} {:>8.2}ms {:>8.2}ms {:>8.2}ms",
            name,
            function.calls,
            function.total.as_secs_f64() * 1000.0,
            function.contract.as_secs_f64() * 1000.0,
            function.handler.as_secs_f64() * 1000.0
        )?;
    }

    Ok(())
}

/// Runs every test in every file that was named. Returns whether they all
/// passed.
///
/// Named, rather than every file compiled: a library pulled in because an
/// import needed it has its own tests and they are not the ones you asked to
/// run.
fn run_tests(
    out: &mut impl Write,
    sources: &SourceMap,
    checks: &[Checked],
    subject: usize,
) -> io::Result<bool> {
    let mut passed = 0usize;
    let mut failed = Vec::new();
    let program = deed_driver::program_of(checks);

    for checked in &checks[..subject.min(checks.len())] {
        let outcomes = deed_interp::run_tests(&program, checked.file);
        let properties = deed_interp::run_properties(
            &program,
            checked.file,
            &checked.module,
            &checked.resolutions,
            PropertyConfig::default(),
        );
        if outcomes.is_empty() && properties.is_empty() {
            continue;
        }

        writeln!(out, "{}", sources.file(checked.file).name())?;
        for outcome in outcomes {
            match outcome.failure {
                None => {
                    passed += 1;
                    writeln!(out, "  ok    {}", outcome.name)?;
                }
                Some(diagnostic) => {
                    writeln!(out, "  FAIL  {}", outcome.name)?;
                    failed.push((outcome.name, diagnostic));
                }
            }
        }

        // Generated from the contract rather than written by hand, so they are
        // labelled that way. Nobody should have to wonder where a failing test
        // they never wrote came from.
        for property in properties {
            let label = format!("property {} ({} cases)", property.function, property.cases);
            match property.failure {
                None => {
                    passed += 1;
                    writeln!(out, "  ok    {label}")?;
                }
                Some(diagnostic) => {
                    writeln!(out, "  FAIL  {label}")?;
                    failed.push((label, diagnostic));
                }
            }
        }
    }

    if passed == 0 && failed.is_empty() {
        writeln!(out, "no tests found")?;
        return Ok(true);
    }

    for (name, diagnostic) in &failed {
        writeln!(out, "\n{name}\n{}", render_human(sources, diagnostic))?;
    }

    writeln!(out, "\n{passed} passed, {} failed", failed.len())?;

    Ok(failed.is_empty())
}

/// Runs every test block that the compiled backend can lower and compile.
///
/// Test blocks the backend cannot lower are skipped, because the backend
/// compiles a subset of the language on purpose, and every one of them is
/// named on the way past. Skipping quietly was the mistake: a run that drops
/// twenty-seven of a hundred and thirty-eight blocks and then prints how many
/// passed reads exactly like a run that had a hundred and eleven to begin
/// with, and a file the backend refused outright read like a file with no
/// tests in it.
///
/// Each `assert refuses` probe is called and must produce a contract-failure
/// trap. Any other outcome (no trap, or a different kind of trap) is a
/// failure. The body function must not trap at all.
fn run_compiled_tests(
    out: &mut impl Write,
    sources: &SourceMap,
    checks: &[Checked],
    subject: usize,
) -> io::Result<bool> {
    let mut passed = 0usize;
    let mut failed: Vec<(String, String)> = Vec::new();
    let mut ran = 0usize;
    let mut skipped: Vec<String> = Vec::new();
    let program = deed_driver::program_of(checks);

    for (at, checked) in checks[..subject.min(checks.len())].iter().enumerate() {
        let name = sources.file(checked.file).name().to_string();
        let lowered = match deed_mir::lower_with_tests_alongside(
            &checked.module,
            &checked.resolutions,
            &checked.types,
            &alongside(checks, at),
        ) {
            Ok(p) => p,
            Err(why) => {
                skipped.push(format!("{name}: {why}"));
                continue;
            }
        };

        for block in &lowered.skipped_tests {
            skipped.push(format!("{name}: test {:?}: {}", block.name, block.why));
        }

        let has_properties = checked.module.items.iter().any(|item| {
            matches!(item, deed_ast::Item::Function(function) if deed_interp::is_testable(function, &checked.module, &checked.resolutions))
        });
        if lowered.tests.is_empty() && !has_properties {
            continue;
        }

        let compiled = match deed_codegen::compile(&lowered) {
            Ok(m) => m,
            Err(why) => {
                skipped.push(format!("{name}: {why}"));
                continue;
            }
        };

        writeln!(out, "{}", sources.file(checked.file).name())?;

        for test in &lowered.tests {
            ran += 1;
            let label = &test.name;
            let mut ok = true;

            // The body must complete without trapping.
            if let Err(trap) = deed_codegen::call(&compiled, &test.body, &[]) {
                failed.push((label.clone(), format!("body trapped: {trap}")));
                ok = false;
            }

            // Each `assert refuses` probe must get a contract-failure trap.
            if ok {
                for probe in &test.refuses {
                    match deed_codegen::call(&compiled, probe, &[]) {
                        Err(deed_codegen::Trap::Failed { code, .. })
                            if is_compiled_contract_failure(&code) => {}
                        Ok(_) => {
                            failed.push((
                                label.clone(),
                                "an `assert refuses` expression did not fail".to_string(),
                            ));
                            ok = false;
                            break;
                        }
                        Err(other) => {
                            failed.push((
                                label.clone(),
                                format!("an `assert refuses` probe trapped unexpectedly: {other}"),
                            ));
                            ok = false;
                            break;
                        }
                    }
                }
            }

            if ok {
                passed += 1;
                writeln!(out, "  ok    {label}")?;
            } else {
                writeln!(out, "  FAIL  {label}")?;
            }
        }

        let mut reference = PropertyInterpreter::new(&program, checked.file);
        let properties = deed_interp::run_properties_with(
            &program,
            checked.file,
            &checked.module,
            &checked.resolutions,
            PropertyConfig::default(),
            |function, values| {
                compiled_property_attempt(
                    checked.file,
                    &lowered,
                    &compiled,
                    &mut reference,
                    function,
                    values,
                )
            },
        );
        for property in properties {
            ran += 1;
            let label = format!("property {} ({} cases)", property.function, property.cases);
            match property.failure {
                None => {
                    passed += 1;
                    writeln!(out, "  ok    {label}")?;
                }
                Some(diagnostic) => {
                    writeln!(out, "  FAIL  {label}")?;
                    failed.push((label, render_human(sources, &diagnostic)));
                }
            }
        }
    }

    if ran == 0 {
        writeln!(out, "no tests found in the compiled backend")?;
        report_skipped(out, &skipped)?;
        return Ok(true);
    }

    for (name, reason) in &failed {
        writeln!(out, "\n{name}\n{reason}")?;
    }

    writeln!(out, "\n{passed} passed, {} failed", failed.len())?;
    report_skipped(out, &skipped)?;

    Ok(failed.is_empty())
}

/// Names everything the compiled path did not get to.
///
/// The count comes first because it is the number a reader is comparing
/// against the interpreter's, and the reasons follow because a reader who
/// wants to know why is looking at one of them.
fn report_skipped(out: &mut impl Write, skipped: &[String]) -> io::Result<()> {
    if skipped.is_empty() {
        return Ok(());
    }
    writeln!(
        out,
        "{} not compiled, so {} not run",
        skipped.len(),
        match skipped.len() {
            1 => "it was",
            _ => "they were",
        }
    )?;
    for reason in skipped {
        writeln!(out, "  {reason}")?;
    }
    Ok(())
}

/// Whether a diagnostic code from the compiled backend counts as a contract
/// failure, which is what `assert refuses` expects.
///
/// Mirrors the interpreter's `is_contract_failure` check.
fn is_compiled_contract_failure(code: &str) -> bool {
    // DEED6002 = PRECONDITION_FAILED
    // DEED6003 = POSTCONDITION_FAILED  (not yet compiled, included for when it is)
    // DEED6004 = REFINEMENT_FAILED     (not yet compiled, included for when it is)
    matches!(code, "DEED6002" | "DEED6003" | "DEED6004")
}

fn report_human(
    out: &mut impl Write,
    sources: &SourceMap,
    checks: &[Checked],
    obligations: bool,
    timings: bool,
) -> io::Result<()> {
    for checked in checks {
        for diagnostic in &checked.diagnostics {
            writeln!(out, "{}", render_human(sources, diagnostic))?;
        }
    }

    if obligations {
        report_obligations(out, sources, checks)?;
    }
    if timings {
        report_timings(out, checks)?;
    }

    let errors: usize = checks.iter().map(Checked::error_count).sum();
    let warnings: usize = checks.iter().map(Checked::warning_count).sum();
    if errors > 0 || warnings > 0 {
        writeln!(
            out,
            "{}, {}",
            plural(errors, "error"),
            plural(warnings, "warning")
        )?;
    }

    Ok(())
}

/// Wall time per pass, summed over every file.
///
/// P9 says check latency is budgeted. A budget nobody measures is a wish, so
/// this is here to make the claim something a reader can check rather than
/// take on faith. It is wall time on one machine and it says so.
fn report_timings(out: &mut impl Write, checks: &[Checked]) -> io::Result<()> {
    let mut total = deed_driver::Timings::default();
    for checked in checks {
        total.lex += checked.timings.lex;
        total.parse += checked.timings.parse;
        total.resolve += checked.timings.resolve;
        total.typeck += checked.timings.typeck;
        total.effects += checked.timings.effects;
    }

    let whole = total.total();
    writeln!(
        out,
        "timings: {:.2}ms over {}",
        whole.as_secs_f64() * 1000.0,
        plural(checks.len(), "file")
    )?;
    for (name, elapsed) in total.passes() {
        let share = if whole.is_zero() {
            0.0
        } else {
            elapsed.as_secs_f64() / whole.as_secs_f64() * 100.0
        };
        writeln!(
            out,
            "  {name:<8} {:>8.2}ms  {share:>4.0}%",
            elapsed.as_secs_f64() * 1000.0
        )?;
    }

    Ok(())
}

fn report_obligations(
    out: &mut impl Write,
    sources: &SourceMap,
    checks: &[Checked],
) -> io::Result<()> {
    let proven: usize = checks.iter().map(|c| c.obligations_at(Tier::Proven)).sum();
    let tested: usize = checks.iter().map(|c| c.obligations_at(Tier::Tested)).sum();
    let guarded: usize = checks.iter().map(|c| c.obligations_at(Tier::Guarded)).sum();

    writeln!(
        out,
        "obligations: {proven} proven, {tested} tested, {guarded} guarded"
    )?;

    for checked in checks {
        let name = sources.file(checked.file).name();
        for ObligationReport {
            tier,
            span,
            subject,
            reason,
        } in &checked.obligations
        {
            let location = sources.file(checked.file).location(span.start);
            let why = match reason {
                Some(reason) => format!("  ({})", reason.text()),
                None => String::new(),
            };
            writeln!(
                out,
                "  {:<8} {name}:{}:{}  {subject}{why}",
                tier.name(),
                location.line,
                location.column
            )?;
        }
    }

    Ok(())
}

fn report_json(
    out: &mut impl Write,
    sources: &SourceMap,
    checks: &[Checked],
    obligations: bool,
    timings: bool,
) -> io::Result<()> {
    write!(
        out,
        "{}",
        deed_driver::json_report_with_timings(sources, checks, obligations, timings)
    )
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("{count} {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// Adds the files an import needs, working out where they are from what they
/// are called.
///
/// A module's name says where it lives: a module named `a/b` is at
/// `<root>/a/b.deed`. The root is not configured anywhere and there is no
/// search path. It comes from a file that was named on the command line: take
/// its own module path off the end of its own file path, and what is left is
/// the root. `examples/todo.deed` saying `module examples/todo` puts the root
/// at the directory holding `examples`.
///
/// That rule is not new. Every file in this repository has always been laid
/// out that way, and until now nothing said so out loud, so a program that
/// imported anything could not be run by naming its own file.
///
/// A `deed.manifest` file in a root adds component roots from other source
/// trees. Those roots are searched only after the roots derived from the named
/// files have been asked and have not answered. The manifest cannot change what
/// a module means; it can only say where to look.
///
/// One thing is not under a root: a module that ships inside the compiler.
/// Those are looked at only after every root has been asked. [`deed_driver::
/// resolve_inputs`] is the rule shared with the language server and future
/// dependency resolution: a file called `std/string.deed` sitting under
/// somebody's own root is the one that wins. Nobody should have to know which
/// is which, and the one that is right there is the one they can read.
fn resolve_imports(
    files: &mut Vec<PathBuf>,
    shipped: &mut Vec<&'static str>,
    manifests: &mut Vec<(String, String, Vec<deed_diagnostics::Diagnostic>)>,
) -> io::Result<()> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut component_roots: Vec<PathBuf> = Vec::new();
    // Files whose bytes were fetched and verified, which are named by their
    // own `module` line rather than by where they sit, so they are handed to
    // the compiler directly instead of becoming a root to search.
    let mut fetched: Vec<PathBuf> = Vec::new();
    let mut known_roots: HashSet<PathBuf> = HashSet::new();
    let mut new_files: Vec<PathBuf> = Vec::new();
    let mut known_files: HashSet<PathBuf> = files.iter().cloned().collect();

    // Read the texts of the initially named files. Two things come from this:
    // the seed texts for resolve_inputs, and the roots that the find closure
    // will use to locate imports on disk.
    let mut seed_texts: Vec<String> = Vec::new();
    for path in files.iter() {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if let Some((module, _)) = deed_driver::imports_of(&text)
            && let Some(root) = root_of(path, &module)
            && known_roots.insert(root.clone())
        {
            read_manifest(&root, &mut component_roots, &mut fetched, manifests);
            roots.push(root);
        }
        seed_texts.push(text);
    }

    // A fetched module joins the seeds rather than becoming a root to search.
    // It is named by its own `module` line and its bytes live under a hash, so
    // there is no directory whose shape could say what it is called, and its
    // own imports have to be resolved the same way the named files' are.
    for path in std::mem::take(&mut fetched) {
        if !known_files.insert(path.clone()) {
            continue;
        }
        seed_texts.push(std::fs::read_to_string(&path).unwrap_or_default());
        files.push(path);
    }

    // The finder: look for each needed module on disk, under every root the
    // seeds have established. When a new file is found, its own root may extend
    // the search for its own imports in the next round.
    let (_, found_shipped) = deed_driver::resolve_inputs(
        seed_texts.iter().map(String::as_str),
        |module: &str| -> Option<(String, String)> {
            let search_roots: Vec<PathBuf> = roots
                .iter()
                .chain(component_roots.iter())
                .cloned()
                .collect();
            for root in search_roots {
                let mut candidate = root;
                for segment in module.split('/') {
                    candidate.push(segment);
                }
                candidate.set_extension("deed");

                if !candidate.is_file() {
                    continue;
                }

                // A file already in the named set or found this run counts as
                // resolved even if we do not add it again.
                if known_files.contains(&candidate) {
                    // Return a non-None to prevent the shipped-module table
                    // from being tried for a module that lives on disk.
                    let text = std::fs::read_to_string(&candidate).unwrap_or_default();
                    return Some((display_path(&candidate), text));
                }

                let Ok(text) = std::fs::read_to_string(&candidate) else {
                    continue;
                };
                if let Some((m, _)) = deed_driver::imports_of(&text)
                    && let Some(new_root) = root_of(&candidate, &m)
                    && known_roots.insert(new_root.clone())
                {
                    read_manifest(&new_root, &mut component_roots, &mut fetched, manifests);
                    roots.push(new_root);
                }
                known_files.insert(candidate.clone());
                new_files.push(candidate.clone());
                return Some((display_path(&candidate), text));
            }
            None
        },
    );

    files.extend(new_files);
    // A manifest a component root brought with it is read while the finder
    // runs, so anything it fetched arrives after the seeds were built. Those
    // are compiled, and their own imports are resolved on the next invocation
    // rather than this one, which is a limit worth having written down.
    for path in fetched {
        if known_files.insert(path.clone()) {
            files.push(path);
        }
    }
    *shipped = found_shipped;
    Ok(())
}

/// Reads a `deed.manifest` from `root`, if one exists, adding its component
/// roots to `component_roots` and collecting any parse diagnostics.
///
/// An absent manifest is silently ignored. An unreadable one is silently
/// ignored too; the error message for that is better coming from the OS than
/// from a detour through the diagnostic system.
fn read_manifest(
    root: &Path,
    component_roots: &mut Vec<PathBuf>,
    fetched: &mut Vec<PathBuf>,
    manifests: &mut Vec<(String, String, Vec<deed_diagnostics::Diagnostic>)>,
) {
    let manifest_path = root.join("deed.manifest");
    let Ok(text) = std::fs::read_to_string(&manifest_path) else {
        return;
    };

    let name = display_path(&manifest_path);

    let mut sources = deed_diagnostics::SourceMap::new();
    let file = sources.add(name.clone(), text.clone());
    let mut parsed = deed_driver::parse_manifest(file, &text);

    for component in &parsed.components {
        let resolved = if component.path.is_absolute() {
            component.path.clone()
        } else {
            root.join(&component.path)
        };
        if component_roots.contains(&resolved) {
            continue;
        }
        component_roots.push(resolved);
    }

    for module in &parsed.modules {
        match retrieve(module) {
            Ok(path) => {
                if !fetched.contains(&path) {
                    fetched.push(path);
                }
            }
            Err(why) => parsed.diagnostics.push(
                deed_diagnostics::Diagnostic::error(
                    deed_driver::codes::MODULE_NOT_FETCHED,
                    file,
                    module.span,
                    why,
                )
                .with_primary_label("this module was not obtained")
                .with_note(
                    "the cache is keyed by the hash, so bytes that do not match are bytes \
                     for a different dependency and are never stored",
                ),
            ),
        }
    }

    if parsed.diagnostics.is_empty() {
        return;
    }
    manifests.push((name, text, parsed.diagnostics));
}

/// The path of a declared module's bytes, fetching them if the cache has none.
///
/// Offline first, and that is the whole shape: the cache is keyed by the hash
/// the manifest states, so a hit means the bytes are already known to be the
/// right ones and nothing goes over the network. A build that has run once
/// runs again on an aeroplane.
fn retrieve(module: &deed_driver::FetchedModule) -> Result<PathBuf, String> {
    let cache = deed_fetch::Cache::platform_default()
        .map_err(|why| format!("the dependency cache could not be opened: {why}"))?;
    if cache.contains(&module.hash) {
        let path = cache.path(&module.hash);
        // A cache entry is only the expected bytes if its contents still hash
        // to the name. A corrupt or tampered entry is treated as a miss and
        // fetched again, rather than compiled under a digest it no longer has.
        if let Ok(cached) = std::fs::read(&path)
            && deed_fetch::verify::verify(&module.hash, &cached).is_ok()
        {
            return Ok(path);
        }
    }

    let bytes = read_location(&module.url)?;
    deed_fetch::verify_and_cache(&cache, &module.hash, &bytes).map_err(|why| match why {
        deed_fetch::FetchError::HashMismatch(mismatch) => format!(
            "`{}` answered with bytes that hash to {}, and the manifest says {}",
            module.url, mismatch.actual, module.hash
        ),
        other => format!("`{}` could not be cached: {other}", module.url),
    })
}

/// The bytes at a location, which is a URL or a path.
///
/// A path is here because a dependency being developed alongside its user is
/// the ordinary case, and asking somebody to publish before they can test is
/// the thing that makes people vendor instead. The hash is checked either way,
/// so a local file is not a way around the check.
fn read_location(url: &str) -> Result<Vec<u8>, String> {
    if url.starts_with("file://") {
        // A file URL is a URI, not a path with a prefix cut off. Cutting it
        // left `/C:/...` on Windows, kept `%20` escapes literal, and treated
        // `file://host/path` as a relative path. Reuse the language server's
        // one file-URI decoder rather than write a second one.
        let path = deed_lsp::uri::to_path(url)
            .ok_or_else(|| format!("`{url}` is not a local file URL"))?;
        return std::fs::read(&path).map_err(|why| format!("`{url}` could not be read: {why}"));
    }
    if !url.contains("://") {
        return std::fs::read(url).map_err(|why| format!("`{url}` could not be read: {why}"));
    }

    let reach = deed_rt::Reach::granting([location_authority(url)]);
    let target = deed_rt::reach::resolve(&reach, url).map_err(|refused| refused.message(url))?;
    let answer = deed_rt::request(&target, "GET", None)?;
    if !(200..300).contains(&answer.status) {
        return Err(format!("`{url}` answered {}", answer.status));
    }
    Ok(answer.body.into_bytes())
}

/// The host a fetch is allowed to reach, which is the one its own URL names.
///
/// A `Reach` is granted rather than assumed even here, because the rule that
/// decides what a URL may reach should have one implementation and this is a
/// caller of it rather than an exception to it.
fn location_authority(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#'])
        .next()
        .unwrap_or(rest)
        .to_string()
}

/// The directory a module path is relative to, when the file is where its name
/// says it should be.
///
/// `None` when it is not, which is a file that cannot say where anything else
/// lives and so is not asked.
fn root_of(path: &Path, module: &str) -> Option<PathBuf> {
    let mut root = path.to_path_buf();
    root.set_extension("");

    for segment in module.split('/').rev() {
        if root.file_name()?.to_str()? != segment {
            return None;
        }
        root.pop();
    }
    Some(root)
}

/// Forward slashes everywhere, so output does not depend on the platform.
fn display_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Builds the list of lock entries for a completed compilation.
///
/// Local file entries are hashed from disk using the display path. Shipped
/// module entries are hashed from the embedded source text. The order is
/// local files first (sorted, as they were compiled), then shipped modules.
fn build_lock_entries(files: &[PathBuf], shipped: &[&'static str]) -> Vec<lock::Entry> {
    let mut entries = Vec::new();

    for path in files {
        let display = display_path(path);
        match lock::entry_for_file(path, &display) {
            Ok(entry) => entries.push(entry),
            Err(_) => {
                // The file was readable during compilation, so this path is
                // only reached if it disappears in the window between. Skip
                // it: the lock will not list it, and a subsequent --locked
                // check will find it missing from the file system.
            }
        }
    }

    for module in shipped {
        if let Some(source) = deed_driver::shipped_source(module) {
            entries.push(lock::entry_for_shipped(module, source));
        }
    }

    entries
}

fn collect(path: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let metadata = std::fs::metadata(path)?;

    if metadata.is_file() {
        out.push(path.to_path_buf());
        return Ok(());
    }

    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let entry_path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();

        // Nothing good has ever come out of walking into these.
        if name.starts_with('.') || name == "target" {
            continue;
        }

        if entry.file_type()?.is_dir() {
            collect(&entry_path, out)?;
        } else if entry_path.extension().is_some_and(|ext| ext == "deed") {
            out.push(entry_path);
        }
    }

    Ok(())
}

#[cfg(test)]
mod input_tests {
    use super::*;

    fn checked_of(source: &str) -> Checked {
        let mut sources = SourceMap::new();
        let file = sources.add("test.deed", source.to_string());
        deed_driver::check(&sources, file)
    }

    fn main_using(row: &str, body: &str) -> String {
        format!("module a\n\nfn main(sys: System) -> Int\n  uses\n{row}{{\n{body}\n    0\n}}\n")
    }

    /// The rule, in the direction that grants.
    #[test]
    fn a_main_that_says_it_reads_a_line_reads_input() {
        let checked = checked_of(&main_using(
            "    Io.line,\n",
            "    let _ = Io.line(sys.console)",
        ));
        assert!(reads_input(&checked));
    }

    /// And in the direction that is the whole point: a program that never
    /// mentions input is never left waiting for it.
    #[test]
    fn a_main_that_writes_and_nothing_else_reads_no_input() {
        let checked = checked_of(&main_using(
            "    Io.write,\n",
            "    Io.write(sys.console, \"x\")",
        ));
        assert!(!reads_input(&checked));
    }

    /// `Io` is not enough and `line` is not enough. Either half on its own
    /// would let a row about something else decide this.
    #[test]
    fn another_effect_with_an_operation_of_the_same_name_is_not_it() {
        let source = "module a\n\n\
             effect Reader {\n    fn line() -> String\n}\n\n\
             fn main(sys: System) -> Int\n  uses\n    Reader.line,\n    Io.write,\n{\n    \
             Io.write(sys.console, Reader.line())\n    0\n}\n";
        assert!(!reads_input(&checked_of(source)));
    }

    /// The row that decides is `main`'s. A function further down the file
    /// reading a line says what that function does, not what the program was
    /// started with.
    #[test]
    fn a_row_on_a_function_that_is_not_main_does_not_decide_it() {
        let source = "module a\n\n\
             fn ask(console: Console) -> Result<String, String>\n  uses\n    Io.line,\n{\n    \
             Io.line(console)\n}\n\n\
             fn main(sys: System) -> Int\n  uses\n    Io.write,\n{\n    \
             Io.write(sys.console, \"x\")\n    0\n}\n";
        assert!(!reads_input(&checked_of(source)));
    }

    /// `uses Io.*` is every operation, and this is one of them.
    #[test]
    fn a_row_naming_the_whole_effect_includes_reading() {
        let checked = checked_of(&main_using(
            "    Io.*,\n",
            "    Io.write(sys.console, \"x\")",
        ));
        assert!(reads_input(&checked));
    }
}

#[cfg(test)]
mod crossing_tests {
    use super::*;
    use deed_codegen::adapter::Cross;

    /// Which types have a crossing, and which are refused so the component is
    /// not written rather than written wrongly.
    ///
    /// `crates/deed-codegen/component.mjs` calls the result of this through a
    /// real component runtime, but it runs under Node and the mutation gate
    /// does not, so the mapping needs saying here too.
    #[test]
    fn a_list_of_numbers_crosses_and_a_list_of_anything_else_does_not() {
        assert_eq!(crossing(&deed_mir::Ty::Bool), Some(Cross::Bool));
        assert_eq!(crossing(&deed_mir::Ty::Int), Some(Cross::Signed64));
        assert_eq!(crossing(&deed_mir::Ty::Str), Some(Cross::Text));
        assert_eq!(
            crossing(&deed_mir::Ty::List(Box::new(deed_mir::Ty::Int))),
            Some(Cross::Numbers)
        );

        // A canonical `bool` is one byte and a slot here is eight, and a
        // string is a pointer and a length per element. Both need a loop
        // nothing writes.
        for element in [deed_mir::Ty::Str, deed_mir::Ty::Bool] {
            assert_eq!(
                crossing(&deed_mir::Ty::List(Box::new(element.clone()))),
                None,
                "a list of {element:?}"
            );
        }
        assert_eq!(crossing(&deed_mir::Ty::Capability), None);
        assert_eq!(crossing(&deed_mir::Ty::Unit), None);
    }
}

#[cfg(test)]
mod manifest_tests {
    use super::*;

    fn temporary_root(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "deed-manifest-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ))
    }

    #[test]
    fn repeated_component_roots_are_added_once() {
        let root = temporary_root("dedup");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("deed.manifest"),
            "component ../shared\ncomponent ../shared\n",
        )
        .unwrap();

        let mut component_roots = Vec::new();
        let mut fetched = Vec::new();
        let mut manifests = Vec::new();
        read_manifest(&root, &mut component_roots, &mut fetched, &mut manifests);

        assert_eq!(component_roots, [root.join("../shared")]);
        assert!(manifests.is_empty());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn invalid_manifest_diagnostics_are_retained() {
        let root = temporary_root("diagnostic");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("deed.manifest"), "component\n").unwrap();

        let mut component_roots = Vec::new();
        let mut fetched = Vec::new();
        let mut manifests = Vec::new();
        read_manifest(&root, &mut component_roots, &mut fetched, &mut manifests);

        assert!(component_roots.is_empty());
        assert_eq!(manifests.len(), 1);
        assert_eq!(
            manifests[0].2[0].code,
            deed_driver::codes::MISSING_COMPONENT_PATH
        );
        std::fs::remove_dir_all(root).ok();
    }

    /// A module whose bytes are somewhere else is fetched, checked and used.
    ///
    /// Written against a local file rather than a server, because what is held
    /// here is that the hash decides: the same path with the wrong hash is
    /// refused, and neither answer depends on a network.
    #[test]
    fn a_module_is_taken_from_where_it_says_and_checked_against_its_hash() {
        let root = temporary_root("fetched");
        std::fs::create_dir_all(&root).unwrap();
        let source = "module far/away\n\nfn answer() -> Int { 42 }\n";
        let elsewhere = root.join("elsewhere.txt");
        std::fs::write(&elsewhere, source).unwrap();
        let digest = deed_fetch::sha256::hex(&deed_fetch::sha256::sha256(source.as_bytes()));

        std::fs::write(
            root.join("deed.manifest"),
            format!("module {} sha256:{digest}\n", elsewhere.display()),
        )
        .unwrap();

        let mut component_roots = Vec::new();
        let mut fetched = Vec::new();
        let mut manifests = Vec::new();
        read_manifest(&root, &mut component_roots, &mut fetched, &mut manifests);

        assert!(manifests.is_empty(), "{manifests:?}");
        assert_eq!(fetched.len(), 1);
        assert_eq!(std::fs::read_to_string(&fetched[0]).unwrap(), source);

        // The same bytes under a hash that is not theirs are refused, and
        // nothing is handed back to be compiled.
        std::fs::write(
            root.join("deed.manifest"),
            format!("module {} sha256:{}\n", elsewhere.display(), "0".repeat(64)),
        )
        .unwrap();
        let mut component_roots = Vec::new();
        let mut fetched = Vec::new();
        let mut manifests = Vec::new();
        read_manifest(&root, &mut component_roots, &mut fetched, &mut manifests);

        assert!(fetched.is_empty());
        assert_eq!(manifests.len(), 1);
        assert_eq!(
            manifests[0].2[0].code,
            deed_driver::codes::MODULE_NOT_FETCHED
        );
        std::fs::remove_dir_all(root).ok();
    }
}

#[cfg(test)]
mod component_tests {
    use super::*;
    use deed_mir::{Field, Function, Layout, Program, Ty, Variant};

    fn all_functions(program: &Program) -> Vec<&Function> {
        program.functions.iter().collect()
    }

    fn record(name: &str, fields: Vec<(&str, Ty)>) -> Layout {
        Layout {
            name: name.to_string(),
            choice: false,
            variants: vec![Variant {
                name: name.to_string(),
                fields: fields
                    .into_iter()
                    .map(|(name, ty)| Field {
                        name: name.to_string(),
                        ty,
                    })
                    .collect(),
            }],
        }
    }

    /// What a component refuses to take across the boundary, and why.
    ///
    /// This used to be a list written here, and it did not look inside a
    /// record: `record Holder { dir: Dir }` went past it and reached the
    /// `unreachable!` in `to_wit_type`, so the compiler panicked on the one
    /// shape `design/04-capabilities.md` rests on being impossible. The
    /// answer comes from the canonical ABI now, which walks fields and
    /// variants because a host has to know how to read them.
    #[test]
    fn what_cannot_cross_the_boundary_is_refused_however_deep_it_is() {
        let mut program = Program::new();
        let holder = program.add_layout(record("Holder", vec![("dir", Ty::Capability)]));
        let boxed = program.add_layout(record("Boxed", vec![("inner", Ty::Aggregate(holder))]));

        assert_eq!(
            wit_incompatible(&Ty::Closure, &program).as_deref(),
            Some("closures cannot cross a component boundary")
        );
        assert!(wit_incompatible(&Ty::Capability, &program).is_some());

        // A list of them, and a list of a list of them.
        assert!(wit_incompatible(&Ty::List(Box::new(Ty::Closure)), &program).is_some());
        assert!(
            wit_incompatible(
                &Ty::List(Box::new(Ty::List(Box::new(Ty::Closure)))),
                &program
            )
            .is_some()
        );

        // A record holding one, and a record holding a record holding one.
        // Neither of these was refused before, and the second is the one a
        // hand-written list is least likely to remember.
        assert!(wit_incompatible(&Ty::Aggregate(holder), &program).is_some());
        assert!(wit_incompatible(&Ty::Aggregate(boxed), &program).is_some());

        // And what does cross still crosses.
        assert_eq!(
            wit_incompatible(&Ty::List(Box::new(Ty::Int)), &program),
            None
        );
        assert_eq!(wit_incompatible(&Ty::Str, &program), None);
    }

    #[test]
    fn generated_wit_has_an_exact_nested_wire_interface() {
        let mut program = Program::new();
        let inner = program.add_layout(record("Inner_Record", vec![("flag_value", Ty::Bool)]));
        let outcome = program.add_layout(Layout {
            name: "Outcome_Type".to_string(),
            choice: true,
            variants: vec![
                Variant {
                    name: "None".to_string(),
                    fields: vec![],
                },
                Variant {
                    name: "One".to_string(),
                    fields: vec![Field {
                        name: "value".to_string(),
                        ty: Ty::Int,
                    }],
                },
                Variant {
                    name: "Pair".to_string(),
                    fields: vec![
                        Field {
                            name: "text_value".to_string(),
                            ty: Ty::Str,
                        },
                        Field {
                            name: "inner".to_string(),
                            ty: Ty::Aggregate(inner),
                        },
                    ],
                },
            ],
        });
        let outer = program.add_layout(record(
            "Outer_Record",
            vec![
                ("nested", Ty::Aggregate(inner)),
                ("outcomes", Ty::List(Box::new(Ty::Aggregate(outcome)))),
            ],
        ));
        program.add_function(Function::new(
            "do_work",
            vec![Ty::Aggregate(outer), Ty::Unit],
            Ty::Aggregate(outcome),
        ));
        program.add_function(Function::new("ping", vec![], Ty::Unit));

        let mut needed = Vec::new();
        collect_layouts(&Ty::Aggregate(outer), &program, &mut needed);
        collect_layouts(&Ty::Aggregate(outcome), &program, &mut needed);
        assert_eq!(needed, [inner, outcome, outer]);

        assert_eq!(
            generate_wit("demo-module", &program, &all_functions(&program)),
            concat!(
                "package deed:demo-module;\n",
                "\n",
                "record inner-record {\n",
                "    flag-value: bool,\n",
                "}\n",
                "\n",
                "record outcome-type-pair {\n",
                "    text-value: string,\n",
                "    inner: inner-record,\n",
                "}\n",
                "variant outcome-type {\n",
                "    none,\n",
                "    one(s64),\n",
                "    pair(outcome-type-pair),\n",
                "}\n",
                "\n",
                "record outer-record {\n",
                "    nested: inner-record,\n",
                "    outcomes: list<outcome-type>,\n",
                "}\n",
                "\n",
                "world component {\n",
                "    export do-work: func(p0: outer-record) -> outcome-type;\n",
                "    export ping: func();\n",
                "}\n",
            )
        );
    }

    #[test]
    fn one_variant_with_a_different_name_is_still_a_choice() {
        let mut program = Program::new();
        let only = program.add_layout(Layout {
            name: "Solo_Choice".to_string(),
            choice: true,
            variants: vec![Variant {
                name: "Only".to_string(),
                fields: vec![Field {
                    name: "value".to_string(),
                    ty: Ty::Int,
                }],
            }],
        });
        program.add_function(Function::new(
            "choose",
            vec![Ty::Aggregate(only)],
            Ty::Aggregate(only),
        ));

        assert_eq!(
            generate_wit("solo", &program, &all_functions(&program)),
            concat!(
                "package deed:solo;\n",
                "\n",
                "variant solo-choice {\n",
                "    only(s64),\n",
                "}\n",
                "\n",
                "world component {\n",
                "    export choose: func(p0: solo-choice) -> solo-choice;\n",
                "}\n",
            )
        );
    }

    #[test]
    fn instantiated_generic_layouts_are_records_with_valid_unique_names() {
        let mut program = Program::new();
        let pair = program.add_layout(Layout {
            name: "Pair<Int, Str>".to_string(),
            choice: false,
            variants: vec![Variant {
                name: "Pair".to_string(),
                fields: vec![
                    Field {
                        name: "left".to_string(),
                        ty: Ty::Int,
                    },
                    Field {
                        name: "right".to_string(),
                        ty: Ty::Str,
                    },
                ],
            }],
        });
        let result = program.add_layout(Layout {
            name: "Result<Int, Str>".to_string(),
            choice: true,
            variants: vec![
                Variant {
                    name: "ok".to_string(),
                    fields: vec![Field {
                        name: "value".to_string(),
                        ty: Ty::Int,
                    }],
                },
                Variant {
                    name: "err".to_string(),
                    fields: vec![Field {
                        name: "value".to_string(),
                        ty: Ty::Str,
                    }],
                },
            ],
        });
        program.add_function(Function::new(
            "keep",
            vec![Ty::Aggregate(pair), Ty::Aggregate(result)],
            Ty::Aggregate(pair),
        ));

        let wit = generate_wit("generic", &program, &all_functions(&program));
        assert_eq!(
            wit,
            concat!(
                "package deed:generic;\n",
                "\n",
                "record pair-int-str {\n",
                "    left: s64,\n",
                "    right: string,\n",
                "}\n",
                "\n",
                "variant result-int-str {\n",
                "    ok(s64),\n",
                "    err(string),\n",
                "}\n",
                "\n",
                "world component {\n",
                "    export keep: func(p0: pair-int-str, p1: result-int-str) -> pair-int-str;\n",
                "}\n",
            )
        );
    }

    #[test]
    fn colliding_instantiated_layout_names_stay_distinct_inside_lists() {
        let mut program = Program::new();
        let first = program.add_layout(record("Pair<Int, Str>", vec![("left", Ty::Int)]));
        let second = program.add_layout(record("pair_int_str", vec![("middle", Ty::Str)]));
        let third = program.add_layout(record("Pair_Int_Str", vec![("right", Ty::Bool)]));
        program.add_function(Function::new(
            "keep",
            vec![
                Ty::List(Box::new(Ty::Aggregate(first))),
                Ty::Aggregate(second),
            ],
            Ty::List(Box::new(Ty::Aggregate(third))),
        ));

        let wit = generate_wit("collide", &program, &all_functions(&program));
        assert_eq!(
            wit,
            concat!(
                "package deed:collide;\n",
                "\n",
                "record pair-int-str {\n",
                "    left: s64,\n",
                "}\n",
                "\n",
                "record pair-int-str-2 {\n",
                "    middle: string,\n",
                "}\n",
                "\n",
                "record pair-int-str-3 {\n",
                "    right: bool,\n",
                "}\n",
                "\n",
                "world component {\n",
                "    export keep: func(p0: list<pair-int-str>, p1: pair-int-str-2) -> list<pair-int-str-3>;\n",
                "}\n",
            )
        );
    }

    /// A component says what it needs before it says what it offers.
    ///
    /// The failure this replaces was silent: a world listing only exports
    /// cannot be wrong, because it never claims anything, and the module it
    /// described had no import section at all and trapped when the export was
    /// called. See issue #912.
    #[test]
    fn an_effect_nothing_handles_is_an_import_in_the_world() {
        let mut program = Program::new();
        let effect = program.add_effect(deed_mir::Effect {
            name: "Random".to_string(),
            operations: vec!["roll".to_string()],
            interface: None,
        });
        let mut pick = Function::new("pick", vec![Ty::Int], Ty::Int);
        pick.body = deed_mir::Block {
            stmts: Vec::new(),
            value: deed_mir::Expr::Perform {
                effect,
                operation: 0,
                args: vec![deed_mir::Expr::Local(deed_mir::Local(0))],
                ret: Box::new(Ty::Int),
            },
        };
        program.add_function(pick);

        assert_eq!(
            generate_wit("guess", &program, &all_functions(&program)),
            concat!(
                "package deed:guess;\n",
                "\n",
                "world component {\n",
                "    import deed:random.roll;\n",
                "    export pick: func(p0: s64) -> s64;\n",
                "}\n",
            )
        );
    }

    /// The name an effect gives is the name the host is asked for, which is
    /// the whole reason to be able to write one: an interface somebody else
    /// defined does not live under `deed:`.
    #[test]
    fn the_interface_an_effect_names_is_the_one_imported() {
        let mut program = Program::new();
        let effect = program.add_effect(deed_mir::Effect {
            name: "Random".to_string(),
            operations: vec!["roll".to_string()],
            interface: Some("wasi:random/random".to_string()),
        });
        let mut pick = Function::new("pick", vec![Ty::Int], Ty::Int);
        pick.body = deed_mir::Block {
            stmts: Vec::new(),
            value: deed_mir::Expr::Perform {
                effect,
                operation: 0,
                args: vec![deed_mir::Expr::Local(deed_mir::Local(0))],
                ret: Box::new(Ty::Int),
            },
        };
        program.add_function(pick);

        let wit = generate_wit("guess", &program, &all_functions(&program));
        assert!(
            wit.contains("    import wasi:random/random.roll;\n"),
            "{wit}"
        );
        assert!(!wit.contains("deed:random"), "{wit}");
    }
}

#[cfg(test)]
mod compiled_tests {
    use super::*;
    use deed_codegen::wasm::{Func, FuncType, Ins, ValType};

    #[test]
    fn compiled_failure_codes_keep_their_diagnostic_labels() {
        let mut sources = SourceMap::new();
        let file = sources.add("test.deed", "0123456789");
        let span = deed_diagnostics::Span::new(2, 5);

        for (code, label) in [
            (deed_mir::codes::ASSERTION_FAILED, "evaluated to false"),
            (deed_mir::codes::PRECONDITION_FAILED, "precondition not met"),
            (
                deed_mir::codes::POSTCONDITION_FAILED,
                "postcondition not met",
            ),
            (deed_mir::codes::NOT_RUNNABLE, "not runnable"),
        ] {
            let trap = deed_codegen::Trap::Failed {
                code: code.to_string(),
                message: "stopped".to_string(),
                span: Some(span),
                blame_caller: false,
            };
            let diagnostic = compiled_diagnostic(file, &trap).expect("known code");
            assert_eq!(diagnostic.code, code);
            assert_eq!(diagnostic.primary.span, span);
            assert_eq!(diagnostic.primary.message, label);
        }
    }

    #[test]
    fn compiled_arguments_use_the_named_exports_signature() {
        let mut module = deed_codegen::Module::new();
        let other_ty = module.intern_type(FuncType {
            params: vec![ValType::I32],
            results: vec![],
        });
        let other = module.add_func(Func {
            type_index: other_ty,
            locals: vec![],
            body: vec![Ins::I32Const(0)],
        });
        module.export("other", other);

        let main_ty = module.intern_type(FuncType {
            params: vec![ValType::I64, ValType::I32],
            results: vec![],
        });
        let main = module.add_func(Func {
            type_index: main_ty,
            locals: vec![],
            body: vec![Ins::I64Const(0)],
        });
        module.export("main", main);

        assert_eq!(
            compiled_args(&module, "main"),
            Some(vec![
                deed_codegen::Value::I64(0),
                deed_codegen::Value::I32(0)
            ])
        );
        assert!(compiled_args(&module, "missing").is_none());
    }

    #[test]
    fn a_compiled_property_uses_the_compiled_answer() {
        let mut sources = SourceMap::new();
        let checked = deed_driver::check_text(
            &mut sources,
            "test.deed",
            "module a\n\n\
             fn same(n: Int) -> Int\n\
               ensures ok => result == n,\n\
             { n }\n",
        );
        let function = checked
            .module
            .items
            .iter()
            .find_map(|item| match item {
                deed_ast::Item::Function(function) => Some(function),
                _ => None,
            })
            .expect("the function should parse");

        let mut program = deed_interp::Program::new();
        program.add(
            checked.file,
            &checked.module,
            &checked.resolutions,
            checked.guards(),
            checked.rows(),
            checked.operators(),
        );
        let mut reference = PropertyInterpreter::new(&program, checked.file);

        let mut compiled = deed_codegen::Module::new();
        let ty = compiled.intern_type(FuncType {
            params: vec![ValType::I64],
            results: vec![ValType::I64],
        });
        let function_index = compiled.add_func(Func {
            type_index: ty,
            locals: vec![],
            body: vec![Ins::I64Const(0), Ins::Return],
        });
        compiled.export("same", function_index);

        let outcome = compiled_property_attempt(
            checked.file,
            &{
                let mut program = deed_mir::Program::new();
                program.add_function(deed_mir::Function::new(
                    "same",
                    vec![deed_mir::Ty::Int],
                    deed_mir::Ty::Int,
                ));
                program
            },
            &compiled,
            &mut reference,
            function,
            &[deed_interp::Value::Int(7)],
        );
        let PropertyAttempt::Failed(diagnostic) = outcome else {
            panic!("the deliberately different compiled answer should fail");
        };
        assert_eq!(diagnostic.code, deed_mir::codes::ASSERTION_FAILED);
    }

    #[test]
    fn a_compiled_property_reads_the_boxed_answer_from_memory() {
        let mut sources = SourceMap::new();
        let checked = deed_driver::check_text(
            &mut sources,
            "test.deed",
            "module a\n\n\
             fn maybe_one() -> Result<Int, String>\n\
               ensures ok => result == 1,\n\
             { ok(1) }\n",
        );
        let function = checked
            .module
            .items
            .iter()
            .find_map(|item| match item {
                deed_ast::Item::Function(function) => Some(function),
                _ => None,
            })
            .expect("the function should parse");

        let mut program = deed_interp::Program::new();
        program.add(
            checked.file,
            &checked.module,
            &checked.resolutions,
            checked.guards(),
            checked.rows(),
            checked.operators(),
        );
        let mut reference = PropertyInterpreter::new(&program, checked.file);

        let lowered = deed_mir::lower(&checked.module, &checked.resolutions, &checked.types)
            .expect("the function should lower");
        let mut compiled = deed_codegen::compile(&lowered).expect("the function should compile");
        let exported = compiled
            .exports
            .iter()
            .find(|(name, _)| name == "maybe_one")
            .map(|(_, index)| *index)
            .expect("the function should be exported");
        let function_index = exported as usize - compiled.imports.len();
        let answer = deed_codegen::layout::HEAP_START + 1024;
        compiled.funcs[function_index].body = vec![Ins::I64Const(answer as i64), Ins::Return];
        let mut aggregate = Vec::new();
        aggregate.extend_from_slice(&0i64.to_le_bytes());
        aggregate.extend_from_slice(&2i64.to_le_bytes());
        compiled.data.push((answer, aggregate));

        let outcome = compiled_property_attempt(
            checked.file,
            &lowered,
            &compiled,
            &mut reference,
            function,
            &[],
        );
        let PropertyAttempt::Failed(diagnostic) = outcome else {
            panic!("the deliberately different boxed answer should fail");
        };
        assert_eq!(diagnostic.code, deed_mir::codes::ASSERTION_FAILED);
    }

    #[test]
    fn a_corrupt_compiled_list_length_is_not_allocated_by_the_runner() {
        let memory = i64::MAX.to_le_bytes();
        assert!(
            decode_property_word(
                &deed_mir::Program::new(),
                &deed_mir::Ty::List(Box::new(deed_mir::Ty::Int)),
                0,
                &memory,
                None,
                &[(); 65],
            )
            .is_none()
        );
    }

    #[test]
    fn a_list_that_exactly_fills_the_remaining_memory_is_read() {
        let mut memory = Vec::new();
        memory.extend_from_slice(&1i64.to_le_bytes());
        memory.extend_from_slice(&7i64.to_le_bytes());
        assert_eq!(
            decode_property_word(
                &deed_mir::Program::new(),
                &deed_mir::Ty::List(Box::new(deed_mir::Ty::Int)),
                0,
                &memory,
                None,
                &[(); 65],
            ),
            Some(deed_interp::Value::List(std::rc::Rc::new(vec![
                deed_interp::Value::Int(7),
            ])))
        );
    }
}

#[cfg(test)]
mod stdin_tests {
    use super::lines_of_input;

    #[test]
    fn one_newline_is_one_empty_line_and_empty_input_is_none() {
        assert_eq!(lines_of_input(""), Vec::<String>::new());
        assert_eq!(lines_of_input("\n"), vec![String::new()]);
        assert_eq!(lines_of_input("\n\n"), vec![String::new(), String::new()]);
        assert_eq!(lines_of_input("a\n"), vec!["a"]);
        assert_eq!(lines_of_input("a\n\n"), vec!["a", ""]);
        assert_eq!(lines_of_input("a\r\nb\r\n"), vec!["a", "b"]);
    }
}

#[cfg(test)]
mod main_signature_tests {
    use super::*;

    #[test]
    fn a_parameterized_system_is_not_a_system() {
        let mut sources = SourceMap::new();
        let checked = deed_driver::check_text(
            &mut sources,
            "test.deed",
            "module a\n\nfn main(sys: System<Int>) -> Int { 0 }\n",
        );
        let problem = main_signature_problem(&checked).expect("this is not System");
        assert!(
            problem.contains("only parameter must be `System`"),
            "{problem}"
        );
    }
}
