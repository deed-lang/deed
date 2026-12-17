//! When the two engines stop, they stop for the same reason.
//!
//! `agreement.rs` compares answers, which only covers programs that have
//! one. A program that breaks its own contract has no answer, and the
//! interesting thing about it is the sentence it stops with. A compiled
//! program that only said "the program stopped" would be worse to debug than
//! an interpreted one for no reason anybody chose, so the code and the
//! message are written into memory before the trap and read back out after.
//!
//! What this checks is that the two agree on which one it was.

use deed_codegen::{Trap, Value, call, compile};
use deed_diagnostics::SourceMap;
use deed_driver::check_all;
use deed_interp::{Program as Interpreted, run_tests};

/// Checks a source, or says why it would not.
fn checked(source: &str) -> deed_driver::Checked {
    let mut sources = SourceMap::new();
    let id = sources.add("failing.deed".to_string(), source.to_string());
    let mut all = check_all(&sources, &[id]);
    let one = all.pop().expect("one file in, one result out");
    assert!(
        !one.has_errors(),
        "this program should check: {:?}",
        one.diagnostics
    );
    one
}

/// Compiles a source and calls a function in it, expecting it to stop.
fn stopped(source: &str, name: &str, args: &[Value]) -> Trap {
    let one = checked(source);
    let program = deed_mir::lower(&one.module, &one.resolutions, &one.types).expect("this lowers");
    let module = compile(&program).expect("this compiles");
    call(&module, name, args).expect_err("this should have stopped")
}

/// A `where` clause the checker could not settle, broken by a caller.
const PRECONDITION: &str = "module a\n\n\
fn halve(n: Int) -> Int\n\
  where n > 0,\n\
{ n / 2 }\n\n\
fn answer(n: Int) -> Int { halve(n) }\n";

#[test]
fn a_broken_precondition_says_which_clause_and_whose_fault_it_is() {
    let trap = stopped(PRECONDITION, "answer", &[Value::I64(-4)]);
    let Trap::Failed { code, message, .. } = trap else {
        panic!("a broken precondition should say what it was, not {trap}");
    };

    assert_eq!(code, deed_interp::codes::PRECONDITION_FAILED);
    assert!(
        message.contains("halve") && message.contains("requires"),
        "the sentence should name the callee and its clause: {message}"
    );
}

/// An `ensures` clause the checker could not settle, broken by the return
/// value. The compiled backend now emits the same check the interpreter runs.
const POSTCONDITION: &str = "module a\n\n\
fn positive(n: Int) -> Int\n\
  ensures\n\
    ok => result > 0,\n\
{\n\
    n\n\
}\n\n\
fn answer(n: Int) -> Int { positive(n) }\n";

#[test]
fn a_broken_postcondition_says_which_clause_and_whose_fault_it_is() {
    let trap = stopped(POSTCONDITION, "answer", &[Value::I64(0)]);
    let Trap::Failed { code, message, .. } = trap else {
        panic!("a broken postcondition should say what it was, not {trap}");
    };
    assert_eq!(code, deed_interp::codes::POSTCONDITION_FAILED);
    assert_eq!(message, "`positive` did not keep this promise");
}

#[test]
fn a_holding_postcondition_does_not_stop_the_program() {
    let one = checked(POSTCONDITION);
    let program = deed_mir::lower(&one.module, &one.resolutions, &one.types).expect("this lowers");
    let module = compile(&program).expect("this compiles");
    assert_eq!(
        call(&module, "answer", &[Value::I64(5)]).expect("five is positive"),
        Some(Value::I64(5))
    );
}

/// An early `return` runs the postcondition too, not just the fall-through
/// tail at the end of the body.
#[test]
fn a_postcondition_checks_an_early_return() {
    let source = "module a\n\n\
fn absolute(n: Int) -> Int\n\
  ensures\n\
    ok => result >= 0,\n\
{\n\
    if n >= 0 {\n\
        return n\n\
    }\n\
    0 - n\n\
}\n\n\
fn answer(n: Int) -> Int { absolute(n) }\n";
    let one = checked(source);
    let program = deed_mir::lower(&one.module, &one.resolutions, &one.types).expect("this lowers");
    let module = compile(&program).expect("this compiles");
    assert_eq!(
        call(&module, "answer", &[Value::I64(7)]).expect("seven is not negative"),
        Some(Value::I64(7))
    );
    assert_eq!(
        call(&module, "answer", &[Value::I64(-7)]).expect("minus seven becomes seven"),
        Some(Value::I64(7))
    );
}

/// Outcome-keyed checks run only for the outcome that came back. An `err`
/// clause reads the error payload and must not touch an `ok` value (or the
/// other way round).
#[test]
fn an_outcome_keyed_postcondition_checks_only_its_outcome() {
    let source = "module a\n\n\
fn honest(n: Int) -> Result<Int, String>\n\
  ensures\n\
    ok => result > 0,\n\
    err => length(result) == 3,\n\
{\n\
    if n == 1 {\n\
        ok(1)\n\
    } else if n == 2 {\n\
        err(\"bad\")\n\
    } else if n == 3 {\n\
        ok(0)\n\
    } else {\n\
        err(\"no\")\n\
    }\n\
}\n\n\
fn ok_value(n: Int) -> Int {\n\
    match honest(n) {\n\
        ok(value) => value,\n\
        err(why) => 0 - 1,\n\
    }\n\
}\n\n\
fn err_size(n: Int) -> Int {\n\
    match honest(n) {\n\
        ok(value) => 0 - 1,\n\
        err(why) => length(why),\n\
    }\n\
}\n";
    let one = checked(source);
    let program = deed_mir::lower(&one.module, &one.resolutions, &one.types).expect("this lowers");
    let module = compile(&program).expect("this compiles");
    assert_eq!(
        call(&module, "ok_value", &[Value::I64(1)]).expect("ok(1) satisfies the ok clause"),
        Some(Value::I64(1))
    );
    assert_eq!(
        call(&module, "err_size", &[Value::I64(2)]).expect("err(\"bad\") has length 3"),
        Some(Value::I64(3))
    );
    let Trap::Failed { code, message, .. } =
        call(&module, "ok_value", &[Value::I64(3)]).expect_err("ok(0) breaks the ok clause")
    else {
        panic!("a broken ok clause should stop");
    };
    assert_eq!(code, deed_interp::codes::POSTCONDITION_FAILED);
    assert_eq!(message, "`honest` did not keep this promise");
    let Trap::Failed { code, .. } =
        call(&module, "err_size", &[Value::I64(4)]).expect_err("err(\"no\") has length 2")
    else {
        panic!("a broken err clause should stop");
    };
    assert_eq!(code, deed_interp::codes::POSTCONDITION_FAILED);
}

/// `old(...)` is evaluated before the body and compared after it, even when
/// the old expression performs an effect operation.
#[test]
fn a_postcondition_reads_old_effect_state_captured_at_entry() {
    let source = "module a\n\n\
effect Counter {\n\
    fn value() -> Int\n\
    fn bump(by: Int) -> ()\n\
}\n\n\
handler InMemory implements Counter {\n\
    state count: Int\n\
    fn value() -> Int { count }\n\
    fn bump(by) -> () {\n\
        count = count + by\n\
    }\n\
}\n\n\
fn changes() -> Int\n\
  uses Counter.value, Counter.bump,\n\
  ensures ok => result == old(Counter.value()),\n\
{\n\
    Counter.bump(1)\n\
    Counter.value()\n\
}\n\n\
fn answer() -> Int {\n\
    with InMemory { count: 0 } {\n\
        changes()\n\
    }\n\
}\n";
    let trap = stopped(source, "answer", &[]);
    let Trap::Failed { code, message, .. } = trap else {
        panic!("the old value should not match the changed one");
    };
    assert_eq!(code, deed_interp::codes::POSTCONDITION_FAILED);
    assert_eq!(message, "`changes` did not keep this promise");
}

/// A refinement the checker could not settle, broken by the value that
/// reaches it.
///
/// Through a call, because a number written on the spot says its own value
/// and the checker settles that one at compile time.
const REFINEMENT: &str = "module a\n\n\
type Positive = Int where value > 0\n\n\
fn square(n: Int) -> Int { n * n }\n\n\
fn answer(n: Int) -> Positive { square(n) }\n";

#[test]
fn a_broken_refinement_says_which_one_it_was() {
    let trap = stopped(REFINEMENT, "answer", &[Value::I64(0)]);
    let Trap::Failed { code, message, .. } = trap else {
        panic!("a broken refinement should say what it was, not {trap}");
    };

    assert_eq!(code, deed_interp::codes::REFINEMENT_FAILED);
    assert!(
        message.contains("Positive"),
        "the sentence should name the refinement: {message}"
    );
}

/// A refinement the checker settled leaves nothing to fail.
///
/// The half that would go missing quietly: a backend that emitted no check
/// at all passes the test above's sibling and this one both, so the pair
/// only means something together with `a_broken_refinement_says_which_one`.
#[test]
fn a_refinement_that_holds_does_not_stop_the_program() {
    let one = checked(REFINEMENT);
    let program = deed_mir::lower(&one.module, &one.resolutions, &one.types).expect("this lowers");
    let module = compile(&program).expect("this compiles");

    assert_eq!(
        call(&module, "answer", &[Value::I64(3)]).expect("this should not have stopped"),
        Some(Value::I64(9))
    );
}

/// Both engines stop on the same refinement, in the same place, with the
/// same sentence.
#[test]
fn the_interpreter_and_compiler_stop_the_same_way_on_a_refinement() {
    let source = format!("{REFINEMENT}\nfn main() -> Int {{ answer(0) }}\n");
    let one = checked(&source);
    let program = deed_mir::lower(&one.module, &one.resolutions, &one.types).expect("this lowers");
    let module = compile(&program).expect("this compiles");
    let trap = call(&module, "main", &[]).expect_err("this should have stopped");
    let Trap::Failed {
        code,
        message: compiled_message,
        span: Some(compiled_span),
        ..
    } = trap
    else {
        panic!("the compiled engine should have stopped with a span, not {trap}");
    };

    let mut interpreted = Interpreted::new();
    interpreted.add(
        one.file,
        &one.module,
        &one.resolutions,
        one.guards(),
        one.rows(),
        one.operators(),
    );
    let run = deed_interp::run_main(&interpreted, one.file, std::path::Path::new(""), &[])
        .expect("the source should define `main`");
    let failure = run.result.expect_err("the interpreter should also fail");

    assert_eq!(code, failure.code);
    assert_eq!(compiled_message, failure.message);
    assert_eq!(compiled_span, failure.primary.span);
}

/// The other place a refinement lands: inside the `ok` of a `Result` that
/// came back from a call, where nothing names the number to prove anything
/// about it.
///
/// The `err` case carries no such number, so it has to go through
/// untouched rather than be run against a predicate it was never about.
#[test]
fn a_refinement_inside_a_result_checks_the_payload_and_leaves_the_failure_alone() {
    let source = "module a\n\n\
type Positive = Int where value > 0\n\n\
fn make(n: Int) -> Result<Int, String> {\n\
    if n == 7 {\n\
        err(\"seven\")\n\
    } else {\n\
        ok(n)\n\
    }\n\
}\n\n\
fn narrowed(n: Int) -> Result<Positive, String> { make(n) }\n\n\
fn answer(n: Int) -> Int {\n\
    match narrowed(n) {\n\
        ok(m) => m,\n\
        err(why) => 0 - length(why),\n\
    }\n\
}\n";
    let one = checked(source);
    let program = deed_mir::lower(&one.module, &one.resolutions, &one.types).expect("this lowers");
    let module = compile(&program).expect("this compiles");

    assert_eq!(
        call(&module, "answer", &[Value::I64(3)]).expect("a positive payload is fine"),
        Some(Value::I64(3))
    );
    assert_eq!(
        call(&module, "answer", &[Value::I64(7)]).expect("an `err` has nothing to check"),
        Some(Value::I64(-5))
    );

    let trap = call(&module, "answer", &[Value::I64(0)]).expect_err("zero is not positive");
    let Trap::Failed { code, message, .. } = trap else {
        panic!("a broken refinement should say what it was, not {trap}");
    };
    assert_eq!(code, deed_interp::codes::REFINEMENT_FAILED);
    assert!(
        message.contains("Positive"),
        "the sentence should name the refinement: {message}"
    );
}

/// The compiled program keeps the interpreter's vocabulary rather than
/// inventing a second one.
///
/// `deed-mir` spells these out instead of depending on `deed-interp`, since
/// a backend that needed the interpreter to build could not replace it. The
/// copy is what this pins.
#[test]
fn the_codes_the_backend_uses_are_the_interpreters_codes() {
    assert_eq!(
        deed_mir::codes::ASSERTION_FAILED,
        deed_interp::codes::ASSERTION_FAILED
    );
    assert_eq!(
        deed_mir::codes::PRECONDITION_FAILED,
        deed_interp::codes::PRECONDITION_FAILED
    );
    assert_eq!(
        deed_mir::codes::POSTCONDITION_FAILED,
        deed_interp::codes::POSTCONDITION_FAILED
    );
    assert_eq!(
        deed_mir::codes::NOT_RUNNABLE,
        deed_interp::codes::NOT_RUNNABLE
    );
    assert_eq!(deed_mir::codes::ABANDONED, deed_interp::codes::ABANDONED);
    assert_eq!(
        deed_mir::codes::REFINEMENT_FAILED,
        deed_interp::codes::REFINEMENT_FAILED
    );
}

/// The same program, run by the interpreter, files a diagnostic with the
/// same code.
///
/// Two engines agreeing that a program is wrong is worth less than two
/// engines agreeing on why, and this is the second one.
#[test]
fn the_interpreter_stops_on_the_same_code() {
    let source = format!("{PRECONDITION}\ntest \"it stops\" {{\n    assert answer(-4) == 0\n}}\n");
    let one = checked(&source);

    let mut interpreted = Interpreted::new();
    interpreted.add(
        one.file,
        &one.module,
        &one.resolutions,
        one.guards(),
        one.rows(),
        one.operators(),
    );
    let outcomes = run_tests(&interpreted, one.file);

    let codes: Vec<String> = outcomes
        .iter()
        .filter_map(|outcome| outcome.failure.as_ref())
        .map(|failure| failure.code.to_string())
        .collect();

    assert!(
        codes
            .iter()
            .any(|code| code == deed_interp::codes::PRECONDITION_FAILED),
        "the interpreter should have filed a precondition failure, not {codes:?}"
    );
}

/// Both engines stop with the same sentence, not just the same code.
///
/// A compiled program that said something different would force a reader
/// to learn two dialects of the same failure, which is worse than one.
/// The message comes from the same place in both paths, so they should
/// agree word for word.
#[test]
fn the_interpreter_and_compiler_stop_with_the_same_message() {
    let trap = stopped(PRECONDITION, "answer", &[Value::I64(-4)]);
    let Trap::Failed {
        message: compiled_message,
        ..
    } = trap
    else {
        panic!("the compiled engine should have stopped with a message, not {trap}");
    };

    let source = format!("{PRECONDITION}\ntest \"it stops\" {{\n    assert answer(-4) == 0\n}}\n");
    let one = checked(&source);

    let mut interpreted = Interpreted::new();
    interpreted.add(
        one.file,
        &one.module,
        &one.resolutions,
        one.guards(),
        one.rows(),
        one.operators(),
    );
    let outcomes = run_tests(&interpreted, one.file);

    let interp_message = outcomes
        .iter()
        .find_map(|outcome| {
            let diag = outcome.failure.as_ref()?;
            (diag.code == deed_interp::codes::PRECONDITION_FAILED).then(|| diag.message.clone())
        })
        .expect("the interpreter should have filed a precondition failure");

    assert_eq!(
        compiled_message, interp_message,
        "compiled and interpreted engines should stop with the same sentence"
    );
}

#[test]
fn the_interpreter_and_compiler_stop_at_the_same_place_for_a_broken_precondition() {
    let source = "module a\n\n\
fn halve(n: Int) -> Int\n\
  where n > 0,\n\
{ n / 2 }\n\n\
fn answer(n: Int) -> Int {\n\
    halve(n)\n\
}\n\n\
fn main() -> Int {\n\
    answer(-4)\n\
}\n";
    let one = checked(source);
    let program = deed_mir::lower(&one.module, &one.resolutions, &one.types).expect("this lowers");
    let module = compile(&program).expect("this compiles");
    let trap = call(&module, "main", &[]).expect_err("this should have stopped");
    let Trap::Failed {
        message: compiled_message,
        span: Some(compiled_span),
        ..
    } = trap
    else {
        panic!("the compiled engine should have stopped with a span, not {trap}");
    };

    let mut interpreted = Interpreted::new();
    interpreted.add(
        one.file,
        &one.module,
        &one.resolutions,
        one.guards(),
        one.rows(),
        one.operators(),
    );
    let run = deed_interp::run_main(&interpreted, one.file, std::path::Path::new(""), &[])
        .expect("the source should define `main`");
    let failure = run.result.expect_err("the interpreter should also fail");

    assert_eq!(compiled_message, failure.message);
    assert_eq!(compiled_span, failure.primary.span);
}

/// A contract the checker settled leaves nothing to fail, so nothing is
/// written and the program does not stop.
///
/// The other half of `a_proven_precondition_compiles_to_nothing` in
/// `agreement.rs`: that one counts instructions, this one runs the thing.
#[test]
fn a_unit_field_initializer_is_still_evaluated() {
    let source = "module a\n\n\
record Box { u: (), n: Int }\n\n\
fn positive(n: Int) -> () where n > 0, { () }\n\n\
fn answer(n: Int) -> Int {\n\
    let b = Box { u: positive(n), n: 7 }\n\
    b.n\n\
}\n";
    let trap = stopped(source, "answer", &[Value::I64(0)]);
    let Trap::Failed { code, .. } = trap else {
        panic!("the compiled engine should have stopped, not {trap}");
    };
    assert_eq!(code, deed_interp::codes::PRECONDITION_FAILED);
}

#[test]
fn a_proven_precondition_does_not_stop_the_program() {
    let source = "module a\n\n\
fn halve(n: Int) -> Int\n\
  where n > 0,\n\
{ n / 2 }\n\n\
fn answer() -> Int { halve(8) }\n";

    let one = checked(source);
    let program = deed_mir::lower(&one.module, &one.resolutions, &one.types).expect("this lowers");
    let module = compile(&program).expect("this compiles");

    assert_eq!(
        call(&module, "answer", &[]).expect("this should not have stopped"),
        Some(Value::I64(4))
    );
}

/// A function handed over as a value keeps its `where` clause in the compiled
/// backend even when no direct call site proved it. The checker records
/// preconditions for direct calls, so `halve` has no recorded caller; the
/// lowering used to read that as "every caller proved it" and drop the check.
#[test]
fn a_function_passed_by_value_keeps_its_precondition_when_compiled() {
    let source = "module a\n\n\
         fn halve(n: Int) -> Int\n\
         \x20 where\n\
         \x20   n >= 0,\n\
         {\n\
         \x20   n / 2\n\
         }\n\n\
         fn apply(step: Fn(Int) -> Int, n: Int) -> Int { step(n) }\n\n\
         fn answer() -> Int { apply(halve, 0 - 2) }\n";
    let trap = stopped(source, "answer", &[]);
    let Trap::Failed { code, message, .. } = trap else {
        panic!("the precondition should have stopped the call, not {trap}");
    };
    assert_eq!(code, deed_interp::codes::PRECONDITION_FAILED);
    assert!(
        message.contains("halve") && message.contains("requires"),
        "the sentence should name the function and its clause: {message}"
    );
}

/// A handler operation and a test block both hand a function over as a value
/// just as a plain function body does, so both keep the precondition alive.
#[test]
fn handing_a_function_over_from_a_handler_or_test_keeps_its_precondition() {
    let source = "module a\n\n\
         fn halve(n: Int) -> Int\n\
         \x20 where\n\
         \x20   n >= 0,\n\
         {\n\
         \x20   n / 2\n\
         }\n\n\
         effect Ask {\n\
         \x20   fn ask(n: Int) -> Int\n\
         }\n\n\
         handler H implements Ask {\n\
         \x20   fn ask(n: Int) -> Int {\n\
         \x20       let step: Fn(Int) -> Int = halve\n\
         \x20       step(n)\n\
         \x20   }\n\
         }\n\n\
         fn run(n: Int) -> Int\n\
         \x20 uses\n\
         \x20   Ask.ask,\n\
         {\n\
         \x20   Ask.ask(n)\n\
         }\n\n\
         fn answer() -> Int {\n\
         \x20   with H {\n\
         \x20       run(0 - 2)\n\
         \x20   }\n\
         }\n";
    let trap = stopped(source, "answer", &[]);
    assert!(
        matches!(&trap, Trap::Failed { code, .. } if code == deed_interp::codes::PRECONDITION_FAILED),
        "the handler operation should have stopped the call: {trap}"
    );

    let test_source = "module a\n\n\
         fn halve(n: Int) -> Int\n\
         \x20 where\n\
         \x20   n >= 0,\n\
         {\n\
         \x20   n / 2\n\
         }\n\n\
         fn apply(step: Fn(Int) -> Int, n: Int) -> Int { step(n) }\n\n\
         test \"a function through a test\" {\n\
         \x20   let value = apply(halve, 0 - 2)\n\
         \x20   let seen = value\n\
         }\n";
    let one = checked(test_source);
    let program =
        deed_mir::lower_with_tests(&one.module, &one.resolutions, &one.types).expect("this lowers");
    let module = compile(&program).expect("this compiles");
    let test = program.tests.first().expect("the program declares a test");
    let trap = call(&module, &test.body, &[]).expect_err("the test should have stopped");
    assert!(
        matches!(&trap, Trap::Failed { code, .. } if code == deed_interp::codes::PRECONDITION_FAILED),
        "the test should have stopped the call: {trap}"
    );
}

/// An operator is reached through the syntax rather than a named call, so the
/// checker records no call site under the function's name. Binding the
/// function to the operator still counts as handing it over.
#[test]
fn an_operator_target_keeps_its_precondition_when_compiled() {
    let source = "module a\n\n\
         record Money { cents: Int }\n\n\
         operator + = plus\n\n\
         fn plus(left: Money, right: Money) -> Money\n\
         \x20 where\n\
         \x20   left.cents >= 0,\n\
         {\n\
         \x20   Money { cents: left.cents + right.cents }\n\
         }\n\n\
         fn answer() -> Money {\n\
         \x20   let a = Money { cents: 0 - 1 }\n\
         \x20   let b = Money { cents: 2 }\n\
         \x20   a + b\n\
         }\n";
    let trap = stopped(source, "answer", &[]);
    assert!(
        matches!(&trap, Trap::Failed { code, .. } if code == deed_interp::codes::PRECONDITION_FAILED),
        "the bound operator should have stopped the call: {trap}"
    );
}
