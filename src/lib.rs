//! Writ front end: lexer, parser, AST and canonical formatter.
//!
//! ```
//! let parsed = writ::parse("fn add(a: Int, b: Int) -> Int\ndo\n    a + b\nend add\n");
//! assert!(parsed.is_ok());
//! assert_eq!(writ::format_module(&parsed.module), "fn add(a: Int, b: Int) -> Int\ndo\n    a + b\nend add\n");
//! ```

pub mod ast;
pub mod diagnostic;
pub mod fmt;
pub mod lexer;
pub mod naming;
pub mod parser;
pub mod span;
pub mod token;

pub use diagnostic::{Diagnostic, apply_fixes};
pub use fmt::format_module;
pub use lexer::lex;
pub use parser::{ParseResult, parse};
pub use span::{LineIndex, Span};
