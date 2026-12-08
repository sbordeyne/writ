use writ::lex;
use writ::token::{Kw, TokenKind};

fn kinds(src: &str) -> Vec<TokenKind> {
    lex(src).tokens.into_iter().map(|t| t.kind).collect()
}

fn ident(s: &str) -> TokenKind {
    TokenKind::Ident(s.to_string())
}

#[test]
fn blank_lines_collapse_into_one_newline() {
    assert_eq!(
        kinds("\n\na\n\n\nb\n"),
        vec![
            ident("a"),
            TokenKind::Newline,
            ident("b"),
            TokenKind::Newline,
            TokenKind::Eof
        ]
    );
}

#[test]
fn trailing_operator_continues_the_line() {
    assert_eq!(
        kinds("a +\n    b"),
        vec![ident("a"), TokenKind::Plus, ident("b"), TokenKind::Eof]
    );
    assert_eq!(
        kinds("x and\ny"),
        vec![
            ident("x"),
            TokenKind::Kw(Kw::And),
            ident("y"),
            TokenKind::Eof
        ]
    );
    assert_eq!(
        kinds("xs.\nmap"),
        vec![ident("xs"), TokenKind::Dot, ident("map"), TokenKind::Eof]
    );
}

#[test]
fn closing_angle_bracket_ends_the_line() {
    // `>` may close a generic list, so it never suppresses a newline.
    assert_eq!(
        kinds("a: List<Int>\nb"),
        vec![
            ident("a"),
            TokenKind::Colon,
            ident("List"),
            TokenKind::Lt,
            ident("Int"),
            TokenKind::Gt,
            TokenKind::Newline,
            ident("b"),
            TokenKind::Eof
        ]
    );
}

#[test]
fn numbers_and_ranges() {
    assert_eq!(
        kinds("1_000 0xff 0b1010 1.5 2e10 3.0e-2 0..10"),
        vec![
            TokenKind::Int("1_000".into()),
            TokenKind::Int("0xff".into()),
            TokenKind::Int("0b1010".into()),
            TokenKind::Float("1.5".into()),
            TokenKind::Float("2e10".into()),
            TokenKind::Float("3.0e-2".into()),
            TokenKind::Int("0".into()),
            TokenKind::DotDot,
            TokenKind::Int("10".into()),
            TokenKind::Eof
        ]
    );
}

#[test]
fn malformed_numbers() {
    for bad in ["1__0", "1_", "12abc", "0x", "1_e5"] {
        let lexed = lex(bad);
        assert_eq!(
            lexed.diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
            vec!["E0004"],
            "{bad}"
        );
    }
    let lexed = lex("007");
    let fix = lexed.diagnostics[0].fix.as_ref().expect("fix");
    assert_eq!(fix.edits[0].replacement, "7");
}

#[test]
fn strings_and_escapes() {
    assert_eq!(
        kinds(r#""a\n\t\"q\" \u{1F600}""#),
        vec![
            TokenKind::Str("a\n\t\"q\" \u{1F600}".into()),
            TokenKind::Eof
        ]
    );
    let lexed = lex(r#""bad \q""#);
    assert_eq!(lexed.diagnostics[0].code, "E0003");
}

#[test]
fn unterminated_string_gets_a_closing_quote_fix() {
    let lexed = lex("let s = \"abc\nnext");
    let d = &lexed.diagnostics[0];
    assert_eq!(d.code, "E0002");
    let fixed = writ::apply_fixes("let s = \"abc\nnext", &lexed.diagnostics);
    assert_eq!(fixed, "let s = \"abc\"\nnext");
}

#[test]
fn holes_versus_try() {
    assert_eq!(
        kinds("?todo ? f()?"),
        vec![
            TokenKind::HoleNamed("todo".into()),
            TokenKind::Question,
            ident("f"),
            TokenKind::LParen,
            TokenKind::RParen,
            TokenKind::Question,
            TokenKind::Eof
        ]
    );
}

#[test]
fn foreign_syntax_is_recognised_and_fixed() {
    let src = "if !a && b || c then x::y end if;";
    let lexed = lex(src);
    assert!(lexed.diagnostics.iter().all(|d| d.code == "E0006"));
    assert_eq!(lexed.diagnostics.len(), 5);
    assert_eq!(
        writ::apply_fixes(src, &lexed.diagnostics),
        "if not a and b or c then x.y end if"
    );
    // The lexer recovers with the Writ token, so parsing can continue.
    assert!(kinds(src).contains(&TokenKind::Kw(Kw::And)));
}

#[test]
fn comments_are_rejected_with_a_note_fix() {
    let src = "    // keep it simple\nx";
    let lexed = lex(src);
    assert_eq!(lexed.diagnostics[0].code, "E0005");
    assert_eq!(
        writ::apply_fixes(src, &lexed.diagnostics),
        "    note \"keep it simple\"\nx"
    );
    // A trailing comment gets no fix: `note` is not valid mid-statement.
    let trailing = lex("x = 1 // why");
    assert!(trailing.diagnostics[0].fix.is_none());
}

#[test]
fn identifiers() {
    assert_eq!(kinds("_"), vec![TokenKind::Underscore, TokenKind::Eof]);
    let lexed = lex("_tmp café");
    let found: Vec<_> = lexed.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(found, vec!["E0007", "E0007"]);
    assert_eq!(
        lexed.diagnostics[0].fix.as_ref().unwrap().edits[0].replacement,
        "tmp"
    );
}

#[test]
fn every_keyword_round_trips() {
    for kw in Kw::ALL {
        assert_eq!(kinds(kw.as_str()), vec![TokenKind::Kw(*kw), TokenKind::Eof]);
    }
}
