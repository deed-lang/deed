//! Effect checking behaviour.
//!
//! The "too wide" rule gets as much attention as "too narrow", because it is
//! the one that decides whether an effect row means anything.
//!
//! A code is not a message. `DEED5004` stood for several sentences and had a
//! test for one of them, which is how a comment claiming it had only one shape
//! left survived being false. Counting them again here would go stale the same
//! way, so the rule instead: every sentence the checker can print has a test
//! that reads the words a person sees, not only the code they were filed under.

use std::collections::HashMap;

use deed_ast::Item;
use deed_diagnostics::{Diagnostic, SourceMap, render_human};
use deed_effects::{Analysis, EffectItem, analyse, codes};
use deed_lexer::tokenize;
use deed_parser::parse;
use deed_resolve::{Universe, resolve};

fn analyse_source(
    src: &str,
) -> (
    SourceMap,
    deed_ast::Module,
    deed_resolve::Resolutions,
    Analysis,
) {
    analyse_source_in(src, &Universe::new())
}

fn analyse_source_in(
    src: &str,
    universe: &Universe,
) -> (
    SourceMap,
    deed_ast::Module,
    deed_resolve::Resolutions,
    Analysis,
) {
    let mut sources = SourceMap::new();
    let file = sources.add("test.deed", src);

    let lexed = tokenize(file, sources.file(file).text());
    assert!(!lexed.has_errors(), "test source should lex cleanly");
    let parsed = parse(file, &lexed.tokens);
    assert!(!parsed.has_errors(), "test source should parse cleanly");
    let resolved = resolve(file, &parsed.module, universe);
    assert!(!resolved.has_errors(), "test source should resolve cleanly");

    let analysis = analyse(
        file,
        &parsed.module,
        &resolved.resolutions,
        &HashMap::new(),
        &HashMap::new(),
    );
    (sources, parsed.module, resolved.resolutions, analysis)
}

/// A universe holding each of `modules`, parsed from source.
///
/// An import with nothing behind it is an error now, so a test about an
/// imported effect needs the effect and every operation it names to exist on
/// the other side.
fn universe_of(modules: &[&str]) -> Universe {
    let mut universe = Universe::new();
    let mut sources = SourceMap::new();
    for (index, source) in modules.iter().enumerate() {
        let file = sources.add(format!("dep{index}.deed"), *source);
        let lexed = tokenize(file, sources.file(file).text());
        let parsed = parse(file, &lexed.tokens);
        universe.add(&parsed.module);
    }
    universe
}

/// A module declaring the `Ledger` effect the import tests reach for.
const LEDGER_MODULE: &str = "module ledger\n\n\
     effect Ledger {\n\
     \x20 fn balance(id: Int) -> Int\n\
     \x20 fn post(amount: Int) -> ()\n\
     }\n";

fn analyse_ok(src: &str) {
    let (sources, _, _, analysis) = analyse_source(src);
    if !analysis.diagnostics.is_empty() {
        panic!(
            "expected a clean analysis:\n{}",
            rendered(&sources, &analysis.diagnostics)
        );
    }
}

fn analyse_ok_in(src: &str, universe: &Universe) {
    let (sources, _, _, analysis) = analyse_source_in(src, universe);
    if !analysis.diagnostics.is_empty() {
        panic!(
            "expected a clean analysis:\n{}",
            rendered(&sources, &analysis.diagnostics)
        );
    }
}

fn codes_of(diagnostics: &[Diagnostic]) -> Vec<&str> {
    diagnostics.iter().map(|d| d.code).collect()
}

fn rendered(sources: &SourceMap, diagnostics: &[Diagnostic]) -> String {
    diagnostics
        .iter()
        .map(|d| render_human(sources, d))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A module with a `Ledger` effect, so the tests can get to the point.
fn with_ledger(body: &str) -> String {
    format!(
        "module a\n\n\
         effect Ledger {{\n\
         \x20 fn balance(id: Int) -> Int\n\
         \x20 fn post(amount: Int) -> ()\n\
         }}\n\n\
         effect Audit {{\n\
         \x20 fn append(note: Int) -> ()\n\
         }}\n\n\
         {body}"
    )
}

// -- the worked example ----------------------------------------------------

#[test]
fn the_worked_example_passes_effect_checking() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/transfer.deed");
    let source = std::fs::read_to_string(path).expect("examples/transfer.deed should exist");

    let mut sources = SourceMap::new();
    let file = sources.add("examples/transfer.deed", source);
    let lexed = tokenize(file, sources.file(file).text());
    let parsed = parse(file, &lexed.tokens);
    let resolved = resolve(file, &parsed.module, &Universe::new());
    assert!(!resolved.has_errors());

    let analysis = analyse(
        file,
        &parsed.module,
        &resolved.resolutions,
        &HashMap::new(),
        &HashMap::new(),
    );
    if !analysis.diagnostics.is_empty() {
        panic!(
            "the worked example should pass effect checking:\n{}",
            rendered(&sources, &analysis.diagnostics)
        );
    }
}

#[test]
fn the_worked_example_row_is_exactly_what_the_body_does() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/transfer.deed");
    let source = std::fs::read_to_string(path).unwrap();

    let mut sources = SourceMap::new();
    let file = sources.add("transfer.deed", source);
    let lexed = tokenize(file, sources.file(file).text());
    let parsed = parse(file, &lexed.tokens);
    let resolved = resolve(file, &parsed.module, &Universe::new());
    let analysis = analyse(
        file,
        &parsed.module,
        &resolved.resolutions,
        &HashMap::new(),
        &HashMap::new(),
    );

    let transfer = parsed
        .module
        .items
        .iter()
        .find_map(|item| match item {
            Item::Function(f) if f.sig.name.name == "transfer" => Some(f),
            _ => None,
        })
        .unwrap();
    let def = resolved
        .resolutions
        .resolution(transfer.sig.name.span)
        .unwrap();

    let declared = analysis.effects.declared(def).unwrap();
    let performed = analysis.effects.performed(def).unwrap();
    assert_eq!(declared.iter().count(), 3);
    assert_eq!(
        declared, performed,
        "the row should be tight, not merely sufficient"
    );

    // `Ledger.total` is called in the `ensures` clause and is deliberately not
    // in the row, because specification is not action.
    let total = performed
        .iter()
        .any(|item| item.operation.as_deref() == Some("total"));
    assert!(
        !total,
        "a contract should not have to pay for what it observes"
    );
}

/// The measurement #12 asked for.
///
/// `03-effects.md` admits that effect systems keep dying on annotation burden.
/// This is that worry as a number rather than a paragraph. The bounds are loose
/// on purpose: the point is to notice growth, not to freeze today's figures.
#[test]
fn the_annotation_burden_is_measured() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/transfer.deed");
    let source = std::fs::read_to_string(path).unwrap();

    let mut sources = SourceMap::new();
    let file = sources.add("transfer.deed", source);
    let lexed = tokenize(file, sources.file(file).text());
    let parsed = parse(file, &lexed.tokens);

    let functions: Vec<_> = parsed
        .module
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Function(f) => Some(f),
            _ => None,
        })
        .collect();

    let total = functions.len();
    let annotated = functions
        .iter()
        .filter(|f| !f.contract.uses.is_empty())
        .count();
    let longest = functions
        .iter()
        .map(|f| f.contract.uses.len())
        .max()
        .unwrap_or(0);

    assert!(total > 0);
    assert!(
        longest <= 5,
        "rows are getting long: the worst is {longest} entries, which is where effect systems start losing people"
    );
    // Purity should be the common case, not the exception. If this ever needs
    // relaxing, that is the finding, not the test being wrong.
    assert!(
        annotated * 2 <= total,
        "{annotated} of {total} functions carry an effect row, and the default is supposed to be purity"
    );
}

// -- too narrow ------------------------------------------------------------

#[test]
fn performing_an_undeclared_effect_is_an_error() {
    let (sources, _, _, analysis) =
        analyse_source(&with_ledger("fn f() -> Int { Ledger.balance(1) }\n"));
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::UNDECLARED_EFFECT]
    );
    let text = rendered(&sources, &analysis.diagnostics);
    assert!(
        text.contains("performs `Ledger.balance` without declaring it"),
        "{text}"
    );
}

#[test]
fn an_effect_reached_through_a_called_function_counts() {
    let (_, _, _, analysis) = analyse_source(&with_ledger(
        "fn inner() -> Int\n  uses Ledger.balance,\n{ Ledger.balance(1) }\n\n\
         fn outer() -> Int { inner() }\n",
    ));
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::UNDECLARED_EFFECT]
    );
}

#[test]
fn declaring_the_whole_effect_covers_its_operations() {
    analyse_ok(&with_ledger(
        "fn f() -> Int\n  uses Ledger,\n{\n  Ledger.post(1)\n  Ledger.balance(2)\n}\n",
    ));
}

#[test]
fn one_operation_does_not_grant_another() {
    let (sources, _, _, analysis) = analyse_source(&with_ledger(
        "fn f() -> Int\n  uses Ledger.balance,\n{\n  Ledger.post(1)\n  Ledger.balance(2)\n}\n",
    ));
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::UNDECLARED_EFFECT]
    );
    assert!(rendered(&sources, &analysis.diagnostics).contains("`Ledger.post`"));
}

// -- too wide --------------------------------------------------------------

#[test]
fn declaring_an_effect_that_is_never_performed_is_an_error() {
    let (sources, _, _, analysis) = analyse_source(&with_ledger(
        "fn f() -> Int\n  uses Ledger.balance, Audit.append,\n{ Ledger.balance(1) }\n",
    ));
    assert_eq!(codes_of(&analysis.diagnostics), vec![codes::UNUSED_EFFECT]);
    let text = rendered(&sources, &analysis.diagnostics);
    assert!(
        text.contains("`Audit.append` is declared but never performed"),
        "{text}"
    );
    assert!(text.contains("only worth reading if it is tight"), "{text}");
}

#[test]
fn a_row_must_be_tight_not_merely_sufficient() {
    // Declaring the whole effect while only using one operation is over-wide,
    // which is the case a laxer rule would let through.
    let (_, _, _, analysis) = analyse_source(&with_ledger(
        "fn f() -> Int\n  uses Ledger, Audit,\n{ Ledger.balance(1) }\n",
    ));
    assert_eq!(codes_of(&analysis.diagnostics), vec![codes::UNUSED_EFFECT]);
}

// -- purity ----------------------------------------------------------------

#[test]
fn a_function_with_no_uses_clause_is_pure() {
    analyse_ok("module a\n\nfn double(n: Int) -> Int { n + n }\n");
}

#[test]
fn purity_is_transitive_through_calls() {
    analyse_ok("module a\n\nfn one() -> Int { 1 }\n\nfn two() -> Int { one() + one() }\n");
}

// -- closures --------------------------------------------------------------

#[test]
fn a_closure_charges_the_function_that_wrote_it() {
    // This is the conservative rule, not the right one. The right one puts the
    // row in the closure's type and charges the call site. What makes the
    // conservative one sound is that a closure cannot leave the function that
    // wrote it, so there is nowhere else the charge could land.
    let (sources, _, _, analysis) = analyse_source(&with_ledger(
        "fn f() -> Int {\n    let write = || { Ledger.post(1) }\n    write()\n    0\n}\n",
    ));
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::UNDECLARED_EFFECT],
        "{}",
        rendered(&sources, &analysis.diagnostics)
    );
}

#[test]
fn declaring_what_the_closure_does_is_enough() {
    analyse_ok(&with_ledger(
        "fn f() -> Int\n  uses\n    Ledger.post,\n{\n    let write = || { Ledger.post(1) }\n    write()\n    0\n}\n",
    ));
}

#[test]
fn a_closure_that_is_never_called_still_charges_its_author() {
    // The over-approximation, stated out loud. Writing a closure is enough,
    // because deciding whether it is ever called is deciding whether a
    // function value escapes, and the point of this rule is not having to.
    let (sources, _, _, analysis) = analyse_source(&with_ledger(
        "fn f() -> Int {\n    let unused = || { Ledger.post(1) }\n    0\n}\n",
    ));
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::UNDECLARED_EFFECT],
        "{}",
        rendered(&sources, &analysis.diagnostics)
    );
}

#[test]
fn a_row_that_only_the_closure_uses_is_not_too_wide() {
    // The other rule has to agree, or declaring the effect the closure needs
    // would trade one error for another and there would be nothing to write.
    analyse_ok(&with_ledger(
        "fn f() -> Int\n  uses\n    Ledger.post,\n{\n    let write = || { Ledger.post(1) }\n    write()\n    0\n}\n",
    ));
}

// -- termination -----------------------------------------------------------

/// The codes reported for `src`, for the tests that only care about those.
fn codes_for(src: &str) -> Vec<String> {
    let (_, _, _, analysis) = analyse_source(src);
    analysis
        .diagnostics
        .iter()
        .map(|d| d.code.to_string())
        .collect()
}

#[test]
fn a_function_that_calls_itself_has_to_say_so() {
    // No termination proving happens anywhere, so `factorial` counts. That is
    // the honest reading of "a loop the compiler cannot show terminates".
    assert_eq!(
        codes_for(
            "module a\n\nfn factorial(n: Int) -> Int {\n    if n <= 1 {\n        1\n    } else {\n        n * factorial(n - 1)\n    }\n}\n"
        ),
        vec![codes::UNDECLARED_EFFECT]
    );
}

#[test]
fn saying_so_is_enough() {
    analyse_ok(
        "module a\n\nfn forever(n: Int) -> Int\n  uses\n    Diverge,\n{\n    forever(n + 1)\n}\n",
    );
}

#[test]
fn mutual_recursion_catches_both_halves() {
    // Neither function calls itself. Between them they can loop forever, and
    // a rule that only looked at direct recursion would miss it entirely.
    assert_eq!(
        codes_for(
            "module a\n\n\
             fn even(n: Int) -> Bool {\n    if n == 0 {\n        true\n    } else {\n        odd(n - 1)\n    }\n}\n\n\
             fn odd(n: Int) -> Bool {\n    if n == 0 {\n        false\n    } else {\n        even(n - 1)\n    }\n}\n"
        ),
        vec![codes::UNDECLARED_EFFECT, codes::UNDECLARED_EFFECT]
    );
}

#[test]
fn calling_something_that_may_not_return_may_not_return() {
    // Straight out of the existing propagation: a call contributes the
    // callee's declared row, and this is in that row like anything else.
    assert_eq!(
        codes_for(
            "module a\n\n\
             fn forever() -> Int\n  uses\n    Diverge,\n{\n    forever()\n}\n\n\
             fn caller() -> Int {\n    forever()\n}\n"
        ),
        vec![codes::UNDECLARED_EFFECT]
    );
}

#[test]
fn declaring_it_without_recursing_is_too_wide() {
    // The tightness rule has to apply here too, or `Diverge` becomes the entry
    // everyone adds pre-emptively and the row stops meaning anything.
    assert_eq!(
        codes_for("module a\n\nfn f() -> Int\n  uses\n    Diverge,\n{\n    1\n}\n"),
        vec![codes::UNUSED_EFFECT]
    );
}

#[test]
fn a_closure_that_calls_a_diverging_function_charges_its_author() {
    assert_eq!(
        codes_for(
            "module a\n\n\
             fn forever() -> Int\n  uses\n    Diverge,\n{\n    forever()\n}\n\n\
             fn caller() -> Int {\n    let go = || { forever() }\n    go()\n    0\n}\n"
        ),
        vec![codes::UNDECLARED_EFFECT]
    );
}

#[test]
fn a_test_that_runs_something_diverging_needs_no_handler() {
    // There is nothing to install. Asking for a handler would be asking for a
    // thing that cannot be written.
    analyse_ok(
        "module a\n\n\
         fn forever(n: Int) -> Int\n  uses\n    Diverge,\n{\n    forever(n + 1)\n}\n\n\
         test \"runs it on purpose\" {\n    assert forever(0) == 0\n}\n",
    );
}

#[test]
fn a_contract_mentioning_a_recursive_function_is_not_a_call() {
    // Specification is not action, the same way it is not for any other
    // effect. A `where` clause naming a recursive function does not run it.
    analyse_ok(
        "module a\n\n\
         fn size() -> Int { 1 }\n\n\
         fn f(n: Int) -> Int\n  where\n    n > size(),\n{\n    n\n}\n",
    );
}

// -- specification is not action -------------------------------------------

#[test]
fn a_contract_may_observe_an_operation_without_declaring_it() {
    // `ensures` describes state rather than changing it. Making an obligation
    // cost permissions would be making obligations expensive to write, which is
    // the opposite of what this language wants.
    //
    // So the row is allowed to be narrower than the clauses: `Ledger.post` is
    // what the body does, `Ledger.balance` is what the postcondition reads, and
    // only the first is declared. This is the shape `examples/transfer.deed`
    // relies on, where `Ledger.total()` appears in an `ensures` clause and in
    // no row anywhere.
    analyse_ok(&with_ledger(
        "fn f() -> Int\n\
         \x20 uses Ledger.post,\n\
         \x20 ensures ok => Ledger.balance(1) == old(Ledger.balance(1)),\n\
         { Ledger.post(1) 0 }\n",
    ));
}

#[test]
fn a_contract_cannot_reach_an_effect_the_signature_never_mentions() {
    // The other half of the same decision. A clause does not have to put an
    // entry in the row, but it cannot perform an effect the row is silent
    // about, because installing the handler is the caller's job and the
    // signature is the only place the caller could find out.
    //
    // Before this rule the file below checked clean and then died at run time
    // with DEED6005, pointing at a clause the caller never wrote.
    let (_, _, _, analysis) = analyse_source(&with_ledger(
        "fn f() -> Int\n  ensures ok => Ledger.balance(1) > 0,\n{ 0 }\n",
    ));
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::CONTRACT_EFFECT_NOT_DECLARED]
    );
}

#[test]
fn a_where_clause_is_held_to_it_too() {
    let (_, _, _, analysis) = analyse_source(&with_ledger(
        "fn f(n: Int) -> Int\n  where n > Ledger.balance(1),\n{ n }\n",
    ));
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::CONTRACT_EFFECT_NOT_DECLARED]
    );
}

#[test]
fn old_is_walked_into_rather_than_stepped_over() {
    // A body steps over `old(...)`, because a body cannot contain one. In a
    // clause the expression inside really is evaluated, on entry, so this is
    // the same reach as the test above wearing a disguise.
    let (_, _, _, analysis) = analyse_source(&with_ledger(
        "fn f() -> Int\n  ensures ok => old(Ledger.balance(1)) > 0,\n{ 0 }\n",
    ));
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::CONTRACT_EFFECT_NOT_DECLARED]
    );
}

#[test]
fn a_clause_reaches_an_effect_through_a_call_as_well() {
    // The worst of the three shapes to meet at run time: the DEED6005 landed
    // inside `reading`, which declared everything correctly and did nothing
    // wrong. The complaint belongs on the clause that called it.
    let (_, _, _, analysis) = analyse_source(&with_ledger(
        "fn reading() -> Int\n\
         \x20 uses Ledger.balance,\n\
         { Ledger.balance(1) }\n\n\
         fn f() -> Int\n  ensures ok => reading() > 0,\n{ 0 }\n",
    ));
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::CONTRACT_EFFECT_NOT_DECLARED]
    );
}

#[test]
fn naming_the_effect_is_enough_to_satisfy_it() {
    // By effect and not by operation. `Ledger.post` is declared and performed,
    // and that is what lets the clause read `Ledger.balance`: the caller
    // already has to install a `Ledger` handler, which is the whole question.
    analyse_ok(&with_ledger(
        "fn f() -> Int\n\
         \x20 uses Ledger.post,\n\
         \x20 ensures ok => Ledger.balance(1) > 0,\n\
         { Ledger.post(1) 0 }\n",
    ));
}

#[test]
fn an_entry_the_contract_alone_performs_is_not_too_wide() {
    // Without this the rule above would have no answer to obey. A function
    // whose body performs nothing and whose postcondition reads the ledger has
    // to be able to declare `Ledger`, and DEED5002 used to reject exactly that
    // for being unused, which left the shape with no writable form at all.
    analyse_ok(&with_ledger(
        "fn f() -> Int\n\
         \x20 uses Ledger.balance,\n\
         \x20 ensures ok => Ledger.balance(1) > 0,\n\
         { 0 }\n",
    ));
}

#[test]
fn unchanged_costs_nothing() {
    // Still nothing, and now for a reason worth writing down: `unchanged(E)`
    // compares the state captured on entry against the state now. It never
    // asks a handler for anything, so it is the one piece of contract syntax
    // that names an effect without reaching for one.
    analyse_ok(&with_ledger(
        "fn f() -> Int\n  ensures err => unchanged(Ledger),\n{ 0 }\n",
    ));
}

// -- handlers and tests ----------------------------------------------------

#[test]
fn a_with_block_discharges_the_effect_its_handler_implements() {
    analyse_ok(&with_ledger(
        "handler InMemory implements Ledger {\n\
         \x20 state holdings: Int\n\n\
         \x20 fn balance(id) -> Int { holdings }\n\
         \x20 fn post(amount) -> () { }\n\
         }\n\n\
         test \"reads a balance\" {\n\
         \x20 with InMemory { holdings: 100 } {\n\
         \x20   assert Ledger.balance(1) == 100\n\
         \x20 }\n\
         }\n",
    ));
}

#[test]
fn a_handler_only_discharges_its_own_effect() {
    let (sources, _, _, analysis) = analyse_source(&with_ledger(
        "handler InMemory implements Ledger {\n\
         \x20 state holdings: Int\n\n\
         \x20 fn balance(id) -> Int { holdings }\n\
         }\n\n\
         test \"writes an audit note\" {\n\
         \x20 with InMemory { holdings: 1 } {\n\
         \x20   Audit.append(1)\n\
         \x20 }\n\
         }\n",
    ));
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::UNHANDLED_EFFECT]
    );
    assert!(rendered(&sources, &analysis.diagnostics).contains("`Audit.append`"));
}

#[test]
fn a_test_performing_an_effect_with_no_with_block_is_an_error() {
    let (_, _, _, analysis) = analyse_source(&with_ledger(
        "test \"forgot the handler\" {\n  Audit.append(1)\n}\n",
    ));
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::UNHANDLED_EFFECT]
    );
}

// -- a call into another module --------------------------------------------

/// A module declaring `Log` and a function that uses it.
const LOGGER: &str = "module logger\n\n\
     effect Log {\n\
     \x20 fn note(message: String) -> ()\n\
     }\n\n\
     fn shout(message: String) -> Int\n\
     \x20 uses Log.note,\n\
     { Log.note(message)\n  1 }\n\n\
     fn quiet(n: Int) -> Int { n }\n";

#[test]
fn calling_into_another_module_is_not_free() {
    // It used to be. `call_effects` had no answer for an import, so the effect
    // system stopped at the module boundary, which is where most calls are.
    let (sources, _, _, analysis) = analyse_source_in(
        "module a\n\nuse logger.{Log, shout}\n\nfn f() -> Int { shout(\"hi\") }\n",
        &universe_of(&[LOGGER]),
    );
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::UNDECLARED_EFFECT]
    );
    assert!(rendered(&sources, &analysis.diagnostics).contains("Log.note"));
}

#[test]
fn declaring_what_the_imported_call_does_is_enough() {
    analyse_ok_in(
        "module a\n\nuse logger.{Log, shout}\n\nfn f() -> Int\n  uses Log.note,\n{ shout(\"hi\") }\n",
        &universe_of(&[LOGGER]),
    );
}

#[test]
fn a_pure_imported_call_stays_pure() {
    analyse_ok_in(
        "module a\n\nuse logger.{quiet}\n\nfn f() -> Int { quiet(1) }\n",
        &universe_of(&[LOGGER]),
    );
}

#[test]
fn the_tightness_rule_still_applies_across_the_boundary() {
    let (_, _, _, analysis) = analyse_source_in(
        "module a\n\nuse logger.{Log, quiet}\n\nfn f() -> Int\n  uses Log.note,\n{ quiet(1) }\n",
        &universe_of(&[LOGGER]),
    );
    assert_eq!(codes_of(&analysis.diagnostics), vec![codes::UNUSED_EFFECT]);
}

#[test]
fn an_effect_that_cannot_be_named_here_says_where_to_import_it() {
    // A function cannot promise something it has no word for, so this is an
    // error rather than a silent pass, and the message is the fix.
    let (sources, _, _, analysis) = analyse_source_in(
        "module a\n\nuse logger.{shout}\n\nfn f() -> Int { shout(\"hi\") }\n",
        &universe_of(&[LOGGER]),
    );
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::EFFECT_NOT_IMPORTED]
    );
    let text = rendered(&sources, &analysis.diagnostics);
    assert!(text.contains("`Log` is not in scope here"), "{text}");
    assert!(text.contains("use logger.{Log}"), "{text}");
}

#[test]
fn a_prelude_effect_needs_no_import_to_travel() {
    // `Io` is in the prelude, so every module can name it and there is nothing
    // to import. A row entry for one arrives under the prelude rather than
    // under whichever module happened to mention it.
    analyse_ok_in(
        "module a\n\nuse writer.{shout}\n\nfn f(out: Console) -> ()\n  uses Io.write,\n{ shout(out) }\n",
        &universe_of(&[
            "module writer\n\nfn shout(out: Console) -> ()\n  uses Io.write,\n{ Io.write(out, \"hi\") }\n",
        ]),
    );
}

#[test]
fn an_effect_travels_through_a_module_in_the_middle() {
    // The middle module had to declare it to call through, so the row it
    // exports carries it, and the third module inherits it the same way.
    let (_, _, _, analysis) = analyse_source_in(
        "module a\n\nuse middle.{relay}\n\nfn f() -> Int { relay() }\n",
        &universe_of(&[
            LOGGER,
            "module middle\n\nuse logger.{Log, shout}\n\nfn relay() -> Int\n  uses Log.note,\n{ shout(\"hi\") }\n",
        ]),
    );
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::EFFECT_NOT_IMPORTED]
    );
}

#[test]
fn an_uncheckable_row_does_not_make_its_callers_look_pure() {
    // `sys.*` is not a row anyone can read, so a caller inheriting an empty
    // one would move the loophole rather than close it. The message is the
    // whole of what stops that here: the exported row really is empty, and
    // nothing else at the call site would tell the reader otherwise. So this
    // reads the sentence rather than the label, and it names the callee,
    // because a caller with two imported calls needs to know which one it is.
    let (sources, _, _, analysis) = analyse_source_in(
        "module a\n\nuse wide.{everything}\n\nfn f(sys: System) -> Int { everything(sys) }\n",
        &universe_of(&["module wide\n\nfn everything(sys: System) -> Int\n  uses sys.*,\n{ 0 }\n"]),
    );
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::UNVERIFIABLE_ROW]
    );
    let text = rendered(&sources, &analysis.diagnostics);
    assert!(
        text.contains("`everything` has a row that is not checked, so this call is not either"),
        "{text}"
    );
}

#[test]
fn the_call_site_hears_about_a_star_rather_than_about_a_capability() {
    // What decides the message above is `Export.row_complete`, and that is set
    // from the syntax of the `uses` clause: false as soon as an entry is
    // starred, whatever the star is on. Pinned in both directions, because the
    // comments on the code say so now and a sentence nothing holds is how this
    // code got its false one in the first place.
    //
    // A declared effect with a star. Where it is written it means the whole of
    // `Log` and checks fine, so the declaration is silent and the call site is
    // told the row is not checked anyway. The exported row is empty, which is
    // what would have made this caller look pure.
    let (sources, _, _, analysis) = analyse_source_in(
        "module a\n\nuse starred.{everything}\n\nfn f() -> Int { everything() }\n",
        &universe_of(&[
            "module starred\n\neffect Log {\n  fn note(message: String) -> ()\n}\n\nfn everything() -> Int\n  uses Log.*,\n{\n  Log.note(\"hi\")\n  0\n}\n",
        ]),
    );
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::UNVERIFIABLE_ROW]
    );
    let text = rendered(&sources, &analysis.diagnostics);
    assert!(
        text.contains("`everything` has a row that is not checked, so this call is not either"),
        "{text}"
    );

    // A capability with no star. Nothing is dropped, so the row is exported as
    // the whole story and the call site is not told anything about it being
    // unchecked. What the caller gets instead is the entry itself, under the
    // callee's module, with advice to import one of the callee's parameters.
    // The row really is unreadable and the call site is the one place that is
    // never said, which is the half of this rule that is too coarse the other
    // way.
    let (sources, _, _, analysis) = analyse_source_in(
        "module a\n\nuse wide.{everything}\n\nfn f(sys: System) -> Int { everything(sys) }\n",
        &universe_of(&["module wide\n\nfn everything(sys: System) -> Int\n  uses sys,\n{ 0 }\n"]),
    );
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::EFFECT_NOT_IMPORTED],
        "{}",
        rendered(&sources, &analysis.diagnostics)
    );
}

#[test]
fn an_imported_effect_handler_only_discharges_its_own_effect() {
    let ledger = "module ledger\n\n\
        effect Ledger {\n\
        \x20 fn post(amount: Int) -> ()\n\
        }\n";
    let (sources, _, _, analysis) = analyse_source_in(
        "module a\n\n\
         use ledger.{Ledger}\n\n\
         effect Audit { fn append(n: Int) -> () }\n\n\
         handler InMemory implements Ledger {\n\
         \x20 fn post(amount) -> () { }\n\
         }\n\n\
         test \"writes an audit note\" {\n\
         \x20 with InMemory {\n\
         \x20   Audit.append(1)\n\
         \x20 }\n\
         }\n",
        &universe_of(&[ledger]),
    );
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::UNHANDLED_EFFECT],
        "{}",
        rendered(&sources, &analysis.diagnostics)
    );
    assert!(rendered(&sources, &analysis.diagnostics).contains("`Audit.append`"));
}

// -- rows across a module boundary -----------------------------------------

#[test]
fn a_row_naming_an_imported_effect_is_checked_like_any_other() {
    // An effect's operations are part of its declaration, so a row naming one
    // from another module is as checkable as a local one. Declaring an
    // operation the body never performs is still too wide.
    let (sources, _, _, analysis) = analyse_source_in(
        "module a\n\nuse ledger.{Ledger}\n\nfn f() -> Int\n  uses Ledger.post,\n{ 0 }\n",
        &universe_of(&[LEDGER_MODULE]),
    );
    assert_eq!(codes_of(&analysis.diagnostics), vec![codes::UNUSED_EFFECT]);
    let text = rendered(&sources, &analysis.diagnostics);
    assert!(
        text.contains("`Ledger.post` is declared but never performed"),
        "{text}"
    );
}

#[test]
fn an_imported_effect_performed_without_being_declared_is_reported() {
    let (sources, _, _, analysis) = analyse_source_in(
        "module a\n\nuse ledger.{Ledger}\n\nfn f() -> Int { Ledger.balance(1) }\n",
        &universe_of(&[LEDGER_MODULE]),
    );
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::UNDECLARED_EFFECT]
    );
    let text = rendered(&sources, &analysis.diagnostics);
    assert!(text.contains("Ledger.balance"), "{text}");
}

#[test]
fn a_tight_row_over_an_imported_effect_is_accepted() {
    let (sources, _, _, analysis) = analyse_source_in(
        "module a\n\nuse ledger.{Ledger}\n\nfn f() -> Int\n  uses Ledger.balance,\n{ Ledger.balance(1) }\n",
        &universe_of(&[LEDGER_MODULE]),
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{}",
        rendered(&sources, &analysis.diagnostics)
    );
}

// -- rows that cannot be checked -------------------------------------------

#[test]
fn granting_everything_a_capability_carries_is_reported() {
    // This is the hole design/04-capabilities.md already worried about. The
    // compiler saying it out loud is better than reporting a clean check it
    // never performed.
    let (sources, _, _, analysis) =
        analyse_source("module a\n\nfn main(sys: System) -> Int\n  uses sys.*,\n{ 0 }\n");
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::UNVERIFIABLE_ROW]
    );
    let text = rendered(&sources, &analysis.diagnostics);
    assert!(
        text.contains("grants everything that capability carries"),
        "{text}"
    );
    assert!(
        text.contains("granting everything is the same as promising nothing"),
        "{text}"
    );
}

#[test]
fn a_capability_named_in_a_row_without_the_star_is_reported() {
    // The same code with a different sentence, because it is a different
    // mistake: `sys.*` says "everything this carries" on purpose, and `sys`
    // says it by leaving a character out. Both leave the row unchecked, so the
    // message has to say which one happened or the fix is a guess.
    let (sources, _, _, analysis) =
        analyse_source("module a\n\nfn main(sys: System) -> Int\n  uses sys,\n{ 0 }\n");
    assert_eq!(
        codes_of(&analysis.diagnostics),
        vec![codes::UNVERIFIABLE_ROW]
    );
    let text = rendered(&sources, &analysis.diagnostics);
    assert!(text.contains("`sys` is a value, not an effect"), "{text}");
    assert!(
        text.contains("a row names effects, not the capabilities they are performed with"),
        "{text}"
    );
}

#[test]
fn an_unverifiable_row_suppresses_both_checks() {
    // Otherwise every entry would be reported as unused, which is noise about
    // something the compiler already admitted it cannot see. This is about what
    // an unverifiable row costs the rest of the function, not about which
    // spellings produce one; each of those has a test of its own next to it.
    let (_, _, _, analysis) = analyse_source(
        "module a\n\neffect Ledger {\n  fn post(n: Int) -> ()\n}\n\nfn main(sys: System) -> Int\n  uses sys.*, Ledger.post,\n{ 0 }\n",
    );
    assert_eq!(
        codes_of(&analysis.diagnostics)
            .iter()
            .filter(|code| **code == codes::UNUSED_EFFECT)
            .count(),
        0
    );
}

#[test]
fn a_uses_entry_naming_something_that_is_not_an_effect_is_rejected() {
    let (sources, _, _, analysis) = analyse_source(
        "module a\n\nrecord Money { units: Int }\n\nfn f() -> Int\n  uses Money,\n{ 0 }\n",
    );
    assert_eq!(codes_of(&analysis.diagnostics), vec![codes::NOT_AN_EFFECT]);
    assert!(rendered(&sources, &analysis.diagnostics).contains("is a record, not an effect"));
}

#[test]
fn an_imported_name_that_is_not_an_effect_is_rejected_the_same_way() {
    // It used to be a warning saying the row was not checked, which read as if
    // the compiler could not tell what `quiet` was. It can: the kind is on the
    // export, so the answer is as definite as it is for a local declaration.
    // Warning about it also switched the too-wide and too-narrow checks off for
    // the whole function, so one wrong entry bought silence about the rest.
    let (sources, _, _, analysis) = analyse_source_in(
        "module a\n\nuse logger.{quiet}\n\nfn f() -> Int\n  uses quiet,\n{ 0 }\n",
        &universe_of(&[LOGGER]),
    );
    assert_eq!(codes_of(&analysis.diagnostics), vec![codes::NOT_AN_EFFECT]);
    let text = rendered(&sources, &analysis.diagnostics);
    assert!(
        text.contains("`quiet` is a function, not an effect"),
        "{text}"
    );
    assert!(
        text.contains("an imported one is checked the same way a local one is"),
        "{text}"
    );
}

#[test]
fn a_wrong_entry_does_not_switch_off_the_rest_of_the_row() {
    // The point of making the entry above an error rather than a warning. The
    // function still declares `Ledger.post` and still never performs it, and
    // that is still reported.
    let (sources, _, _, analysis) = analyse_source_in(
        "module a\n\nuse logger.{quiet}\n\neffect Ledger {\n  fn post(n: Int) -> ()\n}\n\nfn f() -> Int\n  uses quiet, Ledger.post,\n{ 0 }\n",
        &universe_of(&[LOGGER]),
    );
    let text = rendered(&sources, &analysis.diagnostics);
    assert!(
        codes_of(&analysis.diagnostics).contains(&codes::UNUSED_EFFECT),
        "{text}"
    );
    assert!(
        text.contains("`Ledger.post` is declared but never performed"),
        "{text}"
    );
}

#[test]
fn an_import_with_nothing_behind_it_is_not_evidence_that_it_is_not_an_effect() {
    // What keeps the error above off correct programs. Rejecting an imported
    // name needs the export to say which kind of thing it is, and with no
    // module behind the import there is no export to read. "I could not look"
    // is not "it is not an effect", and the resolver has already said the
    // module is missing, so a second sentence here would be a second complaint
    // about one mistake.
    //
    // Not hypothetical. `deed fix` checks a file without building a universe,
    // so `Sink` in `examples/greeting.deed` arrives here every time it runs,
    // and `Sink` is a perfectly good effect declared in `examples/sink.deed`.
    // Rejecting here would tell a correct program in this repository that its
    // own effect is not one.
    let source =
        "module a\n\nuse sink.{Sink}\n\nfn f() -> ()\n  uses Sink.emit,\n{ Sink.emit(\"hi\") }\n";
    let mut sources = SourceMap::new();
    let file = sources.add("test.deed", source);
    let lexed = tokenize(file, sources.file(file).text());
    let parsed = parse(file, &lexed.tokens);
    let resolved = resolve(file, &parsed.module, &Universe::new());

    // The premise, rather than an accident of the fixture: the resolver has
    // already said the module is missing. Without that this test would be
    // asking the effect checker to swallow a mistake nobody reported.
    assert!(
        resolved.has_errors(),
        "{}",
        rendered(&sources, &resolved.diagnostics)
    );

    let analysis = analyse(
        file,
        &parsed.module,
        &resolved.resolutions,
        &HashMap::new(),
        &HashMap::new(),
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{}",
        rendered(&sources, &analysis.diagnostics)
    );

    // The other half of the same arm. Staying quiet is only right because the
    // row is also marked unchecked: an entry nobody could read leaves a row
    // that means nothing, so reporting the rest of it as too wide or too
    // narrow would be reporting a check that never happened. `deed fix` reads
    // this flag for the same reason, and skips the function rather than
    // rewriting a row out of half an answer.
    let function = parsed
        .module
        .items
        .iter()
        .find_map(|item| match item {
            Item::Function(f) => Some(f),
            _ => None,
        })
        .expect("the source declares a function");
    let def = resolved
        .resolutions
        .resolution(function.sig.name.span)
        .expect("the function resolves to itself");
    assert!(analysis.effects.is_unverifiable(def));
}

// -- robustness ------------------------------------------------------------

#[test]
fn broken_input_does_not_panic() {
    let mut sources = SourceMap::new();
    let file = sources.add(
        "broken.deed",
        "module a\n\nfn bad(x: ) -> Int { , }\n\nfn worse() -> Int\n  uses Nope.thing,\n{ 0 }\n",
    );
    let lexed = tokenize(file, sources.file(file).text());
    let parsed = parse(file, &lexed.tokens);
    let resolved = resolve(file, &parsed.module, &Universe::new());
    let analysis = analyse(
        file,
        &parsed.module,
        &resolved.resolutions,
        &HashMap::new(),
        &HashMap::new(),
    );

    // `Nope` never resolved, so there is nothing to say that has not already
    // been said by an earlier pass.
    assert!(
        !codes_of(&analysis.diagnostics).contains(&codes::NOT_AN_EFFECT),
        "{}",
        rendered(&sources, &analysis.diagnostics)
    );
}

/// A function that hands itself to another function is still recursive: the
/// other function can call the value it was given. Passing the name as a value
/// used to be invisible to the call graph, so the cycle did not need
/// `Diverge`.
#[test]
fn recursion_through_a_function_value_needs_diverge() {
    let (sources, _, _, analysis) = analyse_source(
        "module a\n\n\
         fn apply(step: Fn(Int) -> Int, n: Int) -> Int { step(n) }\n\n\
         fn f(n: Int) -> Int {\n\
         \x20   if n == 0 { 0 } else { apply(f, n - 1) }\n\
         }\n",
    );
    let text = rendered(&sources, &analysis.diagnostics);
    assert!(
        codes_of(&analysis.diagnostics).contains(&codes::UNDECLARED_EFFECT),
        "{text}"
    );
    assert!(text.contains("`f` can reach itself"), "{text}");
    assert!(text.contains("add `Diverge`"), "{text}");

    // Handing a function over without a cycle back to its author stays legal.
    analyse_ok(
        "module a\n\n\
         fn apply(step: Fn(Int) -> Int, n: Int) -> Int { step(n) }\n\n\
         fn double(n: Int) -> Int { n + n }\n\n\
         fn f(n: Int) -> Int { apply(double, n) }\n",
    );
}

#[test]
fn rows_are_reported_for_inspection() {
    let (_, module, resolutions, analysis) = analyse_source(&with_ledger(
        "fn f() -> Int\n  uses Ledger.balance,\n{ Ledger.balance(1) }\n",
    ));

    let function = module
        .items
        .iter()
        .find_map(|item| match item {
            Item::Function(f) => Some(f),
            _ => None,
        })
        .unwrap();
    let def = resolutions.resolution(function.sig.name.span).unwrap();
    let ledger = analysis
        .effects
        .declared(def)
        .unwrap()
        .iter()
        .next()
        .unwrap()
        .effect;

    assert!(
        analysis
            .effects
            .performed(def)
            .unwrap()
            .covers(&EffectItem::operation(ledger, "balance"))
    );
}

/// A refinement predicate has no signature row to carry an effect, and runs
/// wherever a value of the refined type is checked. An effectful predicate
/// used to pass this pass and then need a handler nobody could see in advance.
#[test]
fn a_refinement_predicate_may_not_perform_effects() {
    let (sources, _, _, analysis) = analyse_source(
        "module a\n\n\
         effect E { fn ping() -> () }\n\n\
         fn noisy(n: Int) -> Bool\n\
         \x20 uses E.ping,\n\
         {\n\
         \x20   E.ping()\n\
         \x20   n > 0\n\
         }\n\n\
         type Positive = Int where noisy(value)\n",
    );
    let text = rendered(&sources, &analysis.diagnostics);
    assert!(
        codes_of(&analysis.diagnostics).contains(&codes::REFINEMENT_EFFECT),
        "{text}"
    );
    assert!(
        text.contains("a refinement predicate performs `E.ping`"),
        "{text}"
    );

    analyse_ok(
        "module a\n\n\
         type Positive = Int where value > 0\n",
    );
}
