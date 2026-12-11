# Writ — front end (v0.1)

Writ is a compiled, statically typed language designed to be **written by AI agents** and **reviewed by
humans through contracts** rather than code. This crate is its front end: lexer, parser, AST, structured
diagnostics with machine-applicable fixes, the canonical formatter, name resolution across modules, and
type checking with typed holes.

* **Grammar:** [`GRAMMAR.md`](GRAMMAR.md) is the normative EBNF, plus the design rules behind it.
* **Semantic diagnostics:** [`docs/DIAGNOSTICS.md`](docs/DIAGNOSTICS.md) (name resolution and type checking).
* **Examples:** [`examples/bank.writ`](examples/bank.writ), [`examples/algorithms.writ`](examples/algorithms.writ), and [`examples/notes.writ`](examples/notes.writ), a JSON API served over HTTP (`writ build examples/notes.writ`, then `curl localhost:8080/notes`).
* **Contributing / roadmap:** [`HANDOFF.md`](HANDOFF.md), [`CLAUDE.md`](CLAUDE.md), [`docs/DECISIONS.md`](docs/DECISIONS.md).

```writ
pub fn withdraw(db: Db.Write, acct: AccountId, amount: Money where > 0) -> Result<Money where >= 0, WithdrawError>
    requires db.exists(acct)
    ensures result.is_ok() => result.unwrap() == old(db.balance(acct)) - amount
    intent "Debit an account; the balance can never go negative."
do
    let balance = db.balance(acct)
    if balance < amount then
        return Err(InsufficientFunds { balance })
    end if
    db.set_balance(account: acct, to: balance - amount)
    Ok(balance - amount)
end withdraw
```

## Build and run

`mise install` sets up the tools: a stable Rust toolchain and `z3` (for `writ verify`), per project. The only
Rust dependencies are `serde` and `serde_json`.

```sh
cargo build --release
cargo test

writ check  file.writ [--json] [--deny-warnings]  # diagnostics (exit 1 on errors, or warnings if denied)
writ check  src/                        # every module under a source root, with cross-module imports
writ check  src/a/b.writ --root src     # one file, as module a.b of that root (also for fix and parse)
writ check  src/ --verify               # also warn (W0500) about each contract the solver refutes
writ parse  file.writ [--json]          # AST as JSON (+ diagnostics and name resolution with --json)
writ holes  file.writ [--json]          # typed holes, their expected types and the locals that fit
writ caps   file.writ [--json]          # capabilities (effects) each function receives
writ test   file.writ|dir               # run the tests; contracts are checked at runtime
writ test   dir --properties            # also call every pub fn with generated valid inputs
writ verify file.writ [--smt]           # prove contracts with z3 (--smt prints the SMT-LIB); results are cached
writ test   dir --verified              # prove first, then skip the runtime checks of proved contracts
writ test   dir --compiled              # run the tests as native code, failing where `writ test` does
writ run    file.writ [-- args]         # run `main` with the real terminal, environment, files and HTTP
writ build  file.writ [-o out]          # compile `main` into an executable (Cranelift; needs `cc` to link)
writ build  file.writ --compiler llvm   # the same through LLVM (needs `clang`)
writ doc    dir                         # the public surface as Markdown: intents, contracts, capabilities
writ query  file at --at 45:20 --json   # type, name and definition at a position
writ query  dir refs|callers|matches --name Ledger.find   # uses, calls, or `match`es over an enum
writ lsp                                # language server on stdio: diagnostics, hover, definition, references
writ hash   dir                         # content hash of every declaration
writ diff   old new                     # what changed for review: contracts, capabilities, intents, bodies
writ diff   --rev main dir --markdown   # the same against a git revision, as a pull-request comment
writ tokens file.writ [--json]          # token stream
writ fmt    file.writ [--check|--write] # canonical form
writ fix    file.writ [--write]         # apply every machine-applicable fix
```

Use `-` instead of a path to read from stdin. `scripts/check.sh` runs the quality gate that CI runs.

## What an agent gets back

Given this function, which contains eight typical LLM mistakes:

```writ
pub fn Transfer(from: AccountId, to: AccountId, amount) -> Unit
do
    if from = to then
        return
    end if
    // move the money
    let ok = check(from, to) && amount > 0;
    send(from: from, to: to, amount: amount)
end transfer
```

`writ check --json` reports **all of them in one pass**. Each diagnostic has a stable code, a byte span and
a line/column span, the expected and found tokens, and a fix when one can be computed. For example:

```json
{
  "code": "E0100",
  "severity": "error",
  "message": "`=` assigns; it cannot be used in a condition",
  "span": { "start": { "line": 3, "col": 13 }, "end": { "line": 3, "col": 14 }, "bytes": [79, 80] },
  "expected": ["`then`"],
  "found": "`=`",
  "help": "compare with `==`",
  "fix": { "message": "replace `=` with `==`", "edits": [{ "span": { "...": "..." }, "replacement": "==" }] }
}
```

`writ fix` applies the mechanical fixes:

* the rename to `transfer`, including the `end` label;
* `=` to `==` in the condition;
* the comment to `note "move the money"`;
* `&&` to `and`, and the stray `;` removed.

What is left needs judgement: the missing `intent`, the missing type on `amount`, and the unlabelled
arguments in `check(from, to)`.

## Layout

| File | Role |
|------|------|
| `src/lexer.rs` | Source to tokens. Applies the newline rules, decodes literals, and recognises foreign syntax (`&&`, `//`, `;`...) with fixes. |
| `src/parser/` | Recursive descent with error recovery: `mod.rs` (cursor, recovery, labelled ends), `decl.rs`, `expr.rs` (blocks, statements, expressions), `ty.rs` (types and refinements), `pattern.rs`. |
| `src/ast.rs` | The AST. Every node has a span, and it serialises to JSON. |
| `src/diagnostic.rs` | Diagnostic codes, human and JSON rendering, `apply_fixes`. |
| `src/fmt.rs` | Canonical printer: AST to text, with the minimum parentheses. |
| `src/naming.rs` | `lower_snake_case` / `UpperCamelCase` checks and conversions. |
| `src/resolve/` | Name resolution: `items.rs` (module-level items), `scope.rs` (prelude, imports), `walk.rs` (bodies). |
| `src/types/` | Type checking: `ty.rs` (types, unification), `env.rs` (items, impls), `check.rs` (bodies), `exhaust.rs` (`match`), `caps.rs` (capabilities). |
| `src/interp.rs` | Interpreter for `writ test`: runs tests and checks contracts, refinements and invariants at runtime. |
| `src/verify.rs` | Static verification: contracts to SMT-LIB, solved by `z3`. |
| `src/bigint.rs` | Arbitrary-precision integers for the interpreter. |
| `src/codegen/` | Native code: `lower.rs` (AST to Writ IR), `ir.rs`, `clif.rs` (Cranelift), `llvm.rs` (LLVM IR text for clang), `runtime.c` (linked by `cc`), `run.rs` (`writ build`, `writ test --compiled`). |
| `src/program.rs` | Loads the std stubs and the source files, then parses, resolves and type checks them together. |
| `src/suggest.rs` | Edit distance for "did you mean" fixes. |
| `src/main.rs` | CLI. |
| `std/` | Standard library stubs, written in Writ and compiled into the binary. |
| `tests/` | 202 integration tests: lexer, parser, resolver, type checker, CLI, every diagnostic code, formatter round-trips, robustness. |

## Implementation notes

* **Error recovery.** The parser never stops at the first error:
  * A broken statement is skipped to the end of its line.
  * A broken declaration is skipped to the next declaration that starts at column 1.
  * A broken `if` / `while` / `for` header resumes after `then` / `do` when that keyword is on the same line.
    Otherwise the construct is recorded as an *orphan*, and its `end`, `else` or `case` lines are skipped
    instead of closing the enclosing block. This keeps one mistake from cascading into many errors.
* **Newline handling.** It is split between the lexer and the parser. The lexer drops line breaks after
  continuation tokens. The parser keeps a stack of "are newlines significant?" modes: delimited lists push
  *insignificant* and blocks push *significant*. That is what allows a multi-line lambda inside call arguments.
* **The formatter defines canonical form.** Tests check three things. Parsing the formatted output gives the
  same AST, spans aside. Formatting is idempotent. The example files are already canonical.
* **Robustness.** Tests parse every prefix of each example, every single-token deletion and duplication, and
  6,000 random mutations, checking that the parser and the resolver never panic or loop and that every span
  stays inside the file.
* **Speed.** A 193,000-line file is parsed, resolved and type checked in about 0.75 s by the release build,
  I/O included, on one core.

## Not yet implemented

This is the front end only. Next, roughly in this order:

1. More of static verification (M5): mutual recursion in termination proofs, and `%` on floats.
2. More of the agent API (M6): incremental, per-definition checking, and more LSP features.
3. Real `Db`, `Net` over TLS, and the rest of the standard library (`docs/design/standard-library.md`).
4. More of the review layer (M7): hashes stored per definition, and `writ diff` against a git revision.
5. More of code generation: faster runtime paths, and a durable `Db` (Cranelift and LLVM backends are done).
