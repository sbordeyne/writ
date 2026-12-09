# Writ — working rules for Claude

Writ is a compiled language designed for AI authors and human review through contracts. This crate is the
front end: lexer, parser, AST, diagnostics with fixes, formatter and CLI.

* **Context and roadmap:** `HANDOFF.md`
* **Normative grammar:** `GRAMMAR.md`
* **Decision log:** `docs/DECISIONS.md` (append-only)

## Commands

```sh
scripts/check.sh   # quality gate (fmt, clippy, tests, canonical examples); run before every commit; CI runs it too
cargo run -- check <file|dir|-> [--json]
cargo run -- fmt <file> [--check|--write]
cargo run -- fix <file> [--write]
cargo run -- parse <file> --json
```

## Invariants

* Any syntax change updates `GRAMMAR.md` in the same commit.
* Diagnostic codes are stable and never reused. The ranges are:
  * `E00xx` lexical
  * `E01xx` syntax
  * `E02xx` names
  * `E03xx` types
  * `E04xx` effects
  * `E05xx` contracts
  * `E06xx` native code (`writ build`)
  * `Wxxxx` warnings
* The parser never panics or loops on any input. Don't index into `toks` past `Eof`, and don't call
  `unwrap()` on anything that depends on user input.
* `parse(fmt(x))` gives the same AST as `x`, spans aside. `fmt` is idempotent. `examples/*.writ` are canonical.
* If the formatter can fix it, it is not an error.
* JSON output only changes additively.
* No new dependency without a line in `docs/DECISIONS.md`.

## Parser conventions

* Return `PResult<T>`. Call `self.report(diag)` (or `self.unexpected(&[...])`) *before* returning
  `Err(Reported)`.
* Change newline significance only through `self.with_newlines(bool, |p| ...)`. Delimited lists use
  `false`; blocks use `true` (`parse_block` does this itself).
* Close constructs with `expect_end("if" | "match" | ...)` and declarations with `expect_decl_end(&name)`.
* A construct whose header can fail should resync with `sync_past_on_line(kw)`, or push its label onto
  `orphan_ends` so its `end` is skipped (see `parse_condition`).
* Name checks go through `expect_lower` / `expect_upper`, which already attach rename fixes.

## Checklist: adding or changing syntax

1. Update the EBNF in `GRAMMAR.md`, plus keywords (§2.3), precedence (§4) and canonical form (§6) if they
   are affected.
2. Lexer and tokens: a new keyword goes in the `keywords!` macro in `token.rs`. A continuation token goes in
   `is_continuation`.
3. Add the AST node in `ast.rs`, deriving `Serialize` with `rename_all = "snake_case"`.
4. Write the parser code, with recovery.
5. Update the formatter, plus `precedence()` and `is_simple()` in `fmt.rs` if they are affected.
6. Write tests:
   * parser shape (`tests/parser.rs`);
   * round-trip (`tests/roundtrip.rs`);
   * diagnostics (`tests/diagnostics.rs`);
   * a fragment in `parser_survives_random_mutations`.
7. Use the construct in an example if it is a mainstream feature, and keep the example canonical.

## Checklist: adding a diagnostic

1. Pick the next free code in the right range and add a constant in `diagnostic::codes`.
2. Write a message that says what is wrong, a `help` that says what to write instead, and a fix (edits)
   when it is unambiguous.
3. Add a row to the diagnostics table: GRAMMAR.md §5 for syntax, `docs/DIAGNOSTICS.md` for semantic codes.
4. Add a test asserting the code, and the fixed output when there is a fix.

## Style

* Diagnostics speak to an agent: precise, actionable, no jargon without the fix.
* Write module doc comments (`//!`) for every file, and keep them current.
* Prefer small, well-named functions over long matches with inline logic.
