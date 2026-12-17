//! Matching on a `Result`.

use deed_diagnostics::{Diagnostic, SourceMap, render_human};
use deed_driver::check_text;

fn check(src: &str) -> (SourceMap, deed_driver::Checked) {
    let mut sources = SourceMap::new();
    let checked = check_text(&mut sources, "test.deed", src);
    (sources, checked)
}

fn check_ok(src: &str) {
    let (sources, checked) = check(src);
    if !checked.diagnostics.is_empty() {
        panic!(
            "expected a clean check:\n{}",
            rendered(&sources, &checked.diagnostics)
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

const PRELUDE: &str = "\
choice Failure {
    TooBig { limit: Int },
    Empty,
}

fn small(n: Int) -> Result<Int, Failure> {
    if n > 10 {
        return err(TooBig { limit: 10 })
    }
    ok(n)
}
";

fn with_prelude(rest: &str) -> String {
    format!("module a\n\n{PRELUDE}\n{rest}")
}

// -- binding ---------------------------------------------------------------

#[test]
fn both_cases_can_be_bound_with_the_right_types() {
    check_ok(&with_prelude(
        "fn handled(n: Int) -> Int {\n\
         \x20 match small(n) {\n\
         \x20   ok(value) => value + 1,\n\
         \x20   err(TooBig { limit }) => limit,\n\
         \x20   err(Empty) => 0,\n\
         \x20 }\n\
         }\n",
    ));
}

#[test]
fn the_success_binding_has_the_success_type() {
    let (sources, checked) = check(&with_prelude(
        "fn handled(n: Int) -> Int {\n\
         \x20 match small(n) {\n\
         \x20   ok(value) => !value,\n\
         \x20   err(other) => 0,\n\
         \x20 }\n\
         }\n",
    ));
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::TYPE_MISMATCH),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );
    assert!(rendered(&sources, &checked.diagnostics).contains("expected `Bool`, found `Int`"));
}

#[test]
fn the_failure_binding_has_the_error_type() {
    check_ok(&with_prelude(
        "fn describe(f: Failure) -> Int { 0 }\n\n\
         fn handled(n: Int) -> Int {\n\
         \x20 match small(n) {\n\
         \x20   ok(value) => value,\n\
         \x20   err(problem) => describe(problem),\n\
         \x20 }\n\
         }\n",
    ));
}

// -- exhaustiveness --------------------------------------------------------

#[test]
fn forgetting_the_failure_case_is_an_error() {
    let (sources, checked) = check(&with_prelude(
        "fn handled(n: Int) -> Int {\n\
         \x20 match small(n) {\n\
         \x20   ok(value) => value,\n\
         \x20 }\n\
         }\n",
    ));
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![deed_typeck::codes::NON_EXHAUSTIVE_MATCH]
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("does not cover `err`"), "{text}");
    assert!(text.contains("both need an arm"), "{text}");
}

#[test]
fn forgetting_the_success_case_is_an_error_too() {
    let (sources, checked) = check(&with_prelude(
        "fn handled(n: Int) -> Int {\n\
         \x20 match small(n) {\n\
         \x20   err(problem) => 0,\n\
         \x20 }\n\
         }\n",
    ));
    assert!(rendered(&sources, &checked.diagnostics).contains("does not cover `ok`"));
}

#[test]
fn a_wildcard_cannot_swallow_the_failure_case() {
    let (sources, checked) = check(&with_prelude(
        "fn handled(n: Int) -> Int {\n\
         \x20 match small(n) {\n\
         \x20   ok(value) => value,\n\
         \x20   _ => 0,\n\
         \x20 }\n\
         }\n",
    ));
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![deed_typeck::codes::CATCH_ALL_ON_CHOICE]
    );
    assert!(rendered(&sources, &checked.diagnostics).contains("cannot be handled by accident"));
}

#[test]
fn a_bare_binding_cannot_swallow_it_either() {
    let (_, checked) = check(&with_prelude(
        "fn handled(n: Int) -> Int {\n\
         \x20 match small(n) {\n\
         \x20   ok(value) => value,\n\
         \x20   anything => 0,\n\
         \x20 }\n\
         }\n",
    ));
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![deed_typeck::codes::CATCH_ALL_ON_CHOICE]
    );
}

// -- patterns that cannot match --------------------------------------------

#[test]
fn ok_on_something_that_is_not_a_result_is_rejected() {
    let (sources, checked) = check(
        "module a\n\nfn f(n: Int) -> Int {\n  match n {\n    ok(x) => x,\n    err(e) => 0,\n  }\n}\n",
    );
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::PATTERN_MISMATCH),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );
    assert!(rendered(&sources, &checked.diagnostics).contains("`ok(...)` matches a `Result`"));
}

#[test]
fn a_variant_cannot_be_matched_positionally() {
    // Variants have named fields, so `TooBig(x)` can never match anything and
    // should say so rather than silently falling through.
    let (sources, checked) = check(&with_prelude(
        "fn handled(f: Failure) -> Int {\n\
         \x20 match f {\n\
         \x20   TooBig(limit) => limit,\n\
         \x20   Empty => 0,\n\
         \x20 }\n\
         }\n",
    ));
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::PATTERN_MISMATCH),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("only `ok` and `err` carry a value"), "{text}");
    assert!(text.contains("`Variant { field }`"), "{text}");
}

#[test]
fn a_pattern_that_binds_the_wrong_number_of_values_is_rejected() {
    let (sources, checked) = check(&with_prelude(
        "fn handled(n: Int) -> Int {\n\
         \x20 match small(n) {\n\
         \x20   ok(a, b) => a,\n\
         \x20   err(e) => 0,\n\
         \x20 }\n\
         }\n",
    ));
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::PATTERN_MISMATCH),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );
    assert!(rendered(&sources, &checked.diagnostics).contains("binds 2 values"));
}

// -- shadowing still applies -----------------------------------------------

#[test]
fn a_binding_in_a_pattern_cannot_shadow_a_parameter() {
    // Found while writing examples/counter.deed, where the obvious name for the
    // binding was already a parameter.
    let (sources, checked) = check(&with_prelude(
        "fn handled(limit: Int) -> Int {\n\
         \x20 match small(limit) {\n\
         \x20   ok(value) => value,\n\
         \x20   err(TooBig { limit }) => limit,\n\
         \x20   err(Empty) => 0,\n\
         \x20 }\n\
         }\n",
    ));
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_resolve::codes::SHADOWED_BINDING),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );
}

#[test]
fn a_duplicate_field_in_a_pattern_is_refused() {
    for source in [
        "module a\n\nrecord P { a: Int, b: Int }\n\n\
         fn f(p: P) -> Int {\n\
         \x20   match p {\n\
         \x20       P { a: x, a: y } => x + y,\n\
         \x20   }\n\
         }\n",
        "module a\n\nrecord P { a: Int, b: Int }\n\n\
         fn f(p: P) -> Int {\n\
         \x20   let P { a, a: y } = p\n\
         \x20   a + y\n\
         }\n",
        "module a\n\nchoice C { One { n: Int } }\n\n\
         fn f(c: C) -> Int {\n\
         \x20   match c {\n\
         \x20       One { n: a, n: b } => a + b,\n\
         \x20   }\n\
         }\n",
    ] {
        let (sources, checked) = check(source);
        let text = rendered(&sources, &checked.diagnostics);
        assert!(
            codes_of(&checked.diagnostics).contains(&deed_typeck::codes::DUPLICATE_PATTERN_FIELD),
            "should refuse duplicate pattern field:\n{text}"
        );
        assert!(text.contains("is named twice in this pattern"), "{text}");
    }

    check_ok(
        "module a\n\nrecord P { a: Int, b: Int }\n\n\
         fn f(p: P) -> Int {\n\
         \x20   match p {\n\
         \x20       P { a: x, b: y } => x + y,\n\
         \x20   }\n\
         }\n",
    );
}

#[test]
fn renaming_the_binding_fixes_it() {
    check_ok(&with_prelude(
        "fn handled(limit: Int) -> Int {\n\
         \x20 match small(limit) {\n\
         \x20   ok(value) => value,\n\
         \x20   err(TooBig { limit: reached }) => reached,\n\
         \x20   err(Empty) => 0,\n\
         \x20 }\n\
         }\n",
    ));
}

/// A handler's `implements` clause must name an effect even when the handler
/// writes no operations. A record or other declaration used to slip through
/// because only operation signatures were compared.
#[test]
fn a_handler_must_implement_an_effect() {
    let (sources, checked) = check(
        "module a\n\n\
         record P { a: Int }\n\n\
         handler H implements P { }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::IMPLEMENTS_NOT_EFFECT),
        "{text}"
    );
    assert!(
        text.contains("`P` is a record, and a handler implements an effect"),
        "{text}"
    );

    let (sources, checked) = check(
        "module a\n\n\
         fn f() -> Int { 1 }\n\n\
         handler H implements f { }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::IMPLEMENTS_NOT_EFFECT),
        "{text}"
    );

    check_ok(
        "module a\n\n\
         effect E { fn op() -> () }\n\n\
         handler H implements E {\n\
         \x20   fn op() -> () {}\n\
         }\n",
    );
}

/// A handler operation may omit types because the effect already wrote them.
/// When it writes a type anyway it has to match the effect rather than being
/// silently ignored.
#[test]
fn handler_operation_annotations_must_match_the_effect() {
    for source in [
        "module a\n\n\
         effect E { fn op(x: Int) -> Int }\n\n\
         handler H implements E {\n\
         \x20   fn op(x: String) -> Int { 0 }\n\
         }\n",
        "module a\n\n\
         effect E { fn op(x: Int) -> Int }\n\n\
         handler H implements E {\n\
         \x20   fn op(x: Int) -> String { x }\n\
         }\n",
    ] {
        let (sources, checked) = check(source);
        let text = rendered(&sources, &checked.diagnostics);
        assert!(
            codes_of(&checked.diagnostics).contains(&deed_typeck::codes::TYPE_MISMATCH),
            "{text}"
        );
        assert!(text.contains("expected `Int`, found `String`"), "{text}");
    }

    check_ok(
        "module a\n\n\
         effect E { fn op(x: Int) -> Int }\n\n\
         handler H implements E {\n\
         \x20   fn op(x: Int) -> Int { x + 1 }\n\
         }\n",
    );
}

/// Contract clauses are checked as part of their function, so `?` there has
/// to propagate through that function's return type. The return type used to
/// be pushed only after the clauses, so `?` in a `where` or `ensures` clause
/// saw an empty stack and skipped the check entirely.
#[test]
fn try_in_a_contract_uses_the_function_return_type() {
    let (sources, checked) = check(
        "module a\n\n\
         fn helper() -> Result<Int, String> { err(\"no\") }\n\n\
         fn f(n: Int) -> Int\n\
         \x20 where\n\
         \x20   helper()? == n,\n\
         { n }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::TRY_NEEDS_RESULT_RETURN),
        "{text}"
    );

    let (sources, checked) = check(
        "module a\n\n\
         fn helper() -> Result<Int, Int> { err(1) }\n\n\
         fn f(n: Int) -> Result<Int, String>\n\
         \x20 ensures\n\
         \x20   ok => helper()? == n,\n\
         { ok(n) }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::TYPE_MISMATCH),
        "{text}"
    );
    assert!(text.contains("expected `String`, found `Int`"), "{text}");

    check_ok(
        "module a\n\n\
         fn helper() -> Result<Int, String> { ok(1) }\n\n\
         fn f(n: Int) -> Result<Int, String>\n\
         \x20 where\n\
         \x20   helper()? == n,\n\
         \x20 ensures\n\
         \x20   ok => n >= 1,\n\
         { ok(n) }\n",
    );
}

/// `return` and `?` need a function to return from. A test block used to
/// accept both; `return` or a failing `?` then ended the test early and
/// skipped the assertions after it, while the runner reported the test as
/// passing.
#[test]
fn return_and_try_are_refused_outside_a_function() {
    let (sources, checked) = check(
        "module a\n\n\
         test \"skips\" {\n\
         \x20   return 5\n\
         \x20   assert false\n\
         }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::RETURN_OUTSIDE_FUNCTION),
        "{text}"
    );
    assert!(text.contains("inside a test block"), "{text}");

    let (sources, checked) = check(
        "module a\n\n\
         fn helper() -> Result<Int, String> { err(\"no\") }\n\n\
         test \"t\" {\n\
         \x20   let x = helper()?\n\
         \x20   assert x == 1\n\
         }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::TRY_NEEDS_RESULT_RETURN),
        "{text}"
    );
    assert!(text.contains("this is a test block"), "{text}");

    for source in [
        "module a\n\n\
         effect E { fn get() -> Int }\n\n\
         handler H implements E {\n\
         \x20   state n: Int\n\
         \x20   fn get() -> Int { n }\n\
         \x20   finally { return }\n\
         }\n\
         fn f() -> Int { with H { n: 1 } { E.get() } }\n",
        "module a\n\n\
         effect E { fn get() -> Int }\n\n\
         handler H implements E {\n\
         \x20   fn get() -> Int { 1 }\n\
         \x20   finally {\n\
         \x20       let x = ok(1)?\n\
         \x20       ()\n\
         \x20   }\n\
         }\n",
    ] {
        let (sources, checked) = check(source);
        let text = rendered(&sources, &checked.diagnostics);
        assert!(
            codes_of(&checked.diagnostics)
                .iter()
                .any(|code| *code == deed_typeck::codes::RETURN_OUTSIDE_FUNCTION
                    || *code == deed_typeck::codes::TRY_NEEDS_RESULT_RETURN),
            "should refuse return/try in finally:\n{text}"
        );
    }

    check_ok(
        "module a\n\n\
         fn early(n: Int) -> Int {\n\
         \x20   if n > 0 { return 1 }\n\
         \x20   0\n\
         }\n",
    );
}

/// A match is only exhaustive if every value has an arm. Primitive matches
/// (`Int`, `Str`, `Bool`) skipped the exhaustiveness check entirely, so an
/// incomplete match passed `deed check` and failed at runtime with "no arm of
/// this match accepted".
#[test]
fn matching_a_primitive_requires_a_catch_all() {
    for (source, mention) in [
        (
            "module a\n\nfn f(n: Int) -> Int {\n    match n {\n        1 => 10,\n    }\n}\n",
            "Int",
        ),
        (
            "module a\n\nfn f(s: String) -> Int {\n    match s {\n        \"a\" => 1,\n    }\n}\n",
            "String",
        ),
        (
            "module a\n\nfn f(b: Bool) -> Int {\n    match b {\n        true => 1,\n    }\n}\n",
            "`false`",
        ),
    ] {
        let (sources, checked) = check(source);
        let text = rendered(&sources, &checked.diagnostics);
        assert!(
            codes_of(&checked.diagnostics).contains(&deed_typeck::codes::NON_EXHAUSTIVE_MATCH),
            "should refuse incomplete match:\n{text}"
        );
        assert!(text.contains(mention), "{text}");
    }

    check_ok(
        "module a\n\n\
         fn f(n: Int) -> Int {\n\
         \x20   match n {\n\
         \x20       1 => 10,\n\
         \x20       _ => 0,\n\
         \x20   }\n\
         }\n",
    );
    check_ok(
        "module a\n\n\
         fn f(b: Bool) -> Int {\n\
         \x20   match b {\n\
         \x20       true => 1,\n\
         \x20       false => 0,\n\
         \x20   }\n\
         }\n",
    );
    check_ok(
        "module a\n\n\
         fn f(s: String) -> Int {\n\
         \x20   match s {\n\
         \x20       \"a\" => 1,\n\
         \x20       other => 0,\n\
         \x20   }\n\
         }\n",
    );
}

/// `unchanged` names the handler state to compare across a call, so its
/// argument has to be an effect. Records and locals passed check and then
/// stopped in the interpreter with "cannot run this effect reference".
#[test]
fn unchanged_requires_an_effect() {
    for source in [
        "module a\n\n\
         record R { n: Int }\n\n\
         fn f() -> Int\n\
         \x20 ensures ok => unchanged(R),\n\
         { 1 }\n",
        "module a\n\n\
         effect E { fn op() -> () }\n\n\
         fn f(x: Int) -> Int\n\
         \x20 ensures ok => unchanged(x),\n\
         { 1 }\n",
    ] {
        let (sources, checked) = check(source);
        let text = rendered(&sources, &checked.diagnostics);
        assert!(
            codes_of(&checked.diagnostics).contains(&deed_typeck::codes::UNCHANGED_NEEDS_EFFECT),
            "should refuse non-effect in unchanged:\n{text}"
        );
        assert!(text.contains("not an effect"), "{text}");
    }

    check_ok(
        "module a\n\n\
         effect E { fn op() -> () }\n\n\
         fn f() -> Int\n\
         \x20 uses E.op,\n\
         \x20 ensures ok => unchanged(E),\n\
         {\n\
         \x20   E.op()\n\
         \x20   1\n\
         }\n",
    );
}

/// `return` in a closure targets the closure, not the function around it. A
/// closure annotated `Fn() -> String` whose body returns `5` used to pass
/// because the `5` was checked against the enclosing function's `Int`.
#[test]
fn a_closure_return_is_checked_against_the_closure_not_the_enclosing_function() {
    let (sources, checked) = check(
        "module a\n\n\
         fn f() -> Int {\n\
         \x20   let g: Fn() -> String = || { return 5 }\n\
         \x20   if g() == \"x\" { 1 } else { 0 }\n\
         }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::TYPE_MISMATCH),
        "{text}"
    );

    // A closure returning a `String` inside an `Int`-returning function is
    // valid; checking the return against the enclosing function rejected it.
    check_ok(
        "module a\n\n\
         fn f() -> Int {\n\
         \x20   let g = || { return \"x\" }\n\
         \x20   if g() == \"x\" { 1 } else { 0 }\n\
         }\n",
    );

    // The closure's tail and its explicit return have to agree.
    let (sources, checked) = check(
        "module a\n\n\
         fn f() -> Int {\n\
         \x20   let g = || {\n\
         \x20       if true { return 5 }\n\
         \x20       \"x\"\n\
         \x20   }\n\
         \x20   if g() == 5 { 1 } else { 0 }\n\
         }\n",
    );
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::TYPE_MISMATCH),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );
}

/// `?` in a closure propagates to the closure's result, not the enclosing
/// function's. Checking it against an `Int`-returning caller rejected valid
/// code; a closure whose own return type is not a Result still refuses it.
#[test]
fn try_in_a_closure_uses_the_closure_return_type() {
    check_ok(
        "module a\n\n\
         fn helper() -> Result<Int, String> { ok(1) }\n\n\
         fn f() -> Int {\n\
         \x20   let g = || {\n\
         \x20       let x = helper()?\n\
         \x20       ok(x + 1)\n\
         \x20   }\n\
         \x20   match g() {\n\
         \x20       ok(n) => n,\n\
         \x20       err(_) => 0,\n\
         \x20   }\n\
         }\n",
    );

    let (sources, checked) = check(
        "module a\n\n\
         fn helper() -> Result<Int, String> { ok(1) }\n\n\
         fn f() -> Int {\n\
         \x20   let g = || {\n\
         \x20       let x = helper()?\n\
         \x20       x + 1\n\
         \x20   }\n\
         \x20   g()\n\
         }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::TRY_NEEDS_RESULT_RETURN),
        "{text}"
    );
    assert!(text.contains("closure returning a `Result`"), "{text}");
}

#[test]
fn try_uses_the_first_return_and_ignores_unknown_or_never_returns() {
    let (sources, checked) = check(
        "module a\n\n\
         fn good() -> Result<Int, String> { ok(1) }\n\
         fn other() -> Result<Int, Int> { ok(2) }\n\n\
         fn f() -> Result<Int, String> {\n\
         \x20   let g = || {\n\
         \x20       if true { return good() }\n\
         \x20       let x = other()?\n\
         \x20       ok(x)\n\
         \x20   }\n\
         \x20   g()\n\
         }\n",
    );
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::TYPE_MISMATCH),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );

    let (sources, checked) = check(
        "module a\n\n\
         fn helper() -> Result<Int, String> { ok(1) }\n\n\
         fn f() -> Int {\n\
         \x20   let g = || {\n\
         \x20       if true { return 1 }\n\
         \x20       let x = helper()?\n\
         \x20       x\n\
         \x20   }\n\
         \x20   g()\n\
         }\n",
    );
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::TRY_NEEDS_RESULT_RETURN),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );

    for source in [
        "module a\n\n\
         type Loop = Loop\n\n\
         fn helper() -> Result<Int, String> { ok(1) }\n\
         fn unknown() -> Loop { abandon }\n\n\
         fn f() -> Int {\n\
         \x20   let g = || {\n\
         \x20       if true { return unknown() }\n\
         \x20       let x = helper()?\n\
         \x20       x\n\
         \x20   }\n\
         \x20   g()\n\
         }\n",
        "module a\n\n\
         fn helper() -> Result<Int, String> { ok(1) }\n\n\
         fn f() -> Int {\n\
         \x20   let g = || {\n\
         \x20       let x = helper()?\n\
         \x20       abandon\n\
         \x20   }\n\
         \x20   g()\n\
         }\n",
    ] {
        let (sources, checked) = check(source);
        assert!(
            !codes_of(&checked.diagnostics).contains(&deed_typeck::codes::TRY_NEEDS_RESULT_RETURN),
            "{}",
            rendered(&sources, &checked.diagnostics)
        );
    }

    let (sources, checked) = check(
        "module a\n\n\
         type Loop = Loop\n\n\
         fn helper() -> Result<Int, String> { ok(1) }\n\n\
         fn f() -> Loop {\n\
         \x20   let x = helper()?\n\
         \x20   x\n\
         }\n",
    );
    assert!(
        !codes_of(&checked.diagnostics).contains(&deed_typeck::codes::TRY_NEEDS_RESULT_RETURN),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );

    let (sources, checked) = check(
        "module a\n\n\
         fn helper() -> Result<Int, String> { ok(1) }\n\n\
         fn f() -> Int {\n\
         \x20   let x = helper()?\n\
         \x20   x\n\
         }\n",
    );
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::TRY_NEEDS_RESULT_RETURN),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );
}

/// `with` installs a handler. A record or other value there used to pass
/// `deed check` and stop in the interpreter with "cannot run this handler".
#[test]
fn with_requires_a_handler_declaration() {
    let (sources, checked) = check(
        "module a\n\n\
         record P { a: Int }\n\n\
         fn f() -> Int {\n\
         \x20   with P { a: 1 } { 1 }\n\
         }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::NOT_A_HANDLER),
        "{text}"
    );
    assert!(text.contains("`with` installs handlers"), "{text}");

    check_ok(
        "module a\n\n\
         effect E { fn op() -> Int }\n\n\
         handler H implements E {\n\
         \x20   state n: Int\n\
         \x20   fn op() -> Int { n }\n\
         }\n\n\
         fn f() -> Int {\n\
         \x20   with H { n: 1 } { E.op() }\n\
         }\n",
    );
}

/// An `if` with no `else` yields `()` when the condition is false. A function
/// returning `Int` whose tail was `if b { 1 }` passed check and returned `()`
/// under the interpreter; the compiled module failed validation.
#[test]
fn an_if_without_else_cannot_be_the_int_tail_of_a_function() {
    let (sources, checked) = check(
        "module a\n\n\
         fn f(b: Bool) -> Int {\n\
         \x20   if b { 1 }\n\
         }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::TYPE_MISMATCH),
        "{text}"
    );
    assert!(text.contains("expected `Int`"), "{text}");

    check_ok(
        "module a\n\n\
         fn f(b: Bool) -> () {\n\
         \x20   if b { () }\n\
         }\n",
    );
    check_ok(
        "module a\n\n\
         fn f(b: Bool) -> Int {\n\
         \x20   if b { return 1 }\n\
         \x20   return 0\n\
         }\n",
    );
}

/// `old` and `unchanged` only mean something inside a contract clause. The
/// checker accepted them in a body and the interpreter stopped with a
/// "not runnable" hole.
#[test]
fn old_and_unchanged_are_refused_outside_a_contract() {
    let (sources, checked) = check(
        "module a\n\n\
         fn f(n: Int) -> Int {\n\
         \x20   old(n)\n\
         }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::CONTRACT_ONLY),
        "{text}"
    );
    assert!(text.contains("`old(...)` names a value on entry"), "{text}");

    let (sources, checked) = check(
        "module a\n\n\
         effect E { fn op() -> () }\n\n\
         fn f() -> Bool {\n\
         \x20   unchanged(E)\n\
         }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::CONTRACT_ONLY),
        "{text}"
    );

    check_ok(
        "module a\n\n\
         fn f(n: Int) -> Int\n\
         \x20 ensures\n\
         \x20   ok => result == old(n),\n\
         {\n\
         \x20   n\n\
         }\n",
    );
}

/// A member list with one name twice leaves every lookup choosing silently
/// between two declarations. The resolver catches duplicate top-level names
/// and duplicate bindings; these live inside one declaration.
#[test]
fn duplicate_member_names_in_a_declaration_are_refused() {
    for source in [
        "module a\n\nrecord P { a: Int, a: Int }\n",
        "module a\n\nchoice C { A { x: Int, x: Int } }\n",
        "module a\n\neffect E { fn op() -> Int fn op() -> Int }\n",
        "module a\n\neffect E { fn op() -> Int }\n\nhandler H implements E {\n    fn op() -> Int { 1 }\n    fn op() -> Int { 2 }\n}\n",
    ] {
        let (sources, checked) = check(source);
        let text = rendered(&sources, &checked.diagnostics);
        assert!(
            codes_of(&checked.diagnostics).contains(&deed_typeck::codes::DUPLICATE_MEMBER),
            "should refuse duplicate member:\n{text}"
        );
    }

    check_ok(
        "module a\n\n\
         record P { a: Int, b: Int }\n\
         choice C { A { x: Int, y: Int }, B }\n\
         effect E { fn one() -> Int fn two() -> Int }\n",
    );
}

/// A literal that gives the same field twice passed check; the interpreter
/// kept the last value and the compiled backend read the first. It is one
/// field written once, or an error.
#[test]
fn a_duplicate_field_in_a_literal_is_refused() {
    let (sources, checked) = check(
        "module a\n\n\
         record P { a: Int, b: Int }\n\n\
         fn f() -> P {\n\
         \x20   P { a: 1, a: 2, b: 3 }\n\
         }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::DUPLICATE_FIELD),
        "{text}"
    );
    assert!(text.contains("`P` is given `a` twice"), "{text}");

    let (sources, checked) = check(
        "module a\n\n\
         choice C { A { x: Int } }\n\n\
         fn f() -> C {\n\
         \x20   A { x: 1, x: 2 }\n\
         }\n",
    );
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::DUPLICATE_FIELD),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );

    check_ok(
        "module a\n\n\
         record P { a: Int, b: Int }\n\n\
         fn f() -> P {\n\
         \x20   P { a: 1, b: 2 }\n\
         }\n",
    );
}

/// An arm whose field or payload pattern is a test does not cover every value
/// of its variant. `One { n: 5 }` leaves `One { n: 6 }` with no arm, and the
/// match used to be accepted because the variant name was in the arm.
#[test]
fn a_tested_subpattern_does_not_make_a_match_exhaustive() {
    let (sources, checked) = check(
        "module a\n\n\
         choice C { One { n: Int }, Two }\n\n\
         fn f(c: C) -> Int {\n\
         \x20   match c {\n\
         \x20       One { n: 5 } => 5,\n\
         \x20       Two => 0,\n\
         \x20   }\n\
         }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::NON_EXHAUSTIVE_MATCH),
        "{text}"
    );
    assert!(text.contains("`One`"), "{text}");

    let (sources, checked) = check(
        "module a\n\n\
         fn g(r: Result<Int, String>) -> Int {\n\
         \x20   match r {\n\
         \x20       ok(5) => 5,\n\
         \x20       err(_) => 0,\n\
         \x20   }\n\
         }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::NON_EXHAUSTIVE_MATCH),
        "{text}"
    );
    assert!(text.contains("`ok`"), "{text}");

    check_ok(
        "module a\n\n\
         choice C { One { n: Int }, Two }\n\n\
         fn f(c: C) -> Int {\n\
         \x20   match c {\n\
         \x20       One { n: 5 } => 5,\n\
         \x20       One { n } => n,\n\
         \x20       Two => 0,\n\
         \x20   }\n\
         }\n",
    );
    check_ok(
        "module a\n\n\
         fn g(r: Result<Int, String>) -> Int {\n\
         \x20   match r {\n\
         \x20       ok(5) => 5,\n\
         \x20       ok(n) => n,\n\
         \x20       err(_) => 0,\n\
         \x20   }\n\
         }\n",
    );
}

/// A `let` has no second arm, so a pattern that can fail leaves names unbound.
/// `let ok(x) = r` passed the checker and then every use of `x` reached the
/// interpreter's "not runnable" hole.
#[test]
fn a_refutable_let_pattern_is_refused() {
    for source in [
        "module a\n\nfn f(r: Result<Int, String>) -> Int {\n    let ok(x) = r\n    x\n}\n",
        "module a\n\nfn f(n: Int) -> Int {\n    let 5 = n\n    0\n}\n",
        "module a\n\nfn f(b: Bool) -> Int {\n    let true = b\n    0\n}\n",
        "module a\n\nchoice C { A, B }\n\nfn f(c: C) -> Int {\n    let A = c\n    0\n}\n",
        "module a\n\nrecord P { a: Int }\n\nfn f(p: P) -> Int {\n    let P { a: 5 } = p\n    a\n}\n",
    ] {
        let (sources, checked) = check(source);
        assert!(
            codes_of(&checked.diagnostics).contains(&deed_typeck::codes::REFUTABLE_LET),
            "should refuse a refutable let:\n{}",
            rendered(&sources, &checked.diagnostics)
        );
    }

    check_ok(
        "module a\n\nrecord P { a: Int, b: Int }\n\n\
         fn f(p: P) -> Int {\n\
         \x20   let P { a, b } = p\n\
         \x20   a + b\n\
         }\n",
    );
}

/// A variant or record pattern names a nominal type. Matching a variant of
/// one choice against an `Int` or another choice, or naming fields the type
/// does not have, used to check cleanly because a path pattern gave
/// `bind_pattern` nothing to do.
#[test]
fn variant_and_record_patterns_must_match_the_scrutinee_type_and_fields() {
    let (sources, checked) = check(
        "module a\n\n\
         choice C { A, B }\n\
         record P { a: Int }\n\n\
         fn f(n: Int) -> Int {\n\
         \x20   match n {\n\
         \x20       A => 1,\n\
         \x20       _ => 0,\n\
         \x20   }\n\
         }\n",
    );
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::PATTERN_MISMATCH),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );

    let (sources, checked) = check(
        "module a\n\n\
         record P { a: Int }\n\n\
         fn g(p: P) -> Int {\n\
         \x20   let P { z } = p\n\
         \x20   z\n\
         }\n",
    );
    assert!(
        rendered(&sources, &checked.diagnostics).contains("has no field `z`"),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );

    let (sources, checked) = check(
        "module a\n\n\
         record P { a: Int }\n\n\
         fn h() -> Int {\n\
         \x20   let P { a } = 5\n\
         \x20   a\n\
         }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("matches the record `P`, and this is `Int`"),
        "{text}"
    );

    check_ok(
        "module a\n\n\
         choice C { A, B { n: Int } }\n\n\
         fn ok_match(c: C) -> Int {\n\
         \x20   match c {\n\
         \x20       A => 0,\n\
         \x20       B { n } => n,\n\
         \x20   }\n\
         }\n",
    );
}

/// A literal pattern is a claim about the scrutinee's type. An `Int` literal
/// never matches a `String`, and a `Bool` literal never matches an `Int`;
/// these used to check cleanly because literal patterns bind nothing.
#[test]
fn literal_patterns_are_checked_against_the_scrutinee_type() {
    let (sources, checked) = check(
        "module a\n\n\
         fn f(s: String) -> Int {\n\
         \x20   match s {\n\
         \x20       5 => 1,\n\
         \x20       _ => 0,\n\
         \x20   }\n\
         }\n",
    );
    assert!(
        codes_of(&checked.diagnostics).contains(&deed_typeck::codes::PATTERN_MISMATCH),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );
    assert!(
        rendered(&sources, &checked.diagnostics).contains("can only match `Int`"),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );

    check_ok(
        "module a\n\n\
         fn f(s: String) -> Int {\n\
         \x20   match s {\n\
         \x20       \"yes\" => 1,\n\
         \x20       _ => 0,\n\
         \x20   }\n\
         }\n",
    );
}
