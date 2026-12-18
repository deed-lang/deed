use super::*;

pub(super) fn collect_module_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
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

pub(super) fn resolve_module_set(mut files: Vec<PathBuf>) -> Result<ResolvedModuleSet, String> {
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

pub(super) fn check_module_set(
    resolved: &mut ResolvedModuleSet,
) -> Result<CheckedModuleSet, String> {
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

pub(super) fn run_check(args: CheckArgs) -> ExitCode {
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
pub(super) fn alongside(checks: &[Checked], subject: usize) -> Vec<deed_mir::Alongside<'_>> {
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
