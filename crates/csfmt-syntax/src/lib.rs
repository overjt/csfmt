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
pub use lexer::{
    BranchDirectives, InterpolationHole, branch_directives, interpolation_holes,
    is_horizontal_whitespace, tokenize, tokenize_with_symbols,
};
pub use parser::{DEFAULT_STACK_BUDGET, MISSING_LIST_COMMA, set_thread_stack_budget};
pub use line_index::{LineCol, LineIndex};
pub use tree::{
    Descendants, Recovery, SyntaxElement, SyntaxError, SyntaxNode, SyntaxToken, SyntaxTrivia, TextRange,
    Tokens,
};

/// Result of parsing a C# compilation unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parse {
    root: SyntaxNode,
    errors: Vec<SyntaxError>,
    directives: BranchDirectives,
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

    /// What [`branch_directives`] returns for the parsed source and symbols (empty for a
    /// source parsed without symbols).
    pub fn branch_directives(&self) -> &BranchDirectives {
        &self.directives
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
    let (tokens, directives) = lexer::tokenize_with_directives(source, symbols);
    let (root, errors) = parser::parse_compilation_unit(tokens);
    Parse {
        root,
        errors,
        directives,
    }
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
    fn interpolation_holes_are_found_with_their_expression_end() {
        let holes = |text: &str| -> Vec<(String, String)> {
            interpolation_holes(text)
                .iter()
                .map(|h| {
                    (
                        text[h.start..h.expression_end].to_string(),
                        text[h.expression_end..h.close].to_string(),
                    )
                })
                .collect()
        };
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            holes(r#"$"a {x+1} {{b}} {F(a, b),5:N2} {(c ? 1 : 2)}""#),
            vec![pair("x+1", ""), pair("F(a, b)", ",5:N2"), pair("(c ? 1 : 2)", "")]
        );
        assert_eq!(holes(r#"$@"{a}"" {$"{b}"}""#), vec![pair("a", ""), pair("$\"{b}\"", "")]);
        assert_eq!(
            holes("$$\"\"\"{x} {{y}} {{{z}}}\"\"\""),
            vec![pair("y", ""), pair("z", "")]
        );
        assert!(holes(r#""{x}""#).is_empty());
        // The comma of a generic name belongs to the expression (Roslyn's parser reads it).
        assert_eq!(
            holes(r#"$"{f.M<A, B>()} {F<A, B>(),5:N2} {a < b,5} {x.M<A, B>()}""#),
            vec![
                pair("f.M<A, B>()", ""),
                pair("F<A, B>()", ",5:N2"),
                pair("a < b", ",5"),
                pair("x.M<A, B>()", "")
            ]
        );
        assert_eq!(holes("$$\"\"\"{{F<A, B>():N2}}\"\"\""), vec![pair("F<A, B>()", ":N2")]);
    }

    #[test]
    fn commas_of_type_arguments_do_not_make_a_tuple_type() {
        let kinds = |src: &str| -> Vec<SyntaxKind> {
            let parsed = parse(src);
            assert!(parsed.ok(), "unexpected errors in {src}: {:?}", parsed.errors());
            parsed.syntax().descendants().map(|n| n.kind()).collect()
        };
        let cast = kinds("class C { object P(object r) => ((I<T, U>) r).Rule; }");
        assert!(cast.contains(&SyntaxKind::CastExpression));
        assert!(!cast.contains(&SyntaxKind::TupleType));
        let tuple = kinds("class C { void M() { (Dictionary<int, string>, int) x = default; } }");
        assert!(tuple.contains(&SyntaxKind::TupleType));
    }

    #[test]
    fn modern_constructs_from_real_code_parse_without_errors() {
        let cases = [
            // Casts and bitwise/shift operators in patterns and case labels
            "class C { bool M(int k) => k is (int)E.A or (int)E.B; }",
            "class C { bool M(object o) => o is X { Kind.Raw: (int)K.Void } x && x != null; }",
            "class C { void M(int v) { switch (v) { case (byte)'a': case A | B: break; } } }",
            "class C { bool M(byte v) => v is not ((byte)'\\r' or (byte)'\\n'); }",
            "class C { string M(long v) => v switch { >= 1L << 30 => \"G\", (_, A | B) => \"x\", _ => \"\" }; }",
            "class C { bool M(object o) => o is (string?, string?)[] pairs; }",
            "class C { void M(object o) { if (o is bool when) { } switch (o) { case Node not: break; } } }",
            "class C { bool M(int x, int y) => x is A | y > 0; }",
            // Tuple switch statement
            "class C { void M(int a, int b) { switch (a, b) { case (1, 2): break; } } }",
            // Contextual keywords as identifiers
            "class C { void M() { var m = (IMethod)or.Get(); var v = (Panel)group.Build(); var s = (uint)await.Offset; } }",
            "class C { void M() { F(async, async async => await T()); } }",
            "class C { int[] M() => [.. from x in xs where x > 0 select x]; }",
            // Lambdas with nullable return types versus conditionals
            "class C { object M(bool b) => b ? (v, c) => G((T)v!, c) : (v, c) => v; }",
            "class C { object M() => q.Select(g => g.Min(DateTimeOffset? (e) => e.Value)); }",
            "class C { void M() { D = O.S ? (_, _) => V.F<object?>(null) : (d, h) => O.S(d, h); E = b ? (x) => F<int?, string>(x) : (y) => 2; } }",
            // Declarations
            "class C { private enum E : long; public enum F; }",
            "class C : I<C> { static C I<C>.operator +(C l, C r) => l; static implicit I<C>.operator C(string s) => null; }",
            "unsafe class C { delegate*<object, ref dynamic, in int> f; void M() { X(new void*[3][] { }); } }",
            // `<` comparisons that are not type arguments
            "class C { void M() { F((a < b), a > (c ?? b)); F(a < E.G().Length, a > (c ?? b)); } }",
        ];
        for source in cases {
            let parsed = parse(source);
            assert!(parsed.errors().is_empty(), "{source}\n{:?}", parsed.errors());
            assert_eq!(parsed.syntax().text(), source);
        }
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

    /// `var (b, c)` inside the tuple is a designation no tuple type can hold.
    #[test]
    fn foreach_deconstructs_nested_var() {
        for header in ["(int a, var (b, c))", "(var (a, b), int c)", "(int a, (int b, var c))", "(int, int) a"] {
            let source = format!("class C {{ void M() {{ foreach ({header} in x) {{ }} }} }}");
            let parsed = parse(&source);
            assert!(parsed.ok(), "{header}: {:?}", parsed.errors());
        }
    }
}
