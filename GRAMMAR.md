# Writ grammar — v0.1

Writ is a compiled, statically typed language designed to be **written by AI agents and reviewed by humans
at the level of contracts**. This document is the normative grammar implemented by the reference
parser in `src/`.

Notation is EBNF:

| Notation      | Meaning                                                                 |
|---------------|-------------------------------------------------------------------------|
| `"x"`         | literal token                                                           |
| `A B`         | sequence                                                                |
| `A \| B`      | alternative                                                             |
| `[ A ]`       | optional                                                                |
| `{ A }`       | zero or more                                                            |
| `( A )`       | grouping                                                                |
| `~`           | any number of `NL` tokens may appear here (a line break is allowed)     |
| `UPPER_CASE`  | token produced by the lexer                                             |

---

## 1. Design rules the grammar encodes

Each rule exists because it removes a class of mistakes that language models make, or because it makes
the code checkable from a small window of context.

| Rule | Why it helps an AI writer |
|------|---------------------------|
| Blocks are delimited by keywords and closed by a **labelled `end`** (`end withdraw`, `end if`). | Long-range bracket matching is a classic generation failure. A wrong label is caught at the exact line, with a fix. |
| Statements end at a **newline**; a line continues only if it ends with an operator, `,`, `.` or an opening bracket. | No semicolons to forget, and no ambiguity about where a statement ends. |
| **No comments.** Explanations are AST nodes: `intent "..."` on declarations, `note "..."` inside blocks. | Explanations survive formatting, attach to a definition, and can be queried. The codebase becomes the agent's long-term memory. |
| **Case is syntax**: values are `lower_snake_case`, types and variants are `UpperCamelCase`. | Removes the binding-versus-constructor ambiguity in patterns and record literals without name resolution. |
| Calls with two or more arguments must **label every argument**, except calls of a function value held in a local (`combine(acc, x)`), whose type names no parameters. | Prevents swapped-argument bugs (`transfer(a, b)`), and makes the call readable without the callee's signature. |
| **No precedence puzzles**: `and`/`or` never mix without parentheses; comparisons and ranges don't chain. | The meaning of an expression never depends on a precedence table the model half-remembers. |
| Types are **mandatory at boundaries** (parameters, fields, constants) and inferred inside bodies. | A signature is a complete contract; bodies stay short. |
| **No generic arguments in expressions** (`parse<Int>(s)` is not valid). | `<` is only ever a comparison in expressions, so there is no `a < b > c` ambiguity. Use a type annotation instead. |
| **If the formatter can fix it, it is not an error.** Clause order, trailing commas, spacing, blank lines and `use` order are normalised by `writ fmt`. | The agent never spends a compile round on cosmetics. |
| Common syntax from other languages (`&&`, `!`, `;`, `//`, `'str'`, `::`, `+=`) is **recognised and rejected with a fix**. | Models trained on C-family code will emit these. The error teaches the Writ form instead of producing a confusing parse error. |

---

## 2. Lexical grammar

### 2.1 Source text

Source files are UTF-8. Outside string literals only ASCII is allowed. Spaces, tabs and carriage returns
separate tokens and are otherwise ignored. Indentation is not significant: the formatter defines it.

### 2.2 Newlines

The lexer turns line breaks into `NL` tokens with three rules:

1. Consecutive line breaks collapse into a single `NL`. Blank lines carry no meaning.
2. No `NL` is emitted at the start of the file.
3. **Continuation.** No `NL` is emitted after a token that cannot end a statement:
   `( [ { , . .. : = -> => == != <= >= + - * / %` and the keywords `and or not with where`.
   (`<` and `>` are excluded because they also close generic argument lists.)

The parser then applies one more rule:

4. **Delimited lists ignore newlines.** Inside `( )`, `[ ]`, `{ }` and generic `< >`, `NL` tokens are
   skipped. Any `Block` nested inside them (a lambda, `if` or `match` body) makes newlines significant again
   until the block ends.

### 2.3 Identifiers and keywords

```ebnf
IDENT        = LETTER { LETTER | DIGIT | "_" } ;          (* ASCII only *)
LOWER_IDENT  = IDENT starting with "a".."z" ;             (* values, functions, fields, modules *)
UPPER_IDENT  = IDENT starting with "A".."Z" ;             (* types, variants, interfaces *)
LETTER       = "a".."z" | "A".."Z" ;
DIGIT        = "0".."9" ;
```

A lone `_` is the wildcard token. Identifiers cannot start with `_`.

Naming conventions are part of the language (diagnostic `E0106`):

* `lower_snake_case`: `[a-z][a-z0-9]*(_[a-z0-9]+)*`. Used for functions, parameters, variables, fields,
  constants and refinement predicates.
* `UpperCamelCase`: `[A-Z][A-Za-z0-9]*`. Used for types, variants, interfaces and type parameters.

Reserved keywords:

```
and as assert break case const continue decreases do else end ensures enum extern false fn for if impl
in intent interface invariant let match not note or pub record requires return self test then
true type use var where while with
```

`result` and `old` are ordinary identifiers that the checker gives meaning inside `ensures`.

### 2.4 Literals

```ebnf
INT          = DEC_INT | "0x" HEX { HEX | "_" } | "0b" BIN { BIN | "_" } ;
DEC_INT      = "0" | ( "1".."9" { DIGIT | "_" } ) ;     (* no leading zeros *)
FLOAT        = DEC_DIGITS "." DEC_DIGITS [ EXPONENT ] | DEC_DIGITS EXPONENT ;
EXPONENT     = ( "e" | "E" ) [ "+" | "-" ] DEC_DIGITS ;
STRING       = '"' { CHAR | ESCAPE } '"' ;               (* single line *)
ESCAPE       = "\n" | "\t" | "\r" | "\0" | "\\" | '\"' | "\u{" HEX { HEX } "}" ;
FSTRING      = 'f"' { CHAR | ESCAPE | "{{" | "}}" | "{" Expr "}" } '"' ;   (* single line *)
```

* An `_` in a number must sit between two digits (`1_000_000`).
* `1..10` is `INT .. INT`, not a float: a `.` only starts a fraction when a digit follows it.
* Strings cannot span lines. Use `\n`.
* There are no negative literals. `-5` is unary minus applied to `5`.
* An f-string interpolates expressions, Python style: `f"total: {amount + fee}"`. `{{` and `}}` stand for
  literal braces. An interpolation may contain string literals and braces, but not a line break.

### 2.5 Holes

```ebnf
HOLE         = "?" ;                 (* anonymous typed hole, in expression position *)
HOLE_NAMED   = "?" LOWER_IDENT ;     (* named hole, no space: ?todo *)
```

A hole marks code the agent has not written yet. The rest of the program still parses (and later
type-checks), and the checker reports the type each hole must have. In postfix position, `?` is the
error-propagation operator instead (`f(x)?`).

### 2.6 Operators and punctuation

```
(  )  [  ]  {  }  ,  .  ..  :  ->  =>  =  ==  !=  <  <=  >  >=  +  -  *  /  %  ?  _  @
```

### 2.7 Foreign syntax (rejected with a fix)

| Written | Diagnostic | Suggested fix |
|---------|-----------|---------------|
| `// ...`, `/* ... */` | `E0005` comments are not part of Writ | `note "..."` (in a block) or `intent "..."` (on a declaration) |
| `&&`, `\|\|`, `!x` | `E0006` | `and`, `or`, `not x` |
| `;` | `E0006` | delete; statements end at a newline |
| `'text'` | `E0006` | `"text"` |
| `a::b` | `E0006` | `a.b` |
| `x += 1` (and `-= *= /= %=`) | `E0006` | `x = x + 1` |

---

## 3. Syntactic grammar

### 3.1 Files and declarations

A file is a module; its path determines the module name. There is no `module` header.

```ebnf
File          = ~ { ( Use | Decl ) ( NL | EOF ) ~ } EOF ;

Use           = "use" Path [ "as" IDENT ] ;
Path          = IDENT { "." IDENT } ;

Decl          = [ "pub" ] ( FnDecl | ExternDecl | RecordDecl | EnumDecl | TypeAlias | ConstDecl
                          | InterfaceDecl )
              | ImplDecl
              | TestDecl ;
```

### 3.2 Functions

```ebnf
FnDecl        = FnSig ~ "do" Block "end" LOWER_IDENT ;          (* label = function name *)

FnSig         = "fn" LOWER_IDENT [ GenericParams ] Params
                [ ~ "->" Type ]
                { ~ Clause } ;
Clause        = "requires" Expr                                 (* precondition  *)
              | "ensures" Expr                                  (* postcondition; may use `result`, `old(e)` *)
              | "decreases" Expr                                (* termination measure; at most one *)
              | "intent" STRING ;                               (* why this exists; at most one *)

Params        = "(" [ Param { "," Param } [ "," ] ] ")" ;
Param         = [ "var" ] "self"                                (* first parameter of a method only *)
              | [ "var" ] LOWER_IDENT ":" Type ;                (* type is mandatory *)

GenericParams = "<" GenericParam { "," GenericParam } [ "," ] ">" ;
GenericParam  = UPPER_IDENT [ ":" Type { "+" Type } ] ;         (* bounds *)
```

```ebnf
ExternDecl    = "extern" ( FnSig                                (* no body *)
                         | "type" TypeDeclName [ GenericParams ] [ ~ "intent" STRING ] ) ;
```

`extern` declares something the compiler or runtime provides: the standard library's primitive types
and functions, and later foreign functions. An `extern fn` is a signature with its clauses and no body.
An `extern type` is opaque: it has no fields or variants that Writ code can see. An `impl` can declare
`extern fn` methods, which is how the standard library gives methods to its extern types.

A type declared as `Owner.Name` is nested in the type `Owner`, which must be declared in the same module.
It is written `Owner.Name` everywhere, for example the capability `Db.Write` or the error type `Db.Error`.
Records, enums, type aliases and extern types can be nested; the `end` label is the nested name alone
(`record Net.Response` ... `end Response`). A variant of a nested enum is written `Fs.Error.NotFound`.

A function with no `->` returns `Unit`.

**Mutation is in the signature.** Values are immutable. A method that changes its receiver declares
`var self`, and a function that changes an argument declares it `var`: the new value is written back into
the caller's binding, which must itself be a `var`. Nothing else can change a value the caller holds. Capabilities (for example `Db.Write`) are ordinary parameter
types. A function can only perform an effect if a capability for it is passed in, so the signature lists
every effect.

### 3.3 Data types

```ebnf
RecordDecl    = "record" TypeDeclName [ GenericParams ] NL
                { RecordItem NL }
                "end" UPPER_IDENT ;
RecordItem    = "intent" STRING
              | "invariant" Expr                                (* may use `self` *)
              | { Attribute NL } LOWER_IDENT ":" Type ;
Attribute     = "@" LOWER_IDENT "(" [ AttrArg { "," AttrArg } ] ")" ;   (* encoding only *)
AttrArg       = LOWER_IDENT ":" ( STRING | INT | FLOAT | "true" | "false" ) ;

EnumDecl      = "enum" TypeDeclName [ GenericParams ] NL
                { EnumItem NL }
                "end" UPPER_IDENT ;
EnumItem      = "intent" STRING | Variant ;
Variant       = UPPER_IDENT [ "(" Type ")"                      (* at most one positional payload *)
                            | "{" FieldDecl { "," FieldDecl } [ "," ] "}" ] ;
FieldDecl     = LOWER_IDENT ":" Type ;

TypeAlias     = "type" TypeDeclName [ GenericParams ] "=" Type [ ~ "intent" STRING ] ;
TypeDeclName  = [ UPPER_IDENT "." ] UPPER_IDENT ;              (* `Owner.Name`: a nested type *)
ConstDecl     = "const" LOWER_IDENT ":" Type "=" Expr [ ~ "intent" STRING ] ;
```

### 3.4 Interfaces, implementations, tests

```ebnf
InterfaceDecl = "interface" UPPER_IDENT [ GenericParams ] NL
                { ( "intent" STRING | FnSig ) NL }              (* signatures only, no bodies *)
                "end" UPPER_IDENT ;

ImplDecl      = "impl" [ GenericParams ] Type [ "for" Type ] NL (* `impl Iface for Target` or `impl Target` *)
                { [ "pub" ] ( FnDecl | "extern" FnSig ) NL }
                "end" "impl" ;

TestDecl      = "test" STRING [ Params ] "do" Block "end" "test" ;   (* params: capabilities only *)
```

Inside an interface, the type name `Self` stands for the type implementing it (`fn compare(self, other:
Self) -> Ordering`); inside an `impl`, for the target type. An interface whose methods mention `Self`
beyond the receiver can only bound a type parameter (`T: Ord`), never be the type of a value (E0315).

### 3.5 Types and refinements

```ebnf
Type          = BaseType [ "where" Refinement ] ;
BaseType      = TypePath [ "<" Type { "," Type } [ "," ] ">" ]
              | "fn" "(" [ Type { "," Type } ] ")" "->" Type ;
TypePath      = { IDENT "." } UPPER_IDENT ;                     (* last segment is a type name *)

Refinement    = RefineUnary { "and" RefineUnary }               (* all must hold *)
              | RefineUnary { "or"  RefineUnary } ;             (* at least one holds *)
RefineUnary   = "not" RefineUnary | RefineAtom ;
RefineAtom    = CmpOp Additive                                  (* Int where > 0          *)
              | RangeBound ".." RangeBound                      (* Int where 0..100       *)
              | LOWER_IDENT [ Args ]                            (* List<T> where nonempty *)
              | "(" Refinement ")" ;
RangeBound    = [ "-" ] ( INT | FLOAT ) | LOWER_IDENT ;
```

The subject of a refinement is implicit: `Money where >= 0` constrains the value of type `Money`.
In `fn(A) -> B where P`, the refinement applies to `B`.

### 3.6 Blocks and statements

```ebnf
Block         = ~ [ Stmt { NL Stmt } ] ~ ;   (* ends at the enclosing construct's keyword: end / else / case *)

Stmt          = ( "let" | "var" ) LOWER_IDENT [ ":" Type ] "=" Expr     (* let: immutable, var: mutable *)
              | Place "=" Expr
              | "return" [ Expr ]
              | "break"
              | "continue"
              | "while" Expr { ~ "invariant" Expr } [ ~ "decreases" Expr ] ~ "do" Block "end" "while"
              | "for" ( LOWER_IDENT | "_" ) "in" Expr { ~ "invariant" Expr } ~ "do" Block "end" "for"
              | "assert" Expr
              | "note" STRING
              | Expr ;

Place         = ( LOWER_IDENT | "self" ) { "." LOWER_IDENT } ;
```

A loop `invariant` holds before the first iteration and after every iteration; `writ test` checks it at
runtime and `writ verify` proves it. In an invariant of a `for` over a range, the loop variable is the next position: `lo` on entry, `i + 1`
after the iteration with `i`, and `hi` after the loop. In a `for` over a list it is an item, so the
invariants cannot mention it (E0500).

A `decreases` measure is an `Int` that proves termination (D117). On a `while`, it is at least 0 whenever
an iteration starts and lower than at the start of the previous one. On a function, it is at least 0 on
entry, and each call the function makes to itself (directly, not through a lambda) gives a lower one. `writ
test` and compiled code check this at runtime; `writ verify` proves it. A `for` loop always ends and takes
no `decreases` (E0110).

The value of a block is the value of its last statement if that statement is an expression. This is
how a function returns without `return`.

### 3.7 Expressions

```ebnf
Expr          = Logic [ "=>" Expr ] ;                         (* implication, right-associative *)
Logic         = NotExpr { "and" NotExpr }
              | NotExpr { "or"  NotExpr } ;                   (* never mixed without parentheses *)
NotExpr       = "not" NotExpr | Compare ;
Compare       = Range [ CmpOp Range ] ;                       (* non-associative *)
CmpOp         = "==" | "!=" | "<" | "<=" | ">" | ">=" ;
Range         = Additive [ ".." Additive ] ;                  (* half-open, non-associative *)
Additive      = Multiplicative { ( "+" | "-" ) Multiplicative } ;
Multiplicative= Unary { ( "*" | "/" | "%" ) Unary } ;
Unary         = "-" Unary | Postfix ;

Postfix       = Primary { Args                                (* call                    *)
                        | "." IDENT                           (* field / method          *)
                        | "?"                                 (* propagate an Err / None *)
                        | RecordBody                          (* only after a constructor path, see below *)
                        | "with" RecordBody } ;               (* copy with fields replaced *)

Args          = "(" [ Arg { "," Arg } [ "," ] ] ")" ;
Arg           = [ LOWER_IDENT ":" ] Expr ;
RecordBody    = "{" [ FieldInit { "," FieldInit } [ "," ] ] "}" ;
FieldInit     = LOWER_IDENT [ ":" Expr ] ;                    (* `{ balance }` is `{ balance: balance }` *)

Primary       = INT | FLOAT | STRING | FSTRING | "true" | "false"
              | IDENT | "self" | HOLE | HOLE_NAMED
              | "(" Expr ")"
              | "[" [ Expr { "," Expr } [ "," ] ] "]"
              | IfExpr | MatchExpr | Lambda ;

IfExpr        = "if" Expr "then" Block
                { "else" "if" Expr "then" Block }
                [ "else" Block ]
                "end" "if" ;

MatchExpr     = "match" Expr ~
                MatchArm { MatchArm }
                "end" "match" ;
MatchArm      = "case" Pattern [ "if" Expr ] "then" Block ;

Lambda        = "fn" "(" [ LambdaParam { "," LambdaParam } [ "," ] ] ")" [ "->" Type ]
                "do" Block "end" "fn" ;
LambdaParam   = LOWER_IDENT [ ":" Type ] ;                    (* types may be inferred inside bodies *)
```

**`else if`.** `else if` must be written on one line. An `else` followed by a line break and then `if`
starts a nested `if`, which needs its own `end if`.

**Record literals.** A `RecordBody` directly after an expression is a record literal only when that
expression is a *constructor path*: an `UPPER_IDENT`, optionally qualified (`Account`, `WithdrawError.Frozen`,
`bank.Account`). Blocks never start with `{`, so `if ready then` can never be misread as a literal.

### 3.8 Patterns

```ebnf
Pattern       = "_"
              | [ "-" ] ( INT | FLOAT ) | STRING | "true" | "false"
              | LOWER_IDENT                                   (* binds a variable *)
              | CtorPath [ "(" Pattern ")"
                         | "{" [ FieldPat { "," FieldPat } [ "," ] ] [ ".." ] "}" ] ;
CtorPath      = { LOWER_IDENT "." } UPPER_IDENT { "." UPPER_IDENT } ;   (* module prefix first *)
FieldPat      = LOWER_IDENT [ ":" Pattern ] ;                 (* `{ limit }` binds `limit` *)
```

`..` in a field pattern explicitly ignores the remaining fields. Without it, every field must be listed.

---

## 4. Operator precedence

From loosest to tightest:

| Level | Operators | Associativity |
|------:|-----------|---------------|
| 1 | `=>` | right |
| 2 | `and`, `or` | left, never mixed without parentheses |
| 3 | `not` | prefix |
| 4 | `==` `!=` `<` `<=` `>` `>=` | none (no chaining) |
| 5 | `..` | none |
| 6 | `+` `-` | left |
| 7 | `*` `/` `%` | left |
| 8 | `-` | prefix |
| 9 | call `()`, field `.`, `?`, record literal, `with` | postfix, left |

`not a == b` means `not (a == b)`. There are no bitwise operators. Bit manipulation goes through named
functions in `std.bits`.

---

## 5. Rules checked by the parser

These rules go beyond the EBNF. Each violation is a structured diagnostic, and most come with a
machine-applicable fix.

| Code | Rule | Fix provided |
|------|------|--------------|
| `E0001` | Unexpected character | – |
| `E0002` | Unterminated string literal | insert the closing `"` |
| `E0003` | Invalid escape sequence | – |
| `E0004` | Malformed number literal (bad `_`, leading zero, trailing letters) | remove the leading zeros |
| `E0005` | Comments are not part of Writ | replace with `note "..."` |
| `E0006` | Syntax from another language (`&&`, `\|\|`, `!`, `;`, `'..'`, `::`, `+=`) | the Writ equivalent |
| `E0007` | Invalid identifier (non-ASCII, leading `_`) | remove the leading `_` |
| `E0008` | Malformed f-string: a single `}`, or an empty `{}` | double the `}` |
| `E0100` | Unexpected token (lists the expected tokens) | for `=` in a condition: replace with `==` |
| `E0101` | `end` label missing or does not match the open block | insert or replace the label |
| `E0102` | Unlabelled argument in a call with two or more arguments. Calls of a local function value are exempt (its parameters have no names); for a bare-name callee the resolver reports it, once it knows the name is not a local | – |
| `E0103` | `and` and `or` mixed without parentheses | – |
| `E0104` | Chained comparison (`a < b < c`) or range | – |
| `E0105` | Assignment to something that is not a variable or a field | – |
| `E0106` | Naming convention violated | rename the declaration |
| `E0107` | Public item or interface method without an `intent`, or an empty `intent` | – |
| `E0108` | Duplicate `intent` | remove the duplicate |
| `E0109` | Misplaced `self` (outside a method, or not the first parameter) | – |
| `E0110` | Misplaced item (`pub impl`, `pub test`, `pub` on an interface method, a body in an interface or on an `extern fn`, a definition on an `extern type`, a nested named `fn`, a variant with two positional payloads, a `decreases` on a `for` loop) | remove `pub` or the `decreases` where applicable |
| `E0111` | Missing type annotation on a parameter, field or constant | – |
| `E0112` | A second `decreases` on a function or `while` loop | remove it |

Diagnostics are available as JSON (`writ check --json`). Each one has a stable `code`, byte and
line/column spans, the `expected` and `found` tokens, a `help` text and an optional `fix` made of
text edits.

---

## 6. Canonical form

`writ fmt` prints the AST and never needs the original text. Its output is the only canonical spelling
of a program:

* 4-space indentation, no trailing whitespace, a single blank line between declarations, a final newline.
* `use` declarations sorted and deduplicated, then one blank line.
* A function signature, call, list literal or record literal (`{ }` of a constructor or `with`) that would end
  past column 120, counting its indentation and what precedes it on the line, puts each parameter, argument,
  item or field on its own line, indented by 4, with no trailing comma, and the closing `)`, `]` or `}` on its
  own line. Empty lists never wrap, and nothing wraps inside an `f"..."` hole, which cannot span lines.
* An `and` or `or` chain, or a chain of `+` and `-`, that would end past column 120 is wrapped in parentheses
  with one operand per line, each after its operator, indented by 4, and `)` on its own line. A nested
  parenthesised chain wraps the same way when it alone is too long.
* Function headers: signature on one line, then one clause per line indented by 4 in the order
  `requires`, `ensures`, `decreases`, `intent`, then `do` alone on its own line. Adding a clause therefore never moves
  `do`, which keeps diffs minimal.
* An `extern fn` is printed like a function header without `do` or a body. An `extern type` is one line,
  with its `intent` on the next line, indented by 4.
* In records and enums, `intent` comes first, then fields or variants, then invariants. A field's
  attributes each go on their own line just before it, at its indentation.
* Interfaces put a blank line after the `intent` and between method signatures; `impl` blocks put a blank
  line between methods.
* An `if` is written on one line when every branch is a single expression with no nested `if`, `match`
  or lambda, and the one-line form is at most 60 characters. The same rule applies to a lambda body.
  Otherwise they span several lines. The width counts the construct alone, never its indentation, so the
  layout does not depend on context. `match` always spans several lines, with `case` aligned under `match`.
* A loop with no `invariant` is written `while c do` (or `for x in e do`). With invariants, each goes on its own
  line, indented by 4, then the `decreases` if any, and `do` goes alone on the next line at the loop's
  indentation.
* In f-strings, literal braces are doubled and each interpolation is printed in canonical form.
* Field shorthand (`{ balance }`) is used whenever the value is a variable of the same name.
* Parentheses are printed only where precedence or the `and`/`or` rule requires them.
* No trailing commas.

---

## 7. Example

```writ
use std.db.Db
use std.money.Money

pub enum WithdrawError
    intent "Why a withdrawal was refused."
    InsufficientFunds { balance: Money }
    AccountFrozen
end WithdrawError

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

From the signature alone, a reader knows the function writes to the database and to nothing else, that
it fails only with a `WithdrawError`, that its result is never negative, and what it promises about the
new balance.
