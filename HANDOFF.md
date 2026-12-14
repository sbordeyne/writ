# Writ — handoff for Claude Code

> Read this first, then `CLAUDE.md` (working rules), `GRAMMAR.md` (the normative grammar) and
> `docs/DECISIONS.md` (design decisions already made). The project owner is **Simon**.

## 0. TL;DR

* **What:** Writ is a compiled, statically typed language designed to be **written by AI agents** and
  **reviewed by humans through contracts** rather than code. Humans rarely read or write the code itself.
* **This repo:** the front end, v0.1. It contains:
  * the lexer, parser and AST;
  * structured diagnostics with machine-applicable fixes;
  * the canonical formatter;
  * a CLI.

  It is about 21,000 lines of Rust. The dependencies are `serde`, `serde_json`, Cranelift (D095) and `rusqlite`
  (bundled SQLite, for `Sql` in the interpreter, D179).
* **State:** after Iteration 30, 216 tests pass, clippy is clean, CI runs `scripts/check.sh` (z3 comes from
  `mise.toml`), and the examples are canonical, check cleanly and pass `writ test --properties`. M1 (names)
  and M2 (types) are done. M3 has capability types, entry points, `writ caps`, and `Clock`/`Random` with
  deterministic test fakes. M4 has the interpreter, runtime contracts, arbitrary-precision `Int` and
  property-based testing. M5 proves functions and methods over `Int`, `Bool`, `String`, records, enums
  (generic ones included), lists, interfaces and extern types, with loops (through invariants, with
  `break` and `continue`), calls, methods, `?` and `var` parameters, caches results, and drops runtime
  checks of proved obligations (listing them per obligation). Generic functions and lambdas are verified
  too, and every contract of the examples is proved. M6 has `writ query` (type at a position, references,
  callers, match sites) and `writ lsp`. M7 has started: a content hash per declaration (`writ hash`), `writ doc` (the public surface as Markdown) and
  `writ diff` (also against a git revision, and as Markdown for pull requests), which reports changes by
  aspect (signature, contract, capabilities, intent, body). The LSP offers quick fixes and formatting. The
  standard library has `Fs`, `Db.Table` and `Net` APIs with in-memory test fakes. `Float` is verified as
  IEEE 754, and functions taking capabilities are verified. A refuted contract is a W0500 warning with its
  counterexample (`writ check --verify`, and the LSP on open and save). A soundness fuzzer checks that no
  proved obligation ever fails at runtime (`WRIT_FUZZ=<n>` for longer runs). Programs do I/O through the `Console` and `Env` capabilities,
  and `writ run` interprets `main` with the real terminal, arguments, environment, files and HTTP. M8 has a
  Cranelift backend and an LLVM one (`--compiler llvm`, LLVM IR text compiled by clang): `writ build`
  compiles `main` (exact `Int`, strings, records, enums, lists, maps, lambdas, generics, interfaces, `var`
  parameters, every capability, reference counted) to a native
  executable, and `writ test --compiled` runs tests compiled, failing exactly where the interpreter does;
  both examples run compiled, and so do tests taking capabilities (the runtime has the interpreter's fakes).
  Lists, maps, sets and records are updated in place when unique, in compiled code and in the interpreter
  (`docs/design/codegen.md`). The standard
  library is designed (`docs/design/standard-library.md`, accepted); written in Writ so far: `Ord`, `Eq`,
  `Hash`, `Num`, sorting and searching, `Set`, a hashed `Map`, `Heap`, `Deque`, `SortedMap`, `std.text`
  distances, `std.math`, `SortedSet`, `std.graph` (traversals, Dijkstra, A*, topological sort, components), and `std.data` with `std.json`, whose
  `Json.decode<T>` checks refinements and invariants through derived `ToData`/`FromData` (fields renamed
  with `@data`), `std.csv`, `std.toml`, `std.encoding` (`Base64`, `Hex`), `std.time` (dates, instants, RFC 3339; `Data.Time`), a seeded `Rng` and `std.uuid`, `std.regex` (a linear-time Pike VM), `std.url`, `std.path`, `std.bits`, checksums, SHA-256 and HMAC, `std.ini`, `std.glob`, `std.diff`, `std.stats`, `std.bytes` (binary reader and writer), `std.semver`, `std.config`, `std.cache` (LRU, TTL), `std.testing` (`Testing.diff`), `std.tasks` (parallel work in processes; multi-core servers with `listen.workers`), `std.cli` (command lines into a record, with help), `std.resilience` (retry with backoff and jitter, token bucket, fixed window and GCRA limiters, circuit breaker; `clock.sleep`), `std.compress` (deflate, gzip, zlib), `std.yaml` (safe subset), `std.http` (router, typed requests, problems) with `Http.serve` and stateful `Http.serve_state` (an event loop with keep-alive in built programs, D181) over the `Net.Listen` capability, per-client rate limits (`Http.Limiter`), `std.net` addresses (IPv4/IPv6, CIDR, host:port; D280), DNS (`net.resolve`) and TCP client streams (`net.connect`, `Net.Reader`; D281) with scripted fakes, `std.websocket` (an RFC 6455 `ws://` client, frames, the server's upgrade response; D282), the `Log` and `Process` capabilities, and SQLite through the `Sql` capability (`std.sql`: bound parameters, rows decoded into records, constraint errors told apart; D178, D179). `examples/notes.writ` is a JSON API that builds to a native server. `benchmarks/todo-server/writ/app.writ` is a todo API over SQLite, compared there with Go and Rust versions. `Bytes` and the text API (`split`, `trim`, `replace`, `join`, ...) are in the prelude, and HTTP bodies are bytes. Functions and
  `while` loops can state a `decreases` measure, checked at runtime and proved by `writ verify`.
* **Your job:** iterate on the project, starting with **Iteration 1** in §5.
* **How:** work autonomously. Batch design questions instead of stopping on each one. Apply the recommended
  default, record it as *Provisional* in `docs/DECISIONS.md`, and report at the end of the iteration (§7).

---

## 1. The idea: why this language exists

For an AI writer, keystrokes are free. Three things are expensive:

* **context:** how much code must be loaded to understand one piece;
* **iterations:** rounds of compile, read the error, fix;
* **trust:** how a human who never reads the code knows it is right.

Every feature targets one of these three.

| Pillar | Meaning | Status |
|--------|---------|--------|
| **The signature is the whole truth** | Types, capabilities (effects), error types and contracts all live in the function header. A function is understood without reading its body or its callees. | Syntax done. Checking planned (M1–M5). |
| **One way to write anything** | The AST is the source of truth. The formatter defines the single canonical text. No macros, operator overloading, implicit conversions, inheritance, exceptions or shadowing. | Done in the parser, formatter and resolver (E0201). |
| **Invariants live in types** | Sum types, exhaustive `match`, no null, refinement types (`Int where 0..100`), linear types for resources. | Syntax for sum types and refinements done. Checking planned. Linear types not designed yet. |
| **Verification is first-class** | `requires` / `ensures` / `invariant` / `where` are proven by SMT where possible. Otherwise they become runtime checks and generated property tests. The pitch: proofs were too expensive for humans to write, but they are cheap for an AI. | Syntax done. M4–M5. |
| **The compiler is an agent API** | JSON diagnostics with stable codes and fixes, typed holes (`?`, `?name`), a semantic query interface, sub-second incremental builds. | Diagnostics and fixes done. Hole syntax done. Queries and incremental builds planned (M6). |
| **Content-addressed code** | Each definition is identified by the hash of its AST, and names are metadata. Renames become free and dependencies are pinned by hash. | Planned (M7). |
| **Deterministic, observable execution** | Time, randomness, network and file system are only reachable through capability parameters. Structured concurrency only. Record and replay. | Not started. |
| **A review layer for humans** | `intent` is mandatory on public items. A semantic diff shows changed contracts, capabilities and public types ("this change gives `billing` the `Net` capability"). | `intent` done. Semantic diff planned (M7). |

Intended memory model (not designed in detail yet): immutable values with compiler-managed reference
counting (Koka's Perceus approach), and linear types only for real resources such as files, sockets, locks
and transactions. There is no Rust-style borrow checker, because lifetimes cost a model too many iterations.

---

## 2. Repository tour

```
GRAMMAR.md            normative EBNF + design rules + diagnostic table + canonical-form rules
README.md             user-facing overview
docs/DECISIONS.md     decision log (append-only)
examples/*.writ       bank.writ, algorithms.writ; must stay canonical
src/
  lexer.rs            source -> tokens; newline/continuation rules; foreign-syntax fixes (&&, //, ;, ::, ' ')
  token.rs            TokenKind, keyword macro (Kw), quote()
  parser/mod.rs       Parser cursor, newline-mode stack, recovery, labelled `end` checks, naming checks
  parser/decl.rs      use, fn, record, enum, type, const, interface, impl, test; intent rules
  parser/expr.rs      blocks, statements, expressions, postfix, args (E0102), if / match / lambda
  parser/ty.rs        types and refinements
  parser/pattern.rs   match patterns
  ast.rs              AST; every node has a byte Span; serde-serialisable
  diagnostic.rs       codes, Diagnostic builder, JSON + human rendering, apply_fixes()
  fmt.rs              canonical printer; minimal parentheses; INLINE_WIDTH = 60
  naming.rs           lower_snake / UpperCamel checks and conversions
  resolve/            name resolution (M1): items.rs, scope.rs, walk.rs; see docs/DIAGNOSTICS.md
  types/              type checking (M2): ty.rs, env.rs, check.rs, exhaust.rs
  program.rs          std stubs + source files -> parse + resolve + type check; `writ check <dir>`, `--root`
  suggest.rs          edit distance for "did you mean" fixes
  main.rs             CLI: check | parse | tokens | fmt | fix
std/                  standard library stubs in Writ, compiled into the binary
scripts/check.sh      quality gate, also run by CI (.github/workflows/ci.yml)
tests/
  lexer.rs  parser.rs  diagnostics.rs  resolve.rs  types.rs  cli.rs  roundtrip.rs  common/mod.rs (helpers)
```

Commands:

```sh
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test   # quality gate
cargo run -- check examples/bank.writ --json
cargo run -- fmt --check examples/bank.writ
cargo run -- fix some_file.writ          # print the file with every mechanical fix applied
```

### Mechanics worth knowing before you touch the parser

* **Newlines.** Line breaks are handled in two places.
  * The **lexer** emits no `Newline` after a continuation token: binary operators except `<` and `>`, `,`,
    `.`, `=`, `->`, `=>`, an opening bracket, and `and`, `or`, `not`, `with`, `where`.
  * The **parser** keeps a stack of "are newlines significant?" modes (`Parser::with_newlines`). Delimited
    lists push `false` and blocks push `true`. That is what lets a multi-line lambda sit inside call
    arguments. Always change modes through `with_newlines` so the stack stays balanced when an error
    unwinds with `?`.
* **Errors.** `PResult<T> = Result<T, Reported>`. A diagnostic is always recorded *before* `Err(Reported)`
  is returned. `report()` caps the list at 100 diagnostics.
* **Recovery** has four levels:
  1. A broken statement is skipped by `recover_line()`, which stops *before* an `end`.
  2. A broken declaration is skipped by `recover_to_decl()` to the next declaration keyword at column 1.
  3. A broken `if` / `while` / `for` / lambda header resumes after `then` / `do` when that keyword is on
     the same line (`parse_condition`, `sync_past_on_line`).
  4. Otherwise the construct's label is pushed onto `orphan_ends`. `skip_orphan()` then swallows its
     `end <label>`, `else` and `case` lines instead of letting them close the enclosing block. Orphans are
     truncated when the block that owns them exits.
* **Labelled ends.** Use `expect_end(label)` for constructs. For declarations, use `expect_decl_end(name)`:
  it also extends a rename fix (E0106) to the `end` label, so applying the fix keeps them in sync.
* **Diagnostics.** Codes live in `diagnostic::codes`. `E00xx` are lexical and `E01xx` syntactic. Reserved
  ranges: `E02xx` name resolution, `E03xx` types, `E04xx` capabilities and effects, `E05xx` contracts and
  refinements, `Wxxxx` warnings (`Diagnostic::warning`, see D024). A fix is a list of `Edit { span, replacement }`.
  `apply_fixes` applies them all and skips overlapping edits.
* **Formatter.** `fmt.rs` prints from the AST only, never from the source text.
  * Parentheses come from `precedence()` plus the rule that `and` / `or` never mix.
  * An `if` or lambda is printed on one line only if the construct alone fits in 60 characters.
  * The canonical rules are in GRAMMAR.md §6.
* **Test helpers** (`tests/common`):
  * `parse_ok(src)` panics with the rendered diagnostics;
  * `codes(src)` returns the diagnostic codes;
  * `shape(module)` returns the AST as JSON without spans;
  * `in_fn(body)` wraps statements in a function.
* **Baseline.**
  * Robustness: the tests parse every prefix of each example, every single-token deletion and duplication,
    and 6,000 random mutations. The parser never panics or loops.
  * Performance: a 193,000-line file (5.9 MB) is checked in about 0.45 s by the release build.

---

## 3. Ground rules (do not break)

1. **`GRAMMAR.md` is normative.** Any syntax change updates the EBNF and the related sections (keywords,
   precedence, diagnostics table, canonical form) in the same commit.
2. **Diagnostic codes are stable.** Never reuse or renumber a code. Every new diagnostic gets:
   * a code in the right range;
   * a row in the diagnostics table: GRAMMAR.md §5 for syntax, or `docs/DIAGNOSTICS.md` for semantic codes
     (create that file in M1);
   * at least one test;
   * a machine-applicable fix whenever the fix is unambiguous.
3. **The parser never panics and never loops on any input.** New constructs are added to the fragment list
   of the random-mutation test (`tests/roundtrip.rs`).
4. **The formatter round-trips.** `parse(fmt(x))` must give the same AST as `x`, spans aside, and `fmt` must
   be idempotent. `examples/*.writ` must pass `writ fmt --check`.
5. **If the formatter can fix it, it is not an error.** Spacing, clause order, trailing commas and `use`
   order are normalised, not reported.
6. **Foreign syntax gets a targeted fix.** If models commonly emit something from another language, recognise
   it and suggest the Writ form instead of a generic parse error.
7. **JSON output is an API.** Only additive changes. Never rename or remove a field without bumping a
   `"format_version"` field (add one the first time you need it).
8. **Dependencies stay minimal.** Each new crate gets a line in `docs/DECISIONS.md` with its justification.
   `z3`, `cranelift` and `salsa`-style incremental crates are expected later; others need a reason.
9. **The quality gate passes before every commit.**

---

## 4. Known gaps and technical debt

Ranked by how much they will hurt the next milestones.

1. ~~**Error placeholders reuse real nodes.**~~ *Resolved in Iteration 1 (task 1.2, D021).*
   * A failed condition or scrutinee becomes `ExprKind::Hole(None)` (`placeholder()` in `parser/expr.rs`).
   * A missing parameter or field type becomes `TypeKind::Named { path: ["_"] }` (`expect_field_type` in
     `parser/decl.rs`).
   * A broken `for` header gives the loop variable `"_"`.

   A type checker would report bogus holes. Add `ExprKind::Error`, `TypeKind::Error` and
   `PatternKind::Error`, and use them instead. Later passes must skip them silently.
2. ~~**`List<Int>= y` fails**~~ *Resolved in task 1.3.* ("expected `>`, found `>=`") because the lexer produces `>=`. When the parser
   closes a generic list and meets `>=`, it should split the token.
3. ~~**Patterns cannot be module-qualified.**~~ *Resolved in task 1.3.* `case bank.Account { .. }` fails with "expected `then`, found
   `.`", while expressions accept `bank.Account { ... }`. Allow a lower-case module prefix when it is
   followed by `.UpperName`.
4. ~~**The formatter never wraps long lines.**~~ *Resolved: signatures, calls, list and record literals wrap
   at column 120 (D036, D166). Operator chains and long strings still run past it.*
5. **The formatter drops blank lines inside bodies.** Deliberate for now (Q6).
6. ~~**`writ fix` silently drops overlapping edits,**~~ *Resolved in task 1.3 (D022, D023).* and hitting the 100-diagnostic cap is silent too. Report
   both.
7. ~~**Only `error` severity exists.**~~ *Resolved in task 1.4 (D024).* Warnings are needed by M1 (unused imports, unused variables).
8. ~~**Columns count Unicode scalars.**~~ *Resolved in Iteration 10: `writ lsp` converts to UTF-16 code units (D084).*
9. **Interface method signatures do not require an `intent`** (Q7).
10. ~~**No shadowing** is part of the design but not enforced yet.~~ *Resolved in task 1.5 (E0201, D026).*
11. **Missing literal forms (intentional for now):** no string interpolation, raw or multi-line strings,
    tuples, map literals, or character type. See Q4 and Q5.
12. **Integer literals are not range-checked.** The width of `Int` is undecided (Q2).
13. ~~**`writ verify` proves partial correctness.**~~ *Resolved in Iteration 18: optional `decreases`
    clauses on functions and `while` loops are checked and proved (D117). Mutual recursion is not covered.*
14. **Compiled code does not cover everything yet:** `var self` methods called through an interface on a primitive or generic implementor are E0600 for `writ build` (primitives and generic types implement interfaces since D164–D165, functions with preconditions compile as values since D140). Every
    capability compiles; `Db` tables persist as log files when `WRIT_DB` names a directory (D161), in memory otherwise. Linking needs a C compiler,
    and a program using `Sql` also needs the system's `libsqlite3` (D179). `Net` speaks plain HTTP and
    raw TCP only: `https://` and `wss://` wait for TLS (D101, D112), which will run over `Net.Stream` (D281).
    `net.resolve` cannot be given a timeout (`getaddrinfo`); there is no UDP, no listening for raw TCP, and no
    `net.only(hosts)` narrowing yet. WebSocket servers have the upgrade response and frame helpers only:
    `Http.serve` cannot hand a connection over for frames (D282).

---

## 5. Roadmap

Each step ends green on the quality gate, with tests and docs updated.

### Iteration 1 (start here)

| # | Task | Done when |
|---|------|-----------|
| 1.1 | **Repo hygiene.** `git init`, commit the current state as the baseline. Add GitHub Actions CI running `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, and `writ fmt --check` on every example. Add `scripts/check.sh` running the same locally. | CI config present and `scripts/check.sh` passes locally. |
| 1.2 | **Error nodes** (debt #1). | No placeholder `Hole`, no `_` type paths, no `_` loop variable from recovery. `writ fmt` still refuses files with errors. Tests assert that recovery produces `Error` nodes. |
| 1.3 | **Parser debts** #2, #3, #6. | A test for each. `writ fix` prints "N fixes skipped (overlapping)" when that happens. A note diagnostic or stderr line appears when the cap is hit. |
| 1.4 | **Severity and warnings.** Add `Severity::{Error, Warning}` to `Diagnostic`, output it in JSON (`"severity"` already exists) and in human rendering. Warnings don't fail `check` unless `--deny-warnings` is set. | Tested. |
| 1.5 | **Name resolution (M1),** spec below. | The M1 acceptance criteria pass. |

### M1: Modules and name resolution

* A module is its file path relative to a source root: `src/bank/accounts.writ` is `bank.accounts`.
  `writ check <dir>` checks a whole tree. Single-file mode keeps working.
* Std library stubs are written in Writ (for example `std/prelude.writ`, `std/collections.writ`):
  `Int`, `Float`, `Bool`, `String`, `Unit`, `List<T>`, `Map<K, V>`, `Option<T>`, `Result<T, E>`. Body-less
  declarations need syntax first; see Q3.
* Resolve every name: module scope, parameters, `let` / `var`, `for` variables, `match` bindings, lambda
  parameters, record fields, enum variants (`Some` / `None` / `Ok` / `Err` via the prelude), `self` in
  methods, and `use` imports and aliases.
* New diagnostics:
  * `E0200` unknown name, with a "did you mean" fix based on edit distance;
  * `E0201` shadowing an existing binding (no shadowing in Writ);
  * `E0202` unknown type;
  * `E0203` ambiguous or conflicting import;
  * `E0204` unknown module;
  * `W0200` unused import, with a fix that removes it;
  * `W0201` unused variable.
* Output: give each declaration a stable `DefId`, and expose resolution as a side table (not a mutated AST)
  in `writ parse --json` under a new `"resolution"` key. This keeps the JSON change additive.
* Acceptance:
  * both examples resolve, with a std stub that covers what they use;
  * at least one test per diagnostic;
  * the fixes are applied correctly by `writ fix`.

### M2: Type checking

* Bidirectional checking with unification for generics. Signatures are mandatory; bodies are inferred.
* Records:
  * every field is required in a record literal;
  * `with` may only name existing fields;
  * field access must be valid.
* Sum types and exhaustive `match`. A missing arm is reported with a **fix that inserts the missing
  `case ... then ?` arms**, since typed holes are the agent workflow.
* `?` is only valid when the enclosing function's return type can absorb the error.
* Labelled arguments must match parameter names, with a fix for typos. Arity is checked.
* Interfaces and impls: method resolution, completeness of each impl, bound checking.
* Contracts must be `Bool`. `result` is only valid in `ensures`, and so is `old(e)`.
* Refinements are erased to their base type here. They are verified in M4 and M5.
* **Typed holes:** for each `?` / `?name`, report the expected type and the in-scope values whose type
  fits, in a `writ holes --json` command or as info diagnostics.

### M3: Capabilities (effects)

* Capability types (`Db.Read`, `Db.Write`, `Net`, `Clock`, `Fs`, `Random`) are declared in std. User code
  has no way to construct them: they only reach code through `main` or `test` parameters. Most of the
  enforcement then falls out of M2.
* `writ caps <fn> --json` lists the transitive capabilities each function needs.

### M4: Execution and runtime contracts

* A tree-walking interpreter, enough to run `test` blocks (`writ test`). It checks `requires`, `ensures`,
  `invariant` and refinements at runtime.
* Property-based test generation from refinements and `requires`.

### M5: Static verification

* Lower contracts and refinements to SMT-LIB2. Start by piping text to a `z3` / `cvc5` binary, before
  taking on a crate dependency.
* A proven obligation drops its runtime check. An unproven one reports a counterexample in the diagnostic.

### M6: Agent API

* `writ query --json`: callers, references, type at a position, capabilities, match sites of an enum.
* An LSP server.
* Incremental, per-definition recompilation (`salsa`-style).

### M7: Content addressing and review layer

* Hash each declaration's normalised, name-resolved AST.
* `writ diff <old> <new> --json`: changed contracts, capabilities, public types and intents. This is the
  human review surface.

### M8: Code generation

* Cranelift for fast debug builds; LLVM later behind `writ build --compiler llvm` (D095). Done: Writ IR,
  the Cranelift backend, `writ build`, `writ test --compiled` (D096-D098), heap values with reference
  counting and capabilities for `main` (D108), exact `Int` (D110), lambdas, generics, interfaces, `var`
  parameters and `Map` (D111), `Fs` (D112), capability fakes in tests (D114), hashed maps and sets
  (D115), in-place records (D118), functions as values (D119), `Net` (D121), earlier releases
  (D122), typed documents (D126), `Db` (D127), the LLVM backend through clang (D130). See
  `docs/design/codegen.md`.

---

## 6. Open design questions for Simon

When one blocks you, apply the **recommended default**, mark it *Provisional* in `docs/DECISIONS.md`, and
keep going. Simon will confirm or overturn them in batches.

| # | Question | Answer |
|---|----------|--------|
| Q1 | How should the formatter handle long lines? | Over **120** columns, one parameter or argument per line (D036). |
| Q2 | What is `Int`? | One integer type; the width comes from the refinement; unbounded `Int` is arbitrary precision (D037, D057). |
| Q3 | How are body-less declarations written? | `extern fn` and `extern type` (D025). |
| Q4 | Tuples? | No, records only (D038). |
| Q5 | String interpolation? | Yes, `f"text {expr}"` (D039). |
| Q6 | Keep blank lines inside bodies? | No (D040). |
| Q7 | Must interface methods have an `intent`? | Yes (D041). |
| Q8 | Shadowing? | Forbidden everywhere (D026, D034). |
| Q9 | Explicit generic instantiation in expressions? | No: annotate the binding (D058). |
| Q10 | Should `match` arms on enums from another module need qualification? | No (D027; D157 covers enums nested in imported types). |
| Q11–Q16 | `Fs`, `Db` and `Net` APIs | The recommended answers (D081, `docs/design/io-capabilities.md`). |
| Q17 | Should tests that take `Net` run by default now that its fake only answers stubs? | Yes: `--allow-net` is gone (D091). |
| Q18–Q22 | Code generation | Exact `Int` with an `i64` fast path (D099); non-atomic counts; a failed contract stops the program; monomorphisation; Cranelift first, LLVM later (D095). See `docs/design/codegen.md`. |
| Q23–Q40 | Standard library | Accepted (D100–D103): see `docs/design/standard-library.md`. Notably everything in Writ, crypto included (D101), and attributes for format options (D102). |
| Q41–Q54 | Algorithms and the package survey | Accepted (D105, D106): see `docs/design/standard-library-algorithms.md` and `standard-library.md`. Notably full autodiff tensors (CPU first) and Word/PowerPoint formats. |
| Q55 | Should lambdas share captured `var`s? | No: lambdas copy; changing a captured variable is E0206 (D168, D177). |
| Q56 | Labelled function types? | Not now: calls of function values need no labels (D169, D177). |
| Q57 | A way to fail with a message? | Yes: `fail(message)` in the prelude (D175). |
| Q58 | Break long operator chains? | Yes: in parentheses, one operand per line (D176). |
| Q59 | Foreign-function interface? | No, by design: everything comes from the compiler, runtime and interpreter (D191). |
| Q60 | Package manager? | No: one toolchain with a large standard library; unused runtime code is stripped at link time (D192, D193). |
| – | Termination, helper opacity, `binary_search` invariant | Optional `decreases`; contracts only; keep it (D104). |

## 7. Working agreement

* **Be autonomous and batch your questions.** Simon prefers reviewing a batch over being interrupted. Only
  stop for something irreversible or truly ambiguous with no reasonable default.
* **Make small, coherent commits,** one task each, using conventional commit messages (`feat(parser): ...`,
  `fix(lexer): ...`, `docs(grammar): ...`).
* **Follow the checklist** in `CLAUDE.md` when adding syntax or diagnostics.
* **Report at the end of each iteration,** in a short markdown summary:
  * what changed;
  * the new test count and whether the gate is green;
  * decisions taken, flagged *Provisional*;
  * open questions;
  * the proposed next iteration.
* **Keep `README.md` current:** test counts, performance numbers, and the "Not yet implemented" list.
