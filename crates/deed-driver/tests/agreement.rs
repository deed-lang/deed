//! What the backend computes, against what the interpreter computes.
//!
//! A compiler and an interpreter for the same language are two answers to
//! one question, and the only useful thing to do with two answers is compare
//! them. This is the ratchet that stops the backend drifting: every program
//! below is run twice, once by `deed-interp` through its own `test` blocks
//! and once by compiling it to WebAssembly and calling the function, and the
//! two have to land on the same number.
//!
//! Each program carries its expected answer in two places on purpose. The
//! `test` block inside the Deed source is what the interpreter checks, and
//! the number in the table here is what the compiled module is checked
//! against. One place would let a wrong shared answer pass twice.

use deed_codegen::{Trap, Value, call, compile};
use deed_diagnostics::SourceMap;
use deed_driver::check_all;
use deed_interp::codes;
use deed_interp::{
    Program as Interpreted, PropertyConfig, Value as InterpretedValue, generate_inputs, run_main,
    run_tests, shrink_inputs,
};

/// A program, the function to call in it, and what it should come back with.
struct Agreed {
    name: &'static str,
    source: &'static str,
    call: &'static str,
    expect: i64,
}

fn programs() -> Vec<Agreed> {
    vec![
        Agreed {
            name: "arithmetic",
            source: "module a\n\nfn answer() -> Int { 2 + 3 * 4 }\n\ntest \"it adds and multiplies\" {\n    assert answer() == 14\n}\n",
            call: "answer",
            expect: 14,
        },
        Agreed {
            name: "precedence and subtraction",
            source: "module a\n\nfn answer() -> Int { 10 - 2 - 3 }\n\ntest \"subtraction goes left to right\" {\n    assert answer() == 5\n}\n",
            call: "answer",
            expect: 5,
        },
        Agreed {
            name: "division and remainder",
            source: "module a\n\nfn answer() -> Int { 17 / 5 + 17 % 5 }\n\ntest \"it divides and takes a remainder\" {\n    assert answer() == 5\n}\n",
            call: "answer",
            expect: 5,
        },
        Agreed {
            name: "a branch",
            source: "module a\n\nfn answer() -> Int {\n    if 3 > 2 {\n        10\n    } else {\n        20\n    }\n}\n\ntest \"it takes the branch that holds\" {\n    assert answer() == 10\n}\n",
            call: "answer",
            expect: 10,
        },
        Agreed {
            name: "a plain return",
            source: "module a\n\nfn answer() -> Int {\n    return 12\n}\n\ntest \"return ends the function\" {\n    assert answer() == 12\n}\n",
            call: "answer",
            expect: 12,
        },
        Agreed {
            name: "a pattern inside a pattern",
            source: "module a\n\nrecord Inner {\n    depth: Int,\n}\n\nchoice Shape {\n    Dot,\n    Box { size: Inner },\n}\n\nfn depth_of(shape: Shape) -> Int {\n    match shape {\n        Dot => 0,\n        Box { size: Inner { depth } } => depth,\n    }\n}\n\nfn answer() -> Int { depth_of(Box { size: Inner { depth: 7 } }) + depth_of(Dot) }\n\ntest \"the inner pattern names what the outer one reached\" {\n    assert answer() == 7\n}\n",
            call: "answer",
            expect: 7,
        },
        Agreed {
            name: "a let that takes a value apart",
            source: "module a\n\nrecord Point {\n    x: Int,\n    y: Int,\n}\n\nfn sum(point: Point) -> Int {\n    let Point { x, y } = point\n    x + y\n}\n\nfn answer() -> Int { sum(Point { x: 2, y: 3 }) }\n\ntest \"a let can name the fields\" {\n    assert answer() == 5\n}\n",
            call: "answer",
            expect: 5,
        },
        Agreed {
            name: "a return inside an if",
            source: "module a\n\nfn absolute(n: Int) -> Int {\n    if n >= 0 {\n        return n\n    }\n    0 - n\n}\n\nfn answer() -> Int { absolute(5) + absolute(2 - 7) }\n\ntest \"one branch can return early\" {\n    assert answer() == 10\n}\n",
            call: "answer",
            expect: 10,
        },
        Agreed {
            name: "the other branch",
            source: "module a\n\nfn answer() -> Int {\n    if 1 > 2 {\n        10\n    } else {\n        20\n    }\n}\n\ntest \"it takes the other one\" {\n    assert answer() == 20\n}\n",
            call: "answer",
            expect: 20,
        },
        Agreed {
            name: "a call",
            source: "module a\n\nfn double(n: Int) -> Int { n + n }\n\nfn answer() -> Int { double(21) }\n\ntest \"it calls what it declared\" {\n    assert answer() == 42\n}\n",
            call: "answer",
            expect: 42,
        },
        Agreed {
            name: "a call taking two arguments",
            source: "module a\n\nfn combine(a: Int, b: Int) -> Int { a * 10 + b }\n\nfn answer() -> Int { combine(4, 2) }\n\ntest \"arguments arrive in order\" {\n    assert answer() == 42\n}\n",
            call: "answer",
            expect: 42,
        },
        Agreed {
            name: "a let binding",
            source: "module a\n\nfn answer() -> Int {\n    let a = 6\n    let b = 7\n    a * b\n}\n\ntest \"a name holds what it was bound to\" {\n    assert answer() == 42\n}\n",
            call: "answer",
            expect: 42,
        },
        Agreed {
            name: "booleans and comparison",
            source: "module a\n\nfn both(a: Bool, b: Bool) -> Bool { a && b }\n\nfn answer() -> Int {\n    if both(1 < 2, 3 >= 3) {\n        1\n    } else {\n        0\n    }\n}\n\ntest \"it compares and combines\" {\n    assert answer() == 1\n}\n",
            call: "answer",
            expect: 1,
        },
        // `Result` is a choice layout in MIR but the interpreter hashes it as
        // its `ok` flag followed by the payload, with no variant or field
        // name. Both engines must fold it the same way.
        Agreed {
            name: "a Result hashes the same in both engines",
            source: "module a\n\nfn answer() -> Int { hash(ok(1)) }\n\ntest \"result hash\" {\n    assert hash(ok(1)) == 589728592215707255\n}\n",
            call: "answer",
            expect: 589728592215707255,
        },
        // A match used as a value whose first arm leaves by `return` still
        // has the value type of the other arms; the lowering read the first
        // arm's `Never` block as Unit and validation refused the module.
        Agreed {
            name: "a match value with a returning first arm",
            source: "module a\n\nchoice C { A, B }\n\nfn pick(c: C) -> Int {\n    let x = match c {\n        A => { return 5 },\n        B => 2,\n    }\n    x + 1\n}\n\nfn answer() -> Int { pick(A) * 10 + pick(B) }\n\ntest \"a returning arm keeps the match type\" {\n    assert pick(A) == 5\n    assert pick(B) == 3\n}\n",
            call: "answer",
            expect: 53,
        },
        // An `if` used as a value whose one branch doubles as a `return` has
        // no tail expression there, yet the whole `if` still has the other
        // branch's type. Deriving the type from the then tail gave it Unit
        // and the module failed validation for leaving a value behind.
        Agreed {
            name: "an if value with a returning branch",
            source: "module a\n\nfn pick(flag: Bool) -> Int {\n    let x = if flag { return 5 } else { 2 }\n    x + 1\n}\n\nfn answer() -> Int { pick(true) * 10 + pick(false) }\n\ntest \"a returning branch does not change the value type\" {\n    assert pick(true) == 5\n    assert pick(false) == 3\n}\n",
            call: "answer",
            expect: 53,
        },
        // A literal's fields and a handler's initial state are evaluated in
        // the order they are written, even though the layout stores them in
        // declaration order. The backend used to lower field expressions in
        // declaration order, so an effect in one field saw the other first.
        Agreed {
            name: "literal fields and handler state evaluate as written",
            source: "module a\n\neffect Log {\n    fn mark(n: Int) -> Int\n    fn order() -> Int\n}\n\nhandler Trace implements Log {\n    state seen: Int\n\n    fn mark(n) -> Int {\n        seen = seen * 10 + n\n        n\n    }\n\n    fn order() -> Int { seen }\n}\n\neffect E {\n    fn val() -> Int\n}\n\nhandler H implements E {\n    state a: Int\n    state b: Int\n\n    fn val() -> Int { a * 10 + b }\n}\n\nrecord P {\n    a: Int,\n    b: Int,\n}\n\nfn record_order() -> Int {\n    with Trace { seen: 0 } {\n        let p = P { b: Log.mark(1), a: Log.mark(2) }\n        let _unused = p.a + p.b\n        Log.order()\n    }\n}\n\nfn handler_order() -> Int {\n    with Trace { seen: 0 } {\n        let _r = with H { b: Log.mark(1), a: Log.mark(2) } { E.val() }\n        Log.order()\n    }\n}\n\nfn answer() -> Int { record_order() * 100 + handler_order() }\n\ntest \"fields run in written order\" {\n    assert record_order() == 12\n    assert handler_order() == 12\n}\n",
            call: "answer",
            expect: 1212,
        },
        Agreed {
            name: "handler state fields of different types still evaluate in written order",
            source: "module a\n\neffect E {\n    fn val() -> Int\n}\n\nhandler Mixed implements E {\n    state flag: Bool\n    state n: Int\n\n    fn val() -> Int {\n        if flag {\n            n\n        } else {\n            0\n        }\n    }\n}\n\nfn answer() -> Int {\n    with Mixed { n: 7, flag: true } {\n        E.val()\n    }\n}\n\ntest \"out-of-order mixed state fields\" {\n    assert answer() == 7\n}\n",
            call: "answer",
            expect: 7,
        },
        // Both engines promise short-circuit `&&` and `||`. The backend used
        // to emit a plain bitwise operator over both sides, so the right side
        // ran even when the left had already decided the answer.
        Agreed {
            name: "and and or short-circuit",
            source: "module a\n\nfn boom() -> Bool { (1 / 0) == 0 }\n\nfn answer() -> Int {\n    if false && boom() {\n        1\n    } else if true || boom() {\n        2\n    } else {\n        3\n    }\n}\n\ntest \"the right side waits for the left\" {\n    assert answer() == 2\n}\n",
            call: "answer",
            expect: 2,
        },
        Agreed {
            name: "negation and not",
            source: "module a\n\nfn answer() -> Int {\n    if !(0 - 5 > 0) {\n        0 - 7\n    } else {\n        7\n    }\n}\n\ntest \"a negative number is less than zero\" {\n    assert answer() == 0 - 7\n}\n",
            call: "answer",
            expect: -7,
        },
        // Only one leading sign is allowed. Checking `-` and `+` one after
        // the other used to let `-+5` consume both signs and return `-5`.
        Agreed {
            name: "to_int refuses two leading signs",
            source: "module a\n\nfn size(text: String) -> Int {\n    match to_int(text) {\n        ok(n) => n,\n        err(why) => 0 - length(why),\n    }\n}\n\nfn answer() -> Int {\n    size(\"-+5\") + size(\"+-\") + size(\"+7\")\n}\n\ntest \"two signs are not a number\" {\n    assert size(\"-+5\") == 0 - 21\n    assert size(\"+-\") == 0 - 20\n    assert size(\"+7\") == 7\n    assert answer() == 0 - 34\n}\n",
            call: "answer",
            expect: -34,
        },
        Agreed {
            name: "one function calling another calling another",
            source: "module a\n\nfn one() -> Int { 1 }\n\nfn two() -> Int { one() + one() }\n\nfn answer() -> Int { two() + two() }\n\ntest \"calls compose\" {\n    assert answer() == 4\n}\n",
            call: "answer",
            expect: 4,
        },
        // A call written above the declaration it names. Deed has no
        // forward-declaration rule, so lowering has to place every signature
        // before it lowers any body.
        Agreed {
            name: "a call to something declared later",
            source: "module a\n\nfn answer() -> Int { later() }\n\nfn later() -> Int { 99 }\n\ntest \"order in the file does not matter\" {\n    assert answer() == 99\n}\n",
            call: "answer",
            expect: 99,
        },
        Agreed {
            name: "a record",
            source: "module a\n\nrecord Pair {\n    left: Int,\n    right: Int,\n}\n\nfn answer() -> Int {\n    let p = Pair { left: 4, right: 2 }\n    p.left * 10 + p.right\n}\n\ntest \"a record holds both fields\" {\n    assert answer() == 42\n}\n",
            call: "answer",
            expect: 42,
        },
        // A field's place is a property of the type, not of the literal, so
        // writing them out of order still reads back correctly.
        Agreed {
            name: "a record written out of order",
            source: "module a\n\nrecord Pair {\n    left: Int,\n    right: Int,\n}\n\nfn answer() -> Int {\n    let p = Pair { right: 2, left: 4 }\n    p.left * 10 + p.right\n}\n\ntest \"order in the literal does not matter\" {\n    assert answer() == 42\n}\n",
            call: "answer",
            expect: 42,
        },
        // Two addresses live at once, which a shared scratch slot would get
        // wrong by having the inner build overwrite the outer one.
        Agreed {
            name: "a record inside a record",
            source: "module a\n\nrecord Inner {\n    n: Int,\n}\n\nrecord Outer {\n    held: Inner,\n    beside: Int,\n}\n\nfn answer() -> Int {\n    let o = Outer { held: Inner { n: 40 }, beside: 2 }\n    o.held.n + o.beside\n}\n\ntest \"nesting keeps both apart\" {\n    assert answer() == 42\n}\n",
            call: "answer",
            expect: 42,
        },
        Agreed {
            name: "a record passed to a function",
            source: "module a\n\nrecord Pair {\n    left: Int,\n    right: Int,\n}\n\nfn total(p: Pair) -> Int { p.left + p.right }\n\nfn answer() -> Int { total(Pair { left: 40, right: 2 }) }\n\ntest \"a record crosses a call\" {\n    assert answer() == 42\n}\n",
            call: "answer",
            expect: 42,
        },
        Agreed {
            name: "a list and its length",
            source: "module a\n\nfn answer() -> Int { length([1, 2, 3]) }\n\ntest \"a list knows how long it is\" {\n    assert answer() == 3\n}\n",
            call: "answer",
            expect: 3,
        },
        Agreed {
            name: "an empty list",
            source: "module a\n\nfn answer() -> Int { length([]) }\n\ntest \"an empty list has no elements\" {\n    assert answer() == 0\n}\n",
            call: "answer",
            expect: 0,
        },
        Agreed {
            name: "a string length counts unicode scalar values",
            source: "module a\n\nfn answer() -> Int { length(\"e\\u{301}\") }\n\ntest \"a decomposed character counts as two scalar values\" {\n    assert answer() == 2\n}\n",
            call: "answer",
            expect: 2,
        },
        // Strings are bytes in memory, so every one of these is a loop the
        // backend writes rather than an instruction. Both halves of each
        // answer are asked: whether two strings are the same, and what
        // joining them produces.
        Agreed {
            name: "joining two strings",
            source: "module a\n\nfn answer() -> Int {\n    if \"ab\" + \"cde\" == \"abcde\" {\n        1\n    } else {\n        0\n    }\n}\n\ntest \"one string after the other\" {\n    assert answer() == 1\n}\n",
            call: "answer",
            expect: 1,
        },
        Agreed {
            name: "joining an empty string changes nothing",
            source: "module a\n\nfn answer() -> Int { length(\"\" + \"abc\" + \"\") }\n\ntest \"nothing is still nothing\" {\n    assert answer() == 3\n}\n",
            call: "answer",
            expect: 3,
        },
        // The joined string carries a character count rather than a byte
        // count, and the two differ the moment anything is not ASCII.
        Agreed {
            name: "joining counts characters rather than bytes",
            source: "module a\n\nfn answer() -> Int { length(\"é\" + \"x\") }\n\ntest \"two characters, three bytes\" {\n    assert answer() == 2\n}\n",
            call: "answer",
            expect: 2,
        },
        Agreed {
            name: "two strings that differ in one place",
            source: "module a\n\nfn answer() -> Int {\n    if \"abc\" == \"abd\" {\n        1\n    } else {\n        0\n    }\n}\n\ntest \"one byte is enough to tell them apart\" {\n    assert answer() == 0\n}\n",
            call: "answer",
            expect: 0,
        },
        Agreed {
            name: "a string is not its prefix",
            source: "module a\n\nfn answer() -> Int {\n    if \"ab\" != \"abc\" {\n        1\n    } else {\n        0\n    }\n}\n\ntest \"length is asked first\" {\n    assert answer() == 1\n}\n",
            call: "answer",
            expect: 1,
        },
        // The order `design/02-syntax.md` names: by code point, so a number
        // written as text sorts as text.
        Agreed {
            name: "ordering two strings",
            source: "module a\n\nfn earlier(a: String, b: String) -> Bool { a < b }\n\nfn answer() -> Int {\n    if earlier(\"10\", \"9\") && !earlier(\"9\", \"10\") {\n        1\n    } else {\n        0\n    }\n}\n\ntest \"text order is not number order\" {\n    assert answer() == 1\n}\n",
            call: "answer",
            expect: 1,
        },
        Agreed {
            name: "a prefix comes first",
            source: "module a\n\nfn answer() -> Int {\n    if \"ab\" < \"abc\" && \"abc\" > \"ab\" && \"ab\" <= \"ab\" && \"ab\" >= \"ab\" {\n        1\n    } else {\n        0\n    }\n}\n\ntest \"the shorter one comes first when it matches\" {\n    assert answer() == 1\n}\n",
            call: "answer",
            expect: 1,
        },
        // All four in both directions, and on two strings that are the same.
        // Three of them agree wherever one string really does come before the
        // other, so what tells them apart is the pair that is equal and the
        // pair where the answer is no.
        Agreed {
            name: "each ordering operator answers for itself",
            source: "module a\n\nfn answer() -> Int {\n    if \"ab\" < \"abc\" && !(\"abc\" < \"ab\") && !(\"ab\" < \"ab\") &&\n        \"ab\" <= \"abc\" && !(\"abc\" <= \"ab\") && \"ab\" <= \"ab\" &&\n        \"abc\" > \"ab\" && !(\"ab\" > \"abc\") && !(\"ab\" > \"ab\") &&\n        \"abc\" >= \"ab\" && !(\"ab\" >= \"abc\") && \"ab\" >= \"ab\" {\n        1\n    } else {\n        0\n    }\n}\n\ntest \"twelve answers, one for each way round\" {\n    assert answer() == 1\n}\n",
            call: "answer",
            expect: 1,
        },
        // Equality is one operator over every type, so which instruction it
        // is depends on what was compared. A wrong width here answers the
        // wrong question quietly.
        Agreed {
            name: "equality on each width",
            source: "module a\n\nfn answer() -> Int {\n    if 1 == 1 && !(1 == 2) && 1 != 2 && !(1 != 1) &&\n        true == true && !(true == false) && true != false && !(true != true) {\n        1\n    } else {\n        0\n    }\n}\n\ntest \"a number and a boolean are not the same width\" {\n    assert answer() == 1\n}\n",
            call: "answer",
            expect: 1,
        },
        // Two values of a type with no representation. There is nothing on
        // the stack to compare, so the answer is written rather than computed,
        // and it still has to be the right one.
        Agreed {
            name: "equality on something with no representation",
            source: "module a\n\nfn nothing() -> () { () }\n\nfn answer() -> Int {\n    if nothing() == nothing() && !(nothing() != nothing()) {\n        1\n    } else {\n        0\n    }\n}\n\ntest \"two of nothing are the same nothing\" {\n    assert answer() == 1\n}\n",
            call: "answer",
            expect: 1,
        },
        // The prelude's own functions, each of which is a loop the backend
        // writes. What they answer is the interpreter's answer: both engines
        // run every one of these.
        Agreed {
            name: "a number written out",
            source: "module a\n\nfn answer() -> Int {\n    if to_string(0) == \"0\" && to_string(42) == \"42\" && to_string(0 - 7) == \"-7\" {\n        1\n    } else {\n        0\n    }\n}\n\ntest \"a sign and a zero are both digits somebody has to write\" {\n    assert answer() == 1\n}\n",
            call: "answer",
            expect: 1,
        },
        Agreed {
            name: "the smallest number written out",
            source: "module a\n\nfn answer() -> Int { length(to_string(Int.min)) }\n\ntest \"the number with no positive counterpart\" {\n    assert to_string(Int.min) == \"-9223372036854775808\"\n    assert Int.min == 0 - 9223372036854775807 - 1\n    assert answer() == 20\n}\n",
            call: "answer",
            expect: 20,
        },
        // The smallest `Int` written as digits. The minus and the digit run
        // are one literal rather than a negation, so both engines have to
        // read the pair the same way and neither gets to negate a number
        // that does not exist.
        Agreed {
            name: "the smallest number written as digits",
            source: "module a\n\nfn floor() -> Int { -9223372036854775808 }\n\nfn answer() -> Int {\n    if floor() == Int.min && floor() + Int.max == 0 - 1 && to_string(floor()) == \"-9223372036854775808\" {\n        1\n    } else {\n        0\n    }\n}\n\ntest \"the digits one past the largest are a literal with a minus in front\" {\n    assert answer() == 1\n}\n",
            call: "answer",
            expect: 1,
        },
        // The two ends, as numbers rather than as the digits a program used
        // to have to carry. Both engines fold them the same way or the sum
        // below comes out wrong.
        Agreed {
            name: "the limits of the type",
            source: "module a\n\nfn same(got: Int, want: Int) -> Int {\n    if got == want {\n        1\n    } else {\n        0\n    }\n}\n\nfn answer() -> Int {\n    same(Int.max, 9223372036854775807) +\n        same(Int.min, 0 - 9223372036854775807 - 1) +\n        same(Int.max - Int.max, 0) +\n        same(Int.min + Int.max, 0 - 1) +\n        same(Int.max / 2 + 1, 4611686018427387904)\n}\n\ntest \"the range is what the type says it is\" {\n    assert answer() == 5\n}\n",
            call: "answer",
            expect: 5,
        },
        // Negating the smallest has no answer, and stopping is the answer
        // both engines give. Wrapping to itself is what a language that lets
        // this through would do.
        Agreed {
            name: "negating the number with no positive counterpart",
            source: "module a\n\nfn flip(n: Int) -> Int { 0 - n }\n\nfn answer() -> Int { flip(0 - 5) }\n\ntest \"there is nothing to negate it to\" {\n    assert answer() == 5\n    assert flip(Int.max) == Int.min + 1\n}\n",
            call: "answer",
            expect: 5,
        },
        Agreed {
            name: "the same value a number of times",
            source: "module a\n\nfn answer() -> Int {\n    length(repeat(\"ab\", 3)) + length(repeat(\"ab\", 0)) + length(repeat(\"ab\", 0 - 4))\n}\n\ntest \"a count that went negative is no padding rather than a refusal\" {\n    assert answer() == 3\n}\n",
            call: "answer",
            expect: 3,
        },
        Agreed {
            name: "one more on the end",
            source: "module a\n\nfn answer() -> Int {\n    let grown = push(push([], 4), 5)\n    length(grown)\n}\n\ntest \"pushing onto nothing gives one\" {\n    assert answer() == 2\n}\n",
            call: "answer",
            expect: 2,
        },
        Agreed {
            name: "what push put there is what comes back",
            source: "module a\n\nfn answer() -> Int {\n    let grown = push(push([1], 2), 3)\n    match at(grown, 2) {\n        ok(n) => n,\n        err(why) => 0 - 1,\n    }\n}\n\ntest \"the list that went in is still in front\" {\n    assert answer() == 3\n}\n",
            call: "answer",
            expect: 3,
        },
        // An index nobody promised is there, and the sentence both engines
        // answer with. Two engines writing two different strings here is a
        // difference a program can read.
        Agreed {
            name: "an index that is not there",
            source: "module a\n\nfn answer() -> Int {\n    match at([1, 2], 5) {\n        ok(n) => 0,\n        err(why) => length(why),\n    }\n}\n\ntest \"the message names the index and the length\" {\n    let said = match at([1, 2], 5) {\n        ok(n) => \"\",\n        err(why) => why,\n    }\n    assert said == \"index 5 is outside a list of 2\"\n    assert answer() == 30\n}\n",
            call: "answer",
            expect: 30,
        },
        Agreed {
            name: "an index below the start",
            source: "module a\n\nfn answer() -> Int {\n    match at([1, 2], 0 - 1) {\n        ok(n) => 0,\n        err(why) => length(why),\n    }\n}\n\ntest \"a negative index is outside too\" {\n    let said = match at([1, 2], 0 - 1) {\n        ok(n) => \"\",\n        err(why) => why,\n    }\n    assert said == \"index -1 is outside a list of 2\"\n    assert answer() == 31\n}\n",
            call: "answer",
            expect: 31,
        },
        // A list of booleans is narrower on the stack than in memory, so
        // something has to widen it going in and narrow it coming out.
        Agreed {
            name: "a list of booleans keeps its width",
            source: "module a\n\nfn count(flag: Bool) -> Int {\n    if flag {\n        1\n    } else {\n        0\n    }\n}\n\nfn answer() -> Int {\n    let flags = push([true, false], true)\n    match at(flags, 2) {\n        ok(flag) => count(flag),\n        err(why) => 0 - 1,\n    }\n}\n\ntest \"a boolean survives a list\" {\n    assert answer() == 1\n}\n",
            call: "answer",
            expect: 1,
        },
        // Text taken apart and put back together, which is most of what a
        // program that reads anything does.
        //
        // What `answer` returns is the only thing the compiled side is asked
        // for, so an assertion that sits in the `test` block alone is checked
        // against the interpreter and nothing else. Each of these folds the
        // comparison into the answer instead, and counts how many held.
        Agreed {
            name: "text taken apart and put back together",
            source: "module a\n\nfn same(got: String, want: String) -> Int {\n    if got == want {\n        1\n    } else {\n        0\n    }\n}\n\nfn answer() -> Int {\n    same(join(split(\"a,b,c\", \",\"), \"-\"), \"a-b-c\") +\n        same(join(split(\",a,\", \",\"), \"-\"), \"-a-\") +\n        same(join(split(\"añb\", \"\"), \"-\"), \"a-ñ-b\") +\n        same(join(split(\"a--b--c\", \"--\"), \"|\"), \"a|b|c\") +\n        same(join(split(\"abc\", \",\"), \",\"), \"abc\") +\n        same(join(split(\"\", \",\"), \",\"), \"\")\n}\n\ntest \"a separator at an edge leaves an empty piece\" {\n    assert answer() == 6\n}\n",
            call: "answer",
            expect: 6,
        },
        // How many pieces each of those came apart into, which `join` puts
        // back together whether it is right or not.
        Agreed {
            name: "how many pieces text comes apart into",
            source: "module a\n\nfn answer() -> Int {\n    length(split(\"a,b,c\", \",\")) +\n        length(split(\",a,\", \",\")) +\n        length(split(\"añb\", \"\")) +\n        length(split(\"a--b--c\", \"--\")) +\n        length(split(\"abc\", \",\")) +\n        length(split(\"\", \",\"))\n}\n\ntest \"an empty separator gives characters, not bytes\" {\n    assert length(split(\"añb\", \"\")) == 3\n    assert answer() == 14\n}\n",
            call: "answer",
            expect: 14,
        },
        Agreed {
            name: "the ends taken off",
            source: "module a\n\nfn same(got: String, want: String) -> Int {\n    if got == want {\n        1\n    } else {\n        0\n    }\n}\n\nfn answer() -> Int {\n    same(trim(\"  hi \\t\\n\"), \"hi\") +\n        same(trim(\"   \"), \"\") +\n        same(trim(\"hi\"), \"hi\") +\n        same(trim(\"\"), \"\") +\n        same(trim(\" a b \"), \"a b\") +\n        same(trim(\"\\r\\nx\\r\\n\"), \"x\")\n}\n\ntest \"four characters and not the Unicode table\" {\n    assert answer() == 6\n}\n",
            call: "answer",
            expect: 6,
        },
        // The bytes either side of the two ranges, because a shift applied
        // one place too far is the way this gets written wrong.
        Agreed {
            name: "the twenty-six letters and nothing else",
            source: "module a\n\nfn same(got: String, want: String) -> Int {\n    if got == want {\n        1\n    } else {\n        0\n    }\n}\n\nfn answer() -> Int {\n    same(upper(\"añb1\"), \"AñB1\") +\n        same(lower(\"AñB1\"), \"añb1\") +\n        same(upper(\"az\"), \"AZ\") +\n        same(lower(\"AZ\"), \"az\") +\n        same(upper(\"`{\"), \"`{\") +\n        same(lower(\"@[\"), \"@[\")\n}\n\ntest \"text in a script with no case survives\" {\n    assert answer() == 6\n}\n",
            call: "answer",
            expect: 6,
        },
        Agreed {
            name: "a number written out",
            source: "module a\n\nfn same(got: String, want: String) -> Int {\n    if got == want {\n        1\n    } else {\n        0\n    }\n}\n\nfn answer() -> Int {\n    same(to_string(0), \"0\") +\n        same(to_string(7), \"7\") +\n        same(to_string(0 - 7), \"-7\") +\n        same(to_string(9223372036854775807), \"9223372036854775807\") +\n        same(to_string(0 - 9223372036854775807 - 1), \"-9223372036854775808\")\n}\n\ntest \"the smallest number has no positive to negate\" {\n    assert answer() == 5\n}\n",
            call: "answer",
            expect: 5,
        },
        Agreed {
            name: "text that is not a number",
            source: "module a\n\nfn said(text: String) -> String {\n    match to_int(text) {\n        ok(n) => \"\",\n        err(why) => why,\n    }\n}\n\nfn same(got: String, want: String) -> Int {\n    if got == want {\n        1\n    } else {\n        0\n    }\n}\n\nfn answer() -> Int {\n    same(said(\"4x\"), \"`4x` is not a number\") +\n        same(said(\"\"), \"`` is not a number\") +\n        same(said(\" 1\"), \"` 1` is not a number\") +\n        same(said(\"42\"), \"\")\n}\n\ntest \"the message quotes what it was given\" {\n    assert answer() == 4\n}\n",
            call: "answer",
            expect: 4,
        },
        Agreed {
            name: "the boundaries a number can be read at",
            source: "module a\n\nfn read(text: String) -> Int {\n    match to_int(text) {\n        ok(n) => n,\n        err(why) => 0,\n    }\n}\n\nfn failed(text: String) -> Int {\n    match to_int(text) {\n        ok(n) => 0,\n        err(why) => 1,\n    }\n}\n\nfn is(got: Int, want: Int) -> Int {\n    if got == want {\n        1\n    } else {\n        0\n    }\n}\n\nfn answer() -> Int {\n    failed(\"\") + failed(\"-\") + failed(\" 1\") + failed(\"9223372036854775808\") +\n        is(read(\"-9223372036854775808\"), 0 - 9223372036854775807 - 1) +\n        is(read(\"9223372036854775807\"), 9223372036854775807) +\n        is(read(\"+7\"), 7) +\n        is(read(\"-0\"), 0)\n}\n\ntest \"the edges, from both sides\" {\n    assert answer() == 8\n}\n",
            call: "answer",
            expect: 8,
        },
        // `?`, which is a `match` on a `Result` that nobody wrote. The
        // failure case ends the function, so what these count is how far the
        // body got.
        Agreed {
            name: "an error that ends the function it was met in",
            source: "module a\n\nfn half(n: Int) -> Result<Int, String> {\n    if n == 0 {\n        err(\"zero\")\n    } else {\n        ok(n)\n    }\n}\n\nfn twice(n: Int) -> Result<Int, String> {\n    let one = half(n)?\n    let two = half(one)?\n    ok(one + two)\n}\n\nfn outcome(n: Int) -> Int {\n    match twice(n) {\n        ok(m) => m,\n        err(why) => 0 - length(why),\n    }\n}\n\nfn answer() -> Int { outcome(3) + outcome(0) + outcome(5) }\n\ntest \"the second half never runs when the first failed\" {\n    assert outcome(3) == 6\n    assert outcome(0) == 0 - 4\n    assert answer() == 12\n}\n",
            call: "answer",
            expect: 12,
        },
        // In the middle of an expression rather than at the head of a `let`,
        // which is where it is easiest to lower the wrong part.
        Agreed {
            name: "an error met inside an argument",
            source: "module a\n\nfn word(n: Int) -> Result<String, String> {\n    if n == 1 {\n        ok(\"one\")\n    } else {\n        err(\"not one\")\n    }\n}\n\nfn shout(n: Int) -> Result<String, String> {\n    ok(upper(word(n)?))\n}\n\nfn size(n: Int) -> Int {\n    match shout(n) {\n        ok(text) => length(text),\n        err(why) => 0 - length(why),\n    }\n}\n\nfn answer() -> Int { size(1) + size(2) }\n\ntest \"the message comes out as it went in\" {\n    assert size(1) == 3\n    assert size(2) == 0 - 7\n    assert answer() == 0 - 4\n}\n",
            call: "answer",
            expect: -4,
        },
        // The failure the prelude builds, carried out of a function that only
        // passes it along.
        Agreed {
            name: "an error the prelude wrote",
            source: "module a\n\nfn pick(xs: List<Int>, i: Int) -> Result<Int, String> {\n    ok(at(xs, i)?)\n}\n\nfn got(i: Int) -> Int {\n    match pick([4, 5, 6], i) {\n        ok(n) => n,\n        err(why) => 0 - length(why),\n    }\n}\n\nfn answer() -> Int { got(0) + got(2) + got(9) }\n\ntest \"an index nobody has says which one and how many there were\" {\n    assert got(0) == 4\n    assert got(9) == 0 - 30\n    assert answer() == 0 - 20\n}\n",
            call: "answer",
            expect: -20,
        },
        // A declared function written where a value belongs. A call through
        // a value passes an environment and a call by name does not, so the
        // two cannot be the same function however empty the environment is.
        Agreed {
            name: "a function passed by name",
            source: "module a\n\nfn twice(n: Int) -> Int { n + n }\n\nfn less(n: Int) -> Int { n - 1 }\n\nfn apply(step: Fn(Int) -> Int, n: Int) -> Int { step(n) }\n\nfn answer() -> Int {\n    apply(twice, 5) + apply(less, 5) + apply(twice, apply(less, 3))\n}\n\ntest \"the same name twice costs one wrapper\" {\n    assert apply(twice, 5) == 10\n    assert apply(less, 5) == 4\n    assert answer() == 18\n}\n",
            call: "answer",
            expect: 18,
        },
        // A postcondition that holds is checked on the way out by both
        // engines, and the answer is the function's value.
        Agreed {
            name: "a postcondition that holds",
            source: "module a\n\nfn doubled(n: Int) -> Int\n  ensures\n    ok => result == n + n,\n{\n    n + n\n}\n\nfn answer() -> Int { doubled(21) }\n\ntest \"a postcondition holds\" {\n    assert answer() == 42\n}\n",
            call: "answer",
            expect: 42,
        },
        // A contract belongs to the function, not to the way it was called,
        // so a name handed over as a value keeps the clause it was declared
        // with.
        Agreed {
            name: "a function passed by name keeps its contract",
            source: "module a\n\nfn halve(n: Int) -> Int\n  where\n    n >= 0,\n{\n    n / 2\n}\n\nfn apply(step: Fn(Int) -> Int, n: Int) -> Int { step(n) }\n\nfn answer() -> Int { apply(halve, 8) }\n\ntest \"the clause travels with the name\" {\n    assert refuses apply(halve, 0 - 2)\n    assert answer() == 4\n}\n",
            call: "answer",
            expect: 4,
        },
        // A closure written where the value belongs, alongside a name, since
        // the two have to be the same kind of thing to a caller.
        Agreed {
            name: "a closure and a name in the same place",
            source: "module a\n\nfn twice(n: Int) -> Int { n + n }\n\nfn apply(step: Fn(Int) -> Int, n: Int) -> Int { step(n) }\n\nfn adder(by: Int) -> Fn(Int) -> Int {\n    |x: Int| x + by\n}\n\nfn answer() -> Int {\n    apply(twice, 3) + apply(adder(10), 3) + apply(|x: Int| x * 3, 3)\n}\n\ntest \"a closure that left the function that wrote it\" {\n    assert apply(adder(10), 3) == 13\n    assert answer() == 28\n}\n",
            call: "answer",
            expect: 28,
        },
        // An `if` and a `match` where the type is expected rather than
        // worked out. The checker knows what these come to and used to not
        // write it down, so the backend had nothing to lower them with.
        Agreed {
            name: "an if the type is expected of",
            source: "module a\n\nchoice Month {\n    Feb,\n    Apr,\n    Other,\n}\n\nfn days(month: Month, leap: Bool) -> Int {\n    match month {\n        Feb => if leap {\n            29\n        } else {\n            28\n        },\n        Apr => 30,\n        Other => 31,\n    }\n}\n\nfn answer() -> Int {\n    days(Feb, true) + days(Feb, false) + days(Apr, false) + days(Other, false)\n}\n\ntest \"an if is the value of an arm\" {\n    assert days(Feb, true) == 29\n    assert answer() == 118\n}\n",
            call: "answer",
            expect: 118,
        },
        Agreed {
            name: "a match the type is expected of",
            source: "module a\n\nfn first(xs: List<Int>, fallback: Int) -> Int {\n    if length(xs) == 0 {\n        fallback\n    } else {\n        match at(xs, 0) {\n            ok(n) => n,\n            err(why) => fallback,\n        }\n    }\n}\n\nfn answer() -> Int { first([7, 8], 1) + first([], 1) }\n\ntest \"a match is the value of a branch\" {\n    assert first([7, 8], 1) == 7\n    assert first([], 1) == 1\n    assert answer() == 8\n}\n",
            call: "answer",
            expect: 8,
        },
        // The same, one level further in: an `if` that is the value of an
        // arm of a `match` that is itself the value of a branch.
        Agreed {
            name: "an if inside a match inside an if",
            source: "module a\n\nfn size(text: String, wide: Bool) -> Int {\n    if length(text) == 0 {\n        0\n    } else {\n        match to_int(text) {\n            ok(n) => if wide {\n                n + n\n            } else {\n                n\n            },\n            err(why) => length(why),\n        }\n    }\n}\n\nfn answer() -> Int { size(\"21\", true) + size(\"\", false) + size(\"3\", false) }\n\ntest \"the type is expected all the way down\" {\n    assert size(\"21\", true) == 42\n    assert answer() == 45\n}\n",
            call: "answer",
            expect: 45,
        },
        // A walk whose accumulator only the context says the type of. `None`
        // says nothing about what an `Option` holds, and the walk reads the
        // accumulator in its `while` before the body has settled anything.
        Agreed {
            name: "a walk that carries what the return type says",
            source: "module a\n\nchoice Found {\n    Nothing,\n    At { index: Int },\n}\n\nfn is_nothing(found: Found) -> Bool {\n    match found {\n        Nothing => true,\n        At { index } => false,\n    }\n}\n\nfn first_over(xs: List<Int>, bar: Int) -> Found {\n    for x at i in xs with seen = Nothing while is_nothing(seen) {\n        if x > bar {\n            At { index: i }\n        } else {\n            seen\n        }\n    }\n}\n\nfn where_at(xs: List<Int>, bar: Int) -> Int {\n    match first_over(xs, bar) {\n        Nothing => 0 - 1,\n        At { index } => index,\n    }\n}\n\nfn answer() -> Int {\n    where_at([1, 5, 9], 4) + where_at([1, 2], 4) + where_at([7], 4)\n}\n\ntest \"the accumulator is what the walk has to produce\" {\n    assert where_at([1, 5, 9], 4) == 1\n    assert where_at([1, 2], 4) == 0 - 1\n    assert answer() == 0\n}\n",
            call: "answer",
            expect: 0,
        },
        // A type parameter that only appears inside a type somebody
        // declared. `Holder<Int>` and `Holder<String>` are two layouts here
        // and neither says what it holds, so what `T` stands for cannot be
        // read off the value and comes from the checker instead.
        Agreed {
            name: "a type parameter read out of a declared type",
            source: "module a\n\nchoice Holder<T> {\n    Empty,\n    Full { item: T },\n}\n\nfn filled<T>(holder: Holder<T>) -> Bool {\n    match holder {\n        Empty => false,\n        Full { item } => true,\n    }\n}\n\nfn count(one: Holder<Int>, other: Holder<String>) -> Int {\n    let a = if filled(one) {\n        1\n    } else {\n        0\n    }\n    let b = if filled(other) {\n        10\n    } else {\n        0\n    }\n    a + b\n}\n\nfn answer() -> Int {\n    count(Full { item: 1 }, Full { item: \"x\" }) + count(Empty, Full { item: \"x\" })\n}\n\ntest \"one function, two sets of arguments\" {\n    assert count(Empty, Empty) == 0\n    assert answer() == 21\n}\n",
            call: "answer",
            expect: 21,
        },
        // A type parameter that appears only inside an alias. `Pairs<K, V>`
        // says nothing on its own: what `V` stands for is inside what the
        // alias is written over, under whatever the alias called it.
        Agreed {
            name: "a type parameter behind an alias",
            source: "module a\n\nrecord Pair<K, V> {\n    key: K,\n    value: V,\n}\n\ntype Pairs<K, V> = List<Pair<K, V>>\n\nfn value_of<K, V>(pairs: Pairs<K, V>, fallback: V) -> V {\n    for one in pairs with found = fallback {\n        one.value\n    }\n}\n\nfn answer() -> Int {\n    let numbers = [Pair { key: \"a\", value: 1 }, Pair { key: \"b\", value: 2 }]\n    let words = [Pair { key: 1, value: \"xyz\" }]\n    value_of(numbers, 0) + length(value_of(words, \"\"))\n}\n\ntest \"one alias, two sets of arguments\" {\n    assert value_of([], 7) == 7\n    assert answer() == 5\n}\n",
            call: "answer",
            expect: 5,
        },
        // A type parameter that appears only inside a `Result`, which is the
        // one shape nobody declares and the argument cannot answer for.
        Agreed {
            name: "a type parameter inside a Result",
            source: "module a\n\nfn width<T>(outcome: Result<T, String>) -> Int {\n    match outcome {\n        ok(value) => 1,\n        err(why) => length(why),\n    }\n}\n\nfn number(n: Int) -> Result<Int, String> {\n    if n > 0 {\n        ok(n)\n    } else {\n        err(\"small\")\n    }\n}\n\nfn word(n: Int) -> Result<String, String> {\n    if n > 0 {\n        ok(\"one\")\n    } else {\n        err(\"tiny\")\n    }\n}\n\nfn answer() -> Int {\n    width(number(1)) + width(number(0)) + width(word(1)) + width(word(0))\n}\n\ntest \"one function over two payloads\" {\n    assert width(number(0)) == 5\n    assert answer() == 11\n}\n",
            call: "answer",
            expect: 11,
        },
        // A pattern that reaches through what a variant holds. The failure
        // carries a record or a variant, and the arm names a field of it,
        // either under its own name or under one the arm chose.
        Agreed {
            name: "a pattern that reaches one level in",
            source: "module a\n\nrecord OverLimit {\n    limit: Int,\n}\n\nchoice Trouble {\n    TooBig { size: Int },\n}\n\nfn bump(n: Int, limit: Int) -> Result<Int, OverLimit> {\n    if n > limit {\n        err(OverLimit { limit: limit })\n    } else {\n        ok(n)\n    }\n}\n\nfn reached(n: Int, limit: Int) -> Int {\n    match bump(n, limit) {\n        ok(count) => count,\n        err(OverLimit { limit: hit }) => 0 - hit,\n    }\n}\n\nfn shorthand(n: Int, top: Int) -> Int {\n    match bump(n, top) {\n        ok(count) => count,\n        err(OverLimit { limit }) => limit + 1000,\n    }\n}\n\nfn trouble(n: Int) -> Result<Int, Trouble> {\n    if n > 5 {\n        err(TooBig { size: n })\n    } else {\n        ok(n)\n    }\n}\n\nfn size_of(n: Int) -> Int {\n    match trouble(n) {\n        ok(m) => m,\n        err(TooBig { size }) => size + 100,\n    }\n}\n\nfn answer() -> Int {\n    reached(1, 5) + reached(9, 5) + shorthand(9, 5) + size_of(9) + size_of(1)\n}\n\ntest \"the name inside the failure is the one that was written\" {\n    assert reached(9, 5) == 0 - 5\n    assert shorthand(9, 5) == 1005\n    assert size_of(9) == 109\n    assert answer() == 1111\n}\n",
            call: "answer",
            expect: 1111,
        },
        // Equality is structural, and two addresses being equal is not two
        // values being equal. Every shape that lives in memory: a record, a
        // choice with fields, a list, and a record holding both.
        Agreed {
            name: "two values that live in memory",
            source: "module a\n\nrecord Money {\n    units: Int,\n    currency: String,\n}\n\nrecord Account {\n    owner: String,\n    held: Money,\n    seen: List<Int>,\n}\n\nchoice Side {\n    Left { at: Int },\n    Right { at: Int },\n}\n\nfn score(held: Bool) -> Int {\n    if held {\n        1\n    } else {\n        0\n    }\n}\n\nfn pounds(n: Int) -> Money { Money { units: n, currency: \"gbp\" } }\n\nfn account(owner: String, n: Int, seen: List<Int>) -> Account {\n    Account { owner: owner, held: pounds(n), seen: seen }\n}\n\nfn purses(n: Int) -> List<Money> { [pounds(n), pounds(n + 1)] }\n\nfn answer() -> Int {\n    score(pounds(5) == pounds(5)) +\n        score(pounds(5) == pounds(6)) +\n        score(pounds(5) == Money { units: 5, currency: \"usd\" }) +\n        score(account(\"x\", 5, [1]) == account(\"x\", 5, [1])) +\n        score(account(\"x\", 5, [1]) == account(\"y\", 5, [1])) +\n        score(account(\"x\", 5, [1]) == account(\"x\", 6, [1])) +\n        score(account(\"x\", 5, [1]) == account(\"x\", 5, [2])) +\n        score(account(\"x\", 5, [1]) == account(\"x\", 5, [])) +\n        score([1, 2] == [1, 2]) +\n        score([1, 2] == [1, 3]) +\n        score([1, 2] == [1]) +\n        score([\"a\"] == [\"a\"]) +\n        score([\"a\"] == [\"b\"]) +\n        score(purses(1) == purses(1)) +\n        score(purses(1) == purses(2)) +\n        score([[1, 2]] == [[1, 2]]) +\n        score([[1, 2]] == [[1, 3]]) +\n        score(Left { at: 1 } == Left { at: 1 }) +\n        score(Left { at: 1 } == Right { at: 1 }) +\n        score(Left { at: 1 } == Left { at: 2 }) +\n        score(pounds(5) != pounds(6))\n}\n\ntest \"what a value holds is what it is\" {\n    assert pounds(5) == pounds(5)\n    assert purses(1) == purses(1)\n    assert answer() == 8\n}\n",
            call: "answer",
            expect: 8,
        },
        // A handler whose first operation lifts a function of its own. Every
        // operation is placed before any body is lowered, because a body may
        // add functions after itself and the operation after it has already
        // been told where it is.
        Agreed {
            name: "a handler whose first operation lifts something",
            source: "module a\n\neffect Queue {\n    fn take() -> ()\n    fn more() -> Bool\n}\n\nfn tail<T>(xs: List<T>) -> List<T> {\n    for x at i in xs with out = [] {\n        if i > 0 {\n            push(out, x)\n        } else {\n            out\n        }\n    }\n}\n\nhandler Holder implements Queue {\n    state held: List<Int>\n\n    fn take() -> () {\n        held = tail(held)\n    }\n\n    fn more() -> Bool {\n        length(held) > 0\n    }\n}\n\nfn drain() -> Int\n  uses\n    Queue.more,\n    Queue.take,\n    Diverge,\n{\n    if Queue.more() {\n        Queue.take()\n        drain() + 1\n    } else {\n        0\n    }\n}\n\nfn answer() -> Int\n  uses\n    Diverge,\n{\n    with Holder { held: [1, 2, 3] } {\n        drain()\n    }\n}\n\ntest \"the queue drains and the walk ends\" {\n    assert answer() == 3\n}\n",
            call: "answer",
            expect: 3,
        },
        // An effect that takes a row variable, and a handler holding a queue
        // of values typed by it. The tasks are named functions, which arrive
        // as wrapper closures, and the handler calls them out of its own
        // state.
        Agreed {
            name: "a handler that holds a queue of tasks",
            source: "module a\n\neffect Task<uses r> {\n    fn fork(step: Fn() uses r -> ()) -> ()\n    fn run() -> ()\n}\n\neffect Tally {\n    fn add(n: Int) -> ()\n    fn total() -> Int\n}\n\nhandler Summer implements Tally {\n    state sum: Int\n\n    fn add(n) -> () {\n        sum = sum + n\n    }\n\n    fn total() -> Int { sum }\n}\n\nhandler Queued implements Task {\n    state queue: List<Fn() uses r -> ()>\n\n    fn fork(step) -> () {\n        queue = push(queue, step)\n    }\n\n    fn run() -> ()\n      uses\n        r,\n    {\n        for held in queue with done = () {\n            held()\n        }\n    }\n}\n\nfn one() -> ()\n  uses\n    Tally.add,\n{\n    Tally.add(1)\n}\n\nfn ten() -> ()\n  uses\n    Tally.add,\n{\n    Tally.add(10)\n}\n\nfn queued() -> Int\n  uses\n    Tally.add,\n    Tally.total,\n{\n    with Queued { queue: [] } {\n        Task.fork(one)\n        Task.fork(ten)\n        Task.run()\n    }\n    Tally.total()\n}\n\nfn answer() -> Int {\n    with Summer { sum: 0 } {\n        queued()\n    }\n}\n\ntest \"the whole queue ran\" {\n    assert answer() == 11\n}\n",
            call: "answer",
            expect: 11,
        },
        // The same, with a closure task that forks another closure while the
        // handler is running. A closure whose body lifts anything used to
        // come out pointing at whatever the body lifted first, and naming a
        // function as a value is one of the things that lifts.
        Agreed {
            name: "a closure task that forks another closure",
            source: "module a\n\neffect Task<uses r> {\n    fn fork(step: Fn() uses r -> ()) -> ()\n    fn run() -> ()\n}\n\neffect Tally {\n    fn add(n: Int) -> ()\n    fn total() -> Int\n}\n\nhandler Summer implements Tally {\n    state sum: Int\n\n    fn add(n) -> () {\n        sum = sum + n\n    }\n\n    fn total() -> Int { sum }\n}\n\nhandler Queued implements Task {\n    state queue: List<Fn() uses r -> ()>\n\n    fn fork(step) -> () {\n        queue = push(queue, step)\n    }\n\n    fn run() -> ()\n      uses\n        r,\n    {\n        for held in queue with done = () {\n            held()\n        }\n    }\n}\n\nfn hundred() -> ()\n  uses\n    Tally.add,\n{\n    Tally.add(100)\n}\n\nfn queued() -> Int\n  uses\n    Tally.add,\n    Tally.total,\n{\n    with Queued { queue: [] } {\n        Task.fork(|| {\n            Tally.add(1)\n            Task.fork(hundred)\n        })\n        Task.fork(|| Tally.add(10))\n        Task.run()\n    }\n    Tally.total()\n}\n\nfn answer() -> Int {\n    with Summer { sum: 0 } {\n        queued()\n    }\n}\n\ntest \"a closure that lifts something still points at itself\" {\n    assert answer() == 11\n}\n",
            call: "answer",
            expect: 11,
        },
        Agreed {
            name: "a closure that installs a handler over a captured local",
            source: "module a\n\neffect Ask {\n    fn get() -> Int\n}\n\nhandler Fixed implements Ask {\n    state n: Int\n\n    fn get() -> Int { n }\n}\n\nfn answer() -> Int {\n    let k = 7\n    let step = || with Fixed { n: k } { Ask.get() }\n    step()\n}\n\ntest \"a closure captures through a with block\" {\n    assert answer() == 7\n}\n",
            call: "answer",
            expect: 7,
        },
        Agreed {
            name: "a match on a choice",
            source: "module a\n\nchoice Tone {\n    Plain,\n    Loud,\n}\n\nfn weight(tone: Tone) -> Int {\n    match tone {\n        Plain => 1,\n        Loud => 10,\n    }\n}\n\nfn answer() -> Int { weight(Loud) }\n\ntest \"each variant answers for itself\" {\n    assert weight(Plain) == 1\n    assert answer() == 10\n}\n",
            call: "answer",
            expect: 10,
        },
        // A variant with fields, bound by the arm that names it.
        Agreed {
            name: "a match that binds a field",
            source: "module a\n\nchoice Shape {\n    Dot,\n    Box { side: Int },\n}\n\nfn area(shape: Shape) -> Int {\n    match shape {\n        Dot => 0,\n        Box { side } => side * side,\n    }\n}\n\nfn answer() -> Int { area(Box { side: 7 }) }\n\ntest \"an arm reads the field it binds\" {\n    assert area(Dot) == 0\n    assert answer() == 49\n}\n",
            call: "answer",
            expect: 49,
        },
        // Alternatives bind nothing, which is what makes them cheap.
        Agreed {
            name: "a match arm naming several variants",
            source: "module a\n\nchoice Step {\n    Up,\n    Down,\n    Stay,\n}\n\nfn moves(step: Step) -> Int {\n    match step {\n        Up | Down => 1,\n        Stay => 0,\n    }\n}\n\nfn answer() -> Int { moves(Up) + moves(Down) + moves(Stay) }\n\ntest \"two variants share one arm\" {\n    assert answer() == 2\n}\n",
            call: "answer",
            expect: 2,
        },
        Agreed {
            name: "a return inside a match arm",
            source: "module a\n\nchoice Step {\n    Keep,\n    Stop,\n}\n\nfn score(step: Step) -> Int {\n    match step {\n        Stop => {\n            return 9\n            0\n        },\n        Keep => 1,\n    }\n}\n\nfn answer() -> Int { score(Stop) + score(Keep) }\n\ntest \"a match arm can return from the function\" {\n    assert answer() == 10\n}\n",
            call: "answer",
            expect: 10,
        },
        Agreed {
            name: "a walk that adds up",
            source: "module a\n\nfn answer() -> Int {\n    for n in [1, 2, 3, 4] with sum = 0 {\n        sum + n\n    }\n}\n\ntest \"a fold reaches the end\" {\n    assert answer() == 10\n}\n",
            call: "answer",
            expect: 10,
        },
        Agreed {
            name: "a return inside a walk",
            source: "module a\n\nfn answer() -> Int {\n    for n in [1, 2, 3, 4] with sum = 0 {\n        if n == 3 {\n            return sum\n        }\n        sum + n\n    }\n}\n\ntest \"a walk can return from its enclosing function\" {\n    assert answer() == 3\n}\n",
            call: "answer",
            expect: 3,
        },
        Agreed {
            name: "a walk over nothing",
            source: "module a\n\nfn answer() -> Int {\n    for n in [] with sum = 7 {\n        sum + n\n    }\n}\n\ntest \"an empty walk answers with what it started from\" {\n    assert answer() == 7\n}\n",
            call: "answer",
            expect: 7,
        },
        Agreed {
            name: "a walk that says where it is",
            source: "module a\n\nfn answer() -> Int {\n    for n at i in [10, 20, 30] with sum = 0 {\n        sum + i\n    }\n}\n\ntest \"the index counts from zero\" {\n    assert answer() == 3\n}\n",
            call: "answer",
            expect: 3,
        },
        // `while` is read before each turn with the accumulator in scope, so
        // this stops after the third element rather than walking all six.
        Agreed {
            name: "a walk that stops early",
            source: "module a\n\nfn answer() -> Int {\n    for n in [1, 2, 3, 4, 5, 6] with sum = 0 while sum < 6 {\n        sum + n\n    }\n}\n\ntest \"a walk can stop before the end\" {\n    assert answer() == 6\n}\n",
            call: "answer",
            expect: 6,
        },
        Agreed {
            name: "a walk over a list of records",
            source: "module a\n\nrecord Item {\n    weight: Int,\n}\n\nfn answer() -> Int {\n    for item in [Item { weight: 3 }, Item { weight: 4 }] with sum = 0 {\n        sum + item.weight\n    }\n}\n\ntest \"a walk reads a field of each element\" {\n    assert answer() == 7\n}\n",
            call: "answer",
            expect: 7,
        },
        // A walk whose accumulator is only ever pushed onto builds one list
        // rather than one a turn, and this is the shape next door to it: the
        // turn pushes twice, once away from the value it hands back. Read as
        // the fast shape it grows by two a turn into room reserved for one,
        // so it wrote past the end and answered with a list of the wrong
        // length. See `crates/deed-mir/tests/shape.rs`.
        Agreed {
            name: "a walk that pushes away from the value of a turn",
            source: "module a\n\nfn answer() -> Int {\n    let built = for n at i in [1, 2, 3, 4, 5, 6, 7, 8] with out = [] {\n        let ahead = push(out, i)\n        let _ = length(ahead)\n        push(out, i)\n    }\n    length(built)\n}\n\ntest \"a push away from the tail is a push of its own\" {\n    assert answer() == 8\n}\n",
            call: "answer",
            expect: 8,
        },
        // The accumulator that is a record of lists, which is `partition`.
        // Each field only ever pushed onto is one block for the whole walk,
        // and the record around them is still built a turn, so what comes
        // back has to be what a record built a turn would have held.
        Agreed {
            name: "a walk that pushes into a record",
            source: "module a\n\nrecord Parts {\n    kept: List<Int>,\n    rest: List<Int>,\n}\n\nfn total(xs: List<Int>) -> Int {\n    for n in xs with sum = 0 {\n        sum + n\n    }\n}\n\nfn answer() -> Int {\n    let split = for n in [1, 2, 3, 4, 5] with parts = Parts { kept: [], rest: [] } {\n        if n > 3 {\n            Parts { kept: push(parts.kept, n), rest: parts.rest }\n        } else {\n            Parts { kept: parts.kept, rest: push(parts.rest, n) }\n        }\n    }\n    total(split.kept) * 100 + total(split.rest)\n}\n\ntest \"both sides of a walk keep what they were given\" {\n    assert answer() == 906\n}\n",
            call: "answer",
            expect: 906,
        },
        // A field of the record read somewhere other than the two places the
        // rule is about, so that field is built a turn as it always was and
        // the other one is not. Both halves of one walk, which is the pair
        // that says the rule is per field rather than per accumulator. What
        // is read back is what is in the lists rather than how long they are:
        // a block appended to where no room was reserved answers about its
        // length and lies about its contents.
        Agreed {
            name: "a walk that reads one field of the record it carries",
            source: "module a\n\nrecord Parts {\n    kept: List<Int>,\n    rest: List<Int>,\n}\n\nfn total(xs: List<Int>) -> Int {\n    for n in xs with sum = 0 {\n        sum + n\n    }\n}\n\nfn answer() -> Int {\n    let split = for n in [1, 2, 3, 4, 5] with parts = Parts { kept: [], rest: [] } {\n        let so_far = total(parts.rest)\n        Parts { kept: push(parts.kept, so_far), rest: push(parts.rest, n) }\n    }\n    total(split.kept) * 100 + total(split.rest)\n}\n\ntest \"a field read along the way still holds what was put in it\" {\n    assert answer() == 2015\n}\n",
            call: "answer",
            expect: 2015,
        },
        // Reading the accumulator's own length, which is what a walk needs to
        // number what it builds. The list is one block for the whole walk and
        // the length is written as it goes, so each turn reads the number a
        // walk that copied would have read. See
        // `design/decisions/2026-08-05-a-walk-may-read-its-own-length.md`.
        Agreed {
            name: "a walk that reads its own length",
            source: "module a\n\nfn total(xs: List<Int>) -> Int {\n    for n in xs with sum = 0 {\n        sum + n\n    }\n}\n\nfn answer() -> Int {\n    let numbered = for n in [9, 9, 9, 9] with out = [] {\n        push(out, length(out))\n    }\n    total(numbered) * 10 + length(numbered)\n}\n\ntest \"a walk can number what it is building\" {\n    assert answer() == 64\n}\n",
            call: "answer",
            expect: 64,
        },
        // The same read in the `while` clause, which is where `std/list`'s
        // `take` writes it.
        Agreed {
            name: "a walk that stops on its own length",
            source: "module a\n\nfn total(xs: List<Int>) -> Int {\n    for n in xs with sum = 0 {\n        sum + n\n    }\n}\n\nfn answer() -> Int {\n    let taken = for n in [1, 2, 3, 4, 5, 6] with out = [] while length(out) < 3 {\n        push(out, n)\n    }\n    total(taken) * 10 + length(taken)\n}\n\ntest \"a walk can stop on how much it has built\" {\n    assert answer() == 63\n}\n",
            call: "answer",
            expect: 63,
        },
        // And the shape next door to that one: a `while` clause that hands
        // the accumulator to something that keeps it. The handler holds the
        // first list it is given, so the answer says how long that list was
        // when it was handed over. Read as the fast shape, the walk goes on
        // writing into the block the handler is holding and the answer
        // becomes 404. The `while` clause used to be a place nothing looked.
        Agreed {
            name: "a walk whose condition keeps its accumulator",
            source: "module a\n\neffect Slot {\n    fn put(xs: List<Int>) -> ()\n    fn seen() -> Int\n}\n\nhandler Memo implements Slot {\n    state held: List<Int>\n    state got: Bool\n\n    fn put(xs) -> () {\n        if got {\n        } else {\n            held = xs\n            got = true\n        }\n    }\n\n    fn seen() -> Int {\n        length(held)\n    }\n}\n\nfn watched(xs: List<Int>) -> Int uses Slot.put {\n    Slot.put(xs)\n    length(xs)\n}\n\nfn counted() -> Int uses Slot.put, Slot.seen {\n    let built = for n in [1, 2, 3, 4, 5, 6] with out = [] while watched(out) < 4 {\n        push(out, n)\n    }\n    Slot.seen() * 100 + length(built)\n}\n\nfn answer() -> Int {\n    with Memo { held: [], got: false } {\n        counted()\n    }\n}\n\ntest \"the list the condition handed over is the one it was handed\" {\n    assert answer() == 4\n}\n",
            call: "answer",
            expect: 4,
        },
        // A walk that starts from a list it was handed, which is `concat`.        // The list it started from is one the caller still holds, so the walk
        // takes a copy on the way in; what this reads back is that copy being
        // a copy. Written as the list itself it would answer 1563 either way
        // and say nothing.
        Agreed {
            name: "a walk that starts from a list somebody else holds",
            source: "module a\n\nfn total(xs: List<Int>) -> Int {\n    for n in xs with sum = 0 {\n        sum + n\n    }\n}\n\nfn answer() -> Int {\n    let left = [1, 2, 3]\n    let both = for n in [4, 5] with out = left {\n        push(out, n)\n    }\n    total(both) * 100 + total(left) * 10 + length(left)\n}\n\ntest \"the list a walk starts from is not the list it builds\" {\n    assert answer() == 1563\n}\n",
            call: "answer",
            expect: 1563,
        },
        // A push moved into a function and called from a walk used to copy
        // the accumulator once per turn. The reclamation pass hands the
        // accumulator to an internal copy of the callee whose push writes at
        // the end when it is still the heap's end. These cases keep the
        // answer identical while the allocation test holds the cost.
        Agreed {
            name: "a push behind a call still builds the right list",
            source: "module a\n\nfn added(list: List<Int>, n: Int) -> List<Int> {\n    push(list, n)\n}\n\nfn total(xs: List<Int>) -> Int {\n    for n in xs with sum = 0 {\n        sum + n\n    }\n}\n\nfn answer() -> Int {\n    let built = for n in [1, 2, 3] with out = [] {\n        added(out, n)\n    }\n    total(built) * 10 + length(built)\n}\n\ntest \"a push behind a call adds every element\" {\n    assert answer() == 63\n}\n",
            call: "answer",
            expect: 63,
        },
        Agreed {
            name: "a push behind a call does not change a list still held",
            source: "module a\n\nfn added(list: List<Int>, n: Int) -> List<Int> {\n    push(list, n)\n}\n\nfn answer() -> Int {\n    let original = [1, 2]\n    let built = added(original, 3)\n    length(original) * 10 + length(built)\n}\n\ntest \"a list still held keeps its old length\" {\n    assert answer() == 23\n}\n",
            call: "answer",
            expect: 23,
        },
        Agreed {
            name: "a push behind a call on a fresh list keeps every element",
            source: "module a\n\nfn added(list: List<Int>, n: Int) -> List<Int> {\n    push(list, n)\n}\n\nfn total(xs: List<Int>) -> Int {\n    for n in xs with sum = 0 {\n        sum + n\n    }\n}\n\nfn answer() -> Int {\n    let built = added([1, 2], 3)\n    total(built) * 10 + length(built)\n}\n\ntest \"a fresh list may be written where it stands\" {\n    assert answer() == 63\n}\n",
            call: "answer",
            expect: 63,
        },
        Agreed {
            name: "a walk behind a call that starts from a held list leaves it alone",
            source: "module a\n\nfn added(list: List<Int>, n: Int) -> List<Int> {\n    push(list, n)\n}\n\nfn answer() -> Int {\n    let original = [1, 2]\n    let built = for n in [3, 4] with out = original {\n        added(out, n)\n    }\n    length(original) * 100 + length(built)\n}\n\ntest \"a held starting list is still its own list\" {\n    assert answer() == 204\n}\n",
            call: "answer",
            expect: 204,
        },
        Agreed {
            name: "a chained push behind calls still builds the right list",
            source: "module a\n\nfn added(list: List<Int>, n: Int) -> List<Int> {\n    push(list, n)\n}\n\nfn again(list: List<Int>, n: Int) -> List<Int> {\n    added(list, n)\n}\n\nfn total(xs: List<Int>) -> Int {\n    for n in xs with sum = 0 {\n        sum + n\n    }\n}\n\nfn answer() -> Int {\n    let built = for n in [1, 2, 3] with out = [] {\n        again(out, n)\n    }\n    total(built) * 10 + length(built)\n}\n\ntest \"a chain of consuming calls carries the list through\" {\n    assert answer() == 63\n}\n",
            call: "answer",
            expect: 63,
        },
        Agreed {
            name: "a function that mentions its argument twice is not handed over",
            source: "module a\n\nfn kept(list: List<Int>, n: Int) -> List<Int> {\n    let copy = push(list, n)\n    if length(list) == length(copy) {\n        copy\n    } else {\n        push(copy, 99)\n    }\n}\n\nfn answer() -> Int {\n    let built = for n in [1, 2] with out = [] {\n        kept(out, n)\n    }\n    length(built)\n}\n\ntest \"a second mention keeps the copy path and sees the old length\" {\n    assert answer() == 4\n}\n",
            call: "answer",
            expect: 4,
        },
        Agreed {
            name: "a push behind a call stopped by its own length still works",
            source: "module a\n\nfn added(list: List<Int>, n: Int) -> List<Int> {\n    push(list, n)\n}\n\nfn total(xs: List<Int>) -> Int {\n    for n in xs with sum = 0 {\n        sum + n\n    }\n}\n\nfn answer() -> Int {\n    let built = for n in [1, 2, 3, 4] with out = [] while length(out) < 2 {\n        added(out, n)\n    }\n    total(built) * 10 + length(built)\n}\n\ntest \"a condition reading length sees the growing list\" {\n    assert answer() == 32\n}\n",
            call: "answer",
            expect: 32,
        },
        // A `where` the caller satisfies. The checker proves it where the
        // call is written, so the compiled form has nothing left to check
        // and still answers the same.
        Agreed {
            name: "a precondition the caller satisfies",
            source: "module a\n\nfn halve(n: Int) -> Int\n  where\n    n >= 0,\n{\n    n / 2\n}\n\nfn answer() -> Int { halve(10) }\n\ntest \"a proven precondition does not get in the way\" {\n    assert answer() == 5\n}\n",
            call: "answer",
            expect: 5,
        },
        Agreed {
            name: "a refinement the checker proves",
            source: "module a\n\ntype Positive = Int where value > 0\n\nfn one() -> Positive { 1 }\n\nfn answer() -> Int { one() + 41 }\n\ntest \"a proven refinement answers as itself\" {\n    assert answer() == 42\n}\n",
            call: "answer",
            expect: 42,
        },
        Agreed {
            name: "a closure called through a name",
            source: "module a\n\nfn apply(f: Fn(Int) -> Int, n: Int) -> Int { f(n) }\n\nfn answer() -> Int { apply(|n: Int| n + n, 21) }\n\ntest \"a closure is a value that can be called\" {\n    assert answer() == 42\n}\n",
            call: "answer",
            expect: 42,
        },
        Agreed {
            name: "a closure that captures",
            source: "module a\n\nfn apply(f: Fn(Int) -> Int, n: Int) -> Int { f(n) }\n\nfn answer() -> Int {\n    let by = 10\n    apply(|n: Int| n * by, 4)\n}\n\ntest \"a closure reads what it captured\" {\n    assert answer() == 40\n}\n",
            call: "answer",
            expect: 40,
        },
        // A callee that is not a name. Both of these used to be refused by
        // both engines, and binding the same value to a name on the line above
        // ran, which is what said the refusal was about the shape of the
        // callee rather than about the value.
        Agreed {
            name: "a function value held in a field",
            source: "module a\n\nrecord Holder {\n    step: Fn(Int) -> Int,\n}\n\nfn twice(n: Int) -> Int { n + n }\n\nfn answer() -> Int {\n    let held = Holder { step: twice }\n    held.step(21)\n}\n\ntest \"a field can be called where it is read\" {\n    assert answer() == 42\n}\n",
            call: "answer",
            expect: 42,
        },
        Agreed {
            name: "a callee that is a call",
            source: "module a\n\nfn twice(n: Int) -> Int { n + n }\n\nfn chooser() -> Fn(Int) -> Int { twice }\n\nfn answer() -> Int { chooser()(21) }\n\ntest \"the call that picks the function runs once\" {\n    assert answer() == 42\n}\n",
            call: "answer",
            expect: 42,
        },
        // Which of the two runs first, where it can be seen. The callee is the
        // only one that can carry an effect of its own, so this is the only
        // call whose order is observable, and both engines have to pick the
        // same one. `12` is the callee first; `21` would be the argument.
        Agreed {
            name: "the order a call reads its parts in",
            source: "module a\n\neffect Log {\n    fn mark(n: Int) -> Int\n    fn order() -> Int\n}\n\nhandler Trace implements Log {\n    state seen: Int\n\n    fn mark(n) -> Int {\n        seen = seen * 10 + n\n        n\n    }\n\n    fn order() -> Int {\n        seen\n    }\n}\n\nfn twice(n: Int) -> Int { n + n }\n\nfn picking() -> Fn(Int) -> Int\n  uses\n    Log.mark,\n{\n    let _first = Log.mark(1)\n    twice\n}\n\nfn given() -> Int\n  uses\n    Log.mark,\n{\n    Log.mark(2)\n}\n\nfn answer() -> Int {\n    with Trace { seen: 0 } {\n        let _got = picking()(given())\n        Log.order()\n    }\n}\n\ntest \"the callee runs before the argument\" {\n    assert answer() == 12\n}\n",
            call: "answer",
            expect: 12,
        },
        Agreed {
            name: "a generic function at one type",
            source: "module a\n\nfn firstly<T>(items: List<T>, fallback: T) -> T {\n    for item at i in items with found = fallback {\n        if i == 0 {\n            item\n        } else {\n            found\n        }\n    }\n}\n\nfn answer() -> Int { firstly([7, 8, 9], 0) }\n\ntest \"a generic function answers at the type it was called with\" {\n    assert answer() == 7\n}\n",
            call: "answer",
            expect: 7,
        },
        // Two copies of one declaration, which is what monomorphization is
        // for and what a single copy would get wrong.
        Agreed {
            name: "a generic function at two types",
            source: "module a\n\nfn count_of<T>(items: List<T>) -> Int { length(items) }\n\nfn answer() -> Int { count_of([1, 2]) + count_of([true]) }\n\ntest \"one declaration, two element types\" {\n    assert answer() == 3\n}\n",
            call: "answer",
            expect: 3,
        },
        // Handlers. The compiled form is a frame linked into a stack and a
        // search down it, so what these check is that the search finds what
        // the interpreter's scoping says it should.
        Agreed {
            name: "a handler answering an operation",
            source: "module a\n\neffect Counter {\n    fn value() -> Int\n}\n\nhandler Fixed implements Counter {\n    state count: Int\n\n    fn value() -> Int { count }\n}\n\nfn answer() -> Int {\n    with Fixed { count: 7 } {\n        Counter.value()\n    }\n}\n\ntest \"a handler answers what it holds\" {\n    assert answer() == 7\n}\n",
            call: "answer",
            expect: 7,
        },
        Agreed {
            name: "handler state that changes",
            source: "module a\n\neffect Counter {\n    fn value() -> Int\n    fn bump(by: Int) -> ()\n}\n\nhandler InMemory implements Counter {\n    state count: Int\n\n    fn value() -> Int { count }\n\n    fn bump(by) -> () {\n        count = count + by\n    }\n}\n\nfn answer() -> Int {\n    with InMemory { count: 0 } {\n        Counter.bump(2)\n        Counter.bump(3)\n        Counter.value()\n    }\n}\n\ntest \"state carries between operations\" {\n    assert answer() == 5\n}\n",
            call: "answer",
            expect: 5,
        },
        Agreed {
            name: "a return inside a handler operation",
            source: "module a\n\neffect Counter {\n    fn value() -> Int\n}\n\nhandler Fixed implements Counter {\n    state count: Int\n\n    fn value() -> Int {\n        return count\n    }\n}\n\nfn answer() -> Int {\n    with Fixed { count: 6 } {\n        Counter.value()\n    }\n}\n\ntest \"an operation can return early\" {\n    assert answer() == 6\n}\n",
            call: "answer",
            expect: 6,
        },
        // The frame is found at runtime rather than read off the call site,
        // and this is the program that needs it: `report` is compiled once
        // and performs into whichever handler is installed when it runs.
        Agreed {
            name: "performing from a function the handler does not enclose",
            source: "module a\n\neffect Counter {\n    fn value() -> Int\n}\n\nhandler Fixed implements Counter {\n    state count: Int\n\n    fn value() -> Int { count }\n}\n\nfn report() -> Int uses Counter.value { Counter.value() * 2 }\n\nfn answer() -> Int {\n    with Fixed { count: 4 } {\n        report()\n    }\n}\n\ntest \"a performing function finds the handler its caller installed\" {\n    assert answer() == 8\n}\n",
            call: "answer",
            expect: 8,
        },
        Agreed {
            name: "the innermost handler is the one that answers",
            source: "module a\n\neffect Counter {\n    fn value() -> Int\n}\n\nhandler Fixed implements Counter {\n    state count: Int\n\n    fn value() -> Int { count }\n}\n\nfn answer() -> Int {\n    with Fixed { count: 1 } {\n        with Fixed { count: 2 } {\n            Counter.value()\n        }\n    }\n}\n\ntest \"nesting decides\" {\n    assert answer() == 2\n}\n",
            call: "answer",
            expect: 2,
        },
        // What the frame being unlinked buys: the outer handler is back once
        // the inner block ends, rather than being shadowed forever.
        Agreed {
            name: "a handler stops answering when its block ends",
            source: "module a\n\neffect Counter {\n    fn value() -> Int\n}\n\nhandler Fixed implements Counter {\n    state count: Int\n\n    fn value() -> Int { count }\n}\n\nfn answer() -> Int {\n    with Fixed { count: 10 } {\n        let inner = with Fixed { count: 3 } {\n            Counter.value()\n        }\n        inner + Counter.value()\n    }\n}\n\ntest \"the outer handler comes back\" {\n    assert answer() == 13\n}\n",
            call: "answer",
            expect: 13,
        },
        // The frame-list shape survives an inner `with` block for a
        // different effect. After the inner block ends, the outer handler is
        // restored and its state is intact. This is the same property a
        // scheduler needs after a resumption completes inside a nested
        // context: the outer frame must not be corrupted or lost.
        //
        // step() bumps and reads Counter. Called from inside the Flag block
        // (count goes to 1), then after the Flag block ends (count goes to
        // 2). If the outer frame were stale the second call would find the
        // wrong handler or the wrong count.
        Agreed {
            name: "state persists across a nested handler block for a different effect",
            source: "module a\n\neffect Counter {\n    fn value() -> Int\n    fn bump(by: Int) -> ()\n}\n\nhandler InMemory implements Counter {\n    state count: Int\n\n    fn value() -> Int { count }\n\n    fn bump(by) -> () {\n        count = count + by\n    }\n}\n\neffect Flag {\n    fn mark() -> ()\n    fn marked() -> Bool\n}\n\nhandler Toggle implements Flag {\n    state set: Bool\n\n    fn mark() -> () {\n        set = true\n    }\n\n    fn marked() -> Bool { set }\n}\n\nfn step() -> Int\n  uses Counter.bump, Counter.value\n{\n    Counter.bump(1)\n    Counter.value()\n}\n\nfn answer() -> Int {\n    with InMemory { count: 0 } {\n        let a = with Toggle { set: false } {\n            Flag.mark()\n            step()\n        }\n        let b = step()\n        a + b\n    }\n}\n\ntest \"state survives a nested block for a different effect\" {\n    assert answer() == 3\n}\n",
            call: "answer",
            expect: 3,
        },
        // A handler operation performs into a co-installed handler across
        // the frame boundary. Summer.add uses Log.note, and Sink answers
        // Log from the outer `with` block. When Summer.add runs, the frame
        // search finds Sink further down the list, not Summer itself.
        //
        // This is the cross-frame search a suspended operation relies on
        // when it is resumed: the operation's handler must be found in the
        // list even when the search passes through frames the resumption did
        // not itself install.
        Agreed {
            name: "a handler operation that performs into a co-installed handler",
            source: "module a\n\neffect Tally {\n    fn add(n: Int) -> ()\n    fn total() -> Int\n}\n\neffect Log {\n    fn note() -> ()\n}\n\nhandler Summer implements Tally {\n    state sum: Int\n\n    fn add(n) -> ()\n      uses Log.note\n    {\n        Log.note()\n        sum = sum + n\n    }\n\n    fn total() -> Int { sum }\n}\n\nhandler Sink implements Log {\n    state calls: Int\n\n    fn note() -> () {\n        calls = calls + 1\n    }\n}\n\nfn answer() -> Int {\n    with Sink { calls: 0 } {\n        with Summer { sum: 0 } {\n            Tally.add(3)\n            Tally.add(4)\n            Tally.total()\n        }\n    }\n}\n\ntest \"an operation performs into a co-installed handler\" {\n    assert answer() == 7\n}\n",
            call: "answer",
            expect: 7,
        },
        // State that is not a number. A field narrower than a word is
        // widened on the way in, and a handler is the only place anything
        // gets written twice, so this is where getting that wrong shows.
        Agreed {
            name: "handler state that is a boolean",
            source: "module a\n\neffect Switch {\n    fn on() -> Bool\n    fn flip() -> ()\n}\n\nhandler Toggle implements Switch {\n    state lit: Bool\n\n    fn on() -> Bool { lit }\n\n    fn flip() -> () {\n        lit = !lit\n    }\n}\n\nfn answer() -> Int {\n    with Toggle { lit: false } {\n        Switch.flip()\n        if Switch.on() {\n            1\n        } else {\n            0\n        }\n    }\n}\n\ntest \"a boolean field survives being written\" {\n    assert answer() == 1\n}\n",
            call: "answer",
            expect: 1,
        },
        // `Result`, which is a choice with two variants that nobody writes
        // down. Every `Io` operation that can fail hands one back, so this
        // is most of what stands between the backend and the corpus.
        Agreed {
            name: "a Result that holds a value",
            source: "module a\n\nfn halve(n: Int) -> Result<Int, String> {\n    if n % 2 == 0 {\n        ok(n / 2)\n    } else {\n        err(\"odd\")\n    }\n}\n\nfn answer() -> Int {\n    match halve(10) {\n        ok(half) => half,\n        err(why) => 0 - 1,\n    }\n}\n\ntest \"an even number halves\" {\n    assert answer() == 5\n}\n",
            call: "answer",
            expect: 5,
        },
        Agreed {
            name: "a Result that holds an error",
            source: "module a\n\nfn halve(n: Int) -> Result<Int, String> {\n    if n % 2 == 0 {\n        ok(n / 2)\n    } else {\n        err(\"odd\")\n    }\n}\n\nfn answer() -> Int {\n    match halve(7) {\n        ok(half) => half,\n        err(why) => length(why),\n    }\n}\n\ntest \"an odd number does not\" {\n    assert answer() == 3\n}\n",
            call: "answer",
            expect: 3,
        },
        // Two element types, two layouts. One shared shape would read the
        // wrong width out of memory for one of them.
        Agreed {
            name: "two Results holding different things",
            source: "module a\n\nfn number() -> Result<Int, String> { ok(4) }\n\nfn text() -> Result<String, String> { ok(\"abc\") }\n\nfn answer() -> Int {\n    let first = match number() {\n        ok(n) => n,\n        err(why) => 0,\n    }\n    let second = match text() {\n        ok(s) => length(s),\n        err(why) => 0,\n    }\n    first + second\n}\n\ntest \"each Result keeps what it holds\" {\n    assert answer() == 7\n}\n",
            call: "answer",
            expect: 7,
        },
        // A hash is an `Int` a program can print and assert on, so the two
        // engines agreeing about it is not a nicety. These carry the exact
        // number in both places for the reason the file header gives, and it
        // is the whole compatibility surface of the algorithm: changing it is
        // meant to break these.
        Agreed {
            name: "the hash of a number",
            source: "module a\n\nfn answer() -> Int { hash(0) }\n\ntest \"a number folds to a number\" {\n    assert answer() == -5808590958014384161\n}\n",
            call: "answer",
            expect: -5808590958014384161,
        },
        Agreed {
            name: "the hash of a string",
            source: "module a\n\nfn answer() -> Int { hash(\"abc\") }\n\ntest \"a string folds its length then its bytes\" {\n    assert answer() == 3753867429526904406\n}\n",
            call: "answer",
            expect: 3753867429526904406,
        },
        Agreed {
            name: "the hash of a list",
            source: "module a\n\nfn answer() -> Int { hash([1, 2]) }\n\ntest \"a list folds its length then its elements\" {\n    assert answer() == -1541176547504009910\n}\n",
            call: "answer",
            expect: -1541176547504009910,
        },
        Agreed {
            name: "the hash of text made by a helper",
            source: "module a\n\nfn answer() -> Int {\n    if hash(to_string(123)) == hash(\"123\") {\n        1\n    } else {\n        0\n    }\n}\n\ntest \"hash still walks into a helper call\" {\n    assert answer() == 1\n}\n",
            call: "answer",
            expect: 1,
        },
        // The one that found a real disagreement: the backend absorbed the
        // record's name and the interpreter had no name to absorb, because a
        // record there is bare fields.
        Agreed {
            name: "the hash of a record",
            source: "module a\n\nrecord Point { x: Int, y: Int }\n\nfn answer() -> Int { hash(Point { x: 1, y: 2 }) }\n\ntest \"a record folds its fields by name\" {\n    assert answer() == -663802745891465335\n}\n",
            call: "answer",
            expect: -663802745891465335,
        },
        // A choice does carry its variant's name, on both sides, because the
        // interpreter holds one and equality tells two variants apart.
        Agreed {
            name: "the hash of a variant",
            source: "module a\n\nchoice Tone {\n    Plain { n: Int },\n    Loud { n: Int },\n}\n\nfn answer() -> Int {\n    if hash(Plain { n: 1 }) == hash(Loud { n: 1 }) {\n        0\n    } else {\n        1\n    }\n}\n\ntest \"two variants holding the same field are not the same value\" {\n    assert answer() == 1\n}\n",
            call: "answer",
            expect: 1,
        },
        // Field order is not part of a record, so it cannot be part of its
        // hash. The interpreter walks a `BTreeMap` and the backend sorts the
        // layout, which is the only order the two can agree on.
        Agreed {
            name: "a record built in either order",
            source: "module a\n\nrecord Point { x: Int, y: Int }\n\nfn answer() -> Int {\n    if hash(Point { x: 1, y: 2 }) == hash(Point { y: 2, x: 1 }) {\n        1\n    } else {\n        0\n    }\n}\n\ntest \"two ways of writing one record\" {\n    assert answer() == 1\n}\n",
            call: "answer",
            expect: 1,
        },
        // A shape holding another shape, which is where the fold stops being
        // one function and starts being a call to the right one. Everything
        // above holds only words, so all of them pass with the lookup broken.
        Agreed {
            name: "the hash of a list of lists",
            source: "module a\n\nfn answer() -> Int { hash([[1], [2]]) }\n\ntest \"an element that is itself walked\" {\n    assert answer() == 7405462763612019104\n}\n",
            call: "answer",
            expect: 7405462763612019104,
        },
        Agreed {
            name: "the hash of a record holding records",
            source: "module a\n\nrecord Point { x: Int, y: Int }\n\nrecord Line { from: Point, to: Point }\n\nfn answer() -> Int {\n    hash(Line { from: Point { x: 1, y: 2 }, to: Point { x: 3, y: 4 } })\n}\n\ntest \"a field that is itself walked\" {\n    assert answer() == -3575623372190819330\n}\n",
            call: "answer",
            expect: -3575623372190819330,
        },
        // Two fields of different kinds, so the arm that picks the text helper
        // and the arm that picks a shape's fold are both taken in one walk.
        Agreed {
            name: "the hash of a record holding text and a record",
            source: "module a\n\nrecord Point { x: Int, y: Int }\n\nrecord Named { label: String, at: Point }\n\nfn answer() -> Int {\n    hash(Named { label: \"a\", at: Point { x: 1, y: 2 } })\n}\n\ntest \"a string beside a shape\" {\n    assert answer() == -4398552744554337326\n}\n",
            call: "answer",
            expect: -4398552744554337326,
        },
        Agreed {
            name: "the hash of a list of records",
            source: "module a\n\nrecord Point { x: Int, y: Int }\n\nfn answer() -> Int { hash([Point { x: 1, y: 2 }]) }\n\ntest \"an element that is a shape\" {\n    assert answer() == 2014630111992714994\n}\n",
            call: "answer",
            expect: 2014630111992714994,
        },
        // Comparing and hashing the same shape, which is the only way the
        // number a fold is emitted at depends on how many comparisons there
        // are. A program that only hashes has none, so the two are numbered
        // from the same place and getting the arithmetic wrong is invisible.
        Agreed {
            name: "a shape that is both compared and hashed",
            source: "module a\n\nrecord Point { x: Int, y: Int }\n\nfn answer() -> Int {\n    let one = Point { x: 1, y: 2 }\n    let other = Point { x: 1, y: 2 }\n    if one == other {\n        hash(one)\n    } else {\n        0\n    }\n}\n\ntest \"the fold and the comparison are different functions\" {\n    assert answer() == -663802745891465335\n}\n",
            call: "answer",
            expect: -663802745891465335,
        },
        // `()` has no representation and still absorbs a zero word in the
        // interpreter. Skipping the fold in the backend made the two disagree.
        Agreed {
            name: "the hash of unit",
            source: "module a\n\nfn answer() -> Int { hash(()) }\n\ntest \"unit is a zero word\" {\n    assert answer() == -5808590958014384161\n}\n",
            call: "answer",
            expect: -5808590958014384161,
        },
    ]
}

/// Checks a program, and refuses to go on if it does not check.
///
/// A backend is only meant to see programs the checker accepted, so a
/// program that does not check would be testing something this cannot
/// answer.
fn checked(source: &str) -> (SourceMap, deed_driver::Checked) {
    let mut sources = SourceMap::new();
    let id = sources.add("agreement.deed".to_string(), source.to_string());
    let mut all = check_all(&sources, &[id]);
    let one = all.pop().expect("one file in, one result out");
    assert!(
        !one.has_errors(),
        "this program should check: {:?}",
        one.diagnostics
    );
    (sources, one)
}

#[test]
fn the_backend_and_the_interpreter_answer_the_same_thing() {
    let programs = programs();
    assert!(!programs.is_empty(), "nothing to agree about");

    for program in &programs {
        let (_, one) = checked(program.source);

        // The interpreter's half: the file's own `test` block.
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
        assert!(
            !outcomes.is_empty(),
            "`{}` declares no test, so the interpreter is asked nothing",
            program.name
        );
        for outcome in &outcomes {
            assert!(
                outcome.failure.is_none(),
                "`{}` fails under the interpreter: {:?}",
                program.name,
                outcome.failure
            );
        }

        // The backend's half: lower, compile, run.
        let lowered = deed_mir::lower(&one.module, &one.resolutions, &one.types)
            .unwrap_or_else(|why| panic!("`{}` should lower: {why}", program.name));
        let module = compile(&lowered)
            .unwrap_or_else(|why| panic!("`{}` should compile: {why}", program.name));
        let answer = call(&module, program.call, &[])
            .unwrap_or_else(|why| panic!("`{}` should run: {why}", program.name));

        assert_eq!(
            answer.map(Value::as_i64),
            Some(program.expect),
            "`{}` disagrees between the two",
            program.name
        );
    }
}

/// The half of the previous test that is easy to lose: it walks a list, and
/// a list that stopped being built would make every assertion above vacuous.
#[test]
fn the_agreement_covers_more_than_one_program() {
    assert!(
        programs().len() >= 10,
        "the agreement table should carry more than a couple of programs"
    );
}

/// A call into another module answers the same in both engines.
///
/// The interpreter has always been handed every file at once. The backend
/// was handed one, so a program that imported anything was refused, which is
/// most programs that do real work. What is lowered is what is reached: the
/// module below declares four functions and only the three called come
/// across, one of them because another one called it.
#[test]
fn a_call_into_another_module_answers_the_same_thing() {
    let library = "module tools\n\n\
fn twice(n: Int) -> Int { n + n }\n\n\
fn four_times(n: Int) -> Int { twice(twice(n)) }\n\n\
fn wrapped<T>(item: T) -> List<T> { [item] }\n\n\
fn never_called(n: Int) -> Int { n * 1000 }\n";
    let caller = "module a\n\n\
use tools.{twice, four_times, wrapped}\n\n\
fn answer() -> Int {\n\
\x20   twice(3) + length(wrapped(\"x\")) + length(wrapped(1)) + four_times(1)\n\
}\n\n\
test \"a call across a file boundary\" {\n\
\x20   assert answer() == 12\n\
}\n";

    let mut sources = SourceMap::new();
    let ids = vec![
        sources.add("a.deed".to_string(), caller.to_string()),
        sources.add("tools.deed".to_string(), library.to_string()),
    ];
    let checks = check_all(&sources, &ids);
    assert!(
        !checks[0].has_errors(),
        "the caller should check: {:?}",
        checks[0].diagnostics
    );

    let mut interpreted = Interpreted::new();
    for checked in &checks {
        interpreted.add(
            checked.file,
            &checked.module,
            &checked.resolutions,
            checked.guards(),
            checked.rows(),
            checked.operators(),
        );
    }
    let outcomes = run_tests(&interpreted, checks[0].file);
    assert_eq!(outcomes.len(), 1);
    assert!(
        outcomes[0].failure.is_none(),
        "the interpreter should agree: {:?}",
        outcomes[0].failure
    );

    let alongside = vec![deed_mir::Alongside {
        module: &checks[1].module,
        resolutions: &checks[1].resolutions,
        types: &checks[1].types,
    }];
    let lowered = deed_mir::lower_alongside(
        &checks[0].module,
        &checks[0].resolutions,
        &checks[0].types,
        &alongside,
    )
    .expect("this lowers");

    assert!(
        !lowered
            .functions
            .iter()
            .any(|function| function.name.contains("never_called")),
        "only what is reached is lowered, and nothing reaches `never_called`: {:?}",
        lowered
            .functions
            .iter()
            .map(|function| function.name.as_str())
            .collect::<Vec<_>>()
    );

    let module = compile(&lowered).expect("this compiles");
    assert_eq!(
        call(&module, "answer", &[]).expect("this runs"),
        Some(Value::I64(12))
    );
}

#[test]
fn handlers_with_the_same_name_in_two_modules_stay_distinct() {
    let first = "module first\n\n\
effect EA { fn val() -> Int }\n\n\
handler H implements EA {\n\
\x20   state n: Int\n\
\x20   fn val() -> Int { n }\n\
}\n\n\
fn run_a() -> Int {\n\
\x20   with H { n: 6 } { EA.val() }\n\
}\n";
    let second = "module second\n\n\
effect EB { fn val() -> Int }\n\n\
handler H implements EB {\n\
\x20   state n: Int\n\
\x20   fn val() -> Int { n }\n\
}\n\n\
fn run_b() -> Int {\n\
\x20   with H { n: 9 } { EB.val() }\n\
}\n";
    let caller = "module a\n\n\
use first.{run_a}\n\n\
use second.{run_b}\n\n\
fn answer() -> Int { run_a() + run_b() }\n\n\
test \"same-named handlers stay apart\" {\n\
\x20   assert run_a() == 6\n\
\x20   assert run_b() == 9\n\
\x20   assert answer() == 15\n\
}\n";

    let mut sources = SourceMap::new();
    let ids = vec![
        sources.add("a.deed".to_string(), caller.to_string()),
        sources.add("first.deed".to_string(), first.to_string()),
        sources.add("second.deed".to_string(), second.to_string()),
    ];
    let checks = check_all(&sources, &ids);
    assert!(
        !checks[0].has_errors(),
        "the caller should check: {:?}",
        checks[0].diagnostics
    );

    let mut interpreted = Interpreted::new();
    for checked in &checks {
        interpreted.add(
            checked.file,
            &checked.module,
            &checked.resolutions,
            checked.guards(),
            checked.rows(),
            checked.operators(),
        );
    }
    let outcomes = run_tests(&interpreted, checks[0].file);
    assert!(
        outcomes[0].failure.is_none(),
        "the interpreter should agree: {:?}",
        outcomes[0].failure
    );

    let alongside = vec![
        deed_mir::Alongside {
            module: &checks[1].module,
            resolutions: &checks[1].resolutions,
            types: &checks[1].types,
        },
        deed_mir::Alongside {
            module: &checks[2].module,
            resolutions: &checks[2].resolutions,
            types: &checks[2].types,
        },
    ];
    let lowered = deed_mir::lower_alongside(
        &checks[0].module,
        &checks[0].resolutions,
        &checks[0].types,
        &alongside,
    )
    .expect("this lowers");
    let module = compile(&lowered).expect("this compiles");
    assert_eq!(
        call(&module, "answer", &[]).expect("this runs"),
        Some(Value::I64(15))
    );
}

#[test]
fn function_values_with_the_same_name_in_two_modules_stay_distinct() {
    let first = "module first\n\n\
fn d(n: Int) -> Int { n + n }\n\n\
fn run_a() -> Int {\n\
\x20   let f = d\n\
\x20   f(3)\n\
}\n";
    let second = "module second\n\n\
fn d(n: Int) -> Int { n * n }\n\n\
fn run_b() -> Int {\n\
\x20   let f = d\n\
\x20   f(3)\n\
}\n";
    let caller = "module a\n\n\
use first.{run_a}\n\n\
use second.{run_b}\n\n\
fn answer() -> Int { run_a() + run_b() }\n\n\
test \"same-named functions as values stay apart\" {\n\
\x20   assert run_a() == 6\n\
\x20   assert run_b() == 9\n\
\x20   assert answer() == 15\n\
}\n";

    let mut sources = SourceMap::new();
    let ids = vec![
        sources.add("a.deed".to_string(), caller.to_string()),
        sources.add("first.deed".to_string(), first.to_string()),
        sources.add("second.deed".to_string(), second.to_string()),
    ];
    let checks = check_all(&sources, &ids);
    assert!(
        !checks[0].has_errors(),
        "the caller should check: {:?}",
        checks[0].diagnostics
    );

    let mut interpreted = Interpreted::new();
    for checked in &checks {
        interpreted.add(
            checked.file,
            &checked.module,
            &checked.resolutions,
            checked.guards(),
            checked.rows(),
            checked.operators(),
        );
    }
    let outcomes = run_tests(&interpreted, checks[0].file);
    assert!(
        outcomes[0].failure.is_none(),
        "the interpreter should agree: {:?}",
        outcomes[0].failure
    );

    let alongside = vec![
        deed_mir::Alongside {
            module: &checks[1].module,
            resolutions: &checks[1].resolutions,
            types: &checks[1].types,
        },
        deed_mir::Alongside {
            module: &checks[2].module,
            resolutions: &checks[2].resolutions,
            types: &checks[2].types,
        },
    ];
    let lowered = deed_mir::lower_alongside(
        &checks[0].module,
        &checks[0].resolutions,
        &checks[0].types,
        &alongside,
    )
    .expect("this lowers");
    let module = compile(&lowered).expect("this compiles");
    assert_eq!(
        call(&module, "answer", &[]).expect("this runs"),
        Some(Value::I64(15))
    );
}

/// A record and a choice declared in one module and used in another.
///
/// A type crosses a boundary the same way a function does, and what it comes
/// out as has to be what the module that declared it built. Two layouts for
/// one record would make a value of it fit neither, which is the failure this
/// rules out: `held` reads a field of something `shapes` built, and `weight`
/// matches on a variant of something `shapes` declared.
#[test]
fn a_type_from_another_module_is_the_same_type() {
    let library = "module shapes\n\n\
record Box { held: Int }\n\n\
choice Tone {\n    Plain,\n    Loud,\n}\n\n\
fn boxed(n: Int) -> Box { Box { held: n } }\n";
    let caller = "module a\n\n\
use shapes.{Box, Tone, Plain, Loud, boxed}\n\n\
fn held(box: Box) -> Int { box.held }\n\n\
fn weight(tone: Tone) -> Int {\n\
\x20   match tone {\n\
\x20       Plain => 1,\n\
\x20       Loud => 10,\n\
\x20   }\n\
}\n\n\
fn answer() -> Int { held(boxed(4)) + weight(Loud) + weight(Plain) }\n\n\
test \"a record and a choice cross a boundary\" {\n\
\x20   assert held(boxed(4)) == 4\n\
\x20   assert answer() == 15\n\
}\n";

    let mut sources = SourceMap::new();
    let ids = vec![
        sources.add("a.deed".to_string(), caller.to_string()),
        sources.add("shapes.deed".to_string(), library.to_string()),
    ];
    let checks = check_all(&sources, &ids);
    assert!(
        !checks[0].has_errors(),
        "the caller should check: {:?}",
        checks[0].diagnostics
    );

    let mut interpreted = Interpreted::new();
    for checked in &checks {
        interpreted.add(
            checked.file,
            &checked.module,
            &checked.resolutions,
            checked.guards(),
            checked.rows(),
            checked.operators(),
        );
    }
    let outcomes = run_tests(&interpreted, checks[0].file);
    assert!(
        outcomes[0].failure.is_none(),
        "the interpreter should agree: {:?}",
        outcomes[0].failure
    );

    let alongside = vec![deed_mir::Alongside {
        module: &checks[1].module,
        resolutions: &checks[1].resolutions,
        types: &checks[1].types,
    }];
    let lowered = deed_mir::lower_alongside(
        &checks[0].module,
        &checks[0].resolutions,
        &checks[0].types,
        &alongside,
    )
    .expect("this lowers");
    let module = compile(&lowered).expect("this compiles");
    assert_eq!(
        call(&module, "answer", &[]).expect("this runs"),
        Some(Value::I64(15))
    );
}

/// A contract on the other side of a boundary is checked here.
///
/// A callee's `where` clause is dropped when every call the checker recorded
/// proved it, and the calls that reach an imported function were answered for
/// in the caller's table, which the callee's own module never saw. So the
/// check stays whatever the other side worked out about its own callers.
#[test]
fn a_contract_across_a_boundary_is_still_checked() {
    let library = "module tools\n\n\
fn halve(n: Int) -> Int\n  where\n    n >= 0,\n{\n    n / 2\n}\n\n\
fn safe() -> Int { halve(8) }\n";
    let caller = "module a\n\n\
use tools.{halve}\n\n\
fn answer(n: Int) -> Int { halve(n) }\n";

    let mut sources = SourceMap::new();
    let ids = vec![
        sources.add("a.deed".to_string(), caller.to_string()),
        sources.add("tools.deed".to_string(), library.to_string()),
    ];
    let checks = check_all(&sources, &ids);
    let alongside = vec![deed_mir::Alongside {
        module: &checks[1].module,
        resolutions: &checks[1].resolutions,
        types: &checks[1].types,
    }];
    let lowered = deed_mir::lower_alongside(
        &checks[0].module,
        &checks[0].resolutions,
        &checks[0].types,
        &alongside,
    )
    .expect("this lowers");
    let module = compile(&lowered).expect("this compiles");

    assert_eq!(
        call(&module, "answer", &[Value::I64(8)]).expect("this runs"),
        Some(Value::I64(4))
    );
    let trap = call(&module, "answer", &[Value::I64(-2)])
        .expect_err("the clause is not settled from here");
    let Trap::Failed { code, message, .. } = trap else {
        panic!("a broken precondition should say what it was, not {trap}");
    };
    assert_eq!(code, codes::PRECONDITION_FAILED);
    assert!(message.contains("halve"), "{message}");
}

/// A `use` that asks for a function gets the types in its signature too.
///
/// `use std/table.{set}` is the whole of what a program writes, and `set`
/// hands back a `Table<K, V>` over an `Entry<K, V>`. Neither name appears
/// anywhere on this side, so nothing pulled either across and the backend
/// refused the program over a type it had never been told about. A keyed
/// library is the ordinary case: importing the function without importing its
/// return type is what everybody does.
#[test]
fn a_type_a_signature_names_crosses_with_the_function() {
    let library = "module tools\n\n\
record Pair<K, V> {\n    key: K,\n    value: V,\n}\n\n\
type Pairs<K, V> = List<Pair<K, V>>\n\n\
fn put<K, V>(held: Pairs<K, V>, key: K, value: V) -> Pairs<K, V> {\n\
\x20   push(held, Pair { key: key, value: value })\n\
}\n";
    let caller = "module a\n\n\
use tools.{put}\n\n\
fn answer() -> Int { length(put(put([], \"a\", 1), \"b\", 2)) }\n";

    let mut sources = SourceMap::new();
    let ids = vec![
        sources.add("a.deed".to_string(), caller.to_string()),
        sources.add("tools.deed".to_string(), library.to_string()),
    ];
    let checks = check_all(&sources, &ids);
    assert!(
        !checks[0].has_errors(),
        "the caller should check: {:?}",
        checks[0].diagnostics
    );

    let alongside = vec![deed_mir::Alongside {
        module: &checks[1].module,
        resolutions: &checks[1].resolutions,
        types: &checks[1].types,
    }];
    let lowered = deed_mir::lower_alongside(
        &checks[0].module,
        &checks[0].resolutions,
        &checks[0].types,
        &alongside,
    )
    .expect("this lowers");
    let module = compile(&lowered).expect("this compiles");
    assert_eq!(
        call(&module, "answer", &[]).expect("this runs"),
        Some(Value::I64(2))
    );
}

/// A function from another module, named rather than called.
///
/// The keyed libraries take a comparator, and the comparator a program passes
/// is one of theirs: `insert(m, k, v, cmp_string)` names a function it
/// imported. Naming one declared here already worked, and the wrapper an
/// imported one needs is the same wrapper over a body lowered in its own
/// module.
#[test]
fn a_function_from_another_module_can_be_named_as_a_value() {
    let library = "module tools\n\n\
fn twice(n: Int) -> Int { n + n }\n\n\
fn apply(step: Fn(Int) -> Int, n: Int) -> Int { step(n) }\n";
    let caller = "module a\n\n\
use tools.{twice, apply}\n\n\
fn answer() -> Int { apply(twice, 21) }\n";

    let mut sources = SourceMap::new();
    let ids = vec![
        sources.add("a.deed".to_string(), caller.to_string()),
        sources.add("tools.deed".to_string(), library.to_string()),
    ];
    let checks = check_all(&sources, &ids);
    assert!(
        !checks[0].has_errors(),
        "the caller should check: {:?}",
        checks[0].diagnostics
    );

    let alongside = vec![deed_mir::Alongside {
        module: &checks[1].module,
        resolutions: &checks[1].resolutions,
        types: &checks[1].types,
    }];
    let lowered = deed_mir::lower_alongside(
        &checks[0].module,
        &checks[0].resolutions,
        &checks[0].types,
        &alongside,
    )
    .expect("this lowers");
    let module = compile(&lowered).expect("this compiles");
    assert_eq!(
        call(&module, "answer", &[]).expect("this runs"),
        Some(Value::I64(42))
    );
}

/// An `err` says what the error half is and nothing about the success half.
///
/// The function this is inside hands a `Result` back, and that is what says
/// which one it is. Reading anything else, or standing in for the half nobody
/// wrote, builds one shape and reads another. A `Bool` is the half that shows
/// it: everything else in this backend is a word wide, so two layouts that
/// disagree about a number and a string are interchangeable by accident.
#[test]
fn a_result_with_one_half_written_is_the_one_the_function_returns() {
    let source = "module a\n\n\
fn flag(n: Int) -> Result<Bool, String> {\n\
\x20   if n > 0 {\n\
\x20       ok(true)\n\
\x20   } else {\n\
\x20       err(\"no\")\n\
\x20   }\n\
}\n\n\
fn score(n: Int) -> Int {\n\
\x20   match flag(n) {\n\
\x20       ok(held) => if held {\n\
\x20           1\n\
\x20       } else {\n\
\x20           2\n\
\x20       },\n\
\x20       err(why) => length(why),\n\
\x20   }\n\
}\n\n\
fn answer() -> Int { score(1) + score(0) }\n\n\
test \"each half comes back as what it holds\" {\n\
\x20   assert score(1) == 1\n\
\x20   assert score(0) == 2\n\
\x20   assert answer() == 3\n\
}\n";

    let mut sources = SourceMap::new();
    let ids = vec![sources.add("a.deed".to_string(), source.to_string())];
    let checks = check_all(&sources, &ids);
    assert!(!checks[0].has_errors(), "{:?}", checks[0].diagnostics);

    let lowered = deed_mir::lower_alongside(
        &checks[0].module,
        &checks[0].resolutions,
        &checks[0].types,
        &[],
    )
    .expect("this lowers");
    let module = compile(&lowered).expect("this compiles");
    assert_eq!(
        call(&module, "answer", &[]).expect("this runs"),
        Some(Value::I64(3))
    );
}

/// A proof about `Int` is only sound if every engine shares the same boundary.
/// `grow` is Proven because `Int` does not wrap: `n + 1` either answers with
/// another positive integer or fails with arithmetic that has no answer. If the
/// backend wrapped here, this would come back `i64::MIN` and the proof would be
/// a lie.
#[test]
fn overflow_near_the_boundary_fails_the_same_way_under_both_engines() {
    let source = "module a\n\n\
         type Positive = Int where value > 0\n\n\
         fn grow(n: Positive) -> Positive { n + 1 }\n\n\
         test \"the boundary\" {\n\
         \x20 assert grow(9223372036854775807) == 0\n\
         }\n";
    let (_, one) = checked(source);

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
    assert_eq!(outcomes.len(), 1);
    let failure = outcomes[0]
        .failure
        .as_ref()
        .expect("the interpreter should stop at the overflow");
    assert_eq!(failure.code, codes::ARITHMETIC);

    let lowered = deed_mir::lower(&one.module, &one.resolutions, &one.types).expect("this lowers");
    let module = compile(&lowered).expect("this compiles");
    assert_eq!(
        call(&module, "grow", &[Value::I64(i64::MAX)]),
        Err(Trap::Failed {
            code: codes::ARITHMETIC.to_string(),
            message: "this arithmetic has no answer".to_string(),
            span: None,
            blame_caller: false,
        })
    );
}

/// What a tier is worth at runtime, which is the whole of why the checker
/// bothers.
///
/// Two functions with the same body and the same `where` clause. One is
/// called with something the checker can prove satisfies it and the other
/// with something it cannot, and only the second compiles to a check. This
/// is the claim `design/05-backend.md` makes about proven obligations
/// costing nothing, asked as a count of instructions rather than as a
/// sentence.
#[test]
fn a_proven_precondition_compiles_to_nothing_and_a_guarded_one_does_not() {
    let proven = "module a\n\nfn halve(n: Int) -> Int\n  where\n    n >= 0,\n{\n    n / 2\n}\n";
    let guarded = "module a\n\nfn halve(n: Int) -> Int\n  where\n    n >= 0,\n{\n    n / 2\n}\n\nfn any(m: Int) -> Int { halve(m) }\n";

    let sizes: Vec<usize> = [proven, guarded]
        .iter()
        .map(|source| {
            let (_, one) = checked(source);
            let lowered =
                deed_mir::lower(&one.module, &one.resolutions, &one.types).expect("this lowers");
            let module = compile(&lowered).expect("this compiles");
            module.funcs[0].body.len()
        })
        .collect();

    assert!(
        sizes[0] < sizes[1],
        "a call the checker could not prove should compile to more than one it could: {sizes:?}"
    );
}

/// An `assert refuses` keeps the check it is aiming at, and only that one.
///
/// The check is dropped when every recorded call proved the clause, and the
/// checker records no tier for a call inside `assert refuses`: a
/// precondition meant to fail is not an obligation anybody discharged. So
/// the one caller that needs the check is the one caller nothing knew about,
/// and the clause it aims at has to be named rather than inferred from the
/// tiers.
///
/// Both halves matter. A backend that kept every check whenever any `assert
/// refuses` appeared would pass the first assertion and lose what the tier
/// is worth, which is the claim `design/05-backend.md` makes.
#[test]
fn an_assert_refuses_keeps_the_check_it_aims_at_and_no_other() {
    let source = "module a\n\n\
fn halve(n: Int) -> Int\n  where\n    n >= 0,\n{\n    n / 2\n}\n\n\
fn twice(n: Int) -> Int\n  where\n    n >= 0,\n{\n    n + n\n}\n\n\
fn answer() -> Int { twice(4) }\n\n\
test \"a negative one is turned down\" {\n    assert refuses halve(0 - 1)\n}\n";

    let (_, one) = checked(source);
    let lowered = deed_mir::lower(&one.module, &one.resolutions, &one.types).expect("this lowers");
    let sizes: Vec<usize> = lowered
        .functions
        .iter()
        .map(|function| function.body.stmts.len())
        .collect();

    let halve = lowered
        .functions
        .iter()
        .position(|function| function.name == "halve")
        .expect("`halve` is declared");
    let twice = lowered
        .functions
        .iter()
        .position(|function| function.name == "twice")
        .expect("`twice` is declared");

    assert!(
        sizes[halve] > sizes[twice],
        "`halve` is what the `assert refuses` aims at, so it keeps its check \
         and `twice` does not: {sizes:?}"
    );
    assert_eq!(
        sizes[twice], 0,
        "every call to `twice` proved its clause, so it should compile to no \
         check at all: {sizes:?}"
    );
}

/// A program the backend cannot compile has to say so, rather than compile
/// into something that runs and answers wrongly.
#[test]
fn what_the_backend_cannot_compile_is_refused_by_name() {
    let (_, one) = checked(STILL_REFUSED);
    let lowered = deed_mir::lower(&one.module, &one.resolutions, &one.types)
        .expect("this lowers, compiling it is what does not");
    let refused = compile(&lowered).expect_err("this is not compiled yet");
    assert_eq!(refused.function, "same");
    assert!(refused.to_string().contains("in memory"), "{refused}");
}

/// The interpreter stays the reference implementation, so a program the
/// backend refuses still runs. That is the whole of why the interpreter is
/// not being replaced, and it is worth a test rather than a sentence.
#[test]
fn a_program_the_backend_refuses_still_runs_under_the_interpreter() {
    let (_, one) = checked(&format!(
        "{STILL_REFUSED}\ntest \"a function is itself\" {{\n    assert holds(twice)\n}}\n"
    ));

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
    assert_eq!(outcomes.len(), 1);
    assert!(outcomes[0].failure.is_none());

    let lowered = deed_mir::lower(&one.module, &one.resolutions, &one.types).expect("this lowers");
    assert!(
        compile(&lowered).is_err(),
        "the backend has not got here yet"
    );
}

/// A shape the backend does not compile, for the two tests above.
///
/// Two function values, compared. Comparing two records used to be here and
/// is compiled now (#877): the backend writes a comparison per shape and
/// walks what it holds. A function value is where that stops, because what
/// two of them hold is a code pointer and an environment, and neither says
/// whether the two would answer the same way.
///
/// When this stops being refused, these two tests need another shape rather
/// than deleting: what they hold is that a refusal says which function it met
/// and that the interpreter still answers.
const STILL_REFUSED: &str = "module a\n\nfn twice(n: Int) -> Int { n + n }\n\nfn same(one: Fn(Int) -> Int, other: Fn(Int) -> Int) -> Bool { one == other }\n\nfn holds(step: Fn(Int) -> Int) -> Bool { same(step, step) }\n";

/// One generated run, by what happened.
enum Finding {
    Agreed,
    Unsupported(String),
    Crash(String),
    Disagreement { interpreted: i64, compiled: i64 },
}

const GENERATED_SUBJECT: &str = "module a\n\nchoice Mood {\n    Calm,\n    Loud { by: Int },\n}\n\nrecord Sample {\n    numbers: List<Int>,\n    word: String,\n    mood: Mood,\n    yes: Bool,\n}\n\nfn score(sample: Sample) -> Int {\n    let tone = match sample.mood {\n        Calm => 0,\n        Loud { by } => by,\n    }\n\n    let sign = if sample.yes {\n        1\n    } else {\n        0 - 1\n    }\n\n    length(sample.numbers) + length(sample.word) + tone + sign\n}\n";

fn escaped(text: &str) -> String {
    let mut out = String::new();
    out.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn to_deed_literal(value: &InterpretedValue) -> String {
    match value {
        InterpretedValue::Unit => "()".to_string(),
        InterpretedValue::Int(n) => n.to_string(),
        InterpretedValue::Bool(true) => "true".to_string(),
        InterpretedValue::Bool(false) => "false".to_string(),
        InterpretedValue::Str(text) => escaped(text),
        InterpretedValue::List(elements) => {
            let inner: Vec<String> = elements.iter().map(to_deed_literal).collect();
            format!("[{}]", inner.join(", "))
        }
        InterpretedValue::Record(fields) => {
            let inner: Vec<String> = fields
                .iter()
                .map(|(name, value)| format!("{name}: {}", to_deed_literal(value)))
                .collect();
            format!("Sample {{ {} }}", inner.join(", "))
        }
        InterpretedValue::Variant(variant) => {
            if variant.fields.is_empty() {
                variant.name.clone()
            } else {
                let fields: Vec<String> = variant
                    .fields
                    .iter()
                    .map(|(name, value)| format!("{name}: {}", to_deed_literal(value)))
                    .collect();
                format!("{} {{ {} }}", variant.name, fields.join(", "))
            }
        }
        InterpretedValue::Result { ok, value } => {
            let name = if *ok { "ok" } else { "err" };
            format!("{name}({})", to_deed_literal(value))
        }
        InterpretedValue::Capability(_)
        | InterpretedValue::Closure(_)
        | InterpretedValue::Function { .. } => {
            panic!("this generator should not produce callable or capability values")
        }
    }
}

fn generated_program(input: &InterpretedValue) -> String {
    format!(
        "{GENERATED_SUBJECT}\nfn main() -> Int {{\n    score({})\n}}\n",
        to_deed_literal(input)
    )
}

fn run_generated_case(input: &InterpretedValue) -> Finding {
    let source = generated_program(input);
    let (sources, one) = checked(&source);

    let mut interpreted = Interpreted::new();
    interpreted.add(
        one.file,
        &one.module,
        &one.resolutions,
        one.guards(),
        one.rows(),
        one.operators(),
    );
    let interpreted_run = run_main(&interpreted, one.file, std::path::Path::new("."), &[])
        .expect("generated source should declare main");
    let interpreted_value = match interpreted_run.result {
        Ok(value) => match value.as_int() {
            Some(value) => value,
            None => {
                return Finding::Crash("the interpreter returned a non-integer value".to_string());
            }
        },
        Err(why) => {
            let text = deed_diagnostics::render_human(&sources, &why);
            return Finding::Crash(format!("the interpreter stopped:\n{text}"));
        }
    };

    let lowered = match deed_mir::lower(&one.module, &one.resolutions, &one.types) {
        Ok(lowered) => lowered,
        Err(why) => return Finding::Unsupported(why.to_string()),
    };
    let module = match compile(&lowered) {
        Ok(module) => module,
        Err(why) => return Finding::Unsupported(why.to_string()),
    };
    let compiled_value = match call(&module, "main", &[]) {
        Ok(Some(value)) => value.as_i64(),
        Ok(None) => return Finding::Crash("the backend returned no value".to_string()),
        Err(why) => return Finding::Crash(format!("the backend trapped: {why}")),
    };

    if interpreted_value == compiled_value {
        Finding::Agreed
    } else {
        Finding::Disagreement {
            interpreted: interpreted_value,
            compiled: compiled_value,
        }
    }
}

#[test]
fn generated_programs_keep_the_interpreter_and_backend_in_agreement() {
    let (_, generated) = checked(GENERATED_SUBJECT);
    let mut program = Interpreted::new();
    program.add(
        generated.file,
        &generated.module,
        &generated.resolutions,
        generated.guards(),
        generated.rows(),
        generated.operators(),
    );

    let function = generated
        .module
        .items
        .iter()
        .find_map(|item| match item {
            deed_ast::Item::Function(function) if function.sig.name.name == "score" => {
                Some(function)
            }
            _ => None,
        })
        .expect("`score` should exist");

    let cases = generate_inputs(
        &program,
        generated.file,
        &generated.module,
        &generated.resolutions,
        function,
        PropertyConfig {
            cases: 60,
            ..PropertyConfig::default()
        },
    );
    assert!(
        !cases.cases.is_empty(),
        "the generator produced no usable input (seed {:#x}, rejected {})",
        cases.seed,
        cases.rejected
    );

    let mut agreed = 0usize;
    let mut unsupported = Vec::new();
    let mut crashes = Vec::new();
    let mut disagreements = Vec::new();

    for args in &cases.cases {
        let input = args[0].clone();
        match run_generated_case(&input) {
            Finding::Agreed => agreed += 1,
            Finding::Unsupported(why) => unsupported.push((input, why)),
            Finding::Crash(why) => crashes.push((input, why)),
            Finding::Disagreement {
                interpreted,
                compiled,
            } => disagreements.push((input, interpreted, compiled)),
        }
    }

    assert!(
        agreed > 0,
        "no generated input reached both engines; unsupported: {:?}; crashes: {:?}",
        unsupported
            .iter()
            .map(|(value, why)| format!("{} -> {why}", to_deed_literal(value)))
            .collect::<Vec<_>>(),
        crashes
            .iter()
            .map(|(value, why)| format!("{} -> {why}", to_deed_literal(value)))
            .collect::<Vec<_>>()
    );

    if let Some((input, interpreted, compiled)) = disagreements.into_iter().next() {
        let shrunk = shrink_inputs(
            &program,
            generated.file,
            &generated.module,
            &generated.resolutions,
            vec![input.clone()],
            |candidate| {
                matches!(
                    run_generated_case(&candidate[0]),
                    Finding::Disagreement { .. }
                )
            },
        );
        panic!(
            "generated disagreement: input {} shrinks to {}, interpreter {}, backend {}",
            to_deed_literal(&input),
            to_deed_literal(&shrunk[0]),
            interpreted,
            compiled
        );
    }

    assert!(
        crashes.is_empty(),
        "generated crashes: {:?}",
        crashes
            .iter()
            .map(|(value, why)| format!("{} -> {why}", to_deed_literal(value)))
            .collect::<Vec<_>>()
    );
}
