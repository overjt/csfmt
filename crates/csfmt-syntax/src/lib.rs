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
pub use lexer::{tokenize, tokenize_with_symbols};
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
///
/// Every preprocessor branch is parsed as code (see [`parse_with_symbols`] to evaluate
/// `#if` directives like the compiler does).
pub fn parse(source: &str) -> Parse {
    parse_with_symbols(source, None)
}

/// Parses a C# source string, optionally evaluating `#if` / `#elif` / `#else` against
/// `symbols` the way Roslyn does: inactive branches become [`SyntaxKind::DisabledText`]
/// trivia, so the tree only contains the active code. The tree stays lossless.
pub fn parse_with_symbols(source: &str, symbols: Option<&[String]>) -> Parse {
    let tokens = lexer::tokenize_with_symbols(source, symbols);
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
    fn inactive_preprocessor_branches_become_disabled_text() {
        let src = "class C\n{\n#if NET8_0 && !LEGACY\n    void A() { }\n#elif LEGACY\n    void B( {\n#else\n    void C() { }\n#endif\n}\n";
        // No symbols: only the `#else` branch is active, the broken `B(` is disabled text.
        let parsed = parse_with_symbols(src, Some(&[]));
        assert_eq!(parsed.syntax().text(), src);
        assert!(parsed.ok(), "{:?}", parsed.errors());
        let idents: Vec<String> = parsed
            .syntax()
            .tokens()
            .filter(|t| t.kind == SyntaxKind::Identifier)
            .map(|t| t.text.clone())
            .collect();
        assert_eq!(idents, ["C", "C"]);

        let syms = vec!["NET8_0".to_string()];
        let parsed = parse_with_symbols(src, Some(&syms));
        assert!(parsed.ok());
        assert!(parsed.syntax().tokens().any(|t| t.text == "A"));
        assert!(!parsed.syntax().tokens().any(|t| t.text == "B"));

        // `#define` inside the file and nested groups.
        let src = "#define X\n#if X\n#if Y\nint a;\n#else\nint b;\n#endif\n#endif\nclass D { }\n";
        let parsed = parse_with_symbols(src, Some(&[]));
        assert_eq!(parsed.syntax().text(), src);
        assert!(parsed.syntax().tokens().any(|t| t.text == "b"));
        assert!(!parsed.syntax().tokens().any(|t| t.text == "a"));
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
