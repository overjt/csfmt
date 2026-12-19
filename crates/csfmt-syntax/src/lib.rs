//! Lossless Concrete Syntax Tree (CST) and full C# 1–14 lexer/parser in pure Rust.
//!
//! Deep module contract:
//! - `parse(source)` never panics and always produces a lossless tree.
//! - Invariant: `parse(src).syntax().text() == src` for every UTF-8 input.
//! - Zero external dependencies and `#![forbid(unsafe_code)]` via workspace lints.

mod kind;
mod lexer;
mod line_index;
mod parser;
mod tree;

pub use kind::SyntaxKind;
pub use lexer::tokenize;
pub use line_index::{LineCol, LineIndex};
pub use tree::{
    Descendants, SyntaxElement, SyntaxError, SyntaxNode, SyntaxToken, SyntaxTrivia, TextRange,
    Tokens,
};

/// Result of parsing a C# compilation unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parse {
    root: SyntaxNode,
    errors: Vec<SyntaxError>,
}

impl Parse {
    /// Returns the root CST node (`SyntaxKind::CompilationUnit`).
    pub fn syntax(&self) -> &SyntaxNode {
        &self.root
    }

    /// Returns syntax errors encountered during parsing.
    pub fn errors(&self) -> &[SyntaxError] {
        &self.errors
    }

    /// Returns `true` if parsing succeeded without syntax errors.
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Parses a C# source string into a lossless CST.
pub fn parse(source: &str) -> Parse {
    let tokens = lexer::tokenize(source);
    let (root, errors) = parser::parse_compilation_unit(tokens);
    Parse { root, errors }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_is_lossless_for_csharp_with_trivia_and_directives() {
        let src = r#"// Leading comment
#nullable enable
using System;
using System.Collections.Generic;

namespace Demo.App;

/// <summary>Sample type.</summary>
public sealed class Greeter(string name)
{
    private const string Raw = """
        Hello "world"
        """;

    public string Greet() => $"Hi, {name}!";
}
"#;

        let parsed = parse(src);
        assert_eq!(parsed.syntax().text(), src);
        assert_eq!(parsed.syntax().kind(), SyntaxKind::CompilationUnit);
        assert!(parsed.ok(), "unexpected errors: {:?}", parsed.errors());
    }

    #[test]
    fn round_trip_is_lossless_for_empty_and_malformed_input() {
        for src in [
            "",
            "   \r\n\t",
            "class { ??? @@@ \"unterminated",
            "#if DEBUG\nint x = 1;\n",
        ] {
            let parsed = parse(src);
            assert_eq!(parsed.syntax().text(), src);
        }
    }
}
