use super::*;

pub(super) fn run_review(args: ReviewArgs) -> ExitCode {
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

pub(super) fn load_review_side(paths: &[PathBuf]) -> Result<CheckedModuleSet, String> {
    let files = collect_module_files(paths)?;
    let mut resolved = resolve_module_set(files)?;
    check_module_set(&mut resolved)
}

pub(super) fn report_review_diagnostics(label: &str, checked: &CheckedModuleSet) -> bool {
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

pub(super) fn report_review_human(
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
pub(super) fn run_new(name: &str) -> ExitCode {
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
pub(super) fn run_explain(query: &str) -> ExitCode {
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
pub(super) fn run_lsp() -> ExitCode {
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
pub(super) fn run_debug() -> ExitCode {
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
pub(super) fn run_mcp() -> ExitCode {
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
