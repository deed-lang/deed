// What a real component toolchain makes of what `deed build --component` wrote.
//
// The claim `deed build --component` is for is `design/05-backend.md`'s: a
// program's effect row is its world, and nothing else derives one. For four
// releases the world was written as `.wit` text and nothing in this repository
// read it back, which is the shape of a claim nobody who would have to believe
// it had ever tested. This file was written to ask the toolchain that would,
// and what it measured was a gap: `wasm-tools component new` turned the core
// module into a component that exported nothing.
//
// That gap is closed, so this file now measures the thing working rather than
// the thing missing:
//
//   - a component `deed build --component` wrote whose exports need no
//     adapters, which answers correctly when a component runtime calls it;
//   - one whose exports carry text, lists of numbers, lists of booleans,
//     lists of text or lists of lists, records and choices, which all need
//     `cabi_realloc` and wrappers converting between the boundary's canonical
//     layout and this backend's own;
//   - and a capability, which still has no component boundary type and is
//     refused by name rather than given a component that would answer wrongly.
//
// `jco` bundles the Bytecode Alliance's own `wasm-tools` and adds a
// transpiler, so the calls below go through a real component runtime rather
// than through anything in this workspace.
//
//   node crates/deed-codegen/component.mjs <path to deed> <scratch directory>

import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const [deed, scratch] = process.argv.slice(2);
if (!deed || !scratch) {
  console.error("usage: component.mjs <path to deed> <scratch directory>");
  process.exit(2);
}

let failures = 0;
function check(what, ok, detail) {
  if (ok) {
    console.log(`ok    ${what}`);
  } else {
    failures += 1;
    console.log(`FAIL  ${what}${detail === undefined ? "" : `: ${detail}`}`);
  }
}

// Through a shell, because npm installs it as a wrapper script and Node will
// not spawn one directly on Windows.
const jco = (args, options = {}) => execFileSync("jco", args, { shell: true, ...options });

mkdirSync(scratch, { recursive: true });

// -- what crosses unchanged -------------------------------------------------
//
// No `main` and no capability in a signature, which is what a component is
// allowed to be, and nothing wider than a word in either direction, which is
// what can be lifted without adapters. Two types rather than one: a number and
// a boolean are different bytes on the boundary, and swapping them is a
// component that lies about what it takes.
const FLAT = `module adder

fn add(a: Int, b: Int) -> Int { a + b }

fn positive(n: Int) -> Bool { n > 0 }
`;

const flat = join(scratch, "adder.deed");
writeFileSync(flat, FLAT);
execFileSync(deed, ["build", "--component", flat], { stdio: "pipe" });

const world = readFileSync(join(scratch, "adder.wit"), "utf8");
check(
  "the world names both functions the module declares",
  world.includes("export add:") && world.includes("export positive:"),
  JSON.stringify(world),
);

// The core module is still a core module. A host embedding one reads this
// file, and it is the same bytes `deed build` writes.
const core = readFileSync(join(scratch, "adder.wasm"));
const module = await WebAssembly.compile(core);
const exports = WebAssembly.Module.exports(module).map((one) => one.name);
check(
  "and the core module beside it still exports them",
  exports.includes("add") && exports.includes("positive"),
  JSON.stringify(exports),
);

// The component, read with the tooling somebody adopting the component model
// would read it with. This is the assertion that used to say the world was
// empty.
const component = join(scratch, "adder.component.wasm");
const produced = jco(["wit", component], { encoding: "utf8" });
check(
  "and the component it wrote has a world with both of them in it",
  produced.includes("export add:") && produced.includes("export positive:"),
  produced.trim(),
);

// Reading a world is not running one. Anything that got the lift wrong -- the
// wrong core function, the wrong type, a parameter in the wrong place -- still
// produces a component whose world reads correctly.
jco(["transpile", component, "-o", join(scratch, "js"), "--name", "adder"], { stdio: "pipe" });
const running = await import(pathToFileURL(resolve(scratch, "js", "adder.js")).href);
check(
  "a component runtime runs it",
  running.add(20n, 22n) === 42n,
  `add(20, 22) = ${running.add(20n, 22n)}`,
);
check(
  "and the second export is the second function rather than the first",
  running.positive(3n) === true && running.positive(-1n) === false,
  `positive(3) = ${running.positive(3n)}, positive(-1) = ${running.positive(-1n)}`,
);

// -- and what needs adapters -----------------------------------------------
//
// A string crosses as a pointer and a length into memory the caller asked the
// callee to allocate, and comes back through a return area. This backend
// passes one address to a header and some bytes. `cabi_realloc` and the two
// halves of a string are what stand between them.
//
// Four exports rather than one, because the ways this can be wrong are not the
// same way: a string that is not the first parameter, two of them at once, a
// string going one way only, and one export in the same component that needs
// no adapter at all and must not be given one.
const TEXT = `module greeter

fn greet(name: String) -> String { join(["hello, ", name], "") }

fn tag(n: Int, name: String, on: Bool) -> String {
    join([name, "-", to_string(n)], "")
}

fn both(a: String, b: String) -> String { join([a, "|", b], "") }

fn width(text: String) -> Int { length(text) }

fn plain(n: Int) -> Int { n + 1 }
`;

const text = join(scratch, "greeter.deed");
writeFileSync(text, TEXT);
execFileSync(deed, ["build", "--component", text], { stdio: "pipe" });

const greeter = join(scratch, "greeter.component.wasm");
const carrying = jco(["wit", greeter], { encoding: "utf8" });
check(
  "the world of a component carrying text says string on both sides",
  carrying.includes("export greet: func(p0: string) -> string"),
  carrying.trim(),
);
check(
  "and says it for a string that is not the first parameter",
  carrying.includes("export tag: func(p0: s64, p1: string, p2: bool) -> string"),
  carrying.trim(),
);

jco(["transpile", greeter, "-o", join(scratch, "text"), "--name", "greeter"], { stdio: "pipe" });
const said = await import(pathToFileURL(resolve(scratch, "text", "greeter.js")).href);

check("a component runtime hands it a string", said.greet("world") === "hello, world", said.greet("world"));
check("an empty one too", said.greet("") === "hello, ", JSON.stringify(said.greet("")));
check(
  "a string among other parameters lands in the right place",
  said.tag(7n, "row", true) === "row-7",
  said.tag(7n, "row", true),
);
check("two of them do not overwrite each other", said.both("left", "right") === "left|right", said.both("left", "right"));

// The count the layout carries is characters and the boundary carries bytes,
// so a wrapper that copied the byte count would be right for every string in
// this file that is ASCII and wrong for the rest.
const wide = "dünya 日本語";
check(
  "and text outside ASCII arrives with the right character count",
  said.width(wide) === BigInt([...wide].length),
  `width(${wide}) = ${said.width(wide)}, and it has ${[...wide].length} characters`,
);
check("while text going only one way still crosses", said.greet(wide) === `hello, ${wide}`, said.greet(wide));

// Enough to need more memory than a module starts with, which is what a
// `cabi_realloc` that moved the bump pointer without growing would fail at.
// `str_concat` had exactly that bug for two releases.
const long = "x".repeat(300_000);
check(
  "and a string past the pages the module starts with",
  said.greet(long).length === long.length + 7,
  `${said.greet(long).length} characters back from ${long.length}`,
);

check("an export needing no adapter still answers in a component that has them", said.plain(41n) === 42n, said.plain(41n));

// -- a list of numbers, which needs no element loop -------------------------
//
// Both sides keep an `s64` in eight bytes, and this backend stores a list as a
// length and then its elements, so the canonical form is those elements with
// the length taken off the front. Going the other way is a copy: the caller's
// elements are already in this module's memory, allocated through
// `cabi_realloc`, and what is built around them is the length.
const NUMBERS = `module lists

fn doubled(numbers: List<Int>) -> List<Int> {
  for n in numbers with out = [] { push(out, n + n) }
}

fn total(numbers: List<Int>) -> Int {
  for n in numbers with sum = 0 { sum + n }
}

fn counting(upto: Int) -> List<Int> {
  for _s at i in repeat(0, upto) with out = [] { push(out, i) }
}
`;

const numbers = join(scratch, "lists.deed");
writeFileSync(numbers, NUMBERS);
execFileSync(deed, ["build", "--component", numbers], { encoding: "utf8" });

const listing = join(scratch, "lists.component.wasm");
const held = jco(["wit", listing], { encoding: "utf8" });
check(
  "a list of numbers is a list of numbers on the boundary",
  held.includes("export doubled: func(p0: list<s64>) -> list<s64>") &&
    held.includes("export total: func(p0: list<s64>) -> s64") &&
    held.includes("export counting: func(p0: s64) -> list<s64>"),
  held,
);

jco(["transpile", listing, "-o", join(scratch, "rows"), "--name", "lists"], { stdio: "pipe" });
const rows = await import(pathToFileURL(resolve(scratch, "rows", "lists.js")).href);

const doubled = Array.from(rows.doubled([1n, 2n, 3n]));
check("a component runtime hands it a list and reads one back", `${doubled}` === "2,4,6", `${doubled}`);
check("one going only in crosses too", rows.total([1n, 2n, 3n, 4n]) === 10n, rows.total([1n, 2n, 3n, 4n]));
check("and one going only out", `${Array.from(rows.counting(5n))}` === "0,1,2,3,4");

// Nothing about either direction is a fixed size, and an empty one is the
// case where the pointer points at no elements at all.
check("an empty list in and out", rows.doubled([]).length === 0 && rows.total([]) === 0n);

const many = Array.from({ length: 500 }, (_, i) => BigInt(i));
const back = Array.from(rows.doubled(many));
check(
  "a long one keeps every element and its order",
  back.length === 500 && back[0] === 0n && back[499] === 998n,
  `${back.length} back, last ${back[back.length - 1]}`,
);

// -- records, choices and lists of anything --------------------------------
//
// A record is its fields in order, a choice is a discriminant and the join of
// its cases' payloads, and a list is a pointer and count whatever its element.
// The boundary's layouts are the canonical ABI's, not this backend's, so every
// field and element is converted. `negate_flags` is the case where the two
// layouts disagree even for the same value: a canonical `bool` in a list is
// one byte and a slot here is eight.
const KINDS = `module kinds

record Point {
    x: Int,
    y: Int,
}

record Label {
    point: Point,
    text: String,
    flags: List<Bool>,
}

choice Shape {
    Dot,
    Circle { radius: Int },
    Rect { width: Int, height: Int },
}

fn add_points(a: Point, b: Point) -> Point {
    Point { x: a.x + b.x, y: a.y + b.y }
}

fn add_one(n: Int) -> Int {
    n + 1
}

fn area(shape: Shape) -> Int {
    match shape {
        Dot => 0,
        Circle { radius } => radius * radius * 3,
        Rect { width, height } => width * height,
    }
}

fn make_rect(width: Int, height: Int) -> Shape {
    Rect { width: width, height: height }
}

fn relabel(label: Label, extra: String) -> Label {
    Label {
        point: Point { x: label.point.x + 1, y: label.point.y },
        text: label.text + extra,
        flags: label.flags,
    }
}

fn negate_flags(bits: List<Bool>) -> List<Bool> {
    for bit in bits with out = [] { push(out, !bit) }
}

fn exclaim(words: List<String>) -> List<String> {
    for word in words with out = [] { push(out, word + "!") }
}

fn echo_shapes(shapes: List<Shape>) -> List<Shape> {
    for shape in shapes with out = [] { push(out, shape) }
}

fn row_total(row: List<Int>) -> Int {
    for n in row with sum = 0 { sum + n }
}

fn rows_total(rows: List<List<Int>>) -> Int {
    for row in rows with sum = 0 { sum + row_total(row) }
}
`;

const kinds = join(scratch, "kinds.deed");
writeFileSync(kinds, KINDS);
execFileSync(deed, ["build", "--component", kinds], { encoding: "utf8" });
const shaped = join(scratch, "kinds.component.wasm");
const kindsWorld = jco(["wit", shaped], { encoding: "utf8" });
check(
  "the world names the record and the choice types",
  kindsWorld.includes("record point {") &&
    kindsWorld.includes("record shape-rect {") &&
    kindsWorld.includes("variant shape {") &&
    kindsWorld.includes("dot,") &&
    kindsWorld.includes("circle(s64),") &&
    kindsWorld.includes("rect(shape-rect),"),
  kindsWorld,
);
check(
  "and spells lists of text, bools, choices and nested numbers",
  kindsWorld.includes("export negate-flags: func(p0: list<bool>) -> list<bool>") &&
    kindsWorld.includes("export exclaim: func(p0: list<string>) -> list<string>") &&
    kindsWorld.includes("export echo-shapes: func(p0: list<shape>) -> list<shape>") &&
    kindsWorld.includes("export rows-total: func(p0: list<list<s64>>) -> s64") &&
    kindsWorld.includes("export add-points: func(p0: point, p1: point) -> point") &&
    kindsWorld.includes("export add-one: func(p0: s64) -> s64"),
  kindsWorld,
);

jco(["transpile", shaped, "-o", join(scratch, "kinds"), "--name", "kinds"], { stdio: "pipe" });
const kindsRun = await import(pathToFileURL(resolve(scratch, "kinds", "kinds.js")).href);

check(
  "an export that needs no adapter still answers under its kebab name",
  kindsRun.addOne(41n) === 42n && kindsRun.addPoints({ x: 1n, y: 2n }, { x: 30n, y: 40n }).x === 31n,
  `${kindsRun.addOne(41n)}`,
);

const added = kindsRun.addPoints({ x: 1n, y: 2n }, { x: 30n, y: 40n });
check("a record arrives field by field and comes back in canonical memory", added.x === 31n && added.y === 42n, `${added.x},${added.y}`);
check("a choice without a payload crosses", kindsRun.area({ tag: "dot" }) === 0n, `${kindsRun.area({ tag: "dot" })}`);
check("a one-field case crosses", kindsRun.area({ tag: "circle", val: 4n }) === 48n, `${kindsRun.area({ tag: "circle", val: 4n })}`);
check(
  "a multi-field case crosses through its auxiliary record",
  kindsRun.area({ tag: "rect", val: { width: 5n, height: 6n } }) === 30n,
  `${kindsRun.area({ tag: "rect", val: { width: 5n, height: 6n } })}`,
);
const made = kindsRun.makeRect(7n, 8n);
check("a choice built by the module comes back with its fields", made.tag === "rect" && made.val.width === 7n && made.val.height === 8n, JSON.stringify(made, (_, v) => typeof v === "bigint" ? `${v}n` : v));

const label = { point: { x: 4n, y: 9n }, text: "héllo", flags: [true, false, true] };
const relabelled = kindsRun.relabel(label, "!");
check(
  "a record holding a record, text and a list of bools keeps every part",
  relabelled.point.x === 5n &&
    relabelled.point.y === 9n &&
    relabelled.text === "héllo!" &&
    `${relabelled.flags}` === "true,false,true",
  JSON.stringify(relabelled, (_, v) => (typeof v === "bigint" ? `${v}n` : v)),
);

const negated = kindsRun.negateFlags([true, false, true]);
check("a list of bools crosses one canonical byte per element", `${negated}` === "false,true,false", `${negated}`);
check("an empty list of bools crosses as empty", kindsRun.negateFlags([]).length === 0);
const exclaimed = kindsRun.exclaim(["one", "two", "é"]);
check("a list of text crosses element by element", `${exclaimed}` === "one!,two!,é!", `${exclaimed}`);
check("an empty list of text crosses as empty", kindsRun.exclaim([]).length === 0);
check("nested lists of numbers cross in both directions", kindsRun.rowsTotal([[1n, 2n], [3n, 4n, 5n], []]) === 15n, `${kindsRun.rowsTotal([[1n, 2n], [3n, 4n, 5n], []])}`);

const shapesIn = [
  { tag: "dot" },
  { tag: "circle", val: 2n },
  { tag: "rect", val: { width: 3n, height: 4n } },
];
const shapesOut = kindsRun.echoShapes(shapesIn);
check(
  "a list of choices round trips every case",
  shapesOut.length === 3 &&
    shapesOut[0].tag === "dot" &&
    shapesOut[1].tag === "circle" &&
    shapesOut[1].val === 2n &&
    shapesOut[2].tag === "rect" &&
    shapesOut[2].val.width === 3n &&
    shapesOut[2].val.height === 4n,
  JSON.stringify(shapesOut, (_, v) => typeof v === "bigint" ? `${v}n` : v),
);
check("an empty list of choices crosses as empty", kindsRun.echoShapes([]).length === 0);

// -- and what still has none ------------------------------------------------
//
// A capability is a handle scoped to its issuer. The component model's answer
// is a resource and this language has no such type yet, so a signature naming
// one is refused by name rather than given a component that would answer
// wrongly.
const CAP = `module cap

fn write_it(c: Console, msg: String) -> ()
  uses Io.write,
{ Io.write(c, msg) }
`;

const cap = join(scratch, "cap.deed");
writeFileSync(cap, CAP);
const refused = spawnSync(deed, ["build", "--component", cap], { encoding: "utf8" });
const refusal = `${refused.stdout ?? ""}${refused.stderr ?? ""}`;
check(
  "a capability in an export is refused by name",
  refused.status !== 0 &&
    refusal.includes("write_it") &&
    refusal.includes("capabilities are scoped to their issuer"),
  refusal,
);
check("no component binary for the capability", !existsSync(join(scratch, "cap.component.wasm")));
check(
  "and no core module or world either",
  !existsSync(join(scratch, "cap.wasm")) && !existsSync(join(scratch, "cap.wit")),
);

console.log(
  failures === 0
    ? "\nmeasured: components that run, with and without the adapters, and a refusal for capabilities"
    : `\n${failures} failed`,
);
process.exit(failures === 0 ? 0 : 1);
