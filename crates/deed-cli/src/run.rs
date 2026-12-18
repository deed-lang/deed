use super::*;

/// Whether this program's `main` says it reads what somebody typed.
///
/// Standard input is read only when the answer is yes, and that is the whole
/// rule: no guessing about whether a terminal is attached, no flag to
/// remember. The row is already the list of what a program does with the
/// outside, so it is the thing that decides what the outside hands over, and a
/// program that never says `Io.line` cannot be left waiting for input nobody
/// was going to type.
pub(super) fn reads_input(checked: &Checked) -> bool {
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
pub(super) fn granted_environment(names: &[String]) -> Vec<(String, String)> {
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
pub(super) fn read_standard_input() -> io::Result<Vec<String>> {
    let mut text = String::new();
    io::stdin().read_to_string(&mut text)?;
    Ok(lines_of_input(&text))
}

/// Splits complete input into lines without terminators.
///
/// Empty input has no lines, while one newline is a single empty line. The
/// two used to be conflated after stripping the trailing newline, making
/// `Io.line` report no input for a blank line typed on its own.
pub(super) fn lines_of_input(text: &str) -> Vec<String> {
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
pub(super) fn main_signature_problem(checked: &Checked) -> Option<String> {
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
pub(super) fn run_main(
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
pub(super) fn display_main_error(value: &deed_interp::Value) -> String {
    match value {
        deed_interp::Value::Str(text) => text.to_string(),
        other => other.to_string(),
    }
}

/// Reads a compiled `main`'s `Result` answer, if it returned an `err`.
pub(super) fn compiled_main_error(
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

pub(super) fn report_runtime_profile(
    out: &mut impl Write,
    profile: &RuntimeProfile,
) -> io::Result<()> {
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
pub(super) fn run_tests(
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
pub(super) fn run_compiled_tests(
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
pub(super) fn report_skipped(out: &mut impl Write, skipped: &[String]) -> io::Result<()> {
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
pub(super) fn is_compiled_contract_failure(code: &str) -> bool {
    // DEED6002 = PRECONDITION_FAILED
    // DEED6003 = POSTCONDITION_FAILED  (not yet compiled, included for when it is)
    // DEED6004 = REFINEMENT_FAILED     (not yet compiled, included for when it is)
    matches!(code, "DEED6002" | "DEED6003" | "DEED6004")
}

pub(super) fn report_human(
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
pub(super) fn report_timings(out: &mut impl Write, checks: &[Checked]) -> io::Result<()> {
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

pub(super) fn report_obligations(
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

pub(super) fn report_json(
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

pub(super) fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("{count} {noun}")
    } else {
        format!("{count} {noun}s")
    }
}
