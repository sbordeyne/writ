mod common;

use common::{in_fn, parse_ok};
use writ::ast::*;

/// The single expression statement of `in_fn(body)`.
fn expr_of(body: &str) -> Expr {
    let module = parse_ok(&in_fn(body));
    let DeclKind::Fn(f) = &module.decls[0].kind else {
        panic!("not a fn")
    };
    match &f.body.stmts.last().expect("a statement").kind {
        StmtKind::Expr(e) => e.clone(),
        other => panic!("not an expression statement: {other:?}"),
    }
}

fn op(e: &Expr) -> BinOp {
    match &e.kind {
        ExprKind::Binary { op, .. } => *op,
        other => panic!("not binary: {other:?}"),
    }
}

fn sides(e: &Expr) -> (&Expr, &Expr) {
    match &e.kind {
        ExprKind::Binary { lhs, rhs, .. } => (lhs, rhs),
        other => panic!("not binary: {other:?}"),
    }
}

#[test]
fn the_original_snippet_parses() {
    let src = "\
fn withdraw(db: Db.Write, acct: AccountId, amount: Money where > 0)
    -> Result<Money where >= 0, WithdrawError>
    requires db.exists(acct)
    ensures  result.ok => result.value == old(db.balance(acct)) - amount
    intent   \"Debit an account; balance can never go negative.\"
do
    let balance = db.balance(acct)
    if balance < amount then
        return Err(InsufficientFunds { balance })
    end if
    db.set_balance(account: acct, to: balance - amount)
    Ok(balance - amount)
end withdraw
";
    let module = parse_ok(src);
    let DeclKind::Fn(f) = &module.decls[0].kind else {
        panic!()
    };
    assert_eq!(f.sig.name.name, "withdraw");
    assert_eq!(f.sig.params.len(), 3);
    assert_eq!(f.sig.requires.len(), 1);
    assert_eq!(f.sig.ensures.len(), 1);
    assert_eq!(op(&f.sig.ensures[0]), BinOp::Implies);
    assert!(f.sig.intent.is_some());
    assert_eq!(f.body.stmts.len(), 4);
    let Some(Type {
        kind: TypeKind::Named { path, args },
        ..
    }) = &f.sig.ret
    else {
        panic!()
    };
    assert_eq!(path[0].name, "Result");
    assert!(matches!(args[0].kind, TypeKind::Refined { .. }));
}

#[test]
fn arithmetic_precedence() {
    let e = expr_of("1 + 2 * 3 - 4");
    assert_eq!(op(&e), BinOp::Sub);
    let (lhs, _) = sides(&e);
    assert_eq!(op(lhs), BinOp::Add);
    assert_eq!(op(sides(lhs).1), BinOp::Mul);
}

#[test]
fn implication_is_right_associative_and_loosest() {
    let e = expr_of("a and b => c => d");
    assert_eq!(op(&e), BinOp::Implies);
    let (lhs, rhs) = sides(&e);
    assert_eq!(op(lhs), BinOp::And);
    assert_eq!(op(rhs), BinOp::Implies);
}

#[test]
fn not_binds_looser_than_comparison() {
    let e = expr_of("not a == b");
    let ExprKind::Unary {
        op: UnaryOp::Not,
        operand,
    } = &e.kind
    else {
        panic!()
    };
    assert_eq!(op(operand), BinOp::Eq);
}

#[test]
fn ranges_and_unary_minus() {
    let e = expr_of("-1..n + 1");
    assert_eq!(op(&e), BinOp::Range);
    let (lhs, rhs) = sides(&e);
    assert!(matches!(
        lhs.kind,
        ExprKind::Unary {
            op: UnaryOp::Neg,
            ..
        }
    ));
    assert_eq!(op(rhs), BinOp::Add);
}

#[test]
fn postfix_chain() {
    let e = expr_of("ledger.find(id)?.balance with { balance: 0 }");
    let ExprKind::With { base, fields } = &e.kind else {
        panic!("{e:?}")
    };
    assert_eq!(fields[0].name.name, "balance");
    let ExprKind::Field { base, name } = &base.kind else {
        panic!()
    };
    assert_eq!(name.name, "balance");
    assert!(matches!(base.kind, ExprKind::Try(_)));
}

#[test]
fn record_literals_need_a_constructor_path() {
    let e = expr_of("bank.Account { id, balance: 0 }");
    let ExprKind::Record { ctor, fields } = &e.kind else {
        panic!("{e:?}")
    };
    assert!(matches!(ctor.kind, ExprKind::Field { .. }));
    // Shorthand is normalised: `{ id }` is `{ id: id }`.
    assert!(matches!(&fields[0].value.kind, ExprKind::Name(n) if n == "id"));
}

#[test]
fn labelled_arguments() {
    let e = expr_of("transfer(from: a, to: b)");
    let ExprKind::Call { args, .. } = &e.kind else {
        panic!()
    };
    assert_eq!(args[0].label.as_ref().unwrap().name, "from");
    assert_eq!(args[1].label.as_ref().unwrap().name, "to");
    // A single argument may stay unlabelled.
    let e = expr_of("len(xs)");
    let ExprKind::Call { args, .. } = &e.kind else {
        panic!()
    };
    assert!(args[0].label.is_none());
}

#[test]
fn delimited_lists_span_lines() {
    let e = expr_of("send(\n    from: a,\n    to: b,\n)");
    let ExprKind::Call { args, .. } = &e.kind else {
        panic!()
    };
    assert_eq!(args.len(), 2);
    let e = expr_of("[\n    1,\n    2\n]");
    assert!(matches!(&e.kind, ExprKind::List(items) if items.len() == 2));
}

#[test]
fn multi_line_lambda_inside_call_arguments() {
    let e = expr_of("xs.map(fn(x) do\n    let doubled = x * 2\n    doubled + 1\nend fn).sum()");
    let ExprKind::Call { callee, .. } = &e.kind else {
        panic!()
    };
    let ExprKind::Field { base, .. } = &callee.kind else {
        panic!()
    };
    let ExprKind::Call { args, .. } = &base.kind else {
        panic!()
    };
    let ExprKind::Lambda { body, params, .. } = &args[0].value.kind else {
        panic!()
    };
    assert_eq!(params[0].name.name, "x");
    assert_eq!(body.stmts.len(), 2);
}

#[test]
fn if_else_chain_shares_one_end() {
    let e = expr_of("if a then\n    1\nelse if b then\n    2\nelse\n    3\nend if");
    let ExprKind::If {
        branches,
        else_block,
    } = &e.kind
    else {
        panic!()
    };
    assert_eq!(branches.len(), 2);
    assert!(else_block.is_some());
    let inline = expr_of("if a then 1 else 2 end if");
    assert!(matches!(inline.kind, ExprKind::If { .. }));
}

#[test]
fn match_patterns_and_guards() {
    let e = expr_of(
        "match shape\ncase Circle { radius } if radius > 0 then\n    radius * radius\ncase Rect { w: width, .. } then\n    width\ncase Shape.Point then\n    0\ncase Some(-1) then\n    1\ncase _ then\n    2\nend match",
    );
    let ExprKind::Match { arms, .. } = &e.kind else {
        panic!()
    };
    assert_eq!(arms.len(), 5);
    assert!(arms[0].guard.is_some());
    let PatternKind::Ctor {
        payload: CtorPayload::Fields { fields, rest },
        ..
    } = &arms[1].pattern.kind
    else {
        panic!()
    };
    assert!(*rest);
    assert!(matches!(&fields[0].pattern.kind, PatternKind::Binding(n) if n == "width"));
    let PatternKind::Ctor { path, .. } = &arms[2].pattern.kind else {
        panic!()
    };
    assert_eq!(path.len(), 2);
    let PatternKind::Ctor {
        payload: CtorPayload::Positional(inner),
        ..
    } = &arms[3].pattern.kind
    else {
        panic!()
    };
    assert!(matches!(
        inner.kind,
        PatternKind::Lit { negative: true, .. }
    ));
    assert!(matches!(arms[4].pattern.kind, PatternKind::Wildcard));
}

#[test]
fn holes() {
    let e = expr_of("combine(left: ?, right: ?todo)");
    let ExprKind::Call { args, .. } = &e.kind else {
        panic!()
    };
    assert!(matches!(args[0].value.kind, ExprKind::Hole(None)));
    assert!(matches!(&args[1].value.kind, ExprKind::Hole(Some(n)) if n == "todo"));
}

#[test]
fn statements() {
    let module = parse_ok(&in_fn(
        "var total = 0\nfor x in xs do\n    if x < 0 then\n        continue\n    end if\n    total = total + x\nend for\nfor _ in 0..3 do\n    break\nend for\nwhile total > 100 do\n    total = total / 2\nend while\nnote \"why\"\nassert total >= 0\nreturn total",
    ));
    let DeclKind::Fn(f) = &module.decls[0].kind else {
        panic!()
    };
    let kinds: Vec<&str> = f
        .body
        .stmts
        .iter()
        .map(|s| match s.kind {
            StmtKind::Let { mutable: true, .. } => "var",
            StmtKind::Let { .. } => "let",
            StmtKind::For { .. } => "for",
            StmtKind::While { .. } => "while",
            StmtKind::Note(_) => "note",
            StmtKind::Assert(_) => "assert",
            StmtKind::Return(_) => "return",
            _ => "other",
        })
        .collect();
    assert_eq!(
        kinds,
        vec!["var", "for", "for", "while", "note", "assert", "return"]
    );
}

#[test]
fn refinement_types() {
    let module = parse_ok(
        "type Port = Int where 1..65_536 and not reserved\n\
         type Name = String where nonempty and len_between(min: 1, max: 64)\n\
         type Odd = Int where (> 0 and < 10) or == -1\n\
         fn f(xs: List<Int where > 0>, g: fn(Int) -> Int where >= 0) -> Unit\ndo\nend f\n",
    );
    let DeclKind::TypeAlias(port) = &module.decls[0].kind else {
        panic!()
    };
    let TypeKind::Refined { refinement, .. } = &port.ty.kind else {
        panic!()
    };
    let RefinementKind::All(items) = &refinement.kind else {
        panic!()
    };
    assert!(matches!(items[0].kind, RefinementKind::Range { .. }));
    assert!(matches!(items[1].kind, RefinementKind::Not(_)));

    let DeclKind::TypeAlias(odd) = &module.decls[2].kind else {
        panic!()
    };
    let TypeKind::Refined { refinement, .. } = &odd.ty.kind else {
        panic!()
    };
    let RefinementKind::Any(items) = &refinement.kind else {
        panic!()
    };
    assert!(matches!(items[0].kind, RefinementKind::All(_)));

    let DeclKind::Fn(f) = &module.decls[3].kind else {
        panic!()
    };
    let Param::Named { ty, .. } = &f.sig.params[1] else {
        panic!()
    };
    // In `fn(A) -> B where P` the refinement applies to `B`.
    let TypeKind::Fn { ret, .. } = &ty.kind else {
        panic!()
    };
    assert!(matches!(ret.kind, TypeKind::Refined { .. }));
}

#[test]
fn declarations() {
    let module = parse_ok(
        "use std.db.Db\nuse std.io as io\n\n\
         record Pair<A, B: Eq + Hash>\n    first: A\n    second: B\n    invariant self.first != self.second\nend Pair\n\n\
         enum Shape\n    Circle { radius: Float }\n    Square(Float)\n    Empty\nend Shape\n\n\
         const limit: Int = 10\n\n\
         interface Area\n    fn area(self) -> Float\n        ensures result >= 0\n        intent \"Area.\"\nend Area\n\n\
         impl Area for Shape\n    pub fn area(self) -> Float\n        intent \"Area in square units.\"\n    do\n        0.0\n    end area\nend impl\n\n\
         test \"area of empty\" do\n    assert Shape.Empty.area() == 0.0\nend test\n",
    );
    assert_eq!(module.uses.len(), 2);
    assert_eq!(module.uses[1].alias.as_ref().unwrap().name, "io");
    let kinds: Vec<&str> = module.decls.iter().map(|d| d.kind.keyword()).collect();
    assert_eq!(
        kinds,
        vec!["record", "enum", "const", "interface", "impl", "test"]
    );
    let DeclKind::Record(pair) = &module.decls[0].kind else {
        panic!()
    };
    assert_eq!(pair.generics[1].bounds.len(), 2);
    assert_eq!(pair.invariants.len(), 1);
    let DeclKind::Enum(shape) = &module.decls[1].kind else {
        panic!()
    };
    assert!(matches!(
        shape.variants[1].payload,
        VariantPayload::Positional(_)
    ));
    let DeclKind::Impl(imp) = &module.decls[4].kind else {
        panic!()
    };
    assert!(imp.interface.is_some());
    assert!(imp.methods[0].public);
}

#[test]
fn example_programs_parse() {
    for path in ["examples/bank.writ", "examples/algorithms.writ"] {
        let src = std::fs::read_to_string(path).unwrap();
        let module = parse_ok(&src);
        assert!(module.decls.len() >= 5, "{path}");
    }
}

/// The body of the single function in `src`, parsed with errors allowed.
fn broken_body(src: &str) -> Vec<Stmt> {
    let parsed = writ::parse(src);
    assert!(!parsed.is_ok(), "expected diagnostics for:\n{src}");
    let DeclKind::Fn(f) = &parsed.module.decls[0].kind else {
        panic!("not a fn")
    };
    f.body.stmts.clone()
}

#[test]
fn recovery_produces_error_nodes() {
    let stmts = broken_body(&in_fn("if + then\n    1\nend if"));
    let StmtKind::Expr(Expr {
        kind: ExprKind::If { branches, .. },
        ..
    }) = &stmts[0].kind
    else {
        panic!("{stmts:?}")
    };
    assert_eq!(branches[0].cond.kind, ExprKind::Error);

    let stmts = broken_body(&in_fn("for in xs do\n    1\nend for"));
    let StmtKind::For { var, iter, .. } = &stmts[0].kind else {
        panic!("{stmts:?}")
    };
    assert_eq!(*var, None);
    assert_eq!(iter.kind, ExprKind::Error);

    let stmts = broken_body(&in_fn("match )\ncase 1 then\n    2\nend match"));
    let StmtKind::Expr(Expr {
        kind: ExprKind::Match { scrutinee, .. },
        ..
    }) = &stmts[0].kind
    else {
        panic!("{stmts:?}")
    };
    assert_eq!(scrutinee.kind, ExprKind::Error);

    let stmts = broken_body(&in_fn("match x\ncase ) then\n    1\nend match"));
    let StmtKind::Expr(Expr {
        kind: ExprKind::Match { arms, .. },
        ..
    }) = &stmts[0].kind
    else {
        panic!("{stmts:?}")
    };
    assert_eq!(arms[0].pattern.kind, PatternKind::Error);

    let parsed = writ::parse("fn f(amount) -> Int\ndo\n    amount\nend f\n");
    let DeclKind::Fn(f) = &parsed.module.decls[0].kind else {
        panic!()
    };
    let Param::Named { ty, .. } = &f.sig.params[0] else {
        panic!()
    };
    assert_eq!(ty.kind, TypeKind::Error);
}

#[test]
fn error_nodes_never_format_to_a_valid_program() {
    let parsed = writ::parse(&in_fn("if + then\n    1\nend if"));
    let formatted = writ::format_module(&parsed.module);
    assert!(formatted.contains("<error>"), "{formatted}");
    assert!(!writ::parse(&formatted).is_ok());
    let json = serde_json::to_value(&parsed.module).unwrap();
    assert!(json.to_string().contains(r#""cond":{"kind":"error""#));
}

#[test]
fn generic_list_closed_by_greater_equal_is_split() {
    let module = parse_ok(&in_fn("let xs: List<Int>= ys\nxs"));
    let DeclKind::Fn(f) = &module.decls[0].kind else {
        panic!()
    };
    let StmtKind::Let { ty: Some(ty), .. } = &f.body.stmts[0].kind else {
        panic!("{:?}", f.body.stmts[0])
    };
    assert!(matches!(&ty.kind, TypeKind::Named { args, .. } if args.len() == 1));
    parse_ok(&in_fn("let xs: Map<String, List<Int>>= ys\nxs"));
    parse_ok("type Pair<A>= List<A>\n");
}

#[test]
fn patterns_can_be_module_qualified() {
    let e = expr_of(
        "match x\ncase bank.Account { .. } then\n    1\ncase std.option.Option.Some(y) then\n    y\nend match",
    );
    let ExprKind::Match { arms, .. } = &e.kind else {
        panic!("{e:?}")
    };
    let paths: Vec<Vec<&str>> = arms
        .iter()
        .map(|arm| match &arm.pattern.kind {
            PatternKind::Ctor { path, .. } => path.iter().map(|i| i.name.as_str()).collect(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(paths[0], ["bank", "Account"]);
    assert_eq!(paths[1], ["std", "option", "Option", "Some"]);
}

#[test]
fn extern_declarations_have_no_body() {
    let module = parse_ok(
        "pub extern fn sqrt(x: Float where >= 0) -> Float\n    ensures result >= 0\n    intent \"Square root.\"\n\npub extern type List<T>\n    intent \"Ordered sequence.\"\n\nextern type Handle\n",
    );
    let DeclKind::ExternFn(sig) = &module.decls[0].kind else {
        panic!("{:?}", module.decls[0])
    };
    assert_eq!(sig.name.name, "sqrt");
    assert_eq!(sig.ensures.len(), 1);
    let DeclKind::ExternType(t) = &module.decls[1].kind else {
        panic!("{:?}", module.decls[1])
    };
    assert_eq!((t.name.name.as_str(), t.generics.len()), ("List", 1));
    assert!(t.intent.is_some());
    assert!(matches!(&module.decls[2].kind, DeclKind::ExternType(t) if t.intent.is_none()));
}

#[test]
fn fstrings_interpolate_expressions() {
    let e = expr_of(r#"f"{name}: {total + fee(of: x)} {{literal}} {"inner"}""#);
    let ExprKind::Interpolated(parts) = &e.kind else {
        panic!("{e:?}")
    };
    assert_eq!(parts.len(), 5, "{parts:?}");
    assert!(
        matches!(&parts[0], StrPart::Expr(Expr { kind: ExprKind::Name(n), .. }) if n == "name")
    );
    assert_eq!(parts[1], StrPart::Text(": ".to_string()));
    assert!(matches!(
        &parts[2],
        StrPart::Expr(Expr {
            kind: ExprKind::Binary { op: BinOp::Add, .. },
            ..
        })
    ));
    assert_eq!(parts[3], StrPart::Text(" {literal} ".to_string()));
    assert!(
        matches!(&parts[4], StrPart::Expr(Expr { kind: ExprKind::Lit(Lit::Str(s)), .. }) if s == "inner")
    );
}

#[test]
fn nested_records_and_enums() {
    let src = "record Net.Response\n    status: Int\nend Response\n\nenum Fs.Error\n    NotFound { path: String }\nend Error\n";
    let parsed = writ::parse(src);
    assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
    let json = serde_json::to_value(&parsed.module).unwrap();
    assert_eq!(json["decls"][0]["kind"]["record"]["owner"]["name"], "Net");
    assert_eq!(
        json["decls"][0]["kind"]["record"]["name"]["name"],
        "Response"
    );
    assert_eq!(json["decls"][1]["kind"]["enum"]["owner"]["name"], "Fs");
}
