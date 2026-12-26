---
name: deed
description: Write, check, test, format, review, and compile Deed programs using the `deed` CLI or `deed mcp`. Use when creating or editing `.deed` modules, diagnosing `DEED*` errors, proving contract obligations, or producing `deed review` receipts.
---

# Deed

Deed is a contract-first language built for code that agents write and humans review: every function signature carries its types, contracts, and effect row, and nothing implicit crosses a boundary.

## Install & start

```sh
# macOS (Apple Silicon) / Linux
curl -fsSL https://raw.githubusercontent.com/deed-lang/deed/main/install.sh | sh

# Windows (PowerShell)
irm https://raw.githubusercontent.com/deed-lang/deed/main/install.ps1 | iex

# Or with Rust 1.88+ (`deed` on crates.io is unrelated)
cargo install deed-lang
```

Start a new project:

```sh
deed new hello && cd hello
deed test .
deed run main.deed
```

`deed new` writes two `.deed` files (a library module with a contract and tests, plus `main.deed`) and no manifest.

## Agent workflow

Follow this order — skipping `test` is the most common mistake:

1. **Check** (`deed_check` or `deed check --obligations <path>`) — read both `diagnostic` lines and `obligation` lines.
2. **Fix** (`deed_fix` or `deed fix <path>`) — applies only machine-applicable repairs.
3. **Format** (`deed_fmt` or `deed fmt <path>`) — one canonical layout, no config flags.
4. **Test** (`deed_test` or `deed test <path>`) — runs `test` blocks **and** compiler-generated property tests from contracts.
5. **Run** (`deed_run` or `deed run <path>`) — only when a module defines `main`.
6. **Review** (`deed_review` or `deed review --before <old> --after <new>`) — emits a receipt for authority added, obligation tier regressions (`proven -> guarded`), and new `guarded` obligations.

`deed explain <code>` / `deed_explain` explains any diagnostic code (for example `DEED4025`).

## Using `deed mcp`

Configure the compiler as an MCP server (stdio, single binary, embedded `std/`):

```json
{
  "mcpServers": {
    "deed": { "command": "deed", "args": ["mcp"] }
  }
}
```

Tools:
- `deed_check` (`source`) — JSON lines for `diagnostic` and `obligation` entries.
- `deed_fix` (`source`) — applies machine-applicable repairs and reports count.
- `deed_fmt` (`source`) — returns canonical formatting or parse diagnostics.
- `deed_test` (`source`) — runs `test` blocks and contract-generated properties.
- `deed_run` (`source`) — runs `main` with no host authority (refuses modules whose row reaches files).
- `deed_explain` (`code`) — returns the page for a `DEED*` diagnostic code.
- `deed_review` (`before`, `after`, optional `policy`) — takes arrays of full module source strings and returns a `review_receipt` (`denyNewAuthority`, `denyWeakerPromises`, `denyNewGuarded`).

`deed_test` and `deed_run` refuse programs that do not check.

## Core language shape

Every file starts with a `module` header. There is no REPL and no visibility modifier (every top-level declaration is part of the module's API).

```deed
module app/example

type Positive = Int where value > 0

effect Log {
    fn note(message: String) -> ()
}

handler ConsoleLog implements Log {
    state out: Console

    fn note(message) -> ()
      uses Io.write,
    {
        Io.write(out, message)
    }
}

fn checked_port(port: Int) -> Positive
  where
    port > 0,
{
    port
}

fn doubled(n: Int) -> Int
  ensures
    ok => result == n + n,
{
    n + n
}

fn announce(port: Positive) -> Int
  uses Log.note,
{
    Log.note("server on " + to_string(port))
    0
}

fn main(sys: System) -> Int
  uses Io.write,
{
    with ConsoleLog { out: sys.console } {
        let port = checked_port(8080)
        let _same = doubled(port)
        announce(port)
    }
}
```

Key rules:
- **Refinements & contracts**: `type Name = Base where predicate`, `where` preconditions, `ensures` postconditions. Use `assert refuses fn(...)` in `test` blocks to verify a precondition rejection.
- **Obligation tiers**:
  - `proven` — settled by the checker at compile time.
  - `tested` — exercised by tests / generated properties.
  - `guarded` — falls back to a runtime check; read the `reason` field to see what to narrow or add to `where` to prove it.
- **Effect rows (`uses`) are exact**: declaring an effect you do not perform fails, and performing one you do not declare fails.
- **Capabilities are explicit values**: there is no ambient `console`, filesystem, clock, network, or env. Pass capabilities in (`sys: System`, `out: Console`) and discharge custom effects with `with Handler { ... } { ... }`.
- **Standard library** (shipped inside the binary): `std/string`, `std/list`, `std/table`, `std/map`, `std/hashmap`, `std/set`, `std/ratio`, `std/date`, `std/task`.

## CLI quick reference

```sh
deed check --obligations <path>...
deed check --format json <path>...
deed review --before <path>... --after <path>... \
  --deny-new-authority --deny-weaker-promises --deny-new-guarded
deed test [--compiled] <path>...
deed run [--compiled] [--dir <path>] [--allow <host>] [--env <name>] <path>... [-- <arg>...]
deed build [--component] [--reuse] <path>...
deed doc <path>...
deed fmt [--check] <path>...
deed fix [--check] <path>...
deed explain <code>
deed lsp | debug | mcp
```

- `--dir`, `--allow`, and `--env` default to least privilege (`--allow` and `--env` default to none).
- Standard input is read only when `main`'s effect row includes `Io.line`.
- `deed build --component` exports modules without `main` whose signatures cross the canonical ABI (numbers, booleans, text, lists, records, choices; capabilities and closures are refused).
- Use `--lock <path>` / `--locked <path>` to record or verify SHA-256 hashes of inputs.
