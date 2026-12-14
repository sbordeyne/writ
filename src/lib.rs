//! Writ front end: lexer, parser, AST, canonical formatter and name resolution.
//!
//! ```
//! let parsed = writ::parse("fn add(a: Int, b: Int) -> Int\ndo\n    a + b\nend add\n");
//! assert!(parsed.is_ok());
//! assert_eq!(writ::format_module(&parsed.module), "fn add(a: Int, b: Int) -> Int\ndo\n    a + b\nend add\n");
//! ```

pub mod ast;
pub mod bigint;
pub mod codegen;
pub mod diagnostic;
pub mod fmt;
pub(crate) mod interp;
pub mod lexer;
pub mod lsp;
pub mod naming;
pub mod net;
pub mod parser;
pub mod program;
pub mod query;
pub mod resolve;
pub mod review;
pub mod sockets;
pub mod span;
pub mod suggest;
pub(crate) mod text;
pub mod token;
pub mod types;
pub mod verify;

pub use diagnostic::{Diagnostic, FixOutcome, Severity, apply_fixes, apply_fixes_counted};
pub use fmt::format_module;
pub use lexer::lex;
pub use parser::{MAX_DIAGNOSTICS, ParseResult, parse};
pub use program::{FileReport, SourceFile, check, check_source};
pub use span::{LineIndex, Span};
