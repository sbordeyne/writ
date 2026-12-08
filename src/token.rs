//! Tokens produced by the lexer.

use crate::span::Span;

macro_rules! keywords {
    ($($variant:ident => $text:literal),* $(,)?) => {
        /// Reserved keywords.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Kw { $($variant),* }

        impl Kw {
            pub const ALL: &'static [Kw] = &[$(Kw::$variant),*];

            pub fn as_str(self) -> &'static str {
                match self { $(Kw::$variant => $text),* }
            }

            pub fn from_ident(text: &str) -> Option<Kw> {
                match text { $($text => Some(Kw::$variant),)* _ => None }
            }
        }
    };
}

keywords! {
    And => "and", As => "as", Assert => "assert", Break => "break", Case => "case",
    Const => "const", Continue => "continue", Do => "do", Else => "else", End => "end",
    Ensures => "ensures", Enum => "enum", Extern => "extern", False => "false", Fn => "fn", For => "for",
    If => "if", Impl => "impl", In => "in", Intent => "intent", Interface => "interface",
    Invariant => "invariant", Let => "let", Match => "match", Not => "not", Note => "note",
    Or => "or", Pub => "pub", Record => "record", Requires => "requires", Return => "return",
    SelfKw => "self", Test => "test", Then => "then", True => "true", Type => "type",
    Use => "use", Var => "var", Where => "where", While => "while", With => "with",
}

#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    Ident(String),
    Int(String),
    Float(String),
    /// String literal, already unescaped.
    Str(String),
    /// `?name`
    HoleNamed(String),
    Kw(Kw),

    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Dot,
    DotDot,
    Colon,
    Arrow,
    FatArrow,
    Eq,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Question,
    Underscore,

    Newline,
    Eof,
}

impl TokenKind {
    /// Tokens after which a line break does not end the statement.
    pub fn is_continuation(&self) -> bool {
        use TokenKind::*;
        match self {
            LParen | LBracket | LBrace | Comma | Dot | DotDot | Colon | Arrow | FatArrow | Eq
            | EqEq | NotEq | Le | Ge | Plus | Minus | Star | Slash | Percent => true,
            Kw(k) => matches!(
                k,
                self::Kw::And | self::Kw::Or | self::Kw::Not | self::Kw::With | self::Kw::Where
            ),
            _ => false,
        }
    }

    /// Fixed spelling of punctuation tokens.
    pub fn punct(&self) -> Option<&'static str> {
        use TokenKind::*;
        Some(match self {
            LParen => "(",
            RParen => ")",
            LBracket => "[",
            RBracket => "]",
            LBrace => "{",
            RBrace => "}",
            Comma => ",",
            Dot => ".",
            DotDot => "..",
            Colon => ":",
            Arrow => "->",
            FatArrow => "=>",
            Eq => "=",
            EqEq => "==",
            NotEq => "!=",
            Lt => "<",
            Le => "<=",
            Gt => ">",
            Ge => ">=",
            Plus => "+",
            Minus => "-",
            Star => "*",
            Slash => "/",
            Percent => "%",
            Question => "?",
            Underscore => "_",
            _ => return None,
        })
    }

    /// Short machine-stable name, used in token dumps.
    pub fn name(&self) -> &'static str {
        use TokenKind::*;
        match self {
            Ident(_) => "ident",
            Int(_) => "int",
            Float(_) => "float",
            Str(_) => "string",
            HoleNamed(_) => "hole",
            Kw(_) => "keyword",
            Newline => "newline",
            Eof => "eof",
            Question => "question",
            Underscore => "underscore",
            _ => "punct",
        }
    }

    /// Human description, used in diagnostics.
    pub fn describe(&self) -> String {
        use TokenKind::*;
        match self {
            Ident(s) => format!("identifier `{s}`"),
            Int(s) | Float(s) => format!("number `{s}`"),
            Str(_) => "string literal".to_string(),
            HoleNamed(s) => format!("hole `?{s}`"),
            Kw(k) => format!("`{}`", k.as_str()),
            Newline => "newline".to_string(),
            Eof => "end of file".to_string(),
            other => format!("`{}`", other.punct().unwrap_or("?")),
        }
    }

    /// The token's text as it would appear in canonical source.
    pub fn text(&self) -> String {
        use TokenKind::*;
        match self {
            Ident(s) | Int(s) | Float(s) => s.clone(),
            Str(s) => quote(s),
            HoleNamed(s) => format!("?{s}"),
            Kw(k) => k.as_str().to_string(),
            Newline => "\\n".to_string(),
            Eof => String::new(),
            other => other.punct().unwrap_or("").to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

/// Writes `s` as a canonical Writ string literal, quotes included.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
