# Semantic diagnostics

Syntax diagnostics (`E00xx`, `E01xx`) are listed in [GRAMMAR.md §5](../GRAMMAR.md). This file lists the
codes reported after parsing. Codes are stable and never reused.

Name resolution only runs on a file without syntax errors, so a typo never causes a cascade of bogus
"unknown name" errors.

```mermaid
flowchart LR
    src[source files] --> parse
    std[std stubs] --> parse
    parse -->|syntax errors| report
    parse -->|clean AST| items[collect items per module]
    items --> scope[build each module's scope: prelude, own items, imports]
    scope --> walk[walk bodies and resolve every name]
    walk --> report[diagnostics + resolution side table]
```

## Name resolution (M1)

| Code | Severity | Rule | Fix provided |
|------|----------|------|--------------|
| `E0200` | error | Unknown name: a value, constructor, record field, variant, or an item of a module. Also a private item used from another module, and `self` outside a method or record invariant. | replace with the closest name in scope, when exactly one is close |
| `E0201` | error | A binding shadows a name already visible: a variable, parameter, function, constant or import. Writ has no shadowing, even in nested blocks. | – |
| `E0202` | error | Unknown type | replace with the closest type in scope, when exactly one is close |
| `E0203` | error | Conflicting or ambiguous name: an import that clashes with a declaration or with another import, or an unqualified pattern constructor that is a variant of several enums in scope | – |
| `E0204` | error | Unknown module, in a `use` or as a path prefix | replace with the closest module, when exactly one is close |
| `E0205` | error | Duplicate definition in one scope: two items, two fields of a record or variant | – |
| `W0200` | warning | Unused import | remove the `use` line |
| `W0201` | warning | Unused variable: `let`, `var`, a `for` variable or a pattern binding. Parameters are part of a signature and are never reported. | replace a pattern or loop binding with `_`; a `let` has no automatic fix, since removing it could drop a side effect |

Warnings do not fail `writ check` unless `--deny-warnings` is given.

## Scopes

* Every module implicitly sees the public items of `std.prelude`: `Int`, `Float`, `Bool`, `String`, `Unit`,
  `List`, `Option` (`Some`, `None`), `Result` (`Ok`, `Err`), and the refinement predicates `sorted` and
  `nonempty`. A module's own items and its imports override the prelude.
* A module sees all of its own items, public or not, including the variants of its own enums, unqualified.
* `use a.b.Item` imports one item. `use a.b` imports the module as `b`, so its items are written `b.Item`.
  Importing an enum does not import its variants: write `Enum.Variant`. In a `match` pattern, an
  unqualified variant is also looked up among the variants of every enum in scope.
* A nested type is written `Owner.Name` (`Db.Write`). Its owner must be declared in the same module.
* Members of values (`account.balance`, `items.len()`) depend on types and are checked by the type checker.

## Resolution output

`writ parse --json` adds a `"resolution"` object (or `null` when the file has syntax errors):

* `defs`: the module's declarations: items, variants, fields and methods, each with a stable `id`;
* `locals`: parameters, variables, pattern bindings and type parameters;
* `references`: every resolved name, with its span and the `id` it points to.

| Definition | `id` format | Example |
|------------|-------------|---------|
| Module-level item | `module::Name` | `bank::withdraw` |
| Variant, field, method | `module::Owner::name` | `bank::WithdrawError::AccountFrozen` |
| Local binding | `local:<byte offset>` | `local:812` |
| `result`, `old` in `ensures` | `builtin::name` | `builtin::result` |
| Module | its path | `std.collections` |
