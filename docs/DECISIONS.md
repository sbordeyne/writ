# Design decisions

This log is append-only. Never rewrite an entry: supersede it with a new one that references it.

**Status values:**
* **Adopted:** in effect since v0.1.
* **Provisional:** a default applied to keep moving, awaiting Simon's confirmation.
* **Superseded by Dxxx:** replaced by a later entry.

| ID | Decision | Rationale | Status |
|----|----------|-----------|--------|
| D001 | Blocks are keyword-delimited and closed by a labelled `end` (`end withdraw`, `end if`, `end impl`). | Long-range bracket matching is a frequent generation failure. A wrong label is caught at the exact line, with a fix. | Adopted |
| D002 | Statements end at a newline. A line continues only after a continuation token (binary operator except `<` / `>`, `,`, `.`, `=`, `->`, `=>`, an opening bracket, `and`, `or`, `not`, `with`, `where`). Inside delimited lists newlines are ignored, except in nested blocks. | No semicolons, and no ambiguity about where a statement ends. | Adopted |
| D003 | No comments. Explanations are AST nodes: `intent "..."` on declarations, `note "..."` in blocks. `//` and `/* */` are rejected with a fix. | Explanations survive formatting and can be queried, so the codebase becomes the agent's memory. | Adopted |
| D004 | Case is syntax: values `lower_snake_case`, types and variants `UpperCamelCase`. Checked with rename fixes. | Removes the binding-versus-constructor ambiguity in patterns and record literals without name resolution. | Adopted |
| D005 | Calls with two or more arguments label every argument. | Prevents swapped-argument bugs, and calls read without the callee's signature. | Adopted |
| D006 | `and` / `or` never mix without parentheses. Comparisons and ranges are non-associative. | No precedence puzzles. | Adopted |
| D007 | No generic arguments in expression position. Instantiate through type annotations. | `<` is always a comparison in expressions, so there is no `a < b > c` ambiguity. | Adopted (see Q9 in HANDOFF.md) |
| D008 | If the formatter can fix it, it is not an error: clause order, trailing commas, spacing and `use` order are normalised. | The agent never spends a compile round on cosmetics. | Adopted |
| D009 | Types are mandatory at boundaries (parameters, fields, constants) and inferred inside bodies. | A signature is a complete contract; bodies stay short. | Adopted |
| D010 | `pub` items require a non-empty `intent`. | The review layer and the codebase-as-memory depend on it. | Adopted |
| D011 | No `module` header: a file's path is its module path. | One source of truth. | Adopted |
| D012 | Capabilities are ordinary parameter types. No capability parameter means no effect. | Effects are visible in the signature with a single mechanism. | Adopted (enforcement in M3) |
| D013 | Function declarations put `do` alone on its own line, after the signature and clauses. | Adding a clause never moves `do`, so diffs stay minimal. | Adopted |
| D014 | An `if` or lambda is printed on one line only when every branch is a single expression with no nested block, and the construct alone is at most 60 characters. | A deterministic layout that does not depend on context. | Adopted |
| D015 | No tuples. Use records. | One way to group values, with named fields. | Provisional (Q4) |
| D016 | An enum variant has either no payload, one positional payload, or named fields. | Consistent with D005: more than one value means names. | Adopted |
| D017 | `_` is only a wildcard (patterns, `for _ in`). Identifiers cannot start with `_`. | Unused variables are reported by the checker, not hidden by a naming trick. | Adopted |
| D018 | `else if` must be on one line. `else` followed by a line break and `if` is a nested `if`. | Keeps `if` chains under a single `end if` with no ambiguity. | Adopted |
| D019 | Record literals are only recognised after a constructor path (an upper-case final segment). | Blocks never start with `{`, so there is no struct-literal-versus-block ambiguity. | Adopted |
| D020 | Dependencies: `serde`, `serde_json` (with `preserve_order`, so JSON keys keep a stable, readable order). | Minimal footprint. | Adopted |
| D021 | Parse failures become dedicated `Error` nodes (`ExprKind::Error`, `TypeKind::Error`, `PatternKind::Error`, serialised as `"error"`), and a `for` whose header cannot be recovered has `"var": null`. Later passes skip them silently. The formatter prints them as `<error>`, which never parses. | Placeholders that reuse real nodes (`?`, a `_` type, a `_` loop variable) would make the checker report bogus holes and names. New JSON values only, no renamed or removed fields. | Provisional |
| D022 | `writ fix` applies each fix whole or not at all. A fix whose edit overlaps an edit already accepted is skipped and counted ("N fixes skipped (overlapping)"). Identical edits are not a conflict. Two insertions at the same point are a conflict. | A half-applied fix can leave the file worse than before; a second `writ fix` run picks up the skipped ones. | Provisional |
| D023 | Past 100 diagnostics, the first 100 by position are kept. JSON output gains `"truncated": bool`; human output ends with a `note:` line. | The agent must know the list is incomplete. The JSON change is additive. | Provisional |
| D024 | Diagnostics have a severity, `error` or `warning`. Warnings never fail `check`, `parse` or `fix` unless `--deny-warnings` is set, and never stop `fmt`. JSON `"ok"` follows the same rule. | Warnings (unused imports and variables) must not block the agent's loop, while CI can still deny them. | Provisional |
| D025 | Body-less declarations (Q3): `extern fn name(...) -> T` with its clauses and no body, plus `extern type Name<T>` for opaque types such as `Int` or `List<T>`. `intent` is required when `pub`. | The standard library is written in Writ, and its primitive types and functions have no Writ definition. `extern type` extends the Q3 default, which only covered functions. | Provisional (Q3) |
| D026 | No shadowing (Q8): a binding may not reuse any name already visible, including module-level functions, constants, imports and prelude values, in nested blocks too (E0201). Sibling scopes (two `match` arms, two branches) may reuse a name. | One name, one meaning, anywhere in a body. | Provisional (Q8) |
| D027 | Scopes: the prelude (`std.prelude`) is implicit and overridable by a module's own items and imports. A module sees its own enums' variants unqualified. Importing an enum does not import its variants. In patterns only, an unqualified constructor is also looked up among the variants of every enum in scope; two matches are E0203. | Approximates Q10 without types: M2 can narrow it to the scrutinee's type. | Provisional (Q10) |
| D028 | Name resolution is a side table, never an AST mutation. DefIds are strings: `module::Name`, `module::Owner::name`, `local:<byte offset>`, `builtin::result`. | Names are stable across unrelated edits and readable in JSON. Content hashes replace them in M7. | Provisional |
| D029 | Name resolution only runs on files without syntax errors, and failed lookups into a module with syntax errors stay silent. | A syntax error must not cascade into bogus unknown-name errors. | Provisional |
| D030 | Resolution stops at the head of a type path (`Db.Write` resolves `Db`) and at the first value member (`account.balance` resolves `account`). | Members depend on types: M2 checks them. Capability types like `Db.Write` are designed in M3. | Provisional |
| D031 | W0201 (unused variable) covers `let`, `var`, `for` variables and pattern bindings, not function or lambda parameters. | A parameter is part of a signature or of an interface contract. | Provisional |
| D032 | `writ check <dir>` treats the directory as a source root (`a/b.writ` is module `a.b`). A single file is its own module, named after its file stem, and sees only the standard library. The standard library stubs are compiled into the binary from `std/*.writ`. | One file keeps working with no setup; a tree gets cross-module imports. | Provisional |
| D033 | Nested types: `type Owner.Name = ...` or `extern type Owner.Name` declares a type inside a type of the same module, written `Owner.Name` everywhere (`Db.Write`, `Db.Error`). One level only. Supersedes D030 for type paths. | Capabilities and error types belong to their owner type; reuses the alias and extern-type machinery. | Adopted (Simon) |
| D034 | No shadowing of any kind (D026 confirmed). | Shadowing causes LLM bugs. | Adopted (Simon) |
| D035 | `writ check`, `fix` and `parse` take `--root <dir>`: the file is checked as a module of that source root, so it sees its sibling modules. | Single-file workflows inside a project (D032) no longer report sibling imports as unknown. | Adopted (Simon) |
| D036 | Long lines (Q1): when a function signature or a call, measured alone, is over 120 columns, each parameter or argument goes on its own line, indented by 4, with no trailing comma, and `)` on its own line. | Deterministic layout that depends on the construct only, like D014. | Adopted (Simon) |
| D037 | `Int` (Q2) is the only integer type the reader sees. The compiler chooses its machine width from its refinement (`Int where 0..256` fits in 8 bits). An `Int` with no bounding refinement is 64-bit signed and overflow traps. | Keeps types simple for the reader. The default for an unbounded `Int` is provisional. | Adopted (Simon); unbounded default Provisional |
| D038 | No tuples, only records (Q4). Supersedes D015's status. | One way to group values, with named fields. | Adopted (Simon) |
| D039 | String interpolation (Q5) is Python f-string style: `f"total: {amount + fee}"`, with `{{` and `}}` for literal braces. | Readable, and familiar to every model. | Adopted (Simon) |
| D040 | No blank lines inside bodies (Q6): the canonical form has none; use `note` to separate steps. | One canonical layout. | Adopted (Simon) |
| D041 | Interface methods require an `intent` (Q7), since they are public API. | The review layer reads intents. | Adopted (Simon) |
