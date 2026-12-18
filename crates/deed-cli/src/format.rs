use super::*;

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
pub(super) fn run_doc(files: &[PathBuf]) -> ExitCode {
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

pub(super) fn run_fmt(files: &[PathBuf], check_only: bool) -> ExitCode {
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

/// Applies the fixes that are certain and leaves the guesses alone.
///
/// One file at a time, because a fix is a rewrite of the file the diagnostic
/// points at and re-checking the whole set between rounds would multiply the
/// work by the number of files for no gain. The cost is that a fix which only
/// becomes available once another file is fixed needs a second run, which is
/// worth saying rather than hiding.
pub(super) fn run_fix(files: &[PathBuf], check_only: bool) -> ExitCode {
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
pub(super) fn diagnose(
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
pub(super) fn context_for(path: &Path) -> Vec<(String, String)> {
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
