//! Type checking behaviour.
//!
//! This used to open by saying two things got most of the attention: what the
//! checker refuses to say when it does not know, and refinements. Both were
//! the point when the sentence was written and neither is the largest thing
//! here now. Handlers are, on either way of counting, and they arrived long
//! after. Attention is not countable anyway, so the header no longer claims
//! any, and says something that can be read off the file instead.
//!
//! Most of these tests hand the checker a module and then either insist it is
//! accepted or name diagnostic codes that should come back, usually the whole
//! list of them in order. A few ask for something no code carries: that a
//! particular sentence is absent from the rendering, the shape of a fix, and
//! how many obligations landed in a tier. None of them settles for asserting
//! that something failed, which matters because most of these rules were
//! written to replace a worse message rather than to replace silence: a test
//! that only asked for failure would have passed before the change it was
//! written for.
//!
//! This paragraph used to open with a total, and the total was wrong: ninety
//! one when the file held a hundred and thirty-seven, because nothing counted
//! it and everyone who added a test read past it. The claim worth making about
//! this file is the last sentence above, which stays true however many tests
//! there are.
//!
//! What that leaves out is what the reader sees. A code is not a sentence, so
//! the tests whose subject is the wording go on to render the diagnostic and
//! look for the phrase, and those are the ones to copy when adding a message
//! anybody is meant to act on.

use deed_diagnostics::{Diagnostic, SourceMap, render_human};
use deed_lexer::tokenize;
use deed_parser::parse;
use deed_resolve::{Universe, resolve};
use deed_typeck::{Checked, Tier, Ty, Types, World, check, codes, surface};

/// The other modules a test source can see.
#[derive(Default)]
struct Deps {
    universe: Universe,
    world: World,
}

fn check_source(src: &str) -> (SourceMap, Checked) {
    check_source_in(src, &Deps::default())
}

fn check_source_in(src: &str, deps: &Deps) -> (SourceMap, Checked) {
    let mut sources = SourceMap::new();
    let file = sources.add("test.deed", src);

    let lexed = tokenize(file, sources.file(file).text());
    assert!(!lexed.has_errors(), "test source should lex cleanly");
    let parsed = parse(file, &lexed.tokens);
    assert!(!parsed.has_errors(), "test source should parse cleanly");
    let resolved = resolve(file, &parsed.module, &deps.universe);
    assert!(
        !resolved.has_errors(),
        "test source should resolve cleanly: {:?}",
        resolved
            .diagnostics
            .iter()
            .map(|d| d.message.clone())
            .collect::<Vec<_>>()
    );

    let checked = check(file, &parsed.module, &resolved.resolutions, &deps.world);
    (sources, checked)
}

/// The other modules, parsed and lowered.
///
/// An import with nothing behind it is an error now, and a name from elsewhere
/// has a type now, so a test about one needs a real module declaring it.
fn universe_of(modules: &[&str]) -> Deps {
    let mut deps = Deps::default();
    let mut sources = SourceMap::new();
    for (index, source) in modules.iter().enumerate() {
        let file = sources.add(format!("dep{index}.deed"), *source);
        let lexed = tokenize(file, sources.file(file).text());
        let parsed = parse(file, &lexed.tokens);
        deps.universe.add(&parsed.module);
    }

    // A second pass, because a module's surface needs its own names resolved
    // and that needs every module already registered.
    let mut sources = SourceMap::new();
    let mut surfaces = Vec::new();
    for (index, source) in modules.iter().enumerate() {
        let file = sources.add(format!("dep{index}.deed"), *source);
        let lexed = tokenize(file, sources.file(file).text());
        let parsed = parse(file, &lexed.tokens);
        let resolved = resolve(file, &parsed.module, &deps.universe);
        if let Some(name) = &parsed.module.name {
            surfaces.push((
                name.to_string_path(),
                surface(file, &parsed.module, &resolved.resolutions),
            ));
        }
    }
    deps.world = World::of(surfaces);

    deps
}

fn check_ok(src: &str) -> Types {
    check_ok_in(src, &Deps::default())
}

fn check_ok_in(src: &str, deps: &Deps) -> Types {
    let (sources, checked) = check_source_in(src, deps);
    if !checked.diagnostics.is_empty() {
        let rendered: Vec<String> = checked
            .diagnostics
            .iter()
            .map(|d| render_human(&sources, d))
            .collect();
        panic!("expected a clean check:\n{}", rendered.join("\n"));
    }
    checked.types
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

// -- the worked example ----------------------------------------------------

#[test]
fn the_worked_example_type_checks() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/transfer.deed");
    let source = std::fs::read_to_string(path).expect("examples/transfer.deed should exist");

    let mut sources = SourceMap::new();
    let file = sources.add("examples/transfer.deed", source);
    let lexed = tokenize(file, sources.file(file).text());
    let parsed = parse(file, &lexed.tokens);
    let resolved = resolve(file, &parsed.module, &Universe::new());
    assert!(!resolved.has_errors());

    let checked = check(file, &parsed.module, &resolved.resolutions, &World::new());
    if !checked.diagnostics.is_empty() {
        panic!(
            "the worked example should type check:\n{}",
            rendered(&sources, &checked.diagnostics)
        );
    }
}

#[test]
fn the_worked_example_proves_its_refinements() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/transfer.deed");
    let source = std::fs::read_to_string(path).unwrap();

    let mut sources = SourceMap::new();
    let file = sources.add("transfer.deed", source);
    let lexed = tokenize(file, sources.file(file).text());
    let parsed = parse(file, &lexed.tokens);
    let resolved = resolve(file, &parsed.module, &Universe::new());
    let checked = check(file, &parsed.module, &resolved.resolutions, &World::new());

    assert!(
        checked.types.obligations_at(Tier::Proven) > 0,
        "the example should discharge something statically"
    );
    assert_eq!(
        checked.types.obligations_at(Tier::Guarded),
        0,
        "nothing in the example should have needed a runtime check"
    );
}

// -- what the checker refuses to guess -------------------------------------

#[test]
fn a_name_from_another_module_has_a_type() {
    // A name that came from an import used to have no type at all, so nothing
    // done with it was ever checked. It is now identified by the module it
    // came from together with the name it was declared under, which needs no
    // numbering shared between modules.
    let src = "module a\n\n\
               use other.{Thing}\n\n\
               record R { field: Thing }\n\n\
               fn g(r: R) -> Thing { r.field }\n";
    let types = check_ok_in(
        src,
        &universe_of(&["module other\n\nrecord Thing { n: Int }\n"]),
    );

    let start = src.find("r.field").unwrap() as u32;
    let span = deed_diagnostics::Span::new(start, start + "r.field".len() as u32);
    assert_eq!(
        types.type_of(span),
        Some(&Ty::External {
            module: "other".into(),
            name: "Thing".into(),
            args: Vec::new(),
        })
    );
}

#[test]
fn an_operator_with_one_unknown_side_says_nothing() {
    // `balanse` does not resolve, so it has no type, and a type that agrees
    // with everything is what keeps one mistake from being reported twice.
    // The resolver has already said the name is missing.
    let mut sources = SourceMap::new();
    let file = sources.add(
        "test.deed",
        "module a\n\n\
         record Money { units: Int }\n\n\
         fn f(m: Money) -> Bool { balanse() < m }\n\n\
         fn g(m: Money) -> Bool { balanse() - m == balanse() }\n",
    );
    let lexed = tokenize(file, sources.file(file).text());
    let parsed = parse(file, &lexed.tokens);
    let resolved = resolve(file, &parsed.module, &Universe::new());
    let checked = check(file, &parsed.module, &resolved.resolutions, &World::new());
    assert!(
        checked.diagnostics.is_empty(),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );
}

#[test]
fn an_operator_with_two_known_sides_is_checked() {
    let (sources, checked) = check_source(
        "module a\n\nrecord Money { units: Int }\n\nfn f(m: Money, n: Money) -> Int { m + n }\n",
    );
    assert!(
        codes_of(&checked.diagnostics).contains(&codes::TYPE_MISMATCH),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("found `Money`") || text.contains("`Money`"),
        "{text}"
    );
}

#[test]
fn the_question_mark_rejects_a_type_that_is_only_named_like_a_result() {
    // `?` went unchecked here while the `Result` in scope came from an import
    // and so had no type. It has one now, and a record another module happens
    // to have called `Result` is not the one the language provides.
    let (sources, checked) = check_source_in(
        "module a\n\nuse std/result.{Result}\n\nfn f(r: Result) -> Int { r? }\n",
        &universe_of(&["module std/result\n\nrecord Result { n: Int }\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_A_RESULT]);
    assert!(rendered(&sources, &checked.diagnostics).contains("`?` needs a `Result`"));
}

// -- operators -------------------------------------------------------------

#[test]
fn plus_joins_two_strings() {
    check_ok("module a\n\nfn greet(name: String) -> String { \"hello, \" + name }\n");
}

#[test]
fn plus_will_not_join_a_number_to_a_string() {
    // There is no conversion between them, so guessing which one the author
    // meant would be guessing.
    let (sources, checked) =
        check_source("module a\n\nfn f(n: Int) -> String { \"count: \" + n }\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("joined with this"), "{text}");
    assert!(
        text.contains("`String`") && text.contains("`Int`"),
        "{text}"
    );
}

#[test]
fn plus_still_adds_two_numbers() {
    check_ok("module a\n\nfn f(n: Int) -> Int { n + 1 }\n");
}

/// The half of the ordering rule that was kept rather than chosen.
///
/// The rule this test guards replaced one that asked only that both sides
/// agree, so text was comparable before anybody narrowed anything and the
/// narrowing left it in. It stays because it is the only thing in the language
/// that puts two pieces of text in an order and never ties two of them that
/// differ: `length` and `to_int` both rank text and both tie, `ab` with `ba`
/// and `007` with `7`, and `Io.list` sorts file names but wants a `Dir` and a
/// written file per comparison and ties whatever the filesystem does not tell
/// apart. A record is refused below and a caller who wants two of them ranked
/// passes the comparison in, which asks that caller for nothing it does not
/// already have to have, since the shape of a record does not say which field
/// decides the order and some of those fields have no order of their own.
/// `split(s, "")` reaches the characters, so a comparator over text is
/// writable too, but only over the characters it names, and everything else
/// ties.
#[test]
fn strings_are_ordered() {
    check_ok("module a\n\nfn f(a: String, b: String) -> Bool { a < b }\n");
}

#[test]
fn a_record_is_not_ordered() {
    // This used to pass here and fail at runtime, with a message blaming the
    // interpreter for not implementing something that has nothing to implement.
    let (sources, checked) = check_source(
        "module a\n\nrecord Point { x: Int }\n\nfn f(a: Point, b: Point) -> Bool { a < b }\n",
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_ORDERED]);
    assert!(rendered(&sources, &checked.diagnostics).contains("there is none on `Point`"));
}

#[test]
fn a_choice_is_not_ordered_either() {
    // The record case already pins the type name. A choice used to stop at the
    // code, so a rewrite that kept NOT_ORDERED and dropped the name would pass.
    let (sources, checked) = check_source(
        "module a\n\nchoice Tone { Plain, Loud }\n\nfn f(a: Tone, b: Tone) -> Bool { a >= b }\n",
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_ORDERED]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("there is none on `Tone`"), "{text}");
}

/// The case that decides whether this language wants a bound.
///
/// A record and a choice are concrete: the checker can look at them and see
/// there is no order. A type parameter is the one where a trait system would
/// have something to say, because `T: Ord` is exactly the sentence being
/// refused here. Both tests above existed and this one did not, which left
/// the deciding case as the unmeasured one.
///
/// It refuses, and the refusal is the reason a generic sort cannot be written
/// without passing the comparison in. Anything that loosens this is choosing
/// bounds, and should have to come past this test to do it.
#[test]
fn a_type_parameter_is_not_ordered() {
    let (sources, checked) =
        check_source("module a\n\nfn bigger<T>(a: T, b: T) -> Bool { a > b }\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_ORDERED]);
    assert!(
        rendered(&sources, &checked.diagnostics).contains("`T`, a type parameter"),
        "the message should name what it is, not just what it is not"
    );
}

/// And equality is not the same question, on the same type.
///
/// This is why the ordering refusal above costs so little. The bound people
/// reach for first is `Eq`, and here it is not a bound at all: `==` works on
/// a bare `T`, which is what lets `std/table` be a keyed table over any key
/// type without saying anything about it.
#[test]
fn a_type_parameter_is_still_comparable_for_equality() {
    check_ok("module a\n\nfn same<T>(a: T, b: T) -> Bool { a == b }\n");
}

#[test]
fn two_types_that_do_not_match_are_one_mistake_not_two() {
    // Saying the sides disagree and then that the type they do not share has
    // no ordering is two diagnostics for one edit.
    let (sources, checked) = check_source(
        "module a\n\nrecord Point { x: Int }\n\nfn f(a: Point, b: Int) -> Bool { a < b }\n",
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    assert_eq!(checked.diagnostics.len(), 1);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("Point") || text.contains("Int"), "{text}");
}

#[test]
fn anything_can_still_be_compared_for_equality() {
    // Equality is structural and total. Wanting to know whether two records
    // are the same is reasonable; wanting to know which one is larger is not.
    check_ok(
        "module a\n\nrecord Point { x: Int }\n\nfn f(a: Point, b: Point) -> Bool { a == b }\n",
    );
}

#[test]
fn a_refinement_over_a_string_is_ordered_through_its_base() {
    check_ok(
        "module a\n\n\
         type Name = String where length(value) > 0\n\n\
         fn f(a: Name, b: Name) -> Bool { a < b }\n",
    );
}

#[test]
fn length_takes_a_string_and_gives_a_number() {
    check_ok("module a\n\nfn f(s: String) -> Int { length(s) }\n");
}

#[test]
fn length_will_not_measure_a_number() {
    // Its own code rather than a plain mismatch, because `length` takes more
    // than one type now and "expected a String" would be the wrong half of
    // the story.
    let (sources, checked) = check_source("module a\n\nfn f(n: Int) -> Int { length(n) }\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_A_LIST]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("`length` needs something with a length, and this is `Int`"),
        "{text}"
    );
    assert!(text.contains("nothing to measure"), "{text}");
    assert!(
        text.contains("`length` measures a `String` or a `List`"),
        "{text}"
    );
}

#[test]
fn a_for_over_a_string_says_it_walks_a_list() {
    let (sources, checked) = check_source(
        "module a\n\nfn f(text: String) -> Int {\n  for c in text with n = 0 {\n    n + 1\n  }\n}\n",
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_A_LIST]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("`for` walks a list, and this is `String`"),
        "{text}"
    );
    assert!(text.contains("not a list"), "{text}");
    assert!(
        text.contains("there is one thing to walk in this language"),
        "{text}"
    );
}

#[test]
fn a_length_is_never_negative() {
    // The prelude says so, so a refinement that only needs that much is
    // Proven rather than checked again at runtime.
    let types = check_ok(
        "module a\n\n\
         type Counted = Int where value >= 0\n\n\
         fn f(s: String) -> Counted { length(s) }\n",
    );
    assert_eq!(types.obligations_at(Tier::Proven), 1);
}

// -- handlers ---------------------------------------------------------------

const COUNTER: &str = "module a\n\n\
     effect Counter {\n    fn set(to: Int) -> ()\n    fn value() -> Int\n}\n\n";

#[test]
fn a_handler_operation_takes_its_types_from_the_effect() {
    // Nothing here writes `Int` anywhere, and `to + 1` still has to be
    // arithmetic. Before this, every parameter in every handler body was the
    // unknown type, so nothing done with one was checked at all.
    check_ok(&format!(
        "{COUNTER}\
         handler InMemory implements Counter {{\n\
         \x20 state count: Int\n\n\
         \x20 fn set(to) -> () {{\n    count = to + 1\n  }}\n\n\
         \x20 fn value() -> Int {{\n    count\n  }}\n\
         }}\n"
    ));
}

#[test]
fn a_handler_operation_is_checked_against_those_types() {
    let (sources, checked) = check_source(&format!(
        "{COUNTER}\
         handler InMemory implements Counter {{\n\
         \x20 state count: String\n\n\
         \x20 fn set(to) -> () {{\n    count = to\n  }}\n\n\
         \x20 fn value() -> Int {{\n    1\n  }}\n\
         }}\n"
    ));
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("found `Int`"), "{text}");
    assert!(
        text.contains("expected `String`") || text.contains("String"),
        "{text}"
    );
}

#[test]
fn a_closure_over_handler_state_is_reported_with_its_wording() {
    let (sources, checked) = check_source(
        "module a\n\n\
         effect Give {\n\
         \x20 fn getter() -> Fn() -> Int\n\
         }\n\n\
         handler A implements Give {\n\
         \x20 state n: Int\n\n\
         \x20 fn getter() -> Fn() -> Int { || { n } }\n\
         }\n",
    );
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::CLOSURE_OVER_STATE]
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("`n` is handler state, and this closure can outlive the handler"),
        "{text}"
    );
    assert!(text.contains("read inside a closure"), "{text}");
    assert!(text.contains("the handler state it names"), "{text}");
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(
        diagnostic.secondary[0].message,
        "the handler state it names"
    );
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the closed-over name"
    );
}

#[test]
fn assigning_to_a_parameter_is_reported_with_its_wording() {
    let (sources, checked) = check_source("module a\n\nfn f(n: Int) -> Int {\n  n = 1\n  n\n}\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_ASSIGNABLE]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("`n` is a parameter, not handler state"),
        "{text}"
    );
    assert!(text.contains("cannot be assigned to"), "{text}");
    assert!(text.contains("declared here"), "{text}");
    assert!(
        text.contains("handler state is the only mutable thing in Deed"),
        "{text}"
    );
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared here");
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the assignment"
    );
}

#[test]
fn a_refined_state_field_is_an_obligation_like_any_other() {
    // This is the one that could not be written before. The parameter had no
    // type, unknown absorbs, and assigning it to a refined state field raised
    // nothing at all: no warning, no tier, no runtime check.
    let (_, checked) = check_source(
        "module a\n\n\
         type Positive = Int where value > 0\n\n\
         effect Counter {\n    fn set(to: Int) -> ()\n}\n\n\
         handler InMemory implements Counter {\n\
         \x20 state count: Positive\n\n\
         \x20 fn set(to) -> () {\n    count = to\n  }\n\
         }\n",
    );
    assert!(!checked.has_errors());
    assert_eq!(checked.types.obligations_at(Tier::Guarded), 1);
}

#[test]
fn a_handler_operation_the_effect_does_not_have_is_an_error() {
    let (sources, checked) = check_source(&format!(
        "{COUNTER}\
         handler InMemory implements Counter {{\n\
         \x20 state count: Int\n\n\
         \x20 fn set(to) -> () {{\n    count = to\n  }}\n\n\
         \x20 fn value() -> Int {{\n    count\n  }}\n\n\
         \x20 fn nonsense() -> Int {{\n    1\n  }}\n\
         }}\n"
    ));
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::OPERATION_MISMATCH]
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("`Counter` does not declare an operation called `nonsense`"),
        "{text}"
    );
    assert!(text.contains("not part of the effect"), "{text}");
    assert!(
        text.contains("the effect this handler implements"),
        "{text}"
    );
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(
        diagnostic.secondary[0].message,
        "the effect this handler implements"
    );
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the stray operation"
    );
}

#[test]
fn a_handler_operation_with_the_wrong_arity_is_an_error() {
    // Both parameters used to be accepted and both used to be unknown, so a
    // handler could disagree with its effect about the shape of a call and
    // nobody was told.
    let (sources, checked) = check_source(&format!(
        "{COUNTER}\
         handler InMemory implements Counter {{\n\
         \x20 state count: Int\n\n\
         \x20 fn set(to, extra) -> () {{\n    count = 1\n  }}\n\n\
         \x20 fn value() -> Int {{\n    count\n  }}\n\
         }}\n"
    ));
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::OPERATION_MISMATCH]
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("takes 1 argument, and this takes 2"),
        "{text}"
    );
    assert!(
        text.contains("the effect this handler implements"),
        "{text}"
    );
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(
        diagnostic.secondary[0].message,
        "the effect this handler implements"
    );
}

#[test]
fn a_handler_that_leaves_an_operation_out_is_an_error() {
    // The mirror of the test above, and the half that was never checked. A
    // `with` block discharges the effect rather than the operations written
    // inside the handler, so this used to typecheck, install, and fail at the
    // first call that reached `value`.
    let (sources, checked) = check_source(&format!(
        "{COUNTER}\
         handler InMemory implements Counter {{\n\
         \x20 state count: Int\n\n\
         \x20 fn set(to) -> () {{\n    count = to\n  }}\n\
         }}\n"
    ));
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::HANDLER_MISSING_OPERATION]
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("`InMemory` does not implement `value`"),
        "{text}"
    );
    assert!(text.contains("one operation still to write"), "{text}");
    assert!(
        text.contains("a `with` block discharges the effect"),
        "{text}"
    );
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "`Counter` declares them");
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the handler name"
    );
}

#[test]
fn every_operation_left_out_is_named_at_once() {
    // One diagnostic rather than one per operation. The mistake is the
    // handler, not each of the things it did not write, and a reader fixing it
    // wants the list in front of them.
    let (sources, checked) = check_source(&format!(
        "{COUNTER}\
         handler Empty implements Counter {{\n\
         \x20 state count: Int\n\
         }}\n"
    ));
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::HANDLER_MISSING_OPERATION]
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("`set`") && text.contains("`value`"), "{text}");
    assert!(text.contains("2 operations still to write"), "{text}");
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "`Counter` declares them");
}

#[test]
fn a_whole_handler_is_accepted() {
    // Worth having next to the two above: without it they would both pass on a
    // checker that rejected every handler there is.
    check_ok(&format!(
        "{COUNTER}\
         handler InMemory implements Counter {{\n\
         \x20 state count: Int\n\n\
         \x20 fn set(to) -> () {{\n    count = to\n  }}\n\n\
         \x20 fn value() -> Int {{\n    count\n  }}\n\
         }}\n"
    ));
}

#[test]
fn an_imported_effect_is_counted_the_same_way() {
    let (sources, checked) = check_source_in(
        "module a\n\n\
         use other.{Ledger}\n\n\
         handler InMemory implements Ledger {\n\
         \x20 state total: Int\n\n\
         \x20 fn post(amount) -> () {\n    total = total + amount\n  }\n\
         }\n",
        &universe_of(&[
            "module other\n\neffect Ledger {\n    fn post(amount: Int) -> ()\n    fn balance() -> Int\n}\n",
        ]),
    );
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::HANDLER_MISSING_OPERATION]
    );
    assert!(rendered(&sources, &checked.diagnostics).contains("does not implement `balance`"));
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary[0].message, "`Ledger` declares them");
    assert!(
        diagnostic.secondary[0].file.is_some(),
        "the effect is declared in another module"
    );
}

#[test]
fn an_extra_operation_on_an_imported_effect_points_at_the_other_file() {
    let (_, checked) = check_source_in(
        "module a\n\n\
         use other.{Ledger}\n\n\
         handler InMemory implements Ledger {\n\
         \x20 state total: Int\n\n\
         \x20 fn post(amount) -> () {\n    total = total + amount\n  }\n\n\
         \x20 fn invent() -> () {}\n\
         }\n",
        &universe_of(&["module other\n\neffect Ledger {\n    fn post(amount: Int) -> ()\n}\n"]),
    );
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::OPERATION_MISMATCH]
    );
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(
        diagnostic.secondary[0].message,
        "the effect this handler implements"
    );
    assert!(
        diagnostic.secondary[0].file.is_some(),
        "the effect is declared in another module"
    );
}

#[test]
fn a_handler_for_an_imported_effect_gets_its_types_too() {
    check_ok_in(
        "module a\n\n\
         use other.{Ledger}\n\n\
         handler InMemory implements Ledger {\n\
         \x20 state total: Int\n\n\
         \x20 fn post(amount) -> () {\n    total = total + amount\n  }\n\
         }\n",
        &universe_of(&["module other\n\neffect Ledger {\n    fn post(amount: Int) -> ()\n}\n"]),
    );
}

#[test]
fn an_imported_handler_operation_is_checked_against_those_types() {
    let (sources, checked) = check_source_in(
        "module a\n\n\
         use other.{Ledger}\n\n\
         handler InMemory implements Ledger {\n\
         \x20 state total: String\n\n\
         \x20 fn post(amount) -> () {\n    total = amount\n  }\n\
         }\n",
        &universe_of(&["module other\n\neffect Ledger {\n    fn post(amount: Int) -> ()\n}\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("found `Int`") || text.contains("expected `String`"),
        "{text}"
    );
}

#[test]
fn a_handler_literal_is_checked_against_its_state() {
    // `with InMemory { count: "hello" }` used to be accepted. The literal had
    // no type at all, so the field values were never compared with anything.
    let (sources, checked) = check_source(&format!(
        "{COUNTER}\
         handler InMemory implements Counter {{\n\
         \x20 state count: Int\n\n\
         \x20 fn set(to) -> () {{\n    count = to\n  }}\n\n\
         \x20 fn value() -> Int {{\n    count\n  }}\n\
         }}\n\n\
         test \"installing it\" {{\n\
         \x20 with InMemory {{ count: \"hello\" }} {{\n\
         \x20   assert Counter.value() == 0\n\
         \x20 }}\n\
         }}\n"
    ));
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    assert!(rendered(&sources, &checked.diagnostics).contains("found `String`"));
}

#[test]
fn a_handler_literal_missing_state_says_which() {
    let (sources, checked) = check_source(&format!(
        "{COUNTER}\
         handler InMemory implements Counter {{\n\
         \x20 state count: Int\n\
         \x20 state limit: Int\n\n\
         \x20 fn set(to) -> () {{\n    count = to\n  }}\n\n\
         \x20 fn value() -> Int {{\n    count + limit\n  }}\n\
         }}\n\n\
         test \"installing it\" {{\n\
         \x20 with InMemory {{ count: 0 }} {{\n\
         \x20   assert Counter.value() == 0\n\
         \x20 }}\n\
         }}\n"
    ));
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::MISSING_FIELDS]);
    assert!(rendered(&sources, &checked.diagnostics).contains("limit"));
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared here");
}

#[test]
fn a_handler_installed_by_name_alone_still_owes_its_state() {
    // #820: the literal above is checked and leaving it out altogether was
    // not. `with InMemory {` reads as the handler followed by the block, so
    // nothing compared the state against anything and the interpreter was
    // left to notice. A model wrote exactly this and got a clean check.
    let (sources, checked) = check_source(&format!(
        "{COUNTER}\
         handler InMemory implements Counter {{\n\
         \x20 state count: Int\n\n\
         \x20 fn set(to) -> () {{\n    count = to\n  }}\n\n\
         \x20 fn value() -> Int {{\n    count\n  }}\n\
         }}\n\n\
         test \"installing it\" {{\n\
         \x20 with InMemory {{\n\
         \x20   assert Counter.value() == 0\n\
         \x20 }}\n\
         }}\n"
    ));
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::MISSING_FIELDS]);
    assert!(rendered(&sources, &checked.diagnostics).contains("count"));
}

#[test]
fn a_handler_with_no_state_is_installed_by_name_alone() {
    // The other half of that rule: there is nothing to give, so naming the
    // handler is the whole of installing it, and asking for a literal here
    // would be asking for `{}`.
    let (_, checked) = check_source(&format!(
        "{COUNTER}\
         handler Silent implements Counter {{\n\
         \x20 fn set(to) -> () {{\n  }}\n\n\
         \x20 fn value() -> Int {{\n    0\n  }}\n\
         }}\n\n\
         test \"installing it\" {{\n\
         \x20 with Silent {{\n\
         \x20   assert Counter.value() == 0\n\
         \x20 }}\n\
         }}\n"
    ));
    assert_eq!(codes_of(&checked.diagnostics), Vec::<&str>::new());
}

#[test]
fn a_missing_field_on_an_imported_record_points_at_the_other_file() {
    let (_, checked) = check_source_in(
        "module a\n\nuse other.{Point}\n\nfn f() -> Point { Point { x: 1 } }\n",
        &universe_of(&["module other\n\nrecord Point { x: Int, y: Int }\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::MISSING_FIELDS]);
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared here");
    assert!(
        diagnostic.secondary[0].file.is_some(),
        "the record lives in the other module"
    );
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the literal"
    );
}

#[test]
fn a_handler_literal_from_another_module_is_checked_too() {
    let (_, checked) = check_source_in(
        "module a\n\n\
         use other.{Counter, InMemory}\n\n\
         test \"installing it\" {\n\
         \x20 with InMemory { count: \"hello\" } {\n\
         \x20   assert Counter.value() == 0\n\
         \x20 }\n\
         }\n",
        &universe_of(&["module other\n\n\
             effect Counter {\n    fn value() -> Int\n}\n\n\
             handler InMemory implements Counter {\n\
             \x20 state count: Int\n\n\
             \x20 fn value() -> Int { count }\n\
             }\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
}

#[test]
fn an_imported_handler_installed_by_name_alone_still_owes_its_state() {
    let (sources, checked) = check_source_in(
        "module a\n\n\
         use other.{Counter, InMemory}\n\n\
         test \"installing it\" {\n\
         \x20 with InMemory {\n\
         \x20   assert Counter.value() == 0\n\
         \x20 }\n\
         }\n",
        &universe_of(&["module other\n\n\
             effect Counter {\n    fn value() -> Int\n}\n\n\
             handler InMemory implements Counter {\n\
             \x20 state count: Int\n\n\
             \x20 fn value() -> Int { count }\n\
             }\n"]),
    );
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::MISSING_FIELDS],
        "{}",
        rendered(&sources, &checked.diagnostics)
    );
    assert!(rendered(&sources, &checked.diagnostics).contains("count"));
}

#[test]
fn a_call_to_an_imported_effect_operation_is_checked() {
    // This one had no type at all, so the arguments, the arity and the result
    // were all unchecked the moment the effect came from another file.
    let (sources, checked) = check_source_in(
        "module a\n\n\
         use other.{Sink}\n\n\
         fn f() -> Int\n\
         \x20 uses\n\
         \x20   Sink.emit,\n\
         {\n\
         \x20 Sink.emit(1)\n\
         \x20 0\n\
         }\n",
        &universe_of(&["module other\n\neffect Sink {\n    fn emit(line: String) -> ()\n}\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("found `Int`")
            || text.contains("expected `String`")
            || text.contains("`String`"),
        "{text}"
    );
}

#[test]
fn an_imported_effect_operation_call_gives_back_its_declared_type() {
    check_ok_in(
        "module a\n\n\
         use other.{Sink}\n\n\
         fn f() -> Int\n\
         \x20 uses\n\
         \x20   Sink.count,\n\
         {\n\
         \x20 Sink.count() + 1\n\
         }\n",
        &universe_of(&["module other\n\neffect Sink {\n    fn count() -> Int\n}\n"]),
    );
}

#[test]
fn an_imported_effect_operation_called_with_the_wrong_arity_is_an_error() {
    let (sources, checked) = check_source_in(
        "module a\n\n\
         use other.{Sink}\n\n\
         fn f() -> Int\n\
         \x20 uses\n\
         \x20   Sink.count,\n\
         {\n\
         \x20 Sink.count(1)\n\
         }\n",
        &universe_of(&["module other\n\neffect Sink {\n    fn count() -> Int\n}\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::WRONG_ARITY]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("takes 0") || text.contains("1 was given") || text.contains("argument"),
        "{text}"
    );
}

#[test]
fn a_wrong_arity_call_to_an_imported_fn_points_at_the_other_file() {
    // WRONG_ARITY already puts "declared here" on signature.file when the
    // callee crossed a module boundary. Pin the file so a regression that only
    // keeps the phrase still fails.
    let (_, checked) = check_source_in(
        "module a\n\nuse other.{add}\n\nfn f() -> Int { add(1) }\n",
        &universe_of(&["module other\n\nfn add(a: Int, b: Int) -> Int { a + b }\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::WRONG_ARITY]);
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared here");
    assert!(
        diagnostic.secondary[0].file.is_some(),
        "the signature lives in the other module"
    );
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the call site"
    );
}

#[test]
fn a_type_mismatch_on_an_imported_param_points_at_the_other_file() {
    // assign()'s because-clause carries signature.file across the boundary.
    // Without a pin, a regression that drops the file still has the phrase.
    let (_, checked) = check_source_in(
        "module a\n\nuse other.{take}\n\nfn f() -> Int { take(true) }\n",
        &universe_of(&["module other\n\nfn take(n: Int) -> Int { n }\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(
        diagnostic.secondary[0].message,
        "the parameter it is passed to"
    );
    assert!(
        diagnostic.secondary[0].file.is_some(),
        "the parameter lives in the other module"
    );
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the argument"
    );
}

#[test]
fn unchanged_tells_imported_effects_from_imported_records() {
    let deps = universe_of(&[
        "module other\n\neffect E { fn op() -> () }\n",
        "module shapes\n\nrecord R { n: Int }\n",
    ]);
    check_ok_in(
        "module a\n\nuse other.{E}\n\n\
         fn f() -> Int\n\
         \x20 uses E.op,\n\
         \x20 ensures ok => unchanged(E),\n\
         {\n\
         \x20   E.op()\n\
         \x20   1\n\
         }\n",
        &deps,
    );
    let (sources, checked) = check_source_in(
        "module a\n\nuse shapes.{R}\n\n\
         fn f() -> Int\n\
         \x20 ensures ok => unchanged(R),\n\
         { 1 }\n",
        &deps,
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&codes::UNCHANGED_NEEDS_EFFECT),
        "{text}"
    );
    assert!(text.contains("`R` is import, not an effect"), "{text}");
}

// -- refinements -----------------------------------------------------------

#[test]
fn a_literal_satisfying_a_refinement_is_proven() {
    let types = check_ok(
        "module a\n\n\
         type Positive = Int where value > 0\n\n\
         fn take(n: Positive) -> Int { 0 }\n\n\
         fn f() -> Int { take(40) }\n",
    );
    assert_eq!(types.obligations_at(Tier::Proven), 1);
    assert_eq!(types.obligations_at(Tier::Guarded), 0);
}

#[test]
fn a_literal_violating_a_refinement_is_an_error() {
    let (sources, checked) = check_source(
        "module a\n\n\
         type Positive = Int where value > 0\n\n\
         fn take(n: Positive) -> Int { 0 }\n\n\
         fn f() -> Int { take(0) }\n",
    );
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::VIOLATED_REFINEMENT]
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("does not satisfy `Positive`"), "{text}");
    assert!(text.contains("the predicate it has to satisfy"), "{text}");
}

#[test]
fn an_unprovable_refinement_says_so_out_loud() {
    // The design promises Proven, Tested or Guarded, and that a contract never
    // quietly degrades into a runtime check. This is that promise being kept.
    let (sources, checked) = check_source(
        "module a\n\n\
         type Positive = Int where value > 0\n\n\
         fn take(n: Positive) -> Int { 0 }\n\n\
         fn f(n: Int) -> Int { take(n) }\n",
    );
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::UNPROVEN_REFINEMENT]
    );
    assert!(!checked.has_errors(), "it is a warning, not a rejection");
    assert_eq!(checked.types.obligations_at(Tier::Guarded), 1);

    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("becomes a runtime check"), "{text}");
    assert!(text.contains("Guarded"), "{text}");
}

// -- what is known about two names added together ---------------------------
//
// The half a difference could not hold. `where count + delivered > 0` is a
// fact about neither name and about their total, and with nowhere to put it
// the clause was read and dropped, so a function whose precondition was word
// for word its own obligation came back Guarded.

#[test]
fn a_where_clause_about_a_sum_proves_the_refinement_it_states() {
    let types = check_ok(
        "module a\n\n\
         type InStock = Int where value > 0\n\n\
         fn restock(count: Int, delivered: Int) -> InStock\n  \
         where\n    count + delivered > 0,\n{\n    count + delivered\n}\n",
    );
    assert_eq!(types.obligations_at(Tier::Proven), 1);
    assert_eq!(types.obligations_at(Tier::Guarded), 0);
}

/// Addition does not care which way round it is read, and neither does this.
#[test]
fn the_two_names_can_be_stated_in_either_order() {
    let types = check_ok(
        "module a\n\n\
         type InStock = Int where value > 0\n\n\
         fn restock(count: Int, delivered: Int) -> InStock\n  \
         where\n    delivered + count > 0,\n{\n    count + delivered\n}\n",
    );
    assert_eq!(types.obligations_at(Tier::Proven), 1);
}

/// A guard above the value, not just a clause above the body. The same fact
/// arriving by the other route.
#[test]
fn a_guard_on_a_sum_narrows_it_too() {
    let types = check_ok(
        "module a\n\n\
         type InStock = Int where value > 0\n\n\
         fn restock(count: Int, delivered: Int) -> Int {\n    \
         if count + delivered > 0 {\n        \
         let held: InStock = count + delivered\n        held\n    } else {\n        1\n    }\n}\n",
    );
    assert_eq!(types.obligations_at(Tier::Proven), 1);
    assert_eq!(types.obligations_at(Tier::Guarded), 0);
}

/// The bound is the one that was stated, not any bound at all. `> 0` does not
/// settle `> 1`, and saying it did would be worse than saying nothing.
#[test]
fn the_total_only_settles_what_it_actually_bounds() {
    let (_, checked) = check_source(
        "module a\n\n\
         type Plenty = Int where value > 1\n\n\
         fn restock(count: Int, delivered: Int) -> Plenty\n  \
         where\n    count + delivered > 0,\n{\n    count + delivered\n}\n",
    );
    assert_eq!(checked.types.obligations_at(Tier::Guarded), 1);
    assert_eq!(checked.types.obligations_at(Tier::Proven), 0);
}

/// Two names, and only two. Three is a shape this does not hold, and coming
/// back Guarded is the honest answer rather than a wrong one.
#[test]
fn three_names_added_together_are_still_out_of_reach() {
    let (_, checked) = check_source(
        "module a\n\n\
         type InStock = Int where value > 0\n\n\
         fn restock(count: Int, delivered: Int, spare: Int) -> InStock\n  \
         where\n    count + delivered + spare > 0,\n{\n    count + delivered + spare\n}\n",
    );
    assert_eq!(checked.types.obligations_at(Tier::Guarded), 1);
}

// -- a value ruled out at the edge of what is known -------------------------
//
// `!=` used to narrow nothing, on the grounds that a range cannot say "not
// this one" in general. That is true in the middle and false at either end,
// and the end is where the case turned out to be: #929 wrote a contract that
// asks for a number other than the smallest `Int`, and found that
// `if n == Int.min` and `if n <= Int.min` say the same thing about the else
// branch while only the second one proved it.
//
// The two spellings are held against each other in
// `crates/deed-driver/tests/proving.rs`, which is where a precondition raised
// at a call site is measured.

/// A value ruled out in the middle leaves two ranges, and a range is what this
/// holds. Guarded is the honest answer rather than a wrong one.
#[test]
fn ruling_out_a_value_in_the_middle_settles_nothing() {
    let (_, checked) = check_source(
        "module a\n\n\
         type Positive = Int where value > 0\n\n\
         fn f(n: Int) -> Int {\n    \
         if n == 5 {\n        1\n    } else {\n        let held: Positive = n\n        held\n    }\n}\n",
    );
    assert_eq!(checked.types.obligations_at(Tier::Guarded), 1);
    assert_eq!(checked.types.obligations_at(Tier::Proven), 0);
}

/// And ruling one out at the edge does narrow, on the refinement route as well
/// as the precondition one.
#[test]
fn ruling_out_the_smallest_int_narrows_the_other_branch() {
    let types = check_ok(
        "module a\n\n\
         type Bigger = Int where value > Int.min\n\n\
         fn f(n: Int) -> Int {\n    \
         if n == Int.min {\n        1\n    } else {\n        let held: Bigger = n\n        held\n    }\n}\n",
    );
    assert_eq!(types.obligations_at(Tier::Proven), 1);
    assert_eq!(types.obligations_at(Tier::Guarded), 0);
}

/// Both ends, because they are two arms and one of them could be wrong on its
/// own. A mutant that reads the low end when it should read the high one keeps
/// the test above passing.
#[test]
fn ruling_out_the_largest_int_narrows_the_other_branch_too() {
    let types = check_ok(
        "module a\n\n\
         type Smaller = Int where value < Int.max\n\n\
         fn f(n: Int) -> Int {\n    \
         if n == Int.max {\n        1\n    } else {\n        let held: Smaller = n\n        held\n    }\n}\n",
    );
    assert_eq!(types.obligations_at(Tier::Proven), 1);
    assert_eq!(types.obligations_at(Tier::Guarded), 0);
}

/// A single value is what this needs, and a name that could be a range is not
/// one. The two are written so that reading the range's low end as if it were
/// the value would prove the obligation: both sides start at zero, so a
/// narrowing that fired here would move `n` to one and settle `Positive`.
#[test]
fn ruling_out_a_range_rather_than_a_value_settles_nothing() {
    let (_, checked) = check_source(
        "module a\n\n\
         type NonNegative = Int where value >= 0\n\n\
         type Positive = Int where value > 0\n\n\
         fn f(n: NonNegative, m: NonNegative) -> Int {\n    \
         if n == m {\n        1\n    } else {\n        let held: Positive = n\n        held\n    }\n}\n",
    );
    assert_eq!(checked.types.obligations_at(Tier::Guarded), 1);
    assert_eq!(checked.types.obligations_at(Tier::Proven), 0);
}

/// A value the guard settled narrows the branch it settled, and this pins the
/// answer rather than the code that gives it.
///
/// `narrow_side` had an equality arm and nothing could tell: `narrow_relation`
/// settles a pair of names first, so the arm answered a question that had
/// already been answered. It is gone, and this is what says the answer did not
/// go with it.
#[test]
fn settling_a_value_exactly_narrows_the_branch_it_settled() {
    let types = check_ok(
        "module a\n\n\
         type Positive = Int where value > 0\n\n\
         fn f(n: Int, m: Positive) -> Int {\n    \
         if n == m {\n        let held: Positive = n\n        held\n    } else {\n        1\n    }\n}\n",
    );
    assert_eq!(types.obligations_at(Tier::Proven), 1);
    assert_eq!(types.obligations_at(Tier::Guarded), 0);
}

// -- compared against something that is not a constant ----------------------
//
// Two functions in `facts.rs` narrow a name from a comparison, and for a while
// nobody could say which owned the question. `narrow_side` takes a bare name
// on one side and the other side's range; `narrow_scaled` turns the whole
// comparison into a linear form and reads the bound out of it. A bare name
// compared with a literal is that form with a count of one, so both answer it,
// and disabling four of `narrow_side`'s six arms changed nothing across the
// whole suite. That measurement is what the four tests below close.
//
// The dividing line is the other side. `narrow_scaled` needs the form to come
// down to one term, so `n < m` leaves it with two and it answers nothing;
// `narrow_side` asks what `m` is worth and narrows `n` against that. Every one
// of these is written with a name on the right, which is the half only
// `narrow_side` can reach, and there is one per comparison because an arm can
// be wrong on its own.

/// `n < m` puts `n` below the largest `m` can be.
#[test]
fn a_name_below_another_name_takes_its_upper_bound() {
    let types = check_ok(
        "module a\n\n\
         type Small = Int where value < 100\n\n\
         fn f(n: Int, m: Small) -> Int {\n    \
         if n < m {\n        let held: Small = n\n        held\n    } else {\n        1\n    }\n}\n",
    );
    assert_eq!(types.obligations_at(Tier::Proven), 1);
    assert_eq!(types.obligations_at(Tier::Guarded), 0);
}

/// `n <= m` is the same bound without the step, and a separate arm.
#[test]
fn a_name_at_most_another_name_takes_its_upper_bound() {
    let types = check_ok(
        "module a\n\n\
         type Small = Int where value <= 100\n\n\
         fn f(n: Int, m: Small) -> Int {\n    \
         if n <= m {\n        let held: Small = n\n        held\n    } else {\n        1\n    }\n}\n",
    );
    assert_eq!(types.obligations_at(Tier::Proven), 1);
    assert_eq!(types.obligations_at(Tier::Guarded), 0);
}

/// `n > m` puts `n` above the smallest `m` can be. This is the one arm the
/// corpus already reached, and it is here so the four read as one set.
#[test]
fn a_name_above_another_name_takes_its_lower_bound() {
    let types = check_ok(
        "module a\n\n\
         type Positive = Int where value > 0\n\n\
         type NonNegative = Int where value >= 0\n\n\
         fn f(n: Int, m: NonNegative) -> Int {\n    \
         if n > m {\n        let held: Positive = n\n        held\n    } else {\n        1\n    }\n}\n",
    );
    assert_eq!(types.obligations_at(Tier::Proven), 1);
    assert_eq!(types.obligations_at(Tier::Guarded), 0);
}

/// `n >= m` is the same bound without the step.
#[test]
fn a_name_at_least_another_name_takes_its_lower_bound() {
    let types = check_ok(
        "module a\n\n\
         type Positive = Int where value > 0\n\n\
         fn f(n: Int, m: Positive) -> Int {\n    \
         if n >= m {\n        let held: Positive = n\n        held\n    } else {\n        1\n    }\n}\n",
    );
    assert_eq!(types.obligations_at(Tier::Proven), 1);
    assert_eq!(types.obligations_at(Tier::Guarded), 0);
}

/// The bound travelling is the other name's, not any bound at all. Without
/// this, an arm that narrowed to the whole of `Int` would keep the four above
/// passing, since they only ask for what the comparison already implies.
#[test]
fn the_bound_that_travels_is_the_one_the_other_name_carries() {
    let (_, checked) = check_source(
        "module a\n\n\
         type Small = Int where value < 100\n\n\
         type Tiny = Int where value < 10\n\n\
         fn f(n: Int, m: Small) -> Int {\n    \
         if n < m {\n        let held: Tiny = n\n        held\n    } else {\n        1\n    }\n}\n",
    );
    assert_eq!(checked.types.obligations_at(Tier::Guarded), 1);
    assert_eq!(checked.types.obligations_at(Tier::Proven), 0);
}

/// And a name with nothing known about it hands nothing over, which is the
/// difference between reading its range and assuming one.
#[test]
fn an_unbounded_name_on_the_other_side_settles_nothing() {
    let (_, checked) = check_source(
        "module a\n\n\
         type Small = Int where value < 100\n\n\
         fn f(n: Int, m: Int) -> Int {\n    \
         if n < m {\n        let held: Small = n\n        held\n    } else {\n        1\n    }\n}\n",
    );
    assert_eq!(checked.types.obligations_at(Tier::Guarded), 1);
    assert_eq!(checked.types.obligations_at(Tier::Proven), 0);
}

// -- a comparison written with the name on the right ------------------------
//
// Turning a comparison into a linear form and reading the bound out of it puts
// the name on whichever side it was written, at the cost of a count of minus
// one when it was written second. Dividing by that is where `i64::MIN / -1`
// overflowed, and the bound was dropped rather than kept open, so a clause
// with the name on the right learned strictly less than the same clause the
// other way round.
//
// A bare `0 < n` did not show it, because a second function was catching that
// shape from the other end. `0 < n - 5` is the same claim with nothing
// covering for it.

/// The way round it was already written works.
#[test]
fn a_guard_with_the_name_first_settles_the_refinement() {
    let types = check_ok(
        "module a\n\n\
         type Positive = Int where value > 0\n\n\
         fn f(n: Int) -> Int {\n    \
         if n - 5 > 0 {\n        let held: Positive = n\n        held\n    } else {\n        1\n    }\n}\n",
    );
    assert_eq!(types.obligations_at(Tier::Proven), 1);
    assert_eq!(types.obligations_at(Tier::Guarded), 0);
}

/// And so does the other way round, which is the same claim and used to settle
/// nothing.
#[test]
fn a_guard_with_the_name_last_settles_it_the_same_way() {
    let types = check_ok(
        "module a\n\n\
         type Positive = Int where value > 0\n\n\
         fn f(n: Int) -> Int {\n    \
         if 0 < n - 5 {\n        let held: Positive = n\n        held\n    } else {\n        1\n    }\n}\n",
    );
    assert_eq!(types.obligations_at(Tier::Proven), 1);
    assert_eq!(types.obligations_at(Tier::Guarded), 0);
}

/// The bound that arrives is the one the comparison states. Without this, an
/// arm that gave up and left the name unbounded would keep the pair above
/// passing, since both only ask for what `n > 5` already implies.
#[test]
fn the_name_on_the_right_carries_the_bound_it_was_given() {
    let (_, checked) = check_source(
        "module a\n\n\
         type Plenty = Int where value > 10\n\n\
         fn f(n: Int) -> Int {\n    \
         if 0 < n - 5 {\n        let held: Plenty = n\n        held\n    } else {\n        1\n    }\n}\n",
    );
    assert_eq!(checked.types.obligations_at(Tier::Guarded), 1);
    assert_eq!(checked.types.obligations_at(Tier::Proven), 0);
}

#[test]
fn a_refinement_widens_to_its_base_without_an_obligation() {
    let types = check_ok(
        "module a\n\n\
         type Positive = Int where value > 0\n\n\
         fn f(n: Positive) -> Int { n + 1 }\n",
    );
    assert!(types.obligations().is_empty());
}

#[test]
fn an_alias_without_a_predicate_is_transparent() {
    // It adds no information, so it should not add a distinction either.
    check_ok("module a\n\ntype Count = Int\n\nfn f(n: Count) -> Int { n }\n");
}

#[test]
fn a_self_referential_alias_is_reported_once() {
    let (sources, checked) =
        check_source("module a\n\ntype Loop = Loop\n\nfn f(x: Loop) -> Int { 0 }\n");
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::TYPE_ALIAS_CYCLE]
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("Loop") || text.contains("cycle") || text.contains("refers"),
        "{text}"
    );
}

// -- records and choices ---------------------------------------------------

#[test]
fn a_literal_missing_fields_lists_them() {
    let (sources, checked) = check_source(
        "module a\n\nrecord R { a: Int, b: Int, c: Int }\n\nfn f() -> R { R { a: 1 } }\n",
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::MISSING_FIELDS]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("missing `b` and `c`"), "{text}");
    assert!(text.contains("declared here"), "{text}");
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared here");
}

#[test]
fn a_literal_with_an_unknown_field_lists_the_real_ones() {
    let (sources, checked) =
        check_source("module a\n\nrecord R { a: Int }\n\nfn f() -> R { R { a: 1, z: 2 } }\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::UNKNOWN_FIELD]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("it has `a`"), "{text}");
    assert!(text.contains("declared here"), "{text}");
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared here");
}

#[test]
fn an_unknown_field_on_an_imported_record_points_at_the_other_file() {
    let (_, checked) = check_source_in(
        "module a\n\nuse other.{Point}\n\nfn f() -> Point { Point { x: 1, y: 2, z: 3 } }\n",
        &universe_of(&["module other\n\nrecord Point { x: Int, y: Int }\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::UNKNOWN_FIELD]);
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared here");
    assert!(
        diagnostic.secondary[0].file.is_some(),
        "the record lives in the other module"
    );
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the unknown name"
    );
}

#[test]
fn the_shorthand_form_is_type_checked() {
    let (sources, checked) =
        check_source("module a\n\nrecord R { a: Int }\n\nfn f(a: Bool) -> R { R { a } }\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("the field it is assigned to"), "{text}");
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(
        diagnostic.secondary[0].message,
        "the field it is assigned to"
    );
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the value"
    );
}

/// A literal is the one form whose head has to be a declaration rather than a
/// value, and the head is written exactly like a name being read.
///
/// So the mistake is easy: a function is a value with a type, `g { a: 1 }`
/// parses, and what it says is that the answer of calling `g` has fields. The
/// message names the type it found rather than saying the shape was wrong,
/// because the shape was fine and the head was not.
#[test]
fn a_function_is_not_something_a_literal_can_build() {
    let (sources, checked) = check_source(
        "module a\n\nfn g() -> Int { 0 }\n\nfn f() -> Int {\n    let a = g { x: 1 }\n    0\n}\n",
    );
    assert!(
        codes_of(&checked.diagnostics).contains(&codes::NOT_A_CONSTRUCTOR),
        "{:?}",
        codes_of(&checked.diagnostics)
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("`Fn() -> Int` is not a record or a variant"),
        "{text}"
    );
    assert!(text.contains("cannot be built with a literal"), "{text}");
    assert!(text.contains("declared here"), "{text}");
    let diagnostic = checked
        .diagnostics
        .iter()
        .find(|d| d.code == codes::NOT_A_CONSTRUCTOR)
        .expect("NOT_A_CONSTRUCTOR");
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared here");
}

#[test]
fn an_imported_function_is_not_something_a_literal_can_build() {
    let (_, checked) = check_source_in(
        "module a\n\nuse other.{g}\n\nfn f() -> Int {\n    let a = g { x: 1 }\n    0\n}\n",
        &universe_of(&["module other\n\nfn g() -> Int { 0 }\n"]),
    );
    assert!(
        codes_of(&checked.diagnostics).contains(&codes::NOT_A_CONSTRUCTOR),
        "{:?}",
        codes_of(&checked.diagnostics)
    );
    let diagnostic = checked
        .diagnostics
        .iter()
        .find(|d| d.code == codes::NOT_A_CONSTRUCTOR)
        .expect("NOT_A_CONSTRUCTOR");
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared here");
    assert!(
        diagnostic.secondary[0].file.is_some(),
        "the function lives in the other module"
    );
}

/// The same for an ordinary value, which is the shape somebody reaches for
/// when they have forgotten which of two names is the type.
#[test]
fn a_value_is_not_something_a_literal_can_build_either() {
    let (sources, checked) =
        check_source("module a\n\nfn f(n: Int) -> Int {\n    let b = n { x: 1 }\n    0\n}\n");
    assert!(
        codes_of(&checked.diagnostics).contains(&codes::NOT_A_CONSTRUCTOR),
        "{:?}",
        codes_of(&checked.diagnostics)
    );
    assert!(
        rendered(&sources, &checked.diagnostics).contains("`Int` is not a record or a variant")
    );
}

#[test]
fn naming_a_generic_function_as_a_value_is_reported() {
    let (sources, checked) = check_source(
        "module a\n\n\
         fn first<T>(items: List<T>) -> Result<T, String> { at(items, 0) }\n\n\
         fn apply(f: Fn(List<Int>) -> Result<Int, String>) -> Int { 0 }\n\n\
         fn f() -> Int { apply(first) }\n",
    );
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::GENERIC_AS_VALUE]
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("`first` is generic, so naming it does not say what it is"),
        "{text}"
    );
    assert!(text.contains("nothing here says what `T` is"), "{text}");
    assert!(
        text.contains("call it, or write a closure that calls it at the type you want"),
        "{text}"
    );
}

/// A type name in that position is a different mistake with a message of its
/// own, and this one has to stay out of its way. `Int` is not a value at all,
/// so saying it is not a record would be answering the second question first.
#[test]
fn a_type_name_gets_the_message_about_being_a_type() {
    let (sources, checked) =
        check_source("module a\n\nfn f() -> Int {\n    let c = Int { x: 1 }\n    0\n}\n");
    assert!(
        !codes_of(&checked.diagnostics).contains(&codes::NOT_A_CONSTRUCTOR),
        "{:?}",
        codes_of(&checked.diagnostics)
    );
    assert!(
        codes_of(&checked.diagnostics).contains(&codes::NOT_A_VALUE),
        "{:?}",
        codes_of(&checked.diagnostics)
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("`Int` is a type, not a value"), "{text}");
    assert!(text.contains("`Int` cannot be used here"), "{text}");
}

#[test]
fn naming_a_type_as_a_value_is_reported_with_its_wording() {
    let (sources, checked) = check_source("module a\n\nfn f() -> Int { Int }\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_A_VALUE]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("`Int` is a type, not a value"), "{text}");
    assert!(text.contains("`Int` cannot be used here"), "{text}");
}

#[test]
fn naming_an_effect_operation_as_a_value_is_reported() {
    let (sources, checked) =
        check_source("module a\n\neffect E { fn op() -> () }\n\nfn f() -> Int { E.op }\n");
    assert!(
        codes_of(&checked.diagnostics).contains(&codes::NOT_A_VALUE),
        "{:?}",
        codes_of(&checked.diagnostics)
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("`op` is an effect operation, not a value"),
        "{text}"
    );
}

/// `Int.max` is the same shape and a different question: what is being reached
/// for is the number, and there is one. Answering "`Int` is a type" is true
/// and leaves the reader where they were, and so did answering with the digits
/// and asking for them to be written out.
#[test]
fn the_limit_of_a_type_is_the_number_it_stands_for() {
    for word in ["max", "min"] {
        let source = format!("module a\n\nfn f(n: Int) -> Bool {{ n <= Int.{word} }}\n");
        let (_, checked) = check_source(&source);
        assert!(
            checked.diagnostics.is_empty(),
            "`Int.{word}` should be a number: {:?}",
            codes_of(&checked.diagnostics)
        );
    }
}

/// And the number is one the checker can reason with, not only one it accepts.
/// A clause keeping a sum inside the type is the case this exists for:
/// overflow stops the program, so the bound is worth writing and worth
/// settling ahead of time.
#[test]
fn a_clause_bounded_by_the_limit_is_proven_rather_than_guarded() {
    let (_, checked) = check_source(
        "module a\n\n\
         fn headroom(n: Int) -> Int\n\
         \x20 where\n\
         \x20   n >= 0,\n\
         \x20   n <= Int.max - 100,\n\
         {\n\
         \x20   n + 100\n\
         }\n\n\
         fn call() -> Int { headroom(5) }\n",
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

/// And a field read that is not one of the two is a value nothing knows.
///
/// The two names fold to a number where they are written, and everything else
/// spelled `a.b` has to keep falling through to "anything at all". Reading a
/// field as a number would be the checker inventing a fact, which is the one
/// thing a tier is supposed to rule out.
#[test]
fn an_ordinary_field_read_is_not_a_number_the_checker_knows() {
    let (_, checked) = check_source(
        "module a\n\n\
         type Positive = Int where value > 0\n\n\
         record Box {\n\
         \x20   n: Int,\n\
         }\n\n\
         fn take(b: Box) -> Positive\n\
         \x20 where\n\
         \x20   b.n > 0,\n\
         {\n\
         \x20   b.n\n\
         }\n",
    );
    assert!(
        !checked.has_errors(),
        "{:?}",
        codes_of(&checked.diagnostics)
    );
}

/// A field that is not one of the two is an ordinary missing field, and a
/// record with a field called `max` is untouched.
#[test]
fn another_field_on_a_type_name_is_left_to_the_message_it_had() {
    let (_, checked) = check_source("module a\n\nfn f() -> Int { Int.width }\n");
    assert!(
        !checked.diagnostics.is_empty(),
        "`Int.width` is not a number and not a field of anything"
    );

    let (_, checked) = check_source(
        "module a\n\nrecord Bounds { max: Int }\n\nfn f(b: Bounds) -> Int { b.max }\n",
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn field_access_on_a_missing_field_lists_what_is_there() {
    let (sources, checked) =
        check_source("module a\n\nrecord R { alpha: Int }\n\nfn f(r: R) -> Int { r.beta }\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NO_SUCH_FIELD]);
    assert!(rendered(&sources, &checked.diagnostics).contains("it has `alpha`"));
    assert!(rendered(&sources, &checked.diagnostics).contains("declared here"));
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared here");
}

#[test]
fn a_missing_field_on_an_imported_record_access_points_at_the_other_file() {
    let (_, checked) = check_source_in(
        "module a\n\nuse other.{Point}\n\nfn f(p: Point) -> Int { p.z }\n",
        &universe_of(&["module other\n\nrecord Point { x: Int, y: Int }\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NO_SUCH_FIELD]);
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared here");
    assert!(
        diagnostic.secondary[0].file.is_some(),
        "the record lives in the other module"
    );
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the access"
    );
}

/// `xs.length()` is what somebody writes on their first day here, because
/// every language they came from has methods. `length` exists, so "no such
/// field" left them looking for a field.
#[test]
fn a_method_call_says_the_function_is_called_the_other_way_round() {
    let (sources, checked) =
        check_source("module a\n\nfn f(xs: List<Int>) -> Int { xs.length() }\n");
    assert!(
        codes_of(&checked.diagnostics).contains(&codes::NO_SUCH_FIELD),
        "{:?}",
        codes_of(&checked.diagnostics)
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("there are no methods"), "{text}");
    assert!(
        text.contains("`length(x)` rather than `x.length()`"),
        "{text}"
    );
}

/// Only for names that are actually functions. A misspelled field is still a
/// misspelled field, and telling its author to call it would be worse than
/// saying nothing.
#[test]
fn a_missing_field_that_is_not_a_function_is_not_called_a_method() {
    let (sources, checked) =
        check_source("module a\n\nrecord R { alpha: Int }\n\nfn f(r: R) -> Int { r.beta }\n");
    assert!(
        !rendered(&sources, &checked.diagnostics).contains("there are no methods"),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );
}

#[test]
fn a_variant_literal_has_the_type_of_its_choice() {
    let types = check_ok(
        "module a\n\nchoice E { Full { n: Int }, Bare }\n\nfn f() -> E { Full { n: 1 } }\n",
    );
    let _ = types;
}

#[test]
fn a_variant_literal_checks_its_fields() {
    let (sources, checked) = check_source(
        "module a\n\nchoice E { Full { n: Int } }\n\nfn f() -> E { Full { n: true } }\n",
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("found `Bool`") || text.contains("expected `Int`"),
        "{text}"
    );
}

// -- matches ---------------------------------------------------------------

#[test]
fn a_match_missing_variants_names_them() {
    let (sources, checked) = check_source(
        "module a\n\n\
         choice E { A, B, C }\n\n\
         fn f(e: E) -> Int {\n\
         \x20 match e {\n\
         \x20   A => 1,\n\
         \x20 }\n\
         }\n",
    );
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::NON_EXHAUSTIVE_MATCH]
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("this match does not cover `B` and `C`"),
        "{text}"
    );
    assert!(text.contains("not exhaustive"), "{text}");
    assert!(text.contains("every variant of `E` needs an arm"), "{text}");
}

#[test]
fn a_wildcard_arm_on_a_choice_is_rejected() {
    let (sources, checked) = check_source(
        "module a\n\nchoice E { A, B, C }\n\nfn f(e: E) -> Int {\n  match e {\n    A => 1,\n    _ => 2,\n  }\n}\n",
    );
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::CATCH_ALL_ON_CHOICE]
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("this arm matches every variant of `E`"),
        "{text}"
    );
    assert!(text.contains("catches everything"), "{text}");
    assert!(text.contains("in this match"), "{text}");
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "in this match");
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the catch-all arm"
    );
}

#[test]
fn a_bare_binding_arm_on_a_choice_is_rejected_too() {
    let (sources, checked) = check_source(
        "module a\n\nchoice E { A, B }\n\nfn f(e: E) -> Int {\n  match e {\n    A => 1,\n    other => 2,\n  }\n}\n",
    );
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::CATCH_ALL_ON_CHOICE]
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("this arm matches every variant of `E`"),
        "{text}"
    );
    assert!(text.contains("catches everything"), "{text}");
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "in this match");
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the bare binding"
    );
}

#[test]
fn matching_ok_on_an_int_is_a_pattern_mismatch() {
    let (sources, checked) = check_source(
        "module a\n\nfn f(n: Int) -> Int {\n  match n {\n    ok(x) => x,\n    _ => 0,\n  }\n}\n",
    );
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::PATTERN_MISMATCH]
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("`ok(...)` matches a `Result`, and this is `Int`"),
        "{text}"
    );
    assert!(text.contains("cannot match"), "{text}");
}

#[test]
fn a_wildcard_is_fine_where_the_cases_cannot_be_listed() {
    // The rule is about choices. An `Int` has no variants to enumerate.
    check_ok("module a\n\nfn f(n: Int) -> Int {\n  match n {\n    0 => 1,\n    _ => 2,\n  }\n}\n");
}

// -- an arm naming more than one variant -----------------------------------

#[test]
fn one_arm_can_name_several_variants() {
    check_ok(
        "module a\n\n\
         choice E { A, B, C }\n\n\
         fn f(e: E) -> Int {\n\
         \x20 match e {\n\
         \x20   A | B => 1,\n\
         \x20   C => 2,\n\
         \x20 }\n\
         }\n",
    );
}

#[test]
fn naming_several_does_not_make_a_match_complete() {
    // The point of the whole rule. An arm covers what it names and no more,
    // so leaving `C` out is as much an error as it was when each variant had
    // its own arm.
    let (sources, checked) = check_source(
        "module a\n\n\
         choice E { A, B, C }\n\n\
         fn f(e: E) -> Int {\n\
         \x20 match e {\n\
         \x20   A | B => 1,\n\
         \x20 }\n\
         }\n",
    );
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::NON_EXHAUSTIVE_MATCH]
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("this match does not cover `C`"), "{text}");
    assert!(text.contains("not exhaustive"), "{text}");
}

#[test]
fn a_wildcard_inside_an_alternative_is_still_a_catch_all() {
    // `A | _` reaches every variant, and standing next to a name it is easier
    // to miss than a wildcard on its own, which is the reason to check it.
    let (_, checked) = check_source(
        "module a\n\n\
         choice E { A, B, C }\n\n\
         fn f(e: E) -> Int {\n\
         \x20 match e {\n\
         \x20   A | _ => 1,\n\
         \x20 }\n\
         }\n",
    );
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::CATCH_ALL_ON_CHOICE]
    );
}

#[test]
fn a_variant_with_fields_can_be_named_among_alternatives() {
    // Matched by name, without the braces. This is what makes binding nothing
    // cost nothing: the arms that wanted this were binding fields they never
    // read.
    check_ok(
        "module a\n\n\
         choice E { A { n: Int }, B, C }\n\n\
         fn f(e: E) -> Int {\n\
         \x20 match e {\n\
         \x20   A | B => 1,\n\
         \x20   C => 2,\n\
         \x20 }\n\
         }\n",
    );
}

#[test]
fn alternatives_work_across_a_module_boundary() {
    // A second exhaustiveness walk, matching by name rather than by
    // definition, and it had to learn the same thing.
    check_ok_in(
        "module a\n\n\
         use other.{E, A, B, C}\n\n\
         fn f(e: E) -> Int {\n\
         \x20 match e {\n\
         \x20   A | B => 1,\n\
         \x20   C => 2,\n\
         \x20 }\n\
         }\n",
        &universe_of(&["module other\n\nchoice E { A, B, C }\n"]),
    );
}

#[test]
fn all_arms_must_agree() {
    let (sources, checked) = check_source(
        "module a\n\nchoice E { A, B }\n\nfn f(e: E) -> Int {\n  match e {\n    A => 1,\n    B => true,\n  }\n}\n",
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("found `Bool`") || text.contains("expected `Int`"),
        "{text}"
    );
}

#[test]
fn a_variant_pattern_binds_its_fields_with_types() {
    check_ok(
        "module a\n\n\
         choice E { Full { n: Int }, Bare }\n\n\
         fn f(e: E) -> Int {\n\
         \x20 match e {\n\
         \x20   Full { n } => n + 1,\n\
         \x20   Bare => 0,\n\
         \x20 }\n\
         }\n",
    );
}

// -- calls and returns -----------------------------------------------------

#[test]
fn a_wrong_argument_points_at_the_parameter() {
    let (sources, checked) =
        check_source("module a\n\nfn take(n: Int) -> Int { n }\n\nfn f() -> Int { take(true) }\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("expected `Int`, found `Bool`"), "{text}");
    assert!(text.contains("the parameter it is passed to"), "{text}");
}

#[test]
fn the_wrong_number_of_arguments_points_at_the_declaration() {
    let (sources, checked) = check_source(
        "module a\n\nfn take(n: Int, m: Int) -> Int { n }\n\nfn f() -> Int { take(1) }\n",
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::WRONG_ARITY]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("takes 2 arguments, but 1 was given"),
        "{text}"
    );
    assert!(text.contains("declared here"), "{text}");
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared here");
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the call site"
    );
}

#[test]
fn calling_something_that_is_not_a_function_is_reported() {
    let (sources, checked) = check_source("module a\n\nfn f(n: Int) -> Int { n(1) }\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_CALLABLE]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("`Int` is not a function"), "{text}");
    assert!(text.contains("not callable"), "{text}");
}

#[test]
fn a_body_must_produce_the_declared_return_type() {
    let (sources, checked) = check_source("module a\n\nfn f() -> Int { true }\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("the declared return type"), "{text}");
    assert!(
        text.contains("expected `Int`, found `Bool`") || text.contains("found `Bool`"),
        "{text}"
    );
}

#[test]
fn a_body_ending_in_return_is_accepted() {
    check_ok("module a\n\nfn f(n: Int) -> Int {\n  return n\n}\n");
}

#[test]
fn a_return_is_checked_against_the_signature() {
    let (sources, checked) = check_source("module a\n\nfn f() -> Int {\n  return true\n}\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("found `Bool`") || text.contains("expected `Int`"),
        "{text}"
    );
}

#[test]
fn an_if_without_an_else_must_produce_nothing() {
    check_ok("module a\n\nfn f(b: Bool, n: Int) -> Int {\n  if b {\n    return n\n  }\n  0\n}\n");
}

#[test]
fn both_branches_of_an_if_must_agree() {
    let (sources, checked) =
        check_source("module a\n\nfn f(b: Bool) -> Int {\n  if b { 1 } else { true }\n}\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("expected `Int`, found `Bool`") || text.contains("found `Bool`"),
        "{text}"
    );
}

// -- contracts -------------------------------------------------------------

#[test]
fn contract_clauses_must_be_conditions() {
    let (sources, checked) = check_source("module a\n\nfn f(n: Int) -> Int\n  where n,\n{ n }\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("Bool") || text.contains("condition") || text.contains("expected"),
        "{text}"
    );
}

#[test]
fn a_contract_may_talk_about_the_parameters() {
    check_ok(
        "module a\n\n\
         fn f(n: Int, m: Int) -> Int\n\
         \x20 where n > 0, m > 0,\n\
         \x20 ensures ok => old(n) == n,\n\
         { n + m }\n",
    );
}

#[test]
fn unchanged_is_a_condition() {
    check_ok(
        "module a\n\n\
         effect Ledger {\n  fn post(n: Int) -> Int\n}\n\n\
         fn f() -> Int\n\
         \x20 uses Ledger.post,\n\
         \x20 ensures err => unchanged(Ledger),\n\
         { 0 }\n",
    );
}

/// `result` is the return type wherever in the clause it is written.
///
/// It used to be the return type only where a hand-written walk went looking
/// for it, and that walk matched expressions with a wildcard. Everything that
/// fell through the wildcard left `result` with no type, an unknown type
/// agrees with everything, and the clause went through in silence: writing
/// `result == "text"` in a function returning `Int` was rejected on its own
/// and accepted one pair of pipes away, where it failed at run time as a
/// broken promise instead.
///
/// One case per shape the wildcard swallowed, because the hole was never about
/// closures in particular. `deed_resolve::result_def` is written on
/// `deed_ast::children` now, which has no wildcard.
#[test]
fn result_is_checked_wherever_in_a_clause_it_is_written() {
    let shapes = [
        ("a closure", "use_it(|x: Int| result == \"text\")"),
        ("a list", "length([result == \"text\"]) > 0"),
        ("a branch", "if n > 0 { result == \"text\" } else { true }"),
        (
            "a match arm",
            "match n > 0 {\n      true => result == \"text\",\n      false => true,\n    }",
        ),
        ("a block", "{\n      result == \"text\"\n    }"),
        (
            "a walk",
            "for _each in [1] with seen = true { result == \"text\" }",
        ),
    ];

    for (shape, clause) in shapes {
        let source = format!(
            "module a\n\n\
             fn use_it(f: Fn(Int) -> Bool) -> Bool {{ f(1) }}\n\n\
             fn twice(n: Int) -> Int\n\
             \x20 ensures\n\
             \x20   ok  => {clause},\n\
             {{\n\
             \x20 n + n\n\
             }}\n"
        );
        let (sources, checked) = check_source(&source);
        assert!(
            codes_of(&checked.diagnostics).contains(&codes::TYPE_MISMATCH),
            "`result` in {shape} was compared with a `String` and nothing objected: {}",
            rendered(&sources, &checked.diagnostics)
        );
    }
}

/// The other direction: the same clauses are accepted when the type is right.
///
/// Without this the test above passes on a checker that rejects every one of
/// these shapes for some reason of its own.
#[test]
fn a_clause_that_reads_result_correctly_is_accepted_in_every_shape() {
    let shapes = [
        "use_it(|x: Int| result > 0)",
        "length([result > 0]) > 0",
        "if n > 0 { result > 0 } else { true }",
        "match n > 0 {\n      true => result > 0,\n      false => true,\n    }",
        "{\n      result > 0\n    }",
        "for _each in [1] with seen = true { result > 0 }",
    ];

    for clause in shapes {
        let source = format!(
            "module a\n\n\
             fn use_it(f: Fn(Int) -> Bool) -> Bool {{ f(1) }}\n\n\
             fn twice(n: Int) -> Int\n\
             \x20 where n > 0,\n\
             \x20 ensures\n\
             \x20   ok  => {clause},\n\
             {{\n\
             \x20 n + n\n\
             }}\n"
        );
        check_ok(&source);
    }
}

// -- values nobody reads ---------------------------------------------------
//
// A block's value is its tail, so every other expression in it is there for
// what it does. One that produces a value has nowhere to put it, and the two
// ways to get there are a result that was meant to be looked at and a line
// that was meant to belong to the one above it. The second one only became
// possible to tell apart when an expression started ending at the end of a
// line.

#[test]
fn a_statement_that_produces_a_value_says_nobody_reads_it() {
    let (sources, checked) = check_source(
        "module a\n\n\
         fn twice(n: Int) -> Int { n + n }\n\n\
         fn f(n: Int) -> Int {\n\
         \x20 twice(n)\n\
         \x20 n\n\
         }\n",
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::DISCARDED_VALUE]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("produces `Int` and nothing reads it"),
        "{text}"
    );
    assert!(text.contains("write `let _ = ...`"), "{text}");
}

/// The first fix the type checker has ever carried. A type that does not fit
/// has no obvious repair, which is why there were none; this one has exactly
/// one mechanical answer and it is still a guess, because the other way to
/// arrive here is a value that was supposed to be read.
#[test]
fn saying_you_meant_it_is_offered_as_a_fix_and_never_applied() {
    let source = "module a\n\n\
         fn twice(n: Int) -> Int { n + n }\n\n\
         fn f(n: Int) -> Int {\n\
         \x20 twice(n)\n\
         \x20 n\n\
         }\n";
    let (_, checked) = check_source(source);
    let fix = checked.diagnostics[0]
        .fix
        .as_ref()
        .expect("the warning should carry a fix");
    assert_eq!(
        fix.applicability,
        deed_diagnostics::Applicability::MaybeIncorrect
    );
    assert_eq!(fix.edits.len(), 1);
    assert_eq!(fix.edits[0].replacement, "let _ = ");
    // An insertion, so the span has no width and takes nothing out.
    assert_eq!(fix.edits[0].span.start, fix.edits[0].span.end);
    assert_eq!(
        fix.edits[0].span.start as usize,
        source.rfind("twice(n)").expect("the statement is in there")
    );
}

#[test]
fn a_line_that_was_meant_to_continue_the_one_above_says_so() {
    // The reason this is worth having. `let a = 1` with `- 2` under it is two
    // statements, which is the honest reading and still leaves a line doing
    // nothing. Saying so is the difference between a rule that is right and a
    // rule that helps.
    let (sources, checked) = check_source(
        "module a\n\n\
         fn f(n: Int) -> Int {\n\
         \x20 let a = 1\n\
         \x20 - 2\n\
         \x20 a + n\n\
         }\n",
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::DISCARDED_VALUE]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("this produces `Int` and nothing reads it"),
        "{text}"
    );
    assert!(text.contains("write `let _ = ...`"), "{text}");
}

#[test]
fn dropping_a_result_says_the_failure_goes_with_it() {
    // Worth its own sentence. Dropping an `Int` wastes a line and dropping a
    // `Result` loses the failure, which is the thing the type was carrying.
    let (sources, checked) = check_source(
        "module a\n\n\
         fn boom(n: Int) -> Result<Int, String> { ok(n) }\n\n\
         fn f(n: Int) -> Int {\n\
         \x20 boom(n)\n\
         \x20 n\n\
         }\n",
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::DISCARDED_VALUE]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("the failure case goes with it"), "{text}");
}

#[test]
fn a_question_mark_is_a_statement_about_the_failure() {
    // `f()?` drops the success case and keeps the error, which is the one
    // worth not losing, so a statement written as `?` is saying what it means.
    check_ok(
        "module a\n\n\
         fn boom(n: Int) -> Result<Int, String> { ok(n) }\n\n\
         fn f(n: Int) -> Result<Int, String> {\n\
         \x20 boom(n)?\n\
         \x20 ok(n)\n\
         }\n",
    );
}

#[test]
fn a_statement_that_produces_nothing_is_the_ordinary_case() {
    check_ok(
        "module a\n\n\
         effect Log {\n  fn note(message: String) -> ()\n}\n\n\
         fn f(n: Int) -> Int\n\
         \x20 uses Log.note,\n\
         {\n\
         \x20 Log.note(\"hi\")\n\
         \x20 n\n\
         }\n",
    );
}

#[test]
fn saying_you_meant_it_is_enough() {
    // A warning rather than an error, and `let _ = ...` is how a program says
    // it meant to throw the value away. Anything else would mean rewriting
    // working code to keep compiling.
    check_ok(
        "module a\n\n\
         fn twice(n: Int) -> Int { n + n }\n\n\
         fn f(n: Int) -> Int {\n\
         \x20 let _ = twice(n)\n\
         \x20 n\n\
         }\n",
    );
}

#[test]
fn an_expression_that_never_produced_a_value_is_not_discarded() {
    // `Never` is not a value nobody read, it is an expression that did not
    // come back, and `Unknown` is a type the checker does not have rather than
    // one it worked out.
    check_ok(
        "module a\n\n\
         fn f(n: Int) -> Result<Int, String> {\n\
         \x20 if n < 0 {\n\
         \x20   return err(\"no\")\n\
         \x20 }\n\
         \x20 ok(n)\n\
         }\n",
    );
}

// -- generics and robustness -----------------------------------------------

#[test]
fn a_type_declared_with_no_parameters_takes_none() {
    let (sources, checked) =
        check_source("module a\n\nrecord R { n: Int }\n\nfn f(x: R<Int>) -> Int { 0 }\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_GENERIC]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("`R` takes no type arguments, and 1 was given"),
        "{text}"
    );
    assert!(text.contains("declared here"), "{text}");
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared here");
}

#[test]
fn a_wrong_arity_on_an_imported_record_points_at_the_other_file() {
    let (_, checked) = check_source_in(
        "module a\n\nuse other.{Thing}\n\nfn f(x: Thing<Int>) -> Int { 0 }\n",
        &universe_of(&["module other\n\nrecord Thing { n: Int }\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_GENERIC]);
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared here");
    assert!(
        diagnostic.secondary[0].file.is_some(),
        "the record lives in the other module"
    );
}

#[test]
fn a_generic_type_takes_exactly_as_many_as_it_declared() {
    // In both directions. A signature is complete, so `Pair` written bare is
    // as much a hole in one as a parameter with no type, and filling it in
    // with unknowns would make every use of it agree with everything.
    let (sources, checked) = check_source(
        "module a\n\nrecord Pair<A, B> { left: A, right: B }\n\nfn f(x: Pair<Int>) -> Int { 0 }\n",
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_GENERIC]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("`Pair` takes 2 type arguments, and 1 was given"),
        "{text}"
    );

    let (sources, checked) = check_source(
        "module a\n\nrecord Pair<A, B> { left: A, right: B }\n\nfn f(x: Pair) -> Int { 0 }\n",
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_GENERIC]);
    assert!(
        rendered(&sources, &checked.diagnostics).contains("and 0 were given"),
        "a bare generic type is a hole in a signature"
    );
}

#[test]
fn an_imported_type_is_checked_against_what_it_declared() {
    // This used to be accepted, and only because an imported name had no type,
    // so there was nothing for the arguments to be applied to. Which module a
    // type was declared in does not change how many arguments it takes.
    let (sources, checked) = check_source_in(
        "module a\n\nuse other.{Thing}\n\nfn f(x: Thing<Int>) -> Int { 0 }\n",
        &universe_of(&["module other\n\nrecord Thing { n: Int }\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_GENERIC]);
    assert!(rendered(&sources, &checked.diagnostics).contains("`Thing` takes no type arguments"));
}

#[test]
fn a_mismatch_on_an_imported_field_points_at_the_other_file() {
    // The surface carries each field's span and file. Without that, a literal
    // of an imported record could only underline the bad value: the declaration
    // lived in another module and the secondary had nowhere honest to go.
    let (_, checked) = check_source_in(
        "module a\n\nuse other.{Point}\n\nfn f() -> Point {\n    Point { x: true, y: 1 }\n}\n",
        &universe_of(&["module other\n\nrecord Point {\n    x: Int,\n    y: Int,\n}\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(
        diagnostic.secondary.len(),
        1,
        "expected one secondary, got {:?}",
        diagnostic.secondary
    );
    assert_eq!(
        diagnostic.secondary[0].message,
        "the field it is assigned to"
    );
    assert!(
        diagnostic.secondary[0].file.is_some(),
        "the field was declared in another module, so the label has to carry that file"
    );
}

#[test]
fn a_mismatch_on_an_imported_variant_field_points_at_the_other_file() {
    // Same surface path as a record, different arm of `imported_literal`.
    let (_, checked) = check_source_in(
        "module a\n\nuse other.{Color, Rgb}\n\nfn f() -> Color {\n    Rgb { r: true, g: 0, b: 0 }\n}\n",
        &universe_of(&["module other\n\nchoice Color {\n    Rgb { r: Int, g: Int, b: Int },\n}\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(
        diagnostic.secondary[0].message,
        "the field it is assigned to"
    );
    assert!(
        diagnostic.secondary[0].file.is_some(),
        "variant fields cross the boundary with a file too"
    );
}

#[test]
fn a_mismatch_on_an_imported_handler_state_points_at_the_other_file() {
    // Handler state is the third kind of surface that carries field spans.
    // Installing one is still writing a literal.
    let (_, checked) = check_source_in(
        "module a\n\nuse other.{Quiet, Log}\n\nfn f() -> () {\n    with Quiet { n: true } {\n        ()\n    }\n}\n",
        &universe_of(&[
            "module other\n\neffect Log {\n    fn note(line: String) -> ()\n}\n\nhandler Quiet implements Log {\n    state n: Int\n\n    fn note(line: String) -> () {}\n}\n",
        ]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::TYPE_MISMATCH]);
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(
        diagnostic.secondary[0].message,
        "the field it is assigned to"
    );
    assert!(
        diagnostic.secondary[0].file.is_some(),
        "handler state crosses the boundary with a file too"
    );
}

#[test]
fn an_imported_generic_type_takes_the_arguments_it_declared() {
    let (_, checked) = check_source_in(
        "module a\n\nuse other.{Box}\n\nfn f(x: Box<Int>) -> Int { 0 }\n",
        &universe_of(&["module other\n\nrecord Box<T> { value: T }\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), Vec::<&str>::new());

    let (_, checked) = check_source_in(
        "module a\n\nuse other.{Box}\n\nfn f(x: Box) -> Int { 0 }\n",
        &universe_of(&["module other\n\nrecord Box<T> { value: T }\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_GENERIC]);
}

#[test]
fn a_value_used_as_a_type_is_reported() {
    let (sources, checked) =
        check_source("module a\n\nfn thing() -> Int { 0 }\n\nfn f(x: thing) -> Int { 0 }\n");
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_A_TYPE]);
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("declared here"), "{text}");
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared here");
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the use site"
    );
}

#[test]
fn an_imported_value_used_as_a_type_points_at_the_other_file() {
    // The secondary used to underline the same use-site span again and only
    // say which module. The declaration lives in the other file; that is what
    // "declared in `other`" has to mean.
    let (_, checked) = check_source_in(
        "module a\n\nuse other.{thing}\n\nfn f(x: thing) -> Int { 0 }\n",
        &universe_of(&["module other\n\nfn thing() -> Int { 0 }\n"]),
    );
    assert_eq!(codes_of(&checked.diagnostics), vec![codes::NOT_A_TYPE]);
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(diagnostic.secondary[0].message, "declared in `other`");
    assert!(
        diagnostic.secondary[0].file.is_some(),
        "the declaration is in another module"
    );
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the use site"
    );
}

#[test]
fn a_broken_precondition_on_an_imported_fn_points_at_the_other_file() {
    // DEED4025 already walks Origin::Elsewhere for the clause secondary. Without
    // a pin, a regression that drops the file and re-underlines the call site
    // still has the right code and the right phrase.
    let (_, checked) = check_source_in(
        "module a\n\n\
         use other.{halve}\n\n\
         fn caller() -> Int { halve(0 - 5) }\n",
        &universe_of(&["module other\n\n\
             fn halve(n: Int) -> Int\n\
             \x20 where\n\
             \x20   n >= 0,\n\
             {\n\
             \x20 n\n\
             }\n"]),
    );
    assert_eq!(
        codes_of(&checked.diagnostics),
        vec![codes::BROKEN_PRECONDITION]
    );
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.secondary.len(), 1);
    assert_eq!(
        diagnostic.secondary[0].message,
        "the clause it has to satisfy"
    );
    assert!(
        diagnostic.secondary[0].file.is_some(),
        "the where clause lives in the other module"
    );
    assert_ne!(
        diagnostic.secondary[0].span, diagnostic.primary.span,
        "the secondary must not re-underline the call site"
    );
}

#[test]
fn broken_input_does_not_panic_and_does_not_pile_on() {
    let mut sources = SourceMap::new();
    let file = sources.add(
        "broken.deed",
        "module a\n\nfn good() -> Int { 0 }\n\nfn bad(x: ) -> Int { , }\n\nfn worse() -> Nope { missing() }\n",
    );
    let lexed = tokenize(file, sources.file(file).text());
    let parsed = parse(file, &lexed.tokens);
    let resolved = resolve(file, &parsed.module, &Universe::new());
    let checked = check(file, &parsed.module, &resolved.resolutions, &World::new());

    // Names that failed to resolve become Unknown, and Unknown agrees with
    // everything, so the type checker adds nothing to a mess it did not make.
    assert!(
        checked.diagnostics.is_empty(),
        "type checker piled on after earlier errors:\n{}",
        rendered(&sources, &checked.diagnostics)
    );
}

#[test]
fn expression_types_are_recorded() {
    let src = "module a\n\nfn f() -> Int { 1 + 2 }\n";
    let types = check_ok(src);
    let start = src.find("1 + 2").unwrap() as u32;
    let span = deed_diagnostics::Span::new(start, start + 5);
    assert_eq!(types.type_of(span), Some(&Ty::Int));
}

/// Non-choice values also need an irrefutable arm. An empty match or one
/// whose only record pattern tests a literal used to pass and fall through at
/// run time.
#[test]
fn matches_on_records_lists_functions_and_unit_need_an_unfailable_arm() {
    for source in [
        "module a\n\nrecord P { a: Int }\n\nfn f(p: P) -> Int { match p { } }\n",
        "module a\n\nrecord P { a: Int }\n\n\
         fn f(p: P) -> Int { match p { P { a: 1 } => 1 } }\n",
        "module a\n\nfn f(xs: List<Int>) -> Int { match xs { } }\n",
        "module a\n\nfn f(g: Fn(Int) -> Int) -> Int { match g { } }\n",
        "module a\n\nfn f() -> Int { match () { } }\n",
    ] {
        let (sources, checked) = check_source(source);
        let text = rendered(&sources, &checked.diagnostics);
        assert!(
            codes_of(&checked.diagnostics).contains(&codes::NON_EXHAUSTIVE_MATCH),
            "{text}"
        );
        assert!(
            text.contains("has no arm that matches every value"),
            "{text}"
        );
    }

    for source in [
        "module a\n\nrecord P { a: Int }\n\n\
         fn f(p: P) -> Int { match p { P { a } => a } }\n",
        "module a\n\nfn f(xs: List<Int>) -> Int { match xs { _ => 0 } }\n",
        "module a\n\nfn f(g: Fn(Int) -> Int) -> Int { match g { other => 0 } }\n",
    ] {
        check_ok(source);
    }
}

#[test]
fn an_imported_record_pattern_can_cover_a_non_choice_match() {
    let deps = universe_of(&["module other\n\nrecord P { a: Int }\n"]);
    check_ok_in(
        "module a\n\nuse other.{P}\n\n\
         fn f(p: P) -> Int {\n\
         \x20   match p {\n\
         \x20       P { a } => a,\n\
         \x20   }\n\
         }\n",
        &deps,
    );
}

/// A variant with no payload written with its choice name is a value, the
/// same as a payload variant literal is. The checker used to infer the
/// receiver `Color` as an expression and reject it as a type.
#[test]
fn a_qualified_variant_with_no_payload_is_a_value() {
    check_ok(
        "module a\n\n\
         choice Color { Red, Rgb { n: Int } }\n\n\
         fn f() -> Color { Color.Red }\n",
    );

    let deps =
        universe_of(&["module colors\n\nchoice Color { Red, Rgb { r: Int, g: Int, b: Int } }\n"]);
    let (sources, checked) = check_source_in(
        "module a\n\n\
         use colors.{Color}\n\n\
         fn f() -> Color { Color.Red }\n\n\
         fn g() -> Color { Color.Rgb { r: 1, g: 2, b: 3 } }\n",
        &deps,
    );
    assert!(
        checked.diagnostics.is_empty(),
        "expected a clean check:\n{}",
        rendered(&sources, &checked.diagnostics)
    );

    let generic = universe_of(&["module boxes\n\nchoice Box<T> { Empty, Full { value: T } }\n"]);
    check_ok_in(
        "module a\n\nuse boxes.{Box}\n\n\
         fn f() -> Box<Int> { Box.Empty }\n\n\
         fn g(b: Box<Int>) -> Int {\n\
         \x20   match b {\n\
         \x20       Box.Empty => 0,\n\
         \x20       Box.Full { value } => value,\n\
         \x20   }\n\
         }\n",
        &generic,
    );
}

/// A type parameter and a row variable live in signatures, not in the value
/// world. Naming one as a value used to fall through to `Unknown`, or absorb
/// everything, and fail only when the interpreter looked it up.
#[test]
fn type_parameters_and_row_variables_are_not_values() {
    let (sources, checked) = check_source(
        "module a\n\n\
         fn f<T>(x: T) -> T { T }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&codes::NOT_A_VALUE),
        "{text}"
    );
    assert!(
        text.contains("`T` is a type parameter, not a value"),
        "{text}"
    );

    let (sources, checked) = check_source(
        "module a\n\n\
         fn f<uses r>(g: Fn() uses r -> Int) -> Int {\n\
         \x20   let x = r\n\
         \x20   0\n\
         }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&codes::NOT_A_VALUE),
        "{text}"
    );
    assert!(
        text.contains("`r` is a row variable, not a value"),
        "{text}"
    );

    check_ok(
        "module a\n\n\
         fn identity<T>(x: T) -> T { x }\n",
    );
}

#[test]
fn let_patterns_understand_imported_records_and_non_records() {
    let deps = universe_of(&[
        "module shapes\n\nrecord P { a: Int }\n",
        "module other\n\neffect E { fn op() -> () }\n",
    ]);
    check_ok_in(
        "module a\n\nuse shapes.{P}\n\n\
         fn f(p: P) -> Int {\n\
         \x20   let P { a } = p\n\
         \x20   a\n\
         }\n",
        &deps,
    );
    let (sources, checked) = check_source_in(
        "module a\n\nuse other.{E}\n\n\
         fn f(n: Int) -> Int {\n\
         \x20   let E {} = n\n\
         \x20   0\n\
         }\n",
        &deps,
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&codes::REFUTABLE_LET),
        "{text}"
    );
}

#[test]
fn imported_patterns_are_checked_against_the_scrutinee_and_fields() {
    let deps = universe_of(&[
        "module other\n\nrecord P { a: Int }\n\nrecord Q { b: Int }\n\nchoice C { A, B { n: Int } }\n",
    ]);
    check_ok_in(
        "module a\n\nuse other.{P}\n\n\
         fn f(p: P) -> Int {\n\
         \x20   let P { a } = p\n\
         \x20   a\n\
         }\n",
        &deps,
    );
    check_ok_in(
        "module a\n\nuse other.{C, A, B}\n\n\
         fn f(c: C) -> Int {\n\
         \x20   match c {\n\
         \x20       A => 0,\n\
         \x20       B { n } => n,\n\
         \x20   }\n\
         }\n",
        &deps,
    );

    let (sources, checked) = check_source_in(
        "module a\n\nuse other.{C, A}\n\n\
         fn f(n: Int) -> Int {\n\
         \x20   match n {\n\
         \x20       A => 1,\n\
         \x20       _ => 0,\n\
         \x20   }\n\
         }\n",
        &deps,
    );
    assert!(
        codes_of(&checked.diagnostics).contains(&codes::PATTERN_MISMATCH),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );

    let (sources, checked) = check_source_in(
        "module a\n\nuse other.{P}\n\n\
         fn f(p: P) -> Int {\n\
         \x20   let P { z } = p\n\
         \x20   0\n\
         }\n",
        &deps,
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("has no field `z`"), "{text}");

    let (sources, checked) = check_source_in(
        "module a\n\nuse other.{P, Q}\n\n\
         fn f(q: Q) -> Int {\n\
         \x20   match q {\n\
         \x20       P { a } => a,\n\
         \x20       _ => 0,\n\
         \x20   }\n\
         }\n",
        &deps,
    );
    assert!(
        codes_of(&checked.diagnostics).contains(&codes::PATTERN_MISMATCH),
        "{}",
        rendered(&sources, &checked.diagnostics)
    );

    let (sources, checked) = check_source_in(
        "module a\n\nuse other.{C, A, B}\n\n\
         fn f(c: C) -> Int {\n\
         \x20   match c {\n\
         \x20       A => 0,\n\
         \x20       B { z } => z,\n\
         \x20   }\n\
         }\n",
        &deps,
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(text.contains("has no field `z`"), "{text}");
}

#[test]
fn fieldless_variant_patterns_and_choice_mismatches_use_specific_wording() {
    let (sources, checked) = check_source(
        "module a\n\nchoice C { A, B }\n\n\
         fn f(c: C) -> Int {\n\
         \x20   match c {\n\
         \x20       A { x } => 0,\n\
         \x20       B => 1,\n\
         \x20   }\n\
         }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("`A` has no fields, and this pattern names some"),
        "{text}"
    );

    let (sources, checked) = check_source(
        "module a\n\nchoice C { A, B }\n\n\
         fn f(n: Int) -> Int {\n\
         \x20   match n {\n\
         \x20       B => 1,\n\
         \x20       _ => 0,\n\
         \x20   }\n\
         }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        text.contains("matches a variant of `C`, and this is `Int`"),
        "{text}"
    );
}

/// A refinement predicate becomes a runtime boolean check when it is not
/// proven, so it has to type-check as a `Bool`. An `Int`/`String` predicate
/// used to be accepted and then failed when the guard ran.
#[test]
fn a_refinement_predicate_must_be_a_bool() {
    let (sources, checked) = check_source(
        "module a\n\n\
         type Seven = Int where 7\n\n\
         fn f() -> Seven { 7 }\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&codes::TYPE_MISMATCH),
        "{text}"
    );
    assert!(text.contains("expected `Bool`, found `Int`"), "{text}");

    let (sources, checked) = check_source(
        "module a\n\n\
         type Label = String where \"yes\"\n",
    );
    let text = rendered(&sources, &checked.diagnostics);
    assert!(
        codes_of(&checked.diagnostics).contains(&codes::TYPE_MISMATCH),
        "{text}"
    );
    assert!(text.contains("expected `Bool`, found `String`"), "{text}");

    check_ok(
        "module a\n\n\
         type Positive = Int where value > 0\n\n\
         fn f() -> Positive { 1 }\n",
    );
}
