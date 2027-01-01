<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/deed-cipher-lockup-dark.svg">
    <img alt="Deed" src="assets/brand/deed-cipher-lockup.svg" width="380">
  </picture>
</p>

# Deed

A contract-first language where a function signature is a promise the compiler
checks. Built for code that machines write and humans review.

The toolchain works; adoption is the open question. The compiler lexes, parses,
resolves names, checks types, contracts and effect rows, and runs programs
through either the reference interpreter or a WebAssembly backend. Programs
get authority from explicit capabilities, with the same host rules in both
engines. The largest project risk is simpler and measured: no public
repository outside this organization contains known Deed source yet.

## Installation

On Linux or an Apple-silicon Mac:

```
$ curl -fsSL https://raw.githubusercontent.com/deed-lang/deed/main/install.sh | sh
```

On Windows:

```
> irm https://raw.githubusercontent.com/deed-lang/deed/main/install.ps1 | iex
```

Either one downloads the release asset for your machine, verifies it against
the hash the release published, and puts a single `deed` binary in your own
profile. There is nothing else to install: the compiler, the formatter, the
test runner and the language server are all in that one file. Release
binaries for Linux, macOS and Windows are also on the
[releases page](https://github.com/deed-lang/deed/releases).

With Rust 1.88 or newer, from crates.io (the package is `deed-lang`; `deed`
on crates.io belongs to somebody else):

```
$ cargo install deed-lang
$ deed --version
deed 0.2.13
```

The binary it installs is `deed`; the [package README](crates/deed-cli/README.md)
keeps the short install and MCP entry points next to the package metadata.

`0.x` says the language can still move: a file that compiles against one minor
release may not compile against the next. Breaking moves are called out in
release notes, recorded in [CHANGELOG.md](CHANGELOG.md).

## Quick start

`deed new` writes a project — a library module with a contract and its tests,
and a program that imports it:

```
$ deed new greeter
greeter/greeter.deed
greeter/main.deed

next: cd greeter && deed test .

$ cd greeter
$ deed test .
./greeter.deed
  ok    a greeting carries the name it was given
  ok    there is no greeting for nobody
  ok    property greeting (100 cases)

3 passed, 0 failed

$ deed run main.deed
hello, world
```

Only two of those tests were written down. The third is generated from the
contract on `greeting`, which is what a signature being a promise buys. Start
with the [tutorial](TUTORIAL.md) if you want one program built up one step at
a time.

## Example

This is the top of [examples/transfer.deed](examples/transfer.deed), checked
by every pass on every commit:

```deed
fn transfer(from: AccountId, to: AccountId, amount: Amount)
    -> Result<Receipt, TransferError>
  where
    from != to,
  uses
    Ledger.balance,
    Ledger.post,
    Audit.append,
  ensures
    ok  => result.from == from,
    ok  => result.amount == amount,
    ok  => Ledger.balance(from).units == old(Ledger.balance(from).units) - amount.units,
    ok  => Ledger.balance(to).units == old(Ledger.balance(to).units) + amount.units,
    ok  => Ledger.total() == old(Ledger.total()),
    err => unchanged(Ledger),
{
    ...
}
```

Three things follow from that block:

- **You review the signature, not the body.** It fits on one screen and it is
  complete; whoever wrote the body had nothing else to satisfy.
- **The body needs no other context.** No global state, no implicit
  conversions, no inheritance, no exceptions from four frames down.
- **The function cannot reach the network.** It did not ask for that
  capability in `uses`, so it does not have it. Sandboxing stops being a
  container and becomes a type.

A library can offer contracts; it cannot stop you from ignoring them. The
longer version, including the cost model, is in
[design/00-motivation.md](design/00-motivation.md).

## Documentation

- [Tutorial](TUTORIAL.md) — one program built up step by step.
- [How-to guides](how-to/README.md) — short answers: checking a module set,
  writing tests, contracts, effects and capabilities, formatting, backend
  compilation, editor setup.
- [Standard library reference](docs/std.md) — generated from the modules that
  ship with the compiler, one page per module. `deed doc <path>...` writes
  the same page for any module of your own.
- Editors: see [`editors`](editors) for VS Code, Helix and Neovim setup.
- Coding agents: `deed mcp` speaks the Model Context Protocol on stdin and
  stdout, and [how-to/let-an-agent-use-the-compiler.md](how-to/let-an-agent-use-the-compiler.md)
  is the tool reference. If your agent loads skills, point it at
  [skills/deed/SKILL.md](skills/deed/SKILL.md).
- Agent patches: `deed review` compares the checked module set before a
  change with the one after it and prints a receipt naming authority added
  and obligations that fell to a weaker tier; `--deny-new-authority`,
  `--deny-weaker-promises` and `--deny-new-guarded` turn findings into gates.
  [The CI guide](how-to/review-an-agent-patch-in-ci.md) is a complete
  pull-request workflow.
- [Conformance suite](conformance/README.md),
  [benchmarks](benchmarks/README.md) and the [demo](demo/README.md) — two
  identical functions differing by one `uses` entry, compiled side by side.

There is no REPL: `deed run` enters through `main`. For quick experiments,
use a scratch `.deed` file with `deed check`, `deed test` or `deed run`.

## Standard library

`std/list` is a list library written in Deed: `map`, `map_at`, `filter`, `filter_at`, `fold`, `fold_at`, `any`,
`all`, `count_where`, `filtered_with`, `first`, `last`, `reversed`, `prepend`, `find`, `take`, `drop`, `concat`, `flatten`, `partition`, `zip`, `enumerate`, `windows`, `chunks`, `intersperse`, `unzip`, `flat_map`, `scan`, `transpose`, `group_by`, `sort`, `sum` and `largest`, none of them known to the
compiler, no builtin, no special case, no name in the prelude. It is the
first thing in this repository anybody else could have written.

The rest of the shipped library — strings, lists, maps, tables, sets, dates,
ratios and tasks — is documented module by module in
[docs/std.md](docs/std.md).

## Design documents

| Document | What it covers |
| --- | --- |
| [00-motivation.md](design/00-motivation.md) | The cost model, and why a library cannot do this |
| [01-principles.md](design/01-principles.md) | The constraints we are willing to be held to |
| [02-syntax.md](design/02-syntax.md) | Contract blocks, types, errors, modules |
| [03-effects.md](design/03-effects.md) | Effect declarations, propagation, handlers |
| [04-capabilities.md](design/04-capabilities.md) | Authority, how it enters a program, and why |
| [05-backend.md](design/05-backend.md) | Compiling to WebAssembly, and what does not change |
| [06-grammar.md](design/06-grammar.md) | The grammar, checked against the parser both ways |
| [07-checker-semantics.md](design/07-checker-semantics.md) | The checker rules the implementation enforces |
| [07-editions.md](design/07-editions.md) | How a breaking change ships without splitting the ecosystem |
| [characters.md](design/characters.md) | Why characters remain one-scalar strings |
| [fractional-values.md](design/fractional-values.md) | The decision on fractional values and money |
| [hash-map-requirements.md](design/hash-map-requirements.md) | What a hash map would require from the language |
| [refusals.md](design/refusals.md) | Everything deliberately left out, and why |
| [07-versioning.md](design/07-versioning.md) | Compatibility policy for language, diagnostics, and `std/` |

Read them in order. Each one leans on the one before it. Individual
decisions, and what they ruled out, live in
[design/decisions/](design/decisions/).

## Examples

The examples are [transfer.deed](examples/transfer.deed),
[counter.deed](examples/counter.deed), [hello.deed](examples/hello.deed),
[config.deed](examples/config.deed), [todo.deed](examples/todo.deed),
[journal.deed](examples/journal.deed), [logs.deed](examples/logs.deed),
[proven.deed](examples/proven.deed),
[closures.deed](examples/closures.deed), [diverge.deed](examples/diverge.deed),
[strings.deed](examples/strings.deed), [lists.deed](examples/lists.deed),
[generics.deed](examples/generics.deed),
[generic_types.deed](examples/generic_types.deed),
[using_list.deed](examples/using_list.deed), [calculator.deed](examples/calculator.deed),
[ranking.deed](examples/ranking.deed),
[kv_store.deed](examples/kv_store.deed), [json.deed](examples/json.deed),
[stack_machine.deed](examples/stack_machine.deed), [tic_tac_toe.deed](examples/tic_tac_toe.deed),
[markdown.deed](examples/markdown.deed), [scheduler.deed](examples/scheduler.deed),
[tasks.deed](examples/tasks.deed),
[tree.deed](examples/tree.deed), [generator.deed](examples/generator.deed),
[workers.deed](examples/workers.deed), and the three that see
each other: [names.deed](examples/names.deed), [sink.deed](examples/sink.deed) and
[greeting.deed](examples/greeting.deed). All are checked by every pass on every commit,
`hello.deed`, `config.deed`, `todo.deed`, `journal.deed`, `logs.deed` and `workers.deed`
have a `main`, and the rest run their own tests.

`todo.deed` is the one written to find out what is missing rather than to show
what is there: it reads a task list out of a directory, adds or finishes items
from its arguments, and prints what is not done.

```
$ deed test examples/
examples/counter.deed
  ok    bumping twice adds twice
  ...
examples/transfer.deed
  ok    moves the money and conserves the total
  ok    refuses to overdraw and leaves the ledger alone
  ok    refuses a currency mismatch and leaves the ledger alone

138 passed, 0 failed
```

That number used to be 102. Seven of those tests are in `std/table` now, because the table
library stopped living under `examples/` and a module that ships with the compiler is context
rather than subject, so the corpus does not run its tests any more. Nothing was deleted: the
modules that ship carry one hundred and eleven tests of their own, and
`crates/deed-driver/tests/shipped.rs` runs every one of them on every commit.

## What Deed is not

No macros, no inheritance, no exceptions, no operator overloading, no implicit
conversions, no optional syntax. Each of those makes a function impossible to
understand without reading something else, which is exactly the cost this
language exists to remove.

Deed is less pleasant to write by hand than most modern languages. That is the
trade, made on purpose.

## Contributing

See [CONTRIBUTING.md](.github/CONTRIBUTING.md). Short version: the design is
the thing that needs attacking right now, not the code.

## License

Licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE), at your option.
