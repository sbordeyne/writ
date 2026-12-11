//! Lexer: source text -> tokens. Never fails; problems become diagnostics and
//! lexing continues so the parser can report as much as possible in one pass.

use crate::diagnostic::{Diagnostic, Edit, codes};
use crate::span::Span;
use crate::token::{FPart, Kw, Token, TokenKind, quote};

pub struct Lexed {
    pub tokens: Vec<Token>,
    pub diagnostics: Vec<Diagnostic>,
}

pub fn lex(src: &str) -> Lexed {
    let mut lexer = Lexer {
        src,
        pos: 0,
        tokens: Vec::new(),
        diags: Vec::new(),
    };
    lexer.run();
    Lexed {
        tokens: lexer.tokens,
        diagnostics: lexer.diags,
    }
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    tokens: Vec<Token>,
    diags: Vec<Diagnostic>,
}

impl<'a> Lexer<'a> {
    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.src[self.pos..].chars().nth(n)
    }

    fn push(&mut self, kind: TokenKind, lo: usize) {
        self.tokens.push(Token {
            kind,
            span: Span::new(lo, self.pos),
        });
    }

    fn error(&mut self, d: Diagnostic) {
        self.diags.push(d);
    }

    fn run(&mut self) {
        while let Some(c) = self.peek() {
            let lo = self.pos;
            match c {
                ' ' | '\t' | '\r' => self.pos += 1,
                '\n' => {
                    self.pos += 1;
                    self.newline(lo);
                }
                '"' => self.string(),
                'f' if self.peek_at(1) == Some('"') => self.fstring(),
                '\'' => self.single_quoted(),
                '0'..='9' => self.number(),
                'a'..='z' | 'A'..='Z' => self.ident(),
                '_' if self
                    .peek_at(1)
                    .is_some_and(|n| n.is_ascii_alphanumeric() || n == '_') =>
                {
                    self.ident()
                }
                '_' => {
                    self.pos += 1;
                    self.push(TokenKind::Underscore, lo);
                }
                '?' => self.question(),
                '/' if self.peek_at(1) == Some('/') => self.line_comment(),
                '/' if self.peek_at(1) == Some('*') => self.block_comment(),
                c if c.is_alphabetic() => self.ident(),
                c => self.punct(c),
            }
        }
        self.tokens.push(Token {
            kind: TokenKind::Eof,
            span: Span::at(self.pos),
        });
    }

    /// Emits a `Newline` unless the previous token continues the statement.
    fn newline(&mut self, at: usize) {
        let suppress = match self.tokens.last() {
            None => true,
            Some(t) => t.kind == TokenKind::Newline || t.kind.is_continuation(),
        };
        if !suppress {
            self.tokens.push(Token {
                kind: TokenKind::Newline,
                span: Span::new(at, at + 1),
            });
        }
    }

    fn eat_ident_chars(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || c == '_' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn ident(&mut self) {
        let lo = self.pos;
        self.eat_ident_chars();
        let mut non_ascii = false;
        while let Some(c) = self.peek() {
            if c.is_alphanumeric() && !c.is_ascii() {
                non_ascii = true;
                self.pos += c.len_utf8();
                self.eat_ident_chars();
            } else {
                break;
            }
        }
        let span = Span::new(lo, self.pos);
        let text = &self.src[lo..self.pos];
        if non_ascii {
            self.error(
                Diagnostic::error(
                    codes::INVALID_IDENT,
                    span,
                    format!("identifier `{text}` contains non-ASCII characters"),
                )
                .with_help("identifiers are ASCII-only so they tokenize predictably"),
            );
        } else if text.starts_with('_') {
            let trimmed = text.trim_start_matches('_').to_string();
            let mut d = Diagnostic::error(
                codes::INVALID_IDENT,
                span,
                format!("identifier `{text}` must start with a letter"),
            )
            .with_help("use `_` alone for a wildcard; unused variables are reported by the checker, not hidden by a prefix");
            if trimmed.starts_with(|c: char| c.is_ascii_alphabetic()) {
                d = d.with_replacement(span, trimmed, "remove the leading underscore");
            }
            self.error(d);
        }
        let kind = match Kw::from_ident(text) {
            Some(k) => TokenKind::Kw(k),
            None => TokenKind::Ident(text.to_string()),
        };
        self.push(kind, lo);
    }

    fn question(&mut self) {
        let lo = self.pos;
        self.pos += 1;
        if self.peek().is_some_and(|c| c.is_ascii_lowercase()) {
            let name_lo = self.pos;
            self.eat_ident_chars();
            let name = self.src[name_lo..self.pos].to_string();
            self.push(TokenKind::HoleNamed(name), lo);
        } else {
            self.push(TokenKind::Question, lo);
        }
    }

    fn eat_digits(&mut self, radix: u32) {
        while let Some(c) = self.peek() {
            if c.is_digit(radix) || c == '_' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn number(&mut self) {
        let lo = self.pos;
        let mut is_float = false;
        let radix = match (self.peek(), self.peek_at(1)) {
            (Some('0'), Some('x' | 'X')) => 16,
            (Some('0'), Some('b' | 'B')) => 2,
            _ => 10,
        };
        if radix != 10 {
            self.pos += 2;
            self.eat_digits(radix);
        } else {
            self.eat_digits(10);
            if self.peek() == Some('.') && self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
                is_float = true;
                self.pos += 1;
                self.eat_digits(10);
            }
            if matches!(self.peek(), Some('e' | 'E')) {
                let exponent = match self.peek_at(1) {
                    Some(c) if c.is_ascii_digit() => true,
                    Some('+' | '-') => self.peek_at(2).is_some_and(|c| c.is_ascii_digit()),
                    _ => false,
                };
                if exponent {
                    is_float = true;
                    self.pos += 2;
                    self.eat_digits(10);
                }
            }
        }

        let mut malformed = None;
        if self.peek().is_some_and(|c| c.is_alphanumeric() || c == '_') {
            self.eat_ident_chars();
            malformed = Some("a number cannot be followed directly by letters".to_string());
        }
        let text = self.src[lo..self.pos].to_string();
        let span = Span::new(lo, self.pos);
        let digits = if radix != 10 { &text[2..] } else { &text[..] };
        if malformed.is_none() {
            if digits.is_empty() {
                malformed = Some("missing digits after the radix prefix".to_string());
            } else if !underscores_ok(digits, radix) {
                malformed = Some("`_` must sit between two digits".to_string());
            }
        }
        if let Some(why) = malformed {
            self.error(
                Diagnostic::error(
                    codes::MALFORMED_NUMBER,
                    span,
                    format!("malformed number literal `{text}`"),
                )
                .with_help(why),
            );
        } else if radix == 10 {
            let int_part = text.split(['.', 'e', 'E']).next().unwrap_or("");
            if int_part.len() > 1 && int_part.starts_with('0') {
                let trimmed = int_part.trim_start_matches(['0', '_']);
                let fixed_int = if trimmed.is_empty() { "0" } else { trimmed };
                let fixed = format!("{fixed_int}{}", &text[int_part.len()..]);
                self.error(
                    Diagnostic::error(
                        codes::MALFORMED_NUMBER,
                        span,
                        format!("number `{text}` has leading zeros"),
                    )
                    .with_help("leading zeros are not allowed; octal does not exist in Writ")
                    .with_replacement(span, fixed, "remove the leading zeros"),
                );
            }
        }
        let kind = if is_float {
            TokenKind::Float(text)
        } else {
            TokenKind::Int(text)
        };
        self.push(kind, lo);
    }

    fn string(&mut self) {
        let lo = self.pos;
        self.pos += 1;
        let mut value = String::new();
        loop {
            match self.peek() {
                None | Some('\n') => {
                    let span = Span::new(lo, self.pos);
                    let insert_at = self.src[lo..self.pos].trim_end_matches('\r').len() + lo;
                    self.error(
                        Diagnostic::error(
                            codes::UNTERMINATED_STRING,
                            span,
                            "unterminated string literal",
                        )
                        .with_help("strings cannot span lines; write `\\n` for a line break")
                        .with_fix(
                            "close the string",
                            vec![Edit {
                                span: Span::at(insert_at),
                                replacement: "\"".to_string(),
                            }],
                        ),
                    );
                    break;
                }
                Some('"') => {
                    self.pos += 1;
                    break;
                }
                Some('\\') => self.escape(&mut value),
                Some(c) => {
                    value.push(c);
                    self.pos += c.len_utf8();
                }
            }
        }
        self.push(TokenKind::Str(value), lo);
    }

    fn unterminated(&mut self, lo: usize) {
        let span = Span::new(lo, self.pos);
        let insert_at = self.src[lo..self.pos].trim_end_matches('\r').len() + lo;
        self.error(
            Diagnostic::error(
                codes::UNTERMINATED_STRING,
                span,
                "unterminated string literal",
            )
            .with_help("strings cannot span lines; write `\\n` for a line break")
            .with_fix(
                "close the string",
                vec![Edit {
                    span: Span::at(insert_at),
                    replacement: "\"".to_string(),
                }],
            ),
        );
    }

    /// `f"text {expr} more"`. Each interpolation is kept as raw source with its
    /// span; the parser parses it as an expression.
    fn fstring(&mut self) {
        let lo = self.pos;
        self.pos += 2; // `f"`
        let mut parts = Vec::new();
        let mut text = String::new();
        loop {
            match self.peek() {
                None | Some('\n') => {
                    self.unterminated(lo);
                    break;
                }
                Some('"') => {
                    self.pos += 1;
                    break;
                }
                Some('\\') => self.escape(&mut text),
                Some('{') if self.peek_at(1) == Some('{') => {
                    text.push('{');
                    self.pos += 2;
                }
                Some('}') if self.peek_at(1) == Some('}') => {
                    text.push('}');
                    self.pos += 2;
                }
                Some('}') => {
                    let span = Span::new(self.pos, self.pos + 1);
                    self.error(
                        Diagnostic::error(codes::FSTRING, span, "a single `}` in an f-string")
                            .with_help("write `}}` for a literal `}`")
                            .with_replacement(span, "}}", "double the brace"),
                    );
                    text.push('}');
                    self.pos += 1;
                }
                Some('{') => {
                    if !text.is_empty() {
                        parts.push(FPart::Text(std::mem::take(&mut text)));
                    }
                    if !self.interpolation(&mut parts) {
                        self.unterminated(lo);
                        break;
                    }
                }
                Some(c) => {
                    text.push(c);
                    self.pos += c.len_utf8();
                }
            }
        }
        if !text.is_empty() {
            parts.push(FPart::Text(text));
        }
        self.push(TokenKind::FStr(parts), lo);
    }

    /// Scans `{ expr }`, skipping nested braces and string literals. Returns
    /// false if the line ends first.
    fn interpolation(&mut self, parts: &mut Vec<FPart>) -> bool {
        let open = self.pos;
        self.pos += 1;
        let start = self.pos;
        let mut depth = 0usize;
        loop {
            match self.peek() {
                None | Some('\n') => return false,
                Some('}') if depth == 0 => break,
                Some('}') => depth -= 1,
                Some('{') => depth += 1,
                Some('"') => {
                    self.pos += 1;
                    while let Some(c) = self.peek() {
                        if c == '\n' || c == '"' {
                            break;
                        }
                        self.pos += if c == '\\' {
                            1 + self.peek_at(1).map_or(0, char::len_utf8)
                        } else {
                            c.len_utf8()
                        };
                    }
                    if self.peek() != Some('"') {
                        return false;
                    }
                }
                Some(_) => {}
            }
            self.pos += self.peek().map_or(1, char::len_utf8);
        }
        let span = Span::new(start, self.pos);
        self.pos += 1; // `}`
        let text = self.src[span.lo..span.hi].to_string();
        if text.trim().is_empty() {
            self.error(
                Diagnostic::error(
                    codes::FSTRING,
                    Span::new(open, self.pos),
                    "empty `{}` in an f-string",
                )
                .with_help(
                    "put an expression between the braces, or write `{{}}` for literal braces",
                ),
            );
        } else {
            parts.push(FPart::Expr { span, text });
        }
        true
    }

    fn escape(&mut self, value: &mut String) {
        let lo = self.pos;
        self.pos += 1; // backslash
        let simple = match self.peek() {
            Some('n') => Some('\n'),
            Some('t') => Some('\t'),
            Some('r') => Some('\r'),
            Some('0') => Some('\0'),
            Some('\\') => Some('\\'),
            Some('"') => Some('"'),
            _ => None,
        };
        if let Some(c) = simple {
            value.push(c);
            self.pos += 1;
            return;
        }
        match self.peek() {
            Some('u') if self.peek_at(1) == Some('{') => {
                self.pos += 2;
                let hex_lo = self.pos;
                while self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
                    self.pos += 1;
                }
                let hex = &self.src[hex_lo..self.pos];
                let closed = self.peek() == Some('}');
                if closed {
                    self.pos += 1;
                }
                let decoded = if closed && !hex.is_empty() && hex.len() <= 6 {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else {
                    None
                };
                match decoded {
                    Some(c) => value.push(c),
                    None => self.error(
                        Diagnostic::error(
                            codes::INVALID_ESCAPE,
                            Span::new(lo, self.pos),
                            "invalid unicode escape",
                        )
                        .with_help(
                            "write `\\u{XXXX}` with 1 to 6 hex digits naming a valid code point",
                        ),
                    ),
                }
            }
            Some(c) if c != '\n' => {
                self.pos += c.len_utf8();
                value.push(c);
                self.error(
                    Diagnostic::error(
                        codes::INVALID_ESCAPE,
                        Span::new(lo, self.pos),
                        format!("invalid escape sequence `\\{c}`"),
                    )
                    .with_help("valid escapes: \\n \\t \\r \\0 \\\\ \\\" \\u{XXXX}"),
                );
            }
            _ => {} // end of line or file: `string` reports it as unterminated
        }
    }

    fn single_quoted(&mut self) {
        let lo = self.pos;
        let rest = &self.src[lo + 1..];
        let line_end = rest.find('\n').unwrap_or(rest.len());
        match rest[..line_end].find('\'') {
            Some(close) => {
                let content = rest[..close].to_string();
                self.pos = lo + 1 + close + 1;
                let span = Span::new(lo, self.pos);
                self.error(
                    Diagnostic::error(codes::FOREIGN_SYNTAX, span, "strings use double quotes")
                        .with_replacement(span, quote(&content), "use double quotes"),
                );
                self.push(TokenKind::Str(content), lo);
            }
            None => {
                self.pos += 1;
                self.error(Diagnostic::error(
                    codes::UNEXPECTED_CHAR,
                    Span::new(lo, self.pos),
                    "unexpected character `'`",
                ));
            }
        }
    }

    fn line_comment(&mut self) {
        let lo = self.pos;
        while let Some(c) = self.peek() {
            if c == '\n' {
                break;
            }
            self.pos += c.len_utf8();
        }
        let span = Span::new(lo, self.pos);
        let text = self.src[lo + 2..self.pos].trim().to_string();
        let alone_on_line = self.src[..lo]
            .rsplit('\n')
            .next()
            .is_some_and(|before| before.trim().is_empty());
        let mut d = Diagnostic::error(codes::COMMENT, span, "comments are not part of Writ")
            .with_help("explanations are syntax: use `note \"...\"` inside a block, or `intent \"...\"` on a declaration");
        if alone_on_line {
            d = d.with_replacement(
                span,
                format!("note {}", quote(&text)),
                "turn the comment into a `note`",
            );
        }
        self.error(d);
    }

    fn block_comment(&mut self) {
        let lo = self.pos;
        let end = self.src[lo + 2..]
            .find("*/")
            .map(|i| lo + 2 + i + 2)
            .unwrap_or(self.src.len());
        let had_newline = self.src[lo..end].contains('\n');
        self.pos = end;
        self.error(
            Diagnostic::error(codes::COMMENT, Span::new(lo, end), "comments are not part of Writ")
                .with_help("explanations are syntax: use `note \"...\"` inside a block, or `intent \"...\"` on a declaration"),
        );
        if had_newline {
            self.newline(end.saturating_sub(1));
        }
    }

    fn foreign(&mut self, span: Span, message: &str, replacement: &str, fix: &str) {
        self.error(
            Diagnostic::error(codes::FOREIGN_SYNTAX, span, message.to_string()).with_replacement(
                span,
                replacement.to_string(),
                fix.to_string(),
            ),
        );
    }

    fn punct(&mut self, c: char) {
        use TokenKind::*;
        let lo = self.pos;
        let next = self.peek_at(1);
        let (kind, len) = match (c, next) {
            ('+' | '-' | '*' | '/' | '%', Some('=')) => {
                let span = Span::new(lo, lo + 2);
                self.error(
                    Diagnostic::error(
                        codes::FOREIGN_SYNTAX,
                        span,
                        format!("compound assignment `{c}=` is not supported"),
                    )
                    .with_help(format!("write `x = x {c} y`")),
                );
                (Eq, 2)
            }
            ('(', _) => (LParen, 1),
            (')', _) => (RParen, 1),
            ('[', _) => (LBracket, 1),
            (']', _) => (RBracket, 1),
            ('{', _) => (LBrace, 1),
            ('}', _) => (RBrace, 1),
            (',', _) => (Comma, 1),
            ('.', Some('.')) => (DotDot, 2),
            ('.', _) => (Dot, 1),
            (':', Some(':')) => {
                self.foreign(
                    Span::new(lo, lo + 2),
                    "paths use `.`, not `::`",
                    ".",
                    "replace `::` with `.`",
                );
                (Dot, 2)
            }
            (':', _) => (Colon, 1),
            ('-', Some('>')) => (Arrow, 2),
            ('-', _) => (Minus, 1),
            ('=', Some('=')) => (EqEq, 2),
            ('=', Some('>')) => (FatArrow, 2),
            ('=', _) => (Eq, 1),
            ('!', Some('=')) => (NotEq, 2),
            ('!', _) => {
                self.foreign(
                    Span::new(lo, lo + 1),
                    "logical negation is `not`",
                    "not ",
                    "replace `!` with `not`",
                );
                (Kw(crate::token::Kw::Not), 1)
            }
            ('<', Some('=')) => (Le, 2),
            ('<', _) => (Lt, 1),
            ('>', Some('=')) => (Ge, 2),
            ('>', _) => (Gt, 1),
            ('+', _) => (Plus, 1),
            ('@', _) => (At, 1),
            ('*', _) => (Star, 1),
            ('/', _) => (Slash, 1),
            ('%', _) => (Percent, 1),
            ('&', Some('&')) => {
                self.foreign(
                    Span::new(lo, lo + 2),
                    "logical and is `and`",
                    "and",
                    "replace `&&` with `and`",
                );
                (Kw(crate::token::Kw::And), 2)
            }
            ('|', Some('|')) => {
                self.foreign(
                    Span::new(lo, lo + 2),
                    "logical or is `or`",
                    "or",
                    "replace `||` with `or`",
                );
                (Kw(crate::token::Kw::Or), 2)
            }
            (';', _) => {
                self.pos += 1;
                self.foreign(
                    Span::new(lo, lo + 1),
                    "Writ has no semicolons; statements end at a newline",
                    "",
                    "remove the `;`",
                );
                self.newline(lo);
                return;
            }
            _ => {
                self.pos += c.len_utf8();
                self.error(Diagnostic::error(
                    codes::UNEXPECTED_CHAR,
                    Span::new(lo, self.pos),
                    format!("unexpected character `{c}`"),
                ));
                return;
            }
        };
        self.pos += len;
        self.push(kind, lo);
    }
}

/// Every `_` in a numeric literal must sit between two digits.
fn underscores_ok(digits: &str, radix: u32) -> bool {
    let chars: Vec<char> = digits.chars().collect();
    chars.iter().enumerate().all(|(i, &c)| {
        c != '_'
            || (i > 0
                && i + 1 < chars.len()
                && chars[i - 1].is_digit(radix)
                && chars[i + 1].is_digit(radix))
    })
}
