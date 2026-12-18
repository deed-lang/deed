use super::{Interp, OperatorCalls, Promise};
use crate::{DeclaredRows, Guards, Program};
use deed_ast::Item;
use deed_diagnostics::SourceMap;
use deed_resolve::Universe;

/// Both halves of what a row entry admits.
///
/// Read here rather than through a program, because the two ways it can
/// say no cannot both be reached from a file the checker accepts: a row
/// that does not cover what the body performs is refused long before
/// anything runs. The predicate answers `check_row`, which is the runtime
/// invariant that found five escaped effects in #131, so a version of it
/// that took any operation with the right name under the wrong effect
/// would be that invariant quietly agreeing with anything.
#[test]
fn a_row_entry_admits_its_own_effect_and_no_other() {
    let log = (std::rc::Rc::from("a"), "Log".to_string());
    let other = (std::rc::Rc::from("a"), "Ledger".to_string());

    let one = Promise {
        name: "f".to_string(),
        allowed: vec![(log.clone(), Some("note".to_string()))],
    };
    assert!(one.covers(&log, "note"));
    assert!(!one.covers(&log, "other"), "a different operation");
    assert!(
        !one.covers(&other, "note"),
        "the same operation name under another effect"
    );

    let whole = Promise {
        name: "f".to_string(),
        allowed: vec![(log.clone(), None)],
    };
    assert!(whole.covers(&log, "note"), "`uses Log` admits every one");
    assert!(whole.covers(&log, "anything"));
    assert!(!whole.covers(&other, "note"));
}

/// Runs the first `test` block and reads something off the interpreter
/// that ran it, which is the only way to see a table nothing outside the
/// crate can.
fn ran<T>(source: &str, read: impl Fn(&Interp) -> T) -> T {
    let mut sources = SourceMap::new();
    let file = sources.add("test.deed", source);

    let lexed = deed_lexer::tokenize(file, sources.file(file).text());
    assert!(!lexed.has_errors(), "should lex cleanly");
    let parsed = deed_parser::parse(file, &lexed.tokens);
    assert!(!parsed.has_errors(), "should parse cleanly");
    let resolved = deed_resolve::resolve(file, &parsed.module, &Universe::new());
    assert!(!resolved.has_errors(), "should resolve cleanly");

    let mut program = Program::new();
    program.add(
        file,
        &parsed.module,
        &resolved.resolutions,
        Guards::new(),
        DeclaredRows::new(),
        OperatorCalls::new(),
    );

    let module = program.module(file).expect("the module should be there");
    let body = module
        .items
        .iter()
        .find_map(|item| match item {
            Item::Test(test) => Some(&test.body),
            _ => None,
        })
        .expect("a test block");

    let mut interp = Interp::new(&program, file);
    assert!(interp.eval_block(body).is_ok(), "it should run");
    read(&interp)
}

/// How many closure bodies the run kept.
fn closures(source: &str) -> usize {
    ran(source, |interp| interp.closures.len())
}

/// How many call plans the run worked out, across every module in it.
fn plans(source: &str) -> usize {
    ran(source, |interp| {
        interp.modules.iter().map(|code| code.plans.len()).sum()
    })
}

/// The table holds closure expressions, so it is the size of the program
/// and not of the work.
///
/// It used to push on every evaluation, which is once per turn for a
/// closure literal inside a `for` body and once per call for one inside a
/// function that calls itself. Nothing in `examples/` writes either, so
/// nothing noticed, and the entries are never read again: the value points
/// at the first one.
#[test]
fn a_closure_written_once_is_kept_once() {
    let one_turn = closures(
        "module a\n\n\
         fn apply(f: Fn(Int) -> Int, n: Int) -> Int { f(n) }\n\n\
         test \"t\" {\n\
         \x20   let total = for n in [1] with sum = 0 {\n\
         \x20       sum + apply(|x: Int| x + n, 1)\n\
         \x20   }\n\
         \x20   assert total > 0\n\
         }\n",
    );
    let many_turns = closures(
        "module a\n\n\
         fn apply(f: Fn(Int) -> Int, n: Int) -> Int { f(n) }\n\n\
         test \"t\" {\n\
         \x20   let total = for n in [1, 2, 3, 4, 5, 6, 7, 8] with sum = 0 {\n\
         \x20       sum + apply(|x: Int| x + n, 1)\n\
         \x20   }\n\
         \x20   assert total > 0\n\
         }\n",
    );

    assert_eq!(one_turn, 1);
    assert_eq!(
        many_turns, one_turn,
        "eight turns over one closure literal should keep one closure"
    );
}

/// Two literals are two entries, or the fix would be sharing bodies that
/// have nothing to do with each other.
#[test]
fn two_closures_written_are_two_kept() {
    let kept = closures(
        "module a\n\n\
         fn apply(f: Fn(Int) -> Int, n: Int) -> Int { f(n) }\n\n\
         test \"t\" {\n\
         \x20   let a = apply(|x: Int| x + 1, 1)\n\
         \x20   let b = apply(|x: Int| x + 2, 1)\n\
         \x20   assert a + b > 0\n\
         }\n",
    );
    assert_eq!(kept, 2);
}

/// The same shape one layer down. A plan is a property of a declaration,
/// so calling one a thousand times works one out once, and the whole point
/// of having them is that a call stops paying for it.
#[test]
fn a_function_called_many_times_is_planned_once() {
    let once = plans(
        "module a\n\n\
         fn itself(n: Int) -> Int { n }\n\n\
         test \"t\" {\n\
         \x20   let total = for n in [1] with sum = 0 { sum + itself(n) }\n\
         \x20   assert total > 0\n\
         }\n",
    );
    let often = plans(
        "module a\n\n\
         fn itself(n: Int) -> Int { n }\n\n\
         test \"t\" {\n\
         \x20   let total = for n in [1, 2, 3, 4, 5, 6, 7, 8] with sum = 0 { sum + itself(n) }\n\
         \x20   assert total > 0\n\
         }\n",
    );

    assert_eq!(once, 1);
    assert_eq!(
        often, once,
        "eight calls to one declaration should plan it once"
    );
}

/// And a function nobody calls is never planned, which is why this is
/// worked out on the way in rather than for every declaration up front.
#[test]
fn a_function_nobody_calls_is_never_planned() {
    let planned = plans(
        "module a\n\n\
         fn called(n: Int) -> Int { n }\n\n\
         fn never(n: Int) -> Int { n }\n\n\
         test \"t\" {\n\
         \x20   assert called(1) == 1\n\
         }\n",
    );
    assert_eq!(planned, 1);
}
