//! Pass 5: Syntactic style transformations (`dotnet format style` subset) when
//! `FormatMode::Style` is active.
//!
//! Supported rules (all respecting `dotnet_diagnostic.<ID>.severity = none` and `:none`):
//! - `csharp_style_namespace_declarations` (`IDE0160` / `IDE0161`)
//! - `csharp_using_directive_placement` (`IDE0065`)
//! - `dotnet_style_require_accessibility_modifiers` (`IDE0040`)
//! - `dotnet_style_readonly_field` (`IDE0044`)
//! - `csharp_preferred_modifier_order` (`IDE0036`)
//! - `dotnet_style_predefined_type_for_locals_parameters_members` & `..._for_member_access` (`IDE0049`)
//! - `csharp_style_inlined_variable_declaration` (`IDE0018`)
//! - `csharp_style_throw_expression` (`IDE0016`)
//! - `csharp_style_conditional_delegate_call` (`IDE1005`)
//! - `csharp_style_prefer_not_pattern` (`IDE0083`)
//! - `dotnet_style_coalesce_expression` (`IDE0029` / `IDE0030`)
//! - `dotnet_style_prefer_compound_assignment` (`IDE0054`; `IDE0074`'s `if` form in `compound_coalesce.rs`)
//! - `dotnet_style_null_propagation` (`IDE0031`)
//! - `dotnet_style_object_initializer` (`IDE0017`)
//! - `dotnet_style_collection_initializer` (`IDE0028`)
//! - `csharp_style_pattern_matching_over_is_with_cast_check` (`IDE0020` / `IDE0038`)
//! - `csharp_style_pattern_matching_over_as_with_null_check` (`IDE0019`)
//! - `csharp_style_prefer_index_operator` (`IDE0056`)
//! - `csharp_style_prefer_range_operator` (`IDE0057`)
//! - `dotnet_style_explicit_tuple_names` (`IDE0033`)
//! - `dotnet_style_qualification_for_field`/`property`/`method`/`event` (`IDE0003`)
//! - `csharp_style_var_when_type_is_apparent` & `csharp_style_var_for_built_in_types` (`IDE0007` / `IDE0008`)
//! - `csharp_style_prefer_switch_expression` (`IDE0066`)
//! - `csharp_style_expression_bodied_*` (`IDE0021`..`IDE0027`)
//! - `csharp_prefer_braces` (`IDE0011`)

use std::collections::{HashMap, HashSet};

use csfmt_config::{
    AccessibilityModifierPreference, ExpressionBodyPreference, FormatOptions,
    NamespaceDeclarationPreference, PreferBraces, UsingDirectivePlacement,
};
use csfmt_syntax::{SyntaxElement, SyntaxError, SyntaxKind, SyntaxNode, SyntaxToken, TextRange};

use crate::changes::ChangeTracker;
use crate::TextEdit;
use crate::cst::{CstIndex, apply_edits, overlaps_any_error, target_eol};

/// Applies all enabled syntactic style transformations before whitespace formatting.
///
/// Formats the whitespace a code fix touched: `after_fix(before, after)`.
pub(crate) type AfterFix<'a> = dyn Fn(&str, &str) -> String + 'a;

/// `after_fix` is `Some` for `dotnet format style` ([`crate::FormatMode::CodeStyle`]):
/// rules that need semantic analysis do not run (see [`SEMANTIC_RULES`]), and every
/// rule's output goes through `after_fix(before, after)`, which formats the whitespace
/// around the fix.
pub(crate) fn apply_style_rules(
    source: &str,
    options: &FormatOptions,
    mut tracker: Option<&mut ChangeTracker>,
    after_fix: Option<&AfterFix<'_>>,
) -> String {
    let resolved = options.with_roslyn_style_defaults();
    let options = &resolved;
    let mut current = source.to_string();
    // Runs one rule and records its edits under the rule's diagnostic id.
    macro_rules! step {
        ($rule:ident, $id:expr, $desc:expr) => {{
            let skip = after_fix.is_some() && SEMANTIC_RULES.contains(&$id);
            let next = if skip { current.clone() } else { $rule(&current, options) };
            let next = match after_fix {
                Some(f) if next != current => f(&current, &next),
                _ => next,
            };
            if next != current {
                if let Some(t) = tracker.as_deref_mut() {
                    t.record_rule(&current, &next, $id, $desc);
                }
                current = next;
            }
        }};
    }

    // 1. Namespace declaration style (block-scoped <-> file-scoped)
    if after_fix.is_some() && options.namespace_declarations != NamespaceDeclarationPreference::Preserve {
        // `dotnet format style`: Roslyn's text-level conversion, with no formatting pass.
        let next = apply_namespace_declaration_style_text(&current, options);
        if next != current {
            if let Some(t) = tracker.as_deref_mut() {
                t.record_rule(&current, &next, "IDE0161", "Convert namespace declaration style.");
            }
            current = next;
        }
    } else {
        step!(apply_namespace_declaration_style, "IDE0161", "Convert namespace declaration style.");
    }

    // 2. Using directive placement (outside <-> inside namespace)
    if after_fix.is_some() {
        // The fix annotates the moved directives with `Formatter.Annotation`
        // (`MisplacedUsingDirectivesCodeFixProvider`): all their whitespace is formatted.
        let next = apply_using_directive_placement(&current, options);
        if next != current {
            let moved = moved_using_directives(&current, &next, options);
            let next = crate::code_style::format_around_edits_with(&current, &next, options, &moved);
            let next = separator_line_after_moved_usings(&current, &next, options);
            if let Some(t) = tracker.as_deref_mut() {
                t.record_rule(&current, &next, "IDE0065", "Fix using directive placement.");
            }
            current = next;
        }
    } else {
        step!(apply_using_directive_placement, "IDE0065", "Fix using directive placement.");
    }

    // 3. Require explicit accessibility modifiers (`private` / `internal` / `public`), or
    //    omit the default ones. The fix formats only around the keywords it adds.
    {
        let next = apply_require_accessibility_modifiers(&current, options, after_fix);
        if next != current {
            if let Some(t) = tracker.as_deref_mut() {
                t.record_rule(&current, &next, "IDE0040", "Add accessibility modifiers.");
            }
            current = next;
        }
    }

    // 3b. Make private fields `readonly` when never reassigned outside constructors (IDE0044)
    step!(apply_readonly_field, "IDE0044", "Make field readonly.");

    // 4. Preferred modifier order (`public static readonly ...`). The fix moves keywords
    //    between the original tokens' trivia: nothing is formatted.
    {
        let next = apply_preferred_modifier_order(&current, options);
        if next != current {
            if let Some(t) = tracker.as_deref_mut() {
                t.record_rule(&current, &next, "IDE0036", "Order modifiers.");
            }
            current = next;
        }
    }

    // 5. Predefined type names (`Int32` -> `int`, `String.Empty` -> `string.Empty`) (IDE0049)
    step!(apply_predefined_type_names, "IDE0049", "Simplify names.");

    // 6. Inline `out` variable declarations (`Type x; Foo(out x);` -> `Foo(out Type x);`) (IDE0018)
    step!(apply_inlined_variable_declaration, "IDE0018", "Inline variable declaration.");

    // 7. Throw expressions (`if (x == null) throw ...; _x = x;` -> `_x = x ?? throw ...;`) (IDE0016)
    step!(apply_throw_expression, "IDE0016", "Use 'throw' expression.");

    // 8. Conditional delegate calls (`if (h != null) h(a);` -> `h?.Invoke(a);`) (IDE1005)
    step!(apply_conditional_delegate_call, "IDE1005", "Delegate invocation can be simplified.");

    // 9. Prefer `is not` pattern (`!(x is Foo)` -> `x is not Foo`) (IDE0083)
    step!(apply_prefer_not_pattern, "IDE0083", "Use pattern matching.");

    // 10. Coalesce expression (`x != null ? x : y` -> `x ?? y`) (IDE0029 / IDE0030)
    step!(apply_coalesce_expression, "IDE0029", "Use coalesce expression.");

    // 10b. Prefer compound assignment (`x = x + y` -> `x += y`, `x = x ?? y` -> `x ??= y`) (IDE0054)
    if after_fix.is_some() {
        // The fix reuses the old tokens' trivia: its output is final (no cleanup pass).
        let next = apply_prefer_compound_assignment(&current, options);
        if next != current {
            if let Some(t) = tracker.as_deref_mut() {
                t.record_rule(&current, &next, "IDE0054", "Use compound assignment.");
            }
            current = next;
        }
    } else {
        step!(apply_prefer_compound_assignment, "IDE0054", "Use compound assignment.");
    }

    // 10c. `x ?? (x = y)` -> `x ??= y`, `if (x == null) x = y;` -> `x ??= y;` (IDE0074)
    {
        let next = crate::compound_coalesce::apply_compound_coalesce_expression(&current, options);
        let next = crate::compound_coalesce::apply_compound_coalesce_if(&next, options, after_fix.is_some());
        if next != current {
            if let Some(t) = tracker.as_deref_mut() {
                t.record_rule(&current, &next, "IDE0074", "Use compound assignment.");
            }
            current = next;
        }
    }

    // 11. Null propagation (`x != null ? x.Prop : null` -> `x?.Prop`) (IDE0031)
    step!(apply_null_propagation, "IDE0031", "Use null propagation.");

    // 12. Object initializer (`var x = new Foo(); x.A = 1;` -> `var x = new Foo { A = 1 };`) (IDE0017)
    step!(apply_object_initializer, "IDE0017", "Use object initializers.");

    // 13. Collection initializer (`var l = new List<int>(); l.Add(1);` -> `var l = new List<int> { 1 };`) (IDE0028)
    step!(apply_collection_initializer, "IDE0028", "Use collection initializers.");

    // 14. Pattern matching over `is` with cast (`if (x is Foo) { var f = (Foo)x; ... }`) (IDE0020 / IDE0038)
    step!(apply_pattern_matching_is_cast, "IDE0020", "Use pattern matching.");

    // 15. Pattern matching over `as` with null check (`var f = x as Foo; if (f != null)`) (IDE0019)
    step!(apply_pattern_matching_as_null, "IDE0019", "Use pattern matching.");

    // 16. Prefer index operator (`arr[arr.Length - 1]` -> `arr[^1]`) (IDE0056)
    step!(apply_prefer_index_operator, "IDE0056", "Use index operator.");

    // 17. Prefer range operator (`s.Substring(start)` -> `s[start..]`) (IDE0057)
    step!(apply_prefer_range_operator, "IDE0057", "Use range operator.");

    // 17b. Prefer explicit tuple element names (`pair.Item1` -> `pair.Count`) (IDE0033)
    step!(apply_explicit_tuple_names, "IDE0033", "Use explicitly provided tuple name.");

    // 18. Remove redundant `this.` qualification (`this.Name` -> `Name`) (IDE0003)
    step!(apply_remove_this_qualification, "IDE0003", "Remove 'this' qualification.");

    // 19. `var` vs explicit type preferences (apparent types & built-in types) (IDE0007 / IDE0008)
    step!(apply_var_preferences, "IDE0007", "Use preferred 'var' style.");

    // 19b. Prefer switch expression (`switch (x) { case ...: return ...; }` -> `return x switch { ... };`) (IDE0066)
    step!(apply_prefer_switch_expression, "IDE0066", "Convert switch statement to expression.");

    // 20. Expression-bodied members (methods, ctors, operators, properties, indexers, accessors) (IDE0021..IDE0027)
    if after_fix.is_some() {
        // `UseExpressionBodyCodeFixProvider` annotates each rewritten declaration with
        // `Formatter.Annotation`: the cleanup formats its header and the gap before it.
        let next = apply_expression_bodied_members(&current, options);
        if next != current {
            let rewritten = rewritten_body_declarations(&current, &next, options);
            let next = crate::code_style::format_around_edits_with(&current, &next, options, &rewritten);
            if let Some(t) = tracker.as_deref_mut() {
                t.record_rule(&current, &next, "IDE0022", "Use preferred member body style.");
            }
            current = next;
        }
    } else {
        step!(apply_expression_bodied_members, "IDE0022", "Use preferred member body style.");
    }

    // 21. Prefer braces on control-flow statements (`if`, `else`, `for`, `foreach`, `while`, `do`) (IDE0011)
    step!(apply_prefer_braces, "IDE0011", "Add braces.");

    current
}

/// Rules whose analyzer or fix needs semantic analysis (binding, types, data flow), which
/// `csfmt style` leaves alone rather than risk a fix `dotnet format style` would not make.
/// The step ids of [`apply_style_rules`]; each covers its sibling ids (IDE0029 also
/// covers IDE0030, IDE0020 covers IDE0038, IDE0007 covers IDE0008).
pub(crate) const SEMANTIC_RULES: &[&str] = &[
    // `readonly` fields: every write to the field, in every partial part (data flow).
    "IDE0044",
    // Predefined type names: `Int32` must bind to `System.Int32`.
    "IDE0049",
    // Inline `out` variables, throw expressions: data flow.
    "IDE0018",
    "IDE0016",
    // Conditional delegate call: the target must be a delegate.
    "IDE1005",
    // `is not` pattern: not inside expression trees (`Expression<T>` lambdas).
    "IDE0083",
    // Coalesce, null propagation, object / collection initializers, pattern matching,
    // index / range operators, tuple names, `this.`, `var`, switch expressions: types and
    // symbols.
    "IDE0029",
    "IDE0031",
    "IDE0017",
    "IDE0028",
    "IDE0020",
    "IDE0019",
    "IDE0056",
    "IDE0057",
    "IDE0033",
    "IDE0003",
    "IDE0007",
    "IDE0066",
];

// =============================================================================
// 1. `csharp_style_namespace_declarations`
// =============================================================================

fn apply_namespace_declaration_style_text(source: &str, options: &FormatOptions) -> String {
    match options.namespace_declarations {
        NamespaceDeclarationPreference::Preserve => source.to_string(),
        NamespaceDeclarationPreference::FileScoped => {
            if options.is_rule_disabled("IDE0161", Some("csharp_style_namespace_declarations"))
                || !options.language_at_least(100)
            {
                return source.to_string();
            }
            convert_to_file_scoped_namespace_text(source, options)
        }
        NamespaceDeclarationPreference::BlockScoped => {
            if options.is_rule_disabled("IDE0160", Some("csharp_style_namespace_declarations")) {
                return source.to_string();
            }
            convert_to_block_scoped_namespace_text(source, options)
        }
    }
}

fn apply_namespace_declaration_style(source: &str, options: &FormatOptions) -> String {
    match options.namespace_declarations {
        NamespaceDeclarationPreference::Preserve => source.to_string(),
        NamespaceDeclarationPreference::FileScoped => {
            // File-scoped namespaces need C# 10 (`ConvertToFileScopedNamespaceDiagnosticAnalyzer`).
            if options.is_rule_disabled("IDE0161", Some("csharp_style_namespace_declarations"))
                || !options.language_at_least(100)
            {
                return source.to_string();
            }
            convert_to_file_scoped_namespace(source, options)
        }
        NamespaceDeclarationPreference::BlockScoped => {
            if options.is_rule_disabled("IDE0160", Some("csharp_style_namespace_declarations")) {
                return source.to_string();
            }
            convert_to_block_scoped_namespace(source, options)
        }
    }
}

/// The block namespace a file-scoped conversion (IDE0161) applies to: the only namespace
/// of the file, at the top level, without nested namespaces or other top-level members,
/// with no comment or directive before its `{`.
struct FileScopedCandidate<'a> {
    ns: &'a SyntaxNode,
    /// End of the namespace name (without its trivia).
    name_end: usize,
    open_brace: &'a SyntaxToken,
    close_brace: &'a SyntaxToken,
    /// A `;` after the `}`.
    trailing_semi: Option<&'a SyntaxToken>,
}

fn file_scoped_candidate(root: &SyntaxNode) -> Option<FileScopedCandidate<'_>> {
    let mut block_ns: Option<&SyntaxNode> = None;
    for child in root.child_nodes() {
        match child.kind() {
            SyntaxKind::UsingDirective | SyntaxKind::AttributeList => {}
            SyntaxKind::NamespaceDeclaration => {
                if block_ns.is_some() {
                    return None; // Multiple top-level namespaces -> cannot convert
                }
                block_ns = Some(child);
            }
            _ => return None, // Top-level types/statements/file-scoped ns present
        }
    }

    let ns = block_ns?;

    // C# forbids nested namespaces inside a file-scoped namespace.
    if ns.child_nodes().any(|c| {
        matches!(
            c.kind(),
            SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration
        )
    }) {
        return None;
    }

    // Find direct `{`, `}`, and optional trailing `;` of the namespace.
    let mut open_brace: Option<&SyntaxToken> = None;
    let mut close_brace: Option<&SyntaxToken> = None;
    let mut trailing_semi: Option<&SyntaxToken> = None;
    let mut name_end: Option<usize> = None;

    for child in ns.children() {
        match child {
            csfmt_syntax::SyntaxElement::Token(t) => match t.kind {
                SyntaxKind::OpenBrace if open_brace.is_none() => open_brace = Some(t),
                SyntaxKind::CloseBrace => close_brace = Some(t),
                SyntaxKind::Semicolon if close_brace.is_some() => trailing_semi = Some(t),
                _ if open_brace.is_none() => name_end = Some(t.range.end),
                _ => {}
            },
            csfmt_syntax::SyntaxElement::Node(n) if open_brace.is_none() => {
                name_end = Some(n.trimmed_range().end);
            }
            _ => {}
        }
    }

    let (Some(name_end), Some(open_brace), Some(close_brace)) = (name_end, open_brace, close_brace)
    else {
        return None;
    };

    // Preserve comments between namespace name and `{` by aborting conversion if present.
    if open_brace.leading_trivia.iter().any(|t| {
        matches!(
            t.kind,
            SyntaxKind::SingleLineComment
                | SyntaxKind::MultiLineComment
                | SyntaxKind::XmlDocComment
                | SyntaxKind::PreprocessorDirective
        )
    }) {
        return None;
    }

    Some(FileScopedCandidate { ns, name_end, open_brace, close_brace, trailing_semi })
}

/// IDE0161 as `dotnet format style` writes it: Roslyn's
/// `ConvertNamespaceTransform.ConvertNamespaceDeclarationAsync` edits the text and returns
/// it without a formatting pass.
///
/// - The `;` keeps the name's trailing trivia and the `{`'s leading trivia, plus the `{`'s
///   trailing trivia unless that is only spaces (so `namespace N\n{\n` gives
///   `namespace N;\n\n`).
/// - The trivia of the `}` moves after the last member. The trailing line breaks are then
///   trimmed so that the namespace ends with a line break only if it did before.
/// - Every line after the `;` loses the part of its indentation it shares with the
///   indentation of the namespace body (`DedentNamespace`). Lines that start inside a
///   string literal are kept, except in a multi-line raw string whose closing `"""` can
///   be dedented that much.
fn convert_to_file_scoped_namespace_text(source: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(source, options);
    if !parsed.ok() {
        return source.to_string();
    }
    let root = parsed.syntax();
    let Some(c) = file_scoped_candidate(root) else {
        return source.to_string();
    };
    let tokens: Vec<&SyntaxToken> =
        c.ns.tokens().filter(|t| t.range.start != t.range.end).collect();
    let Some(name_token) = tokens.iter().find(|t| t.range.end == c.name_end) else {
        return source.to_string();
    };
    let Some(prev) = tokens.iter().rev().find(|t| t.range.end <= c.close_brace.range.start)
    else {
        return source.to_string();
    };
    let last = c.trailing_semi.unwrap_or(c.close_brace);
    let original_had_newline =
        last.trailing_trivia.last().is_some_and(|t| t.kind == SyntaxKind::EndOfLine);

    let keep_brace_trailing =
        c.open_brace.trailing_trivia.iter().any(|t| t.kind != SyntaxKind::Whitespace);
    let mut semicolon_trivia: Vec<&csfmt_syntax::SyntaxTrivia> = name_token.trailing_trivia.iter().collect();
    semicolon_trivia.extend(&c.open_brace.leading_trivia);
    if keep_brace_trailing {
        semicolon_trivia.extend(&c.open_brace.trailing_trivia);
    }
    let mut moved: Vec<&csfmt_syntax::SyntaxTrivia> = c.close_brace.leading_trivia.iter().collect();
    moved.extend(&c.close_brace.trailing_trivia);
    if let Some(semi) = c.trailing_semi {
        moved.extend(&semi.leading_trivia);
        moved.extend(&semi.trailing_trivia);
    }

    let mut out = String::with_capacity(source.len());
    out.push_str(&source[..c.name_end]);
    out.push(';');
    let semicolon = c.name_end;
    if std::ptr::eq(*prev, c.open_brace) {
        // Empty namespace: the `;` is the last token and takes the `}`'s trivia.
        semicolon_trivia.extend(moved);
        out.push_str(&trim_namespace_trailing_trivia(&semicolon_trivia, original_had_newline));
    } else {
        semicolon_trivia.iter().for_each(|t| out.push_str(&t.text));
        out.push_str(&source[c.open_brace.full_range().end..prev.range.end]);
        let mut tail: Vec<&csfmt_syntax::SyntaxTrivia> = prev.trailing_trivia.iter().collect();
        tail.extend(moved);
        out.push_str(&trim_namespace_trailing_trivia(&tail, original_had_newline));
    }
    out.push_str(&source[last.full_range().end..]);

    let open_line = line_number_at(source, c.open_brace.range.start);
    if open_line == line_number_at(source, c.close_brace.range.start) {
        return out;
    }
    // The smart indenter's indentation of the first line of the body: one level, wherever
    // the namespace is (checked with an indented namespace).
    dedent_after(&out, semicolon, &indentation_unit(options), options)
}

/// The trivia as Roslyn holds it: a directive owns the line break after it.
enum RoslynTrivia {
    EndOfLine,
    /// `#endif` or `#endregion` (with its line break).
    EndDirective,
    Other,
}

/// `ConvertNamespaceDeclaration`'s loop: while the trivia ends with a line break, drop it,
/// unless the namespace ended with a line break and the trivia before that break is not
/// a line break, `#endif` or `#endregion`.
fn trim_namespace_trailing_trivia(trivia: &[&csfmt_syntax::SyntaxTrivia], had_newline: bool) -> String {
    let mut items: Vec<(RoslynTrivia, String)> = Vec::new();
    let mut i = 0;
    while i < trivia.len() {
        let t = trivia[i];
        match t.kind {
            SyntaxKind::EndOfLine => items.push((RoslynTrivia::EndOfLine, t.text.clone())),
            SyntaxKind::PreprocessorDirective => {
                let mut text = t.text.clone();
                if trivia.get(i + 1).is_some_and(|n| n.kind == SyntaxKind::EndOfLine) {
                    i += 1;
                    text.push_str(&trivia[i].text);
                }
                let word = t.text.trim_start().trim_start_matches('#').trim_start();
                let end = word.starts_with("endif") || word.starts_with("endregion");
                items.push((if end { RoslynTrivia::EndDirective } else { RoslynTrivia::Other }, text));
            }
            _ => items.push((RoslynTrivia::Other, t.text.clone())),
        }
        i += 1;
    }
    while let Some((RoslynTrivia::EndOfLine, _)) = items.last() {
        let before_is_break = matches!(
            items.len().checked_sub(2).map(|k| &items[k].0),
            Some(RoslynTrivia::EndOfLine | RoslynTrivia::EndDirective)
        );
        if had_newline && !before_is_break {
            break;
        }
        items.pop();
    }
    items.into_iter().map(|(_, text)| text).collect()
}

fn line_number_at(text: &str, pos: usize) -> usize {
    line_starts(text).iter().take_while(|&&s| s <= pos).count()
}

/// Line starts as `SourceText` sees them (`\r\n`, `\r`, `\n`, U+0085, U+2028, U+2029).
fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    let mut chars = text.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        match ch {
            '\r' => {
                if let Some(&(_, '\n')) = chars.peek() {
                    chars.next();
                    starts.push(i + 2);
                } else {
                    starts.push(i + 1);
                }
            }
            '\n' | '\u{85}' | '\u{2028}' | '\u{2029}' => starts.push(i + ch.len_utf8()),
            _ => {}
        }
    }
    starts
}

/// One indentation level as Roslyn writes it (`CreateIndentationString`): tabs and spaces
/// when `indent_style = tab`.
fn indentation_unit(options: &FormatOptions) -> String {
    let size = options.indent_size;
    if options.indent_style == csfmt_config::IndentStyle::Tab {
        let tab = options.tab_width.max(1);
        format!("{}{}", "\t".repeat(size / tab), " ".repeat(size % tab))
    } else {
        " ".repeat(size)
    }
}

/// The string literals of `text`, to tell whether a line starts inside one
/// (`SyntaxTree.IsEntirelyWithinStringLiteral`).
struct StringLiterals {
    spans: Vec<StringLiteralSpan>,
}

struct StringLiteralSpan {
    start: usize,
    end: usize,
    raw: bool,
    /// The interpolation holes, `{` to `}`.
    holes: Vec<(usize, usize)>,
}

impl StringLiterals {
    fn new(root: &SyntaxNode) -> Self {
        let spans = root
            .tokens()
            .filter(|t| t.kind == SyntaxKind::StringLiteral)
            .map(|t| {
                let after_prefix = t.text.trim_start_matches(['$', '@']);
                // `@"""x"" "` is a verbatim string starting with an escaped quote: a raw
                // string has no `@`.
                let raw = !t.text[..t.text.len() - after_prefix.len()].contains('@') && after_prefix.starts_with("\"\"\"");
                let holes = if !raw && t.text.starts_with(['$', '@']) && t.text.contains('$') {
                    interpolation_holes(&t.text, t.range.start)
                } else {
                    Vec::new()
                };
                StringLiteralSpan { start: t.range.start, end: t.range.end, raw, holes }
            })
            .collect();
        Self { spans }
    }

    /// The literal `pos` is strictly inside, outside its interpolation holes: its end and
    /// whether it is a raw string.
    fn containing(&self, pos: usize) -> Option<(usize, bool)> {
        self.spans
            .iter()
            .find(|l| l.start < pos && pos < l.end && !l.holes.iter().any(|&(hs, he)| hs <= pos && pos < he))
            .map(|l| (l.end, l.raw))
    }
}

/// The interpolation holes of a non-raw interpolated string token (`$"..."`, `$@"..."`):
/// byte ranges from each `{` to its `}` (escaped `{{` / `}}` are text).
fn interpolation_holes(text: &str, offset: usize) -> Vec<(usize, usize)> {
    let b = text.as_bytes();
    let prefix = text.len() - text.trim_start_matches(['$', '@']).len();
    let verbatim = text[..prefix].contains('@');
    let mut holes = Vec::new();
    let mut i = prefix + 1;
    while i < b.len() {
        match b[i] {
            b'"' if verbatim && b.get(i + 1) == Some(&b'"') => i += 2,
            b'"' => break,
            b'\\' if !verbatim => i += 2,
            b'{' | b'}' if b.get(i + 1) == Some(&b[i]) => i += 2,
            b'{' => {
                let start = i;
                let mut depth = 0usize;
                while i < b.len() {
                    match b[i] {
                        b'{' => depth += 1,
                        b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        quote @ (b'"' | b'\'') => {
                            // A nested literal: skip to its closing quote.
                            i += 1;
                            while i < b.len() && b[i] != quote {
                                i += if b[i] == b'\\' { 2 } else { 1 };
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                holes.push((offset + start, offset + (i + 1).min(b.len())));
                i += 1;
            }
            _ => i += 1,
        }
    }
    holes
}

/// `DedentNamespace`: removes from each line after the one holding `semicolon` the prefix
/// it shares with `indentation`.
fn dedent_after(text: &str, semicolon: usize, indentation: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(text, options);
    let strings = StringLiterals::new(parsed.syntax());
    let starts = line_starts(text);
    let line_end = |start: usize| {
        text[start..].find(['\r', '\n', '\u{85}', '\u{2028}', '\u{2029}']).map_or(text.len(), |p| start + p)
    };
    let common = |start: usize| {
        let line = &text[start..line_end(start)];
        line.bytes().zip(indentation.bytes()).take_while(|(a, b)| a == b).count()
    };
    let first = line_number_at(text, semicolon);
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for &start in starts.iter().skip(first) {
        if let Some((end, raw)) = strings.containing(start) {
            // Only a multi-line raw string whose closing line can be dedented that much.
            let closing_line = starts.iter().rev().find(|&&s| s <= end).copied().unwrap_or(0);
            if !raw || common(closing_line) != indentation.len() {
                continue;
            }
        }
        let remove = common(start);
        out.push_str(&text[copied..start]);
        copied = start + remove;
    }
    out.push_str(&text[copied..]);
    out
}

fn convert_to_file_scoped_namespace(source: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(source, options);
    if !parsed.ok() {
        return source.to_string();
    }
    let root = parsed.syntax();
    let eol = target_eol(source, options);
    let Some(FileScopedCandidate { ns, name_end, open_brace, close_brace, trailing_semi }) =
        file_scoped_candidate(root)
    else {
        return source.to_string();
    };

    // Determine end of `{` edit: ensure a clean blank line separates `namespace Foo;`
    // from following members when the namespace body is non-empty and didn't already have one.
    let open_replace_end = open_brace.range.end;
    let has_body_members = ns.child_nodes().any(|c| {
        c.range().start > open_brace.range.end && c.range().end <= close_brace.range.start
    });
    let after_open = open_brace.full_range().end;
    let already_has_blank_line = source
        .get(after_open..)
        .is_some_and(|rest| rest.starts_with("\r\n") || rest.starts_with('\n') || rest.starts_with('\r'));
    let open_replacement = if !has_body_members {
        ";".to_string()
    } else if open_brace.has_trailing_newline() {
        if already_has_blank_line {
            ";".to_string()
        } else {
            format!(";{eol}")
        }
    } else {
        format!(";{eol}{eol}")
    };

    // Remove `}` (and optional trailing `;` and its own line's leading whitespace + trailing EOL if alone).
    let close_start = {
        let mut s = close_brace.range.start;
        // Strip leading horizontal whitespace on the `}` line.
        while s > 0 && matches!(source.as_bytes()[s - 1], b' ' | b'\t') {
            s -= 1;
        }
        s
    };
    let last_close_tok = trailing_semi.unwrap_or(close_brace);
    let close_end = if !has_inline_comment(last_close_tok) {
        last_close_tok
            .trailing_trivia
            .last()
            .map(|t| t.range.end)
            .unwrap_or(last_close_tok.range.end)
    } else {
        last_close_tok.range.end
    };

    let edits = vec![
        TextEdit {
            range: TextRange::new(name_end, open_replace_end),
            replacement: open_replacement,
        },
        TextEdit {
            range: TextRange::new(close_start, close_end),
            replacement: String::new(),
        },
    ];

    apply_edits(source, edits)
}

/// IDE0160 as `dotnet format style` writes it: Roslyn's
/// `ConvertNamespaceTransform.ConvertFileScopedNamespaceAsync`, a text edit with no
/// formatting pass.
///
/// - The name keeps its trivia and the `;`'s leading trivia, then a line break (with the
///   namespace's line indentation) before `{` when `csharp_new_line_before_open_brace`
///   covers types, else a space. The `{` takes the `;`'s trailing trivia and ends its line.
/// - One blank line at the start of the body is removed.
/// - The `}` goes on its own line after the last member, with the namespace's line
///   indentation. Comments on the lines after the namespace move before it. A line break
///   follows it unless the file ended without one.
/// - Every line between the braces gets one indentation level, except blank lines, lines
///   that start inside a string literal and directives other than `#region` / `#endregion`
///   (`IndentNamespace`).
fn convert_to_block_scoped_namespace_text(source: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(source, options);
    if !parsed.ok() {
        return source.to_string();
    }
    let root = parsed.syntax();
    let Some(fs_ns) = root.child_nodes().find(|c| c.kind() == SyntaxKind::FileScopedNamespaceDeclaration)
    else {
        return source.to_string();
    };
    let Some(semi) = fs_ns.child_tokens().find(|t| t.kind == SyntaxKind::Semicolon) else {
        return source.to_string();
    };
    let Some(last_tok) = fs_ns.tokens().filter(|t| t.range.start != t.range.end).last() else {
        return source.to_string();
    };
    let ns_end = last_tok.full_range().end;
    let Some(next) = root.tokens().find(|t| t.range.start >= ns_end && t.full_range().start >= ns_end) else {
        return source.to_string();
    };
    let newline = crate::code_style::fallback_newline(options);
    let ns_start = fs_ns.first_token().map_or(fs_ns.range().start, |t| t.range.start);
    let line_start = source[..ns_start].rfind(['\n', '\r']).map_or(0, |p| p + 1);
    let outer: &str = {
        let line = &source[line_start..ns_start];
        &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
    };

    // Trivia of the next token on the lines before it moves inside the block.
    let next_line_start = source[..next.range.start].rfind(['\n', '\r']).map_or(0, |p| p + 1);
    let text_before_next = !source[next_line_start..next.range.start].trim().is_empty();
    let split = if text_before_next { next.range.start } else { next_line_start };
    let moved: String = next.leading_trivia.iter().filter(|t| t.range.start < split).map(|t| t.text.as_str()).collect();
    let kept_start = next.leading_trivia.iter().find(|t| t.range.start >= split).map_or(next.range.start, |t| t.range.start);
    let mut close_leading = moved.clone();
    if !moved.is_empty() && text_before_next {
        close_leading.push_str(newline);
    }
    close_leading.push_str(outer);

    let mut out = String::with_capacity(source.len() + 16);
    out.push_str(&source[..semi.range.start]);
    if options.new_line_before_open_brace.types {
        out.push_str(newline);
        out.push_str(outer);
    } else {
        out.push(' ');
    }
    out.push('{');
    let semi_trailing: String = semi.trailing_trivia.iter().map(|t| t.text.as_str()).collect();
    out.push_str(&semi_trailing);
    if !semi.trailing_trivia.last().is_some_and(|t| t.kind == SyntaxKind::EndOfLine) {
        out.push_str(newline);
    }
    let open_line_end = out.len();

    let ends_at_line_start = source.is_empty() || source.ends_with(['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}']);
    let close_has_newline = next.kind != SyntaxKind::Eof || ends_at_line_start;
    let body_start = semi.full_range().end;
    let has_body = body_start < ns_end;
    if has_body {
        // `HasLeadingBlankLine` on the first token of the body.
        let first = fs_ns.tokens().find(|t| t.range.start > semi.range.start && t.range.start != t.range.end);
        let skip = first.map_or(0, |t| leading_blank_line_len(&t.leading_trivia));
        out.push_str(&source[body_start + skip..ns_end]);
        if !close_has_newline {
            out.push_str(newline);
        }
        out.push_str(&close_leading);
    } else {
        let without_blank = strip_leading_blank_line(&close_leading);
        out.push_str(without_blank);
    }
    let close_line_start = out.rfind(['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}']).map_or(0, |p| p + out[p..].chars().next().map_or(1, char::len_utf8));
    out.push('}');
    if close_has_newline {
        out.push_str(newline);
    }
    out.push_str(&source[kept_start..]);
    indent_between(&out, open_line_end, close_line_start, &indentation_unit(options), options)
}

/// Length of a leading `[EndOfLine]` or `[Whitespace, EndOfLine]` of `trivia`.
fn leading_blank_line_len(trivia: &[csfmt_syntax::SyntaxTrivia]) -> usize {
    match trivia {
        [eol, ..] if eol.kind == SyntaxKind::EndOfLine => eol.text.len(),
        [ws, eol, ..] if ws.kind == SyntaxKind::Whitespace && eol.kind == SyntaxKind::EndOfLine => {
            ws.text.len() + eol.text.len()
        }
        _ => 0,
    }
}

fn strip_leading_blank_line(text: &str) -> &str {
    let rest = text.trim_start_matches([' ', '\t']);
    for eol in ["\r\n", "\n", "\r"] {
        if let Some(r) = text.strip_prefix(eol) {
            return r;
        }
        if let Some(r) = rest.strip_prefix(eol) {
            return r;
        }
    }
    text
}

/// `IndentNamespace`: indents the lines starting in `[from, before)` (the lines between
/// the brace lines).
fn indent_between(text: &str, from: usize, before: usize, indentation: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(text, options);
    let strings = StringLiterals::new(parsed.syntax());
    let directives: Vec<(usize, bool)> = parsed
        .syntax()
        .tokens()
        .flat_map(|t| t.leading_trivia.iter())
        .filter(|t| t.kind == SyntaxKind::PreprocessorDirective)
        .map(|t| {
            let word = t.text.trim_start().trim_start_matches('#').trim_start();
            (t.range.start, word.starts_with("region") || word.starts_with("endregion"))
        })
        .collect();
    let mut out = String::with_capacity(text.len() + 256);
    let mut copied = 0;
    for start in line_starts(text).into_iter().filter(|&s| s >= from && s < before) {
        let end = text[start..].find(['\r', '\n', '\u{85}', '\u{2028}', '\u{2029}']).map_or(text.len(), |p| start + p);
        if text[start..end].chars().all(char::is_whitespace) || strings.containing(start).is_some() {
            continue;
        }
        if text[start..].starts_with('#')
            && directives.iter().any(|&(s, region)| s == start && !region)
        {
            continue;
        }
        out.push_str(&text[copied..start]);
        out.push_str(indentation);
        copied = start;
    }
    out.push_str(&text[copied..]);
    out
}

fn convert_to_block_scoped_namespace(source: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(source, options);
    if !parsed.ok() {
        return source.to_string();
    }
    let root = parsed.syntax();
    let eol = target_eol(source, options);

    let Some(fs_ns) = root
        .child_nodes()
        .find(|c| c.kind() == SyntaxKind::FileScopedNamespaceDeclaration)
    else {
        return source.to_string();
    };

    let Some(semi) = fs_ns
        .child_tokens()
        .find(|t| t.kind == SyntaxKind::Semicolon)
    else {
        return source.to_string();
    };

    let Some(last_tok) = fs_ns.last_token() else {
        return source.to_string();
    };

    let close_insert_pos = trailing_inline_end(last_tok);
    let mut open_replace_end = semi.range.end;
    let open_replacement = if semi.has_trailing_newline() {
        // Consume one blank line immediately following `namespace Foo;` so the block body
        // doesn't start with an unwanted leading blank line.
        let after_semi_eol = semi.full_range().end;
        if let Some(rest) = source.get(after_semi_eol..) {
            if rest.starts_with("\r\n") {
                open_replace_end = after_semi_eol + 2;
                format!("{eol}{{{eol}")
            } else if rest.starts_with('\n') || rest.starts_with('\r') {
                open_replace_end = after_semi_eol + 1;
                format!("{eol}{{{eol}")
            } else {
                format!("{eol}{{")
            }
        } else {
            format!("{eol}{{")
        }
    } else {
        format!("{eol}{{{eol}")
    };

    let edits = vec![
        TextEdit {
            range: TextRange::new(semi.range.start, open_replace_end),
            replacement: open_replacement,
        },
        TextEdit {
            range: TextRange::new(close_insert_pos, close_insert_pos),
            replacement: format!("{eol}}}"),
        },
    ];

    apply_edits(source, edits)
}

// =============================================================================
// 2. `csharp_using_directive_placement`
// =============================================================================

/// Byte ranges (leading trivia included) of the using directives of `after` that changed
/// container (compilation unit <-> namespace) from `before`.
fn moved_using_directives(before: &str, after: &str, options: &FormatOptions) -> Vec<(usize, usize)> {
    fn directives(text: &str, options: &FormatOptions) -> Vec<(bool, String, (usize, usize))> {
        let parsed = crate::parse_source(text, options);
        let mut out = Vec::new();
        let visit = |node: &SyntaxNode, in_namespace: bool, out: &mut Vec<_>| {
            for child in node.child_nodes().filter(|c| c.kind() == SyntaxKind::UsingDirective) {
                let range = child.range();
                let full_start = child.first_token().map_or(range.start, |t| t.full_range().start);
                out.push((in_namespace, child.trimmed_text(), (full_start, child.trimmed_range().end)));
            }
        };
        visit(parsed.syntax(), false, &mut out);
        for ns in parsed.syntax().child_nodes().filter(|c| {
            matches!(c.kind(), SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration)
        }) {
            visit(ns, true, &mut out);
        }
        out
    }
    let old = directives(before, options);
    directives(after, options)
        .into_iter()
        .filter(|(inside, text, _)| old.iter().any(|(o_inside, o_text, _)| o_inside != inside && o_text == text))
        .map(|(_, _, range)| range)
        .collect()
}

/// The gap `MisplacedUsingDirectivesCodeFixProvider` leaves between the moved usings and the
/// first member of the container that receives them: the line break that ends the last
/// using, then the member's original leading trivia (without the file banner, which goes
/// before the usings). `EnsureLeadingBlankLineBeforeFirstMember` first inserts
/// `SyntaxFactory.CarriageReturnLineFeed` in that trivia when it does not start with a line
/// break: not elastic, so the blank line is `\r\n` whatever the configured newline.
///
/// Keeps `next` when its text around the usings does not have the expected shape.
fn separator_line_after_moved_usings(current: &str, next: &str, options: &FormatOptions) -> String {
    let outside = match options.using_directive_placement {
        UsingDirectivePlacement::OutsideNamespace => true,
        UsingDirectivePlacement::InsideNamespace => false,
        UsingDirectivePlacement::Preserve => return next.to_string(),
    };
    // The member's leading trivia in `current`, without the file banner.
    let original = || -> Option<(String, bool, Option<usize>)> {
        let parsed = crate::parse_source(current, options);
        let root = parsed.syntax();
        let token = if outside {
            root.child_nodes()
                .find(|n| {
                    !matches!(
                        n.kind(),
                        SyntaxKind::UsingDirective | SyntaxKind::ExternAliasDirective | SyntaxKind::AttributeList
                    )
                })?
                .first_token()?
        } else {
            namespace_first_member(root)?.first_token()?
        };
        let mut trivia: Vec<&csfmt_syntax::SyntaxTrivia> = token.leading_trivia.iter().collect();
        let at_file_start = token.full_range().start == 0;
        let mut banner_len = None;
        if at_file_start {
            let kinds: Vec<SyntaxKind> = trivia.iter().map(|t| t.kind).collect();
            let banner = crate::organize_imports::match_file_banner(&kinds, 0).unwrap_or(0);
            banner_len = Some(trivia.drain(..banner).map(|t| t.text.len()).sum());
        }
        let starts_with_line_break = trivia.first().is_some_and(|t| t.kind == SyntaxKind::EndOfLine);
        let text: String = trivia.iter().map(|t| t.text.as_str()).collect();
        Some((text, starts_with_line_break, banner_len))
    };
    let Some((leading, starts_with_line_break, banner_len)) = original() else {
        return next.to_string();
    };
    let parsed = crate::parse_source(next, options);
    let root = parsed.syntax();
    let container = if outside {
        root
    } else {
        match root.child_nodes().find(|n| {
            matches!(
                n.kind(),
                SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration
            )
        }) {
            Some(ns) => ns,
            None => return next.to_string(),
        }
    };
    let usings: Vec<&SyntaxNode> = container.child_nodes().filter(|n| n.kind() == SyntaxKind::UsingDirective).collect();
    let (Some(first_using), Some(last_using)) = (usings.first(), usings.last()) else {
        return next.to_string();
    };
    let (Some(first_using_start), Some(using_end)) = (
        first_using.first_token().map(|t| t.range.start),
        last_using.last_token().map(|t| t.range.end),
    ) else {
        return next.to_string();
    };
    let Some(member_start) = container
        .child_nodes()
        .find(|n| n.range().start >= using_end && n.kind() != SyntaxKind::AttributeList)
        .and_then(|n| n.first_token())
        .map(|t| t.range.start)
    else {
        return next.to_string();
    };
    let gap = &next[using_end..member_start];
    // The last using's trailing trivia ends with its first line break.
    let Some(break_at) = gap.find(['\r', '\n']) else {
        return next.to_string();
    };
    let own_end = break_at + if gap[break_at..].starts_with("\r\n") { 2 } else { 1 };
    let separator = if starts_with_line_break { "" } else { "\r\n" };

    let mut out = String::with_capacity(next.len() + 2);
    if outside
        && let Some(banner) = banner_len
        && !leading.is_empty()
        && first_using_start == banner + leading.len()
        && next.get(banner..first_using_start) == Some(leading.as_str())
    {
        // The member was the file's first token: its trivia stayed before the usings.
        out.push_str(&next[..banner]);
        out.push_str(&next[first_using_start..using_end + own_end]);
    } else if !gap.ends_with(leading.as_str()) || gap.len() - leading.len() < own_end {
        return next.to_string();
    } else {
        out.push_str(&next[..using_end + own_end]);
    }
    out.push_str(separator);
    out.push_str(&leading);
    out.push_str(&next[member_start..]);
    out
}

fn namespace_first_member(root: &SyntaxNode) -> Option<&SyntaxNode> {
    let ns = root.child_nodes().find(|n| {
        matches!(
            n.kind(),
            SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration
        )
    })?;
    let anchor = ns
        .child_tokens()
        .find(|t| matches!(t.kind, SyntaxKind::OpenBrace | SyntaxKind::Semicolon))?
        .range
        .end;
    ns.child_nodes().find(|n| {
        n.range().start >= anchor
            && !matches!(n.kind(), SyntaxKind::UsingDirective | SyntaxKind::ExternAliasDirective)
    })
}

fn apply_using_directive_placement(source: &str, options: &FormatOptions) -> String {
    if options.is_rule_disabled("IDE0065", Some("csharp_using_directive_placement")) {
        return source.to_string();
    }
    match options.using_directive_placement {
        UsingDirectivePlacement::Preserve => source.to_string(),
        UsingDirectivePlacement::OutsideNamespace => move_usings_outside_namespace(source, options),
        UsingDirectivePlacement::InsideNamespace => move_usings_inside_namespace(source, options),
    }
}

fn move_usings_outside_namespace(source: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(source, options);
    if !parsed.ok() {
        return source.to_string();
    }
    let root = parsed.syntax();
    let eol = target_eol(source, options);

    // Find a top-level namespace (block-scoped or file-scoped) that directly contains `UsingDirective`s.
    let namespaces: Vec<&SyntaxNode> = root
        .child_nodes()
        .filter(|n| {
            matches!(
                n.kind(),
                SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration
            )
        })
        .collect();
    if namespaces.len() != 1 {
        return source.to_string();
    }
    let ns = namespaces[0];

    let inner_usings: Vec<&SyntaxNode> = ns
        .child_nodes()
        .filter(|n| n.kind() == SyntaxKind::UsingDirective)
        .collect();
    if inner_usings.is_empty() {
        return source.to_string();
    }

    // Abort if any using inside the namespace has preprocessor directives attached.
    if has_preprocessor_in_nodes(&inner_usings) {
        return source.to_string();
    }

    let Some(first_u) = inner_usings.first().and_then(|u| u.first_token()) else {
        return source.to_string();
    };
    let Some(last_u) = inner_usings.last().and_then(|u| u.last_token()) else {
        return source.to_string();
    };

    // Collect the using lines to move.
    let mut moved_lines = Vec::with_capacity(inner_usings.len());
    for u in &inner_usings {
        let Some(ft) = u.first_token() else {
            return source.to_string();
        };
        let Some(lt) = u.last_token() else {
            return source.to_string();
        };
        let end = trailing_inline_end(lt);
        moved_lines.push(source[ft.range.start..end].to_string());
    }

    // Remove range inside namespace: from start of first using's line to end of last using's full trailing trivia.
    let remove_start = line_start_of(source, first_u.range.start);
    let mut remove_end = last_u.full_range().end;
    // Consume one extra blank line immediately following the removed usings if present.
    if let Some(rest) = source.get(remove_end..) {
        if rest.starts_with("\r\n") {
            remove_end += 2;
        } else if rest.starts_with('\n') || rest.starts_with('\r') {
            remove_end += 1;
        }
    }

    // Insertion point: right after existing top-level usings if any, else right before `namespace`.
    let existing_top_usings: Vec<&SyntaxNode> = root
        .child_nodes()
        .filter(|n| n.kind() == SyntaxKind::UsingDirective)
        .collect();

    let (insert_pos, insert_text) = if let Some(last_top) = existing_top_usings.last() {
        let Some(lt) = last_top.last_token() else {
            return source.to_string();
        };
        let pos = trailing_inline_end(lt);
        let mut text = String::new();
        for line in &moved_lines {
            text.push_str(eol);
            text.push_str(line);
        }
        (pos, text)
    } else {
        let Some(ns_first) = ns.first_token() else {
            return source.to_string();
        };
        let pos = ns_first.range.start;
        let mut text = moved_lines.join(eol);
        text.push_str(eol);
        text.push_str(eol);
        (pos, text)
    };

    if insert_pos > remove_start {
        return source.to_string();
    }

    let edits = vec![
        TextEdit {
            range: TextRange::new(insert_pos, insert_pos),
            replacement: insert_text,
        },
        TextEdit {
            range: TextRange::new(remove_start, remove_end),
            replacement: String::new(),
        },
    ];

    apply_edits(source, edits)
}

fn move_usings_inside_namespace(source: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(source, options);
    if !parsed.ok() {
        return source.to_string();
    }
    let root = parsed.syntax();
    let eol = target_eol(source, options);

    let mut target_ns: Option<&SyntaxNode> = None;
    let mut movable_usings: Vec<&SyntaxNode> = Vec::new();

    for child in root.child_nodes() {
        match child.kind() {
            SyntaxKind::UsingDirective => {
                if target_ns.is_none() {
                    let is_global = child
                        .first_token()
                        .is_some_and(|t| t.is_keyword("global"));
                    if !is_global {
                        movable_usings.push(child);
                    }
                }
            }
            SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration => {
                if target_ns.is_some() {
                    return source.to_string(); // Multiple namespaces -> skip
                }
                target_ns = Some(child);
            }
            SyntaxKind::AttributeList => {}
            _ => return source.to_string(),
        }
    }

    let Some(ns) = target_ns else {
        return source.to_string();
    };
    if movable_usings.is_empty() || has_preprocessor_in_nodes(&movable_usings) {
        return source.to_string();
    }

    // Find insertion anchor inside namespace: right after `{` (block) or `;` (file-scoped).
    let anchor_tok = if ns.kind() == SyntaxKind::NamespaceDeclaration {
        ns.child_tokens().find(|t| t.kind == SyntaxKind::OpenBrace)
    } else {
        ns.child_tokens().find(|t| t.kind == SyntaxKind::Semicolon)
    };
    let Some(anchor_tok) = anchor_tok else {
        return source.to_string();
    };

    let Some(first_u) = movable_usings.first().and_then(|u| u.first_token()) else {
        return source.to_string();
    };
    let Some(last_u) = movable_usings.last().and_then(|u| u.last_token()) else {
        return source.to_string();
    };

    let mut moved_lines = Vec::with_capacity(movable_usings.len());
    for u in &movable_usings {
        let Some(ft) = u.first_token() else {
            return source.to_string();
        };
        let Some(lt) = u.last_token() else {
            return source.to_string();
        };
        let end = trailing_inline_end(lt);
        moved_lines.push(source[ft.range.start..end].to_string());
    }

    // Remove from start of first movable using's own line (preserving file headers above it!).
    let remove_start = line_start_of(source, first_u.range.start);
    let mut remove_end = last_u.full_range().end;
    let has_remaining_top_level_before = source[..remove_start]
        .lines()
        .any(|l| !l.trim().is_empty());
    if !has_remaining_top_level_before
        && let Some(rest) = source.get(remove_end..)
    {
        if rest.starts_with("\r\n") {
            remove_end += 2;
        } else if rest.starts_with('\n') || rest.starts_with('\r') {
            remove_end += 1;
        }
    }

    let insert_pos = trailing_inline_end(anchor_tok);
    let has_existing_inner_usings = ns
        .child_nodes()
        .any(|c| c.kind() == SyntaxKind::UsingDirective);
    let mut insert_text = String::new();
    for line in &moved_lines {
        insert_text.push_str(eol);
        insert_text.push_str(line);
    }
    if !has_existing_inner_usings {
        insert_text.push_str(eol);
    }

    if remove_end > insert_pos {
        return source.to_string();
    }

    let edits = vec![
        TextEdit {
            range: TextRange::new(remove_start, remove_end),
            replacement: String::new(),
        },
        TextEdit {
            range: TextRange::new(insert_pos, insert_pos),
            replacement: insert_text,
        },
    ];

    apply_edits(source, edits)
}

fn has_preprocessor_in_nodes(nodes: &[&SyntaxNode]) -> bool {
    for (idx, node) in nodes.iter().enumerate() {
        for (ti, tok) in node.tokens().enumerate() {
            let check_leading = idx > 0 || ti > 0;
            if check_leading
                && tok
                    .leading_trivia
                    .iter()
                    .any(|t| t.kind == SyntaxKind::PreprocessorDirective)
            {
                return true;
            }
            if tok
                .trailing_trivia
                .iter()
                .any(|t| t.kind == SyntaxKind::PreprocessorDirective)
            {
                return true;
            }
        }
    }
    false
}

// =============================================================================
// 3. `dotnet_style_require_accessibility_modifiers`
// =============================================================================

/// What IDE0040 does to one declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AccessibilityFix {
    /// Remove its accessibility modifiers (`omit_if_default`, or `public` on an interface
    /// member under `for_non_interface_members`).
    Remove,
    /// Add these accessibility keywords.
    Add(String),
}

/// IDE0040 (`AddOrRemoveAccessibilityModifiers`), with Roslyn's fix
/// (`AddOrRemoveAccessibilityModifiersHelpers.UpdateDeclaration`).
///
/// The fix calls `SyntaxGenerator.WithAccessibility`, which rebuilds the modifier list in
/// the generator's order (`AsModifierList`: accessibility, `file`, `abstract`, `new`,
/// `sealed`, `override`, `virtual`, `static`, `async`, `const`, `readonly`, `unsafe`,
/// `volatile`, `extern`, `required`, `fixed`, `ref`, `partial`) and reuses the original
/// tokens with their own trivia (`Merge`): adding or removing an accessibility also
/// reorders the other modifiers. `PreserveTrivia` moves the declaration's leading trivia to
/// its new first token. A removed modifier takes its trivia with it (a comment after
/// `private` too) and nothing is formatted; only an added keyword carries elastic trivia,
/// so `after_fix` (the fix cleanup) formats only around it.
fn apply_require_accessibility_modifiers(
    source: &str,
    options: &FormatOptions,
    after_fix: Option<&AfterFix<'_>>,
) -> String {
    if options.is_rule_disabled(
        "IDE0040",
        Some("dotnet_style_require_accessibility_modifiers"),
    ) || matches!(
        options.require_accessibility_modifiers,
        AccessibilityModifierPreference::Never | AccessibilityModifierPreference::Preserve
    ) {
        return source.to_string();
    }
    // 1. The modifier lists of the fixed declarations, in the generator's order, without
    //    the accessibility the fix removes (original tokens: no formatting).
    let rewritten = rewrite_accessibility_modifier_lists(source, options);
    // 2. The accessibility the fix adds, first in the list (new tokens: formatted).
    let added = insert_accessibility_modifiers(&rewritten, options);
    match after_fix {
        Some(f) if added != rewritten => f(&rewritten, &added),
        _ => added,
    }
}

/// The declarations IDE0040 reports and what its fix does to each
/// (`CSharpAddOrRemoveAccessibilityModifiersDiagnosticAnalyzer` and
/// `CSharpAddOrRemoveAccessibilityModifiers.ShouldUpdateAccessibilityModifier`).
fn accessibility_fixes(
    cst: &CstIndex<'_>,
    errors: &[SyntaxError],
    options: &FormatOptions,
) -> Vec<(usize, AccessibilityFix)> {
    let preference = options.require_accessibility_modifiers;
    let mut fixes = Vec::new();
    for node_id in 0..cst.nodes.len() {
        let kind = cst.nodes[node_id].kind;
        if !kind.is_member_declaration() || !visited_by_accessibility_analyzer(cst, node_id) {
            continue;
        }
        if overlaps_any_error(cst.nodes[node_id].node.trimmed_range(), errors)
            || in_generated_code_declaration(cst, node_id)
        {
            continue;
        }
        let modifiers = declaration_modifiers(cst, node_id);
        let has = |text: &str| modifiers.iter().any(|&t| cst.tokens[t].token.text == text);
        // `GetNameToken`: conversion operators have no name and are never reported.
        if kind == SyntaxKind::OperatorDeclaration
            && cst.direct_child_tokens_iter(node_id).any(|t| {
                let tok = cst.tokens[t].token;
                tok.kind.is_keyword() && matches!(tok.text.as_str(), "implicit" | "explicit")
            })
        {
            continue;
        }
        // `CanHaveAccessibility`.
        let can_have = match kind {
            k if k.is_type_declaration() => !has("file"),
            SyntaxKind::FieldDeclaration => true,
            SyntaxKind::ConstructorDeclaration => !has("static"),
            SyntaxKind::MethodDeclaration => !has("partial") && !is_explicit_interface_member(cst, node_id),
            SyntaxKind::PropertyDeclaration
            | SyntaxKind::IndexerDeclaration
            | SyntaxKind::EventDeclaration
            | SyntaxKind::OperatorDeclaration => !is_explicit_interface_member(cst, node_id),
            _ => false,
        };
        if !can_have {
            continue;
        }
        let accessibility: Vec<&str> = modifiers
            .iter()
            .map(|&t| cst.tokens[t].token.text.as_str())
            .filter(|t| is_accessibility_keyword(t))
            .collect();
        let parent_kind = cst.parent_kind(node_id);
        let in_interface = parent_kind == Some(SyntaxKind::InterfaceDeclaration);
        let fix = match preference {
            AccessibilityModifierPreference::Always => {
                if !accessibility.is_empty() {
                    continue;
                }
                match preferred_accessibility(cst, node_id, &modifiers, options) {
                    Some(access) => AccessibilityFix::Add(access),
                    None => continue,
                }
            }
            AccessibilityModifierPreference::ForNonInterfaceMembers => {
                if in_interface {
                    if accessibility != ["public"] {
                        continue;
                    }
                    AccessibilityFix::Remove
                } else {
                    if !accessibility.is_empty() {
                        continue;
                    }
                    match preferred_accessibility(cst, node_id, &modifiers, options) {
                        Some(access) => AccessibilityFix::Add(access),
                        None => continue,
                    }
                }
            }
            AccessibilityModifierPreference::OmitIfDefault => {
                let default = match parent_kind {
                    Some(
                        SyntaxKind::CompilationUnit
                        | SyntaxKind::NamespaceDeclaration
                        | SyntaxKind::FileScopedNamespaceDeclaration,
                    ) => "internal",
                    Some(SyntaxKind::ClassDeclaration | SyntaxKind::StructDeclaration | SyntaxKind::RecordDeclaration) => {
                        "private"
                    }
                    Some(SyntaxKind::InterfaceDeclaration) => "public",
                    _ => continue,
                };
                // `GetAccessibilityAndModifiers`: the last keyword wins, but `private
                // protected` and `protected internal` (either order) are their own.
                if accessibility != [default] {
                    continue;
                }
                AccessibilityFix::Remove
            }
            AccessibilityModifierPreference::Never | AccessibilityModifierPreference::Preserve => continue,
        };
        fixes.push((node_id, fix));
    }
    fixes
}

/// The analyzer driver drops a code-style diagnostic located in generated code: in a
/// declaration with `[GeneratedCode]` (`System.CodeDom.Compiler.GeneratedCodeAttribute`),
/// or nested in one (`GeneratedCodeUtilities.IsGeneratedSymbolWithGeneratedCodeAttribute`
/// checks the containing symbols). An attribute on the return value or a parameter does
/// not count, nor does one on a partial type with another part (a symbol with several
/// declarations is never generated); csfmt sees the parts in this file only.
fn in_generated_code_declaration(cst: &CstIndex<'_>, node_id: usize) -> bool {
    let mut current = Some(node_id);
    while let Some(id) = current {
        if cst.nodes[id].kind.is_member_declaration() && has_generated_code_attribute(cst, id) {
            let partial = cst.direct_child_tokens_iter(id).any(|t| {
                let tok = cst.tokens[t].token;
                tok.kind.is_keyword() && tok.text == "partial"
            });
            let other_part = partial && {
                let identity = type_identity(cst, id);
                (0..cst.nodes.len())
                    .any(|o| o != id && cst.nodes[o].kind.is_type_declaration() && type_identity(cst, o) == identity)
            };
            if !other_part {
                return true;
            }
        }
        current = cst.nodes[id].parent;
    }
    false
}

fn has_generated_code_attribute(cst: &CstIndex<'_>, node_id: usize) -> bool {
    cst.direct_child_nodes_iter(node_id)
        .filter(|&list| cst.nodes[list].kind == SyntaxKind::AttributeList)
        .filter(|&list| {
            // `[return: ...]`, `[param: ...]`, `[field: ...]` apply to something else.
            let tokens: Vec<usize> = cst.direct_child_tokens_iter(list).collect();
            !tokens.windows(2).any(|w| {
                cst.tokens[w[1]].token.kind == SyntaxKind::Colon
                    && matches!(cst.tokens[w[0]].token.text.as_str(), "return" | "param" | "field" | "typevar")
            })
        })
        .flat_map(|list| cst.direct_child_nodes_iter(list).collect::<Vec<_>>())
        .filter(|&attr| cst.nodes[attr].kind == SyntaxKind::Attribute)
        .any(|attr| {
            let name_end = cst
                .direct_child_nodes_iter(attr)
                .find(|&c| cst.nodes[c].kind == SyntaxKind::ArgumentList)
                .map_or(cst.nodes[attr].last_tok, |args| cst.nodes[args].first_tok);
            name_end > cst.nodes[attr].first_tok
                && matches!(
                    cst.tokens[name_end - 1].token.text.as_str(),
                    "GeneratedCode" | "GeneratedCodeAttribute"
                )
        })
}

/// The analyzer visits the members of the compilation unit, of namespaces and of type
/// declarations (`TypeDeclarationSyntax`: not enums), recursively.
fn visited_by_accessibility_analyzer(cst: &CstIndex<'_>, node_id: usize) -> bool {
    let mut current = cst.nodes[node_id].parent;
    while let Some(id) = current {
        match cst.nodes[id].kind {
            SyntaxKind::CompilationUnit => return true,
            SyntaxKind::NamespaceDeclaration
            | SyntaxKind::FileScopedNamespaceDeclaration
            | SyntaxKind::ClassDeclaration
            | SyntaxKind::StructDeclaration
            | SyntaxKind::RecordDeclaration
            | SyntaxKind::InterfaceDeclaration
            | SyntaxKind::ExtensionDeclaration => current = cst.nodes[id].parent,
            _ => return false,
        }
    }
    false
}

/// The accessibility the fix adds (`GetPreferredAccessibility`): `public` in an interface,
/// `protected` for an abstract and `public` for a virtual method, property or event, else
/// the symbol's declared accessibility (`private` for a member, `internal` for a top-level
/// type, the merged accessibility of a partial type). `None` when that is not known from
/// this file: an override (the overridden member's accessibility) or a partial type whose
/// other parts may be in another file.
fn preferred_accessibility(
    cst: &CstIndex<'_>,
    node_id: usize,
    modifiers: &[usize],
    options: &FormatOptions,
) -> Option<String> {
    let kind = cst.nodes[node_id].kind;
    let has = |text: &str| modifiers.iter().any(|&t| cst.tokens[t].token.text == text);
    let parent_kind = cst.parent_kind(node_id);
    let member_kind = matches!(
        kind,
        SyntaxKind::MethodDeclaration
            | SyntaxKind::PropertyDeclaration
            | SyntaxKind::IndexerDeclaration
            | SyntaxKind::EventDeclaration
            | SyntaxKind::OperatorDeclaration
    );
    if member_kind && has("override") {
        return None;
    }
    if parent_kind == Some(SyntaxKind::InterfaceDeclaration) {
        return Some("public".to_string());
    }
    if member_kind && has("abstract") {
        return Some("protected".to_string());
    }
    if member_kind && has("virtual") {
        return Some("public".to_string());
    }
    let default = match parent_kind {
        Some(
            SyntaxKind::CompilationUnit
            | SyntaxKind::NamespaceDeclaration
            | SyntaxKind::FileScopedNamespaceDeclaration,
        ) => "internal",
        _ => "private",
    };
    if kind.is_type_declaration() && has("partial") {
        return match partial_type_accessibility(cst, node_id, options) {
            Some(Some(declared)) => Some(declared),
            Some(None) => Some(default.to_string()),
            None => None,
        };
    }
    Some(default.to_string())
}

fn is_accessibility_keyword(text: &str) -> bool {
    matches!(text, "public" | "private" | "protected" | "internal")
}

/// The generator's modifier order (`CSharpSyntaxGenerator.AsModifierList`), after the
/// accessibility keywords.
const GENERATOR_MODIFIER_ORDER: &[&str] = &[
    "file", "abstract", "new", "sealed", "override", "virtual", "static", "async", "const", "readonly", "unsafe",
    "volatile", "extern", "required", "fixed", "ref", "partial",
];

/// Step 1 of IDE0040's fix: every fixed declaration's modifiers in the generator's order,
/// without the accessibility keywords the fix removes.
fn rewrite_accessibility_modifier_lists(source: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(source, options);
    let cst = CstIndex::build(parsed.syntax());
    let mut edits = Vec::new();
    for (node_id, fix) in accessibility_fixes(&cst, parsed.errors(), options) {
        let modifiers = declaration_modifiers(&cst, node_id);
        let Some(&first) = modifiers.first() else {
            continue;
        };
        let text_of = |t: usize| cst.tokens[t].token.text.as_str();
        let mut kept: Vec<usize> = Vec::new();
        for name in GENERATOR_MODIFIER_ORDER {
            if let Some(&t) = modifiers.iter().find(|&&t| text_of(t) == *name) {
                kept.push(t);
            }
        }
        let removed: Vec<usize> = modifiers.iter().copied().filter(|t| !kept.contains(t)).collect();
        if removed.iter().any(|&t| !is_accessibility_keyword(text_of(t)))
            || (fix != AccessibilityFix::Remove && !removed.is_empty())
        {
            // A duplicate or unknown modifier: the code does not compile.
            continue;
        }
        if kept == modifiers {
            continue;
        }
        let token = |t: usize| cst.tokens[t].token;
        // Trivia a removed modifier takes away: leave a directive alone.
        let carries_directive = |t: usize| {
            let tok = token(t);
            tok.leading_trivia.iter().chain(&tok.trailing_trivia).any(|tr| matches!(tr.kind, SyntaxKind::PreprocessorDirective | SyntaxKind::DisabledText))
        };
        let attributes = first_non_attribute_tok_idx(&cst, node_id) != Some(cst.nodes[node_id].first_tok);
        if removed.iter().any(|&t| (attributes || t != first) && carries_directive(t)) {
            continue;
        }
        let trivia_text = |trivia: &[csfmt_syntax::SyntaxTrivia]| trivia.iter().map(|t| t.text.as_str()).collect::<String>();
        let full_start = token(first).full_range().start;
        let full_end = token(*modifiers.last().unwrap()).full_range().end;
        let mut replacement = String::new();
        if !attributes {
            replacement.push_str(&trivia_text(&token(first).leading_trivia));
        }
        for &t in &kept {
            if attributes || t != first {
                replacement.push_str(&trivia_text(&token(t).leading_trivia));
            }
            replacement.push_str(text_of(t));
            replacement.push_str(&trivia_text(&token(t).trailing_trivia));
        }
        edits.push(TextEdit {
            range: TextRange::new(full_start, full_end),
            replacement,
        });
    }
    apply_edits(source, edits)
}

/// Step 2 of IDE0040's fix: the added accessibility keywords, before the other modifiers.
fn insert_accessibility_modifiers(source: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(source, options);
    let cst = CstIndex::build(parsed.syntax());
    let mut edits = Vec::new();
    for (node_id, fix) in accessibility_fixes(&cst, parsed.errors(), options) {
        let AccessibilityFix::Add(access) = fix else {
            continue;
        };
        let Some(tok_idx) = first_non_attribute_tok_idx(&cst, node_id) else {
            continue;
        };
        let insert_pos = cst.tokens[tok_idx].token.range.start;
        edits.push(TextEdit {
            range: TextRange::new(insert_pos, insert_pos),
            replacement: format!("{access} "),
        });
    }
    apply_edits(source, edits)
}

/// A declaration's modifier tokens as Roslyn's parser reads them (`Modifiers`): the
/// modifier keywords after its attribute lists. `ref` is a modifier only on a struct
/// (elsewhere it starts the type), and nothing after `fixed` is (the fixed-size buffer's
/// element type follows).
fn declaration_modifiers(cst: &CstIndex<'_>, node_id: usize) -> Vec<usize> {
    let mut modifiers = Vec::new();
    let Some(start) = first_non_attribute_tok_idx(cst, node_id) else {
        return modifiers;
    };
    let kind = cst.nodes[node_id].kind;
    let mut idx = start;
    while idx < cst.nodes[node_id].last_tok && cst.tokens[idx].parent == node_id {
        let tok = cst.tokens[idx].token;
        if !tok.kind.is_keyword() || !is_member_modifier(&tok.text) {
            break;
        }
        if tok.text == "ref" && kind != SyntaxKind::StructDeclaration {
            break;
        }
        modifiers.push(idx);
        if tok.text == "fixed" {
            break;
        }
        idx += 1;
    }
    modifiers
}

fn is_member_modifier(text: &str) -> bool {
    is_accessibility_keyword(text) || GENERATOR_MODIFIER_ORDER.contains(&text)
}

/// The accessibility a partial type declaration without one gets: `Some(Some(keywords))`
/// when another part declares it, `Some(None)` (the default) when every part is known (the
/// type is nested in types that are not partial, or the project's other files were read),
/// and `None` when a part in another file could declare it.
fn partial_type_accessibility(cst: &CstIndex<'_>, node_id: usize, options: &FormatOptions) -> Option<Option<String>> {
    let identity = type_identity(cst, node_id);
    for other in 0..cst.nodes.len() {
        if other != node_id
            && cst.nodes[other].kind.is_type_declaration()
            && type_identity(cst, other) == identity
        {
            let keywords = accessibility_keywords(cst, other);
            if !keywords.is_empty() {
                return Some(Some(keywords.join(" ")));
            }
        }
    }
    if let Some(project) = &options.partial_type_accessibility {
        return Some(project.get(&identity).cloned());
    }
    let mut nested = false;
    let mut parent = cst.nodes[node_id].parent;
    while let Some(id) = parent {
        if cst.nodes[id].kind.is_type_declaration() {
            if cst.direct_child_tokens_iter(id).any(|t| {
                let tok = cst.tokens[t].token;
                tok.kind.is_keyword() && tok.text == "partial"
            }) {
                return None;
            }
            nested = true;
        }
        parent = cst.nodes[id].parent;
    }
    nested.then_some(None)
}

/// The accessibility keywords of every partial type declaration of `source` that states
/// one, keyed by [`type_identity`].
pub(crate) fn declared_partial_type_accessibilities(source: &str, options: &FormatOptions) -> Vec<(String, String)> {
    let parsed = crate::parse_source(source, options);
    let cst = CstIndex::build(parsed.syntax());
    let mut out = Vec::new();
    for id in 0..cst.nodes.len() {
        if !cst.nodes[id].kind.is_type_declaration() {
            continue;
        }
        let modifiers = declaration_modifiers(&cst, id);
        if !modifiers.iter().any(|&t| cst.tokens[t].token.text == "partial") {
            continue;
        }
        let keywords = accessibility_keywords(&cst, id);
        if !keywords.is_empty() {
            out.push((type_identity(&cst, id), keywords.join(" ")));
        }
    }
    out
}

fn accessibility_keywords<'a>(cst: &CstIndex<'a>, node_id: usize) -> Vec<&'a str> {
    cst.direct_child_tokens_iter(node_id)
        .map(|t| cst.tokens[t].token)
        .filter(|t| {
            t.kind.is_keyword() && matches!(t.text.as_str(), "public" | "private" | "protected" | "internal" | "file")
        })
        .map(|t| t.text.as_str())
        .collect()
}

/// The qualified name and arity of a type declaration (the parts of a partial type share it).
fn type_identity(cst: &CstIndex<'_>, node_id: usize) -> String {
    let mut parts = Vec::new();
    let mut current = Some(node_id);
    while let Some(id) = current {
        let kind = cst.nodes[id].kind;
        if kind.is_type_declaration() {
            let name = cst
                .direct_child_tokens_iter(id)
                .map(|t| cst.tokens[t].token)
                .find(|t| t.kind == SyntaxKind::Identifier)
                .map_or("", |t| t.text.as_str());
            let arity = cst
                .direct_child_nodes_iter(id)
                .find(|&c| cst.nodes[c].kind == SyntaxKind::TypeParameterList)
                .map_or(0, |c| cst.direct_child_tokens_of_kind(c, SyntaxKind::Comma).len() + 1);
            parts.push(format!("{name}`{arity}"));
        } else if matches!(
            kind,
            SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration
        ) {
            let text = cst.nodes[id].node.trimmed_text();
            let head = text.split(['{', ';']).next().unwrap_or("");
            let name: String = head.trim_start().trim_start_matches("namespace").chars().filter(|c| !c.is_whitespace()).collect();
            parts.push(name);
        }
        current = cst.nodes[id].parent;
    }
    parts.reverse();
    parts.join(".")
}

fn is_explicit_interface_member(cst: &CstIndex<'_>, node_id: usize) -> bool {
    let kind = cst.nodes[node_id].kind;
    if !matches!(
        kind,
        SyntaxKind::MethodDeclaration
            | SyntaxKind::PropertyDeclaration
            | SyntaxKind::EventDeclaration
            | SyntaxKind::IndexerDeclaration
    ) {
        return false;
    }

    // In `csfmt-syntax`, a member declaration's children after attributes/modifiers are:
    //   [return_type_elem, member_name_elem, ...] (or `event`, type, member_name for events).
    // When the member name is an explicit interface implementation (`IFoo.Bar` or `IFoo.this`),
    // `parse_member_name` wraps it in `SyntaxKind::QualifiedName`!
    // Note: the return type itself could also be a `QualifiedName` (like `System.String Foo()`),
    // so we specifically check whether the member name element (the element AFTER the type) is a `QualifiedName`!
    let node = cst.nodes[node_id].node;
    let mut seen_type = false;
    for child in node.children() {
        match child {
            csfmt_syntax::SyntaxElement::Node(n) => {
                if n.kind() == SyntaxKind::AttributeList {
                    continue;
                }
                if !seen_type {
                    seen_type = true;
                } else {
                    return n.kind() == SyntaxKind::QualifiedName;
                }
            }
            csfmt_syntax::SyntaxElement::Token(t) => {
                if t.kind.is_keyword() && is_any_modifier_or_event(&t.text) {
                    continue;
                }
                if !seen_type {
                    // Predefined type token like `void`, `int`, `string`, or simple type identifier
                    seen_type = true;
                } else {
                    return false;
                }
            }
        }
    }
    false
}

fn is_any_modifier_or_event(text: &str) -> bool {
    matches!(
        text,
        "public"
            | "private"
            | "protected"
            | "internal"
            | "file"
            | "static"
            | "abstract"
            | "sealed"
            | "partial"
            | "unsafe"
            | "new"
            | "readonly"
            | "ref"
            | "extern"
            | "virtual"
            | "override"
            | "volatile"
            | "async"
            | "const"
            | "required"
            | "scoped"
            | "fixed"
            | "event"
    )
}


// =============================================================================
// 4. `csharp_preferred_modifier_order`
// =============================================================================

/// IDE0036 (`CSharpOrderModifiersDiagnosticAnalyzer` and `AbstractOrderModifiersCodeFixProvider`).
///
/// The analyzer checks the modifiers of every member declaration (recursing through
/// namespaces and types, not into bodies) and of property, indexer and event accessors.
/// The fix sorts the keywords stably by their position in the preferred order (keywords
/// it does not list last, `partial` always last) and gives each sorted keyword the trivia
/// of the keyword that was at its position (`WithTriviaFrom(modifiers[i])`): comments and
/// line breaks between modifiers stay where they are, and nothing is formatted.
/// An entry of the list that is not a C# keyword turns the rule off (`TryParse`).
fn apply_preferred_modifier_order(source: &str, options: &FormatOptions) -> String {
    let order = &options.preferred_modifier_order;
    if order.is_empty()
        || options.is_rule_disabled("IDE0036", Some("csharp_preferred_modifier_order"))
        || !order
            .iter()
            .all(|m| SyntaxKind::is_reserved_keyword(m) || SyntaxKind::is_contextual_keyword(m))
    {
        return source.to_string();
    }

    let parsed = crate::parse_source(source, options);
    let errors = parsed.errors();
    let cst = CstIndex::build(parsed.syntax());

    let mut edits = Vec::new();
    for node_id in 0..cst.nodes.len() {
        let kind = cst.nodes[node_id].kind;
        let visited = if kind == SyntaxKind::AccessorDeclaration {
            cst.parent_kind(node_id) == Some(SyntaxKind::AccessorList)
                && cst.nodes[node_id]
                    .parent
                    .and_then(|list| cst.nodes[list].parent)
                    .is_some_and(|member| visited_by_modifier_order_analyzer(&cst, member))
        } else {
            kind.is_member_declaration() && visited_by_modifier_order_analyzer(&cst, node_id)
        };
        if !visited
            || overlaps_any_error(cst.nodes[node_id].node.trimmed_range(), errors)
            || in_generated_code_declaration(&cst, node_id)
        {
            continue;
        }

        let mods = declaration_modifiers(&cst, node_id);
        if mods.len() < 2 {
            continue;
        }
        // A directive between the keywords: leave the declaration alone.
        if mods.windows(2).any(|w| {
            let (a, b) = (cst.tokens[w[0]].token, cst.tokens[w[1]].token);
            a.trailing_trivia
                .iter()
                .chain(&b.leading_trivia)
                .any(|t| matches!(t.kind, SyntaxKind::PreprocessorDirective | SyntaxKind::DisabledText))
        }) {
            continue;
        }

        let text_of = |t: usize| cst.tokens[t].token.text.as_str();
        let rank = |t: usize| {
            let text = text_of(t);
            if text == "partial" {
                return usize::MAX;
            }
            order.iter().position(|m| m == text).unwrap_or(usize::MAX)
        };
        let mut sorted = mods.clone();
        sorted.sort_by_key(|&t| rank(t));
        if sorted == mods {
            continue;
        }
        for (&at, &keyword) in mods.iter().zip(&sorted) {
            if at != keyword {
                edits.push(TextEdit {
                    range: cst.tokens[at].token.range,
                    replacement: text_of(keyword).to_string(),
                });
            }
        }
    }

    apply_edits(source, edits)
}

/// IDE0036 checks the member declarations of the compilation unit, namespaces and other
/// member declarations (types, enums), not those in bodies.
fn visited_by_modifier_order_analyzer(cst: &CstIndex<'_>, node_id: usize) -> bool {
    let mut current = cst.nodes[node_id].parent;
    while let Some(id) = current {
        match cst.nodes[id].kind {
            SyntaxKind::CompilationUnit => return true,
            SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration => {}
            kind if kind.is_member_declaration() => {}
            _ => return false,
        }
        current = cst.nodes[id].parent;
    }
    false
}

fn first_non_attribute_tok_idx(cst: &CstIndex<'_>, node_id: usize) -> Option<usize> {
    let info = &cst.nodes[node_id];
    let mut tok_idx = info.first_tok;
    for child_id in cst.direct_child_nodes(node_id) {
        if cst.nodes[child_id].kind == SyntaxKind::AttributeList {
            tok_idx = cst.nodes[child_id].last_tok;
        } else {
            break;
        }
    }
    (tok_idx < info.last_tok && tok_idx < cst.tokens.len()).then_some(tok_idx)
}


// =============================================================================
// 5. `csharp_style_inlined_variable_declaration`
// =============================================================================

fn apply_inlined_variable_declaration(source: &str, options: &FormatOptions) -> String {
    if options.inlined_variable_declaration != Some(true)
        || options.is_rule_disabled("IDE0018", Some("csharp_style_inlined_variable_declaration"))
    {
        return source.to_string();
    }

    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        let kind = cst.nodes[node_id].kind;
        if !matches!(kind, SyntaxKind::Block | SyntaxKind::SwitchSection) {
            continue;
        }
        let stmts: Vec<usize> = cst
            .direct_child_nodes(node_id)
            .into_iter()
            .filter(|&cid| cst.nodes[cid].kind.is_statement())
            .collect();

        let mut i = 0;
        while i + 1 < stmts.len() {
            let decl_id = stmts[i];
            let next_id = stmts[i + 1];

            if let Some((del_edit, arg_edit)) =
                try_inline_out_var(source, &cst, decl_id, next_id, errors)
            {
                edits.push(del_edit);
                edits.push(arg_edit);
                i += 2;
            } else {
                i += 1;
            }
        }
    }

    apply_edits(source, edits)
}

fn try_inline_out_var(
    source: &str,
    cst: &CstIndex<'_>,
    decl_id: usize,
    next_id: usize,
    errors: &[SyntaxError],
) -> Option<(TextEdit, TextEdit)> {
    let decl_node = cst.nodes[decl_id].node;
    let next_node = cst.nodes[next_id].node;
    if decl_node.kind() != SyntaxKind::LocalDeclarationStatement {
        return None;
    }
    if overlaps_any_error(decl_node.trimmed_range(), errors)
        || overlaps_any_error(next_node.trimmed_range(), errors)
        || decl_node.descendants().any(|d| d.kind() == SyntaxKind::Error)
        || next_node.descendants().any(|d| d.kind() == SyntaxKind::Error)
    {
        return None;
    }

    // Must be `Type name;` with no modifiers, no `=`, no `,`.
    let children = decl_node.children();
    if children.len() != 3 {
        return None;
    }
    let type_elem = &children[0];
    let name_tok = children[1].as_token()?;
    let semi_tok = children[2].as_token()?;
    if !is_ident_like(name_tok) || semi_tok.kind != SyntaxKind::Semicolon {
        return None;
    }
    if has_inline_comment(semi_tok)
        || decl_node.tokens().any(|t| {
            t.leading_trivia
                .iter()
                .chain(t.trailing_trivia.iter())
                .any(|tr| tr.kind == SyntaxKind::PreprocessorDirective)
        })
    {
        return None;
    }

    let type_range = element_trimmed_range(type_elem)?;
    let type_text = source.get(type_range.start..type_range.end)?.trim();
    if type_text.is_empty() || type_text == "var" {
        return None;
    }
    let var_name = name_tok.text.as_str();

    // Find the first `Argument` in `next_id` of the form `out <var_name>` at the same scope
    // (not nested inside an inner `Block`, `LambdaExpression`, or `LocalFunctionStatement`).
    let mut found_out_arg: Option<usize> = None;
    let next_first = cst.nodes[next_id].first_tok;
    let next_last = cst.nodes[next_id].last_tok;

    for id in next_id + 1..cst.nodes.len() {
        if cst.nodes[id].first_tok >= next_last {
            break;
        }
        if cst.nodes[id].kind != SyntaxKind::Argument {
            continue;
        }
        let arg_children = cst.nodes[id].node.children();
        // Match `[out, name]` or `[paramName, :, out, name]` (no existing type between `out` and `name`).
        let (out_tok, ident_tok) = match arg_children {
            [SyntaxElement::Token(o), SyntaxElement::Token(ident)]
                if o.is_keyword("out") && is_ident_like(ident) =>
            {
                (o, ident)
            }
            [
                SyntaxElement::Token(_),
                SyntaxElement::Token(colon),
                SyntaxElement::Token(o),
                SyntaxElement::Token(ident),
            ] if colon.kind == SyntaxKind::Colon && o.is_keyword("out") && is_ident_like(ident) => {
                (o, ident)
            }
            _ => continue,
        };

        if ident_tok.text != var_name {
            continue;
        }
        // Ensure the argument is not inside a nested scope that would shrink variable visibility.
        if is_inside_nested_scope(cst, id, next_id) {
            return None;
        }
        // Ensure `var_name` is not referenced earlier in `next_id` before this `out` argument.
        let arg_first_tok = cst.nodes[id].first_tok;
        for tok_info in &cst.tokens[next_first..arg_first_tok] {
            let t = tok_info.token;
            if is_ident_like(t) && t.text == var_name {
                return None;
            }
        }
        let _ = out_tok;
        found_out_arg = Some(id);
        break;
    }

    let arg_id = found_out_arg?;
    let arg_node = cst.nodes[arg_id].node;
    let out_tok = arg_node
        .child_tokens()
        .find(|t| t.is_keyword("out"))?;
    let ident_tok = arg_node
        .child_tokens()
        .find(|t| is_ident_like(t) && t.text == var_name)?;

    let decl_first_tok = decl_node.first_token()?;
    let line_start = line_start_of(source, decl_first_tok.range.start);
    // Only delete from `line_start` if nothing precedes the declaration on its line.
    let del_start = if source[line_start..decl_first_tok.range.start]
        .chars()
        .all(|c| c == ' ' || c == '\t')
    {
        line_start
    } else {
        decl_first_tok.range.start
    };
    let del_end = semi_tok.full_range().end;

    Some((
        TextEdit {
            range: TextRange::new(del_start, del_end),
            replacement: String::new(),
        },
        TextEdit {
            range: TextRange::new(out_tok.range.start, ident_tok.range.end),
            replacement: format!("out {type_text} {var_name}"),
        },
    ))
}

fn is_inside_nested_scope(cst: &CstIndex<'_>, mut node_id: usize, stop_at: usize) -> bool {
    while node_id != stop_at {
        match cst.nodes[node_id].parent {
            Some(p) => {
                if p == stop_at {
                    return false;
                }
                if matches!(
                    cst.nodes[p].kind,
                    SyntaxKind::Block
                        | SyntaxKind::LambdaExpression
                        | SyntaxKind::LocalFunctionStatement
                ) {
                    return true;
                }
                node_id = p;
            }
            None => return true,
        }
    }
    false
}

// =============================================================================
// 6. `csharp_style_throw_expression`
// =============================================================================

fn apply_throw_expression(source: &str, options: &FormatOptions) -> String {
    if options.throw_expression != Some(true)
        || options.is_rule_disabled("IDE0016", Some("csharp_style_throw_expression"))
    {
        return source.to_string();
    }

    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        let kind = cst.nodes[node_id].kind;
        if !matches!(kind, SyntaxKind::Block | SyntaxKind::SwitchSection) {
            continue;
        }
        let stmts: Vec<usize> = cst
            .direct_child_nodes(node_id)
            .into_iter()
            .filter(|&cid| cst.nodes[cid].kind.is_statement())
            .collect();

        let mut i = 0;
        while i + 1 < stmts.len() {
            let if_id = stmts[i];
            let next_id = stmts[i + 1];

            if let Some(edit) = try_combine_throw_expression(source, &cst, if_id, next_id, errors) {
                edits.push(edit);
                i += 2;
            } else {
                i += 1;
            }
        }
    }

    apply_edits(source, edits)
}

fn try_combine_throw_expression(
    source: &str,
    cst: &CstIndex<'_>,
    if_id: usize,
    next_id: usize,
    errors: &[SyntaxError],
) -> Option<TextEdit> {
    let if_node = cst.nodes[if_id].node;
    let next_node = cst.nodes[next_id].node;
    if if_node.kind() != SyntaxKind::IfStatement {
        return None;
    }
    if overlaps_any_error(if_node.trimmed_range(), errors)
        || overlaps_any_error(next_node.trimmed_range(), errors)
        || if_node.descendants().any(|d| d.kind() == SyntaxKind::Error)
        || next_node.descendants().any(|d| d.kind() == SyntaxKind::Error)
    {
        return None;
    }

    // Must have no `else` clause.
    if if_node.child_nodes().any(|c| c.kind() == SyntaxKind::ElseClause) {
        return None;
    }
    // Preserve comments/preprocessor directives inside the `if` statement.
    let if_first = cst.nodes[if_id].first_tok;
    let if_last = cst.nodes[if_id].last_tok;
    if has_comments_or_directives_inside_tokens(cst, if_first, if_last) {
        return None;
    }

    // Extract condition: `arg == null`, `null == arg`, or `arg is null`.
    let cond_node = extract_if_condition(if_node)?;
    let checked_ident = extract_null_equality_ident(cond_node)?;

    // Extract body: single `ThrowStatement` with expression (directly or inside a 1-stmt `Block`).
    let body_stmt = if_node.child_nodes().find(|c| c.kind().is_statement())?;
    let throw_stmt = unwrap_single_statement(body_stmt, SyntaxKind::ThrowStatement)?;
    let throw_text = extract_throw_expr_text(source, throw_stmt)?;

    // Check `next_node` for `_lhs = arg;`, `Type x = arg;`, or `return arg;`.
    let (rhs_start, rhs_end) = match next_node.kind() {
        SyntaxKind::ExpressionStatement => {
            let assign = next_node
                .child_nodes()
                .find(|c| c.kind() == SyntaxKind::AssignmentExpression)?;
            let children = assign.children();
            if children.len() != 3 {
                return None;
            }
            let op = children[1].as_token()?;
            if op.text != "=" {
                return None;
            }
            let rhs_tok = single_ident_element(&children[2])?;
            if rhs_tok.text != checked_ident {
                return None;
            }
            (rhs_tok.range.start, rhs_tok.range.end)
        }
        SyntaxKind::LocalDeclarationStatement => {
            // Single declarator `Type name = arg;`
            if next_node.child_tokens().any(|t| t.kind == SyntaxKind::Comma) {
                return None;
            }
            let children = next_node.children();
            let eq_pos = children
                .iter()
                .position(|c| c.as_token().is_some_and(|t| t.text == "="))?;
            let init = children.get(eq_pos + 1)?;
            let rhs_tok = single_ident_element(init)?;
            if rhs_tok.text != checked_ident {
                return None;
            }
            (rhs_tok.range.start, rhs_tok.range.end)
        }
        SyntaxKind::ReturnStatement => {
            let children = next_node.children();
            if children.len() != 3 {
                return None;
            }
            let rhs_tok = single_ident_element(&children[1])?;
            if rhs_tok.text != checked_ident {
                return None;
            }
            (rhs_tok.range.start, rhs_tok.range.end)
        }
        _ => return None,
    };

    let if_start_tok = if_node.first_token()?;
    let next_first_tok = next_node.first_token()?;
    // Keep any comments attached to `next_node` by aborting if `next_first_tok` has leading comments.
    if next_first_tok.leading_trivia.iter().any(|t| {
        matches!(
            t.kind,
            SyntaxKind::SingleLineComment
                | SyntaxKind::MultiLineComment
                | SyntaxKind::XmlDocComment
                | SyntaxKind::PreprocessorDirective
        )
    }) {
        return None;
    }

    let prefix = source.get(next_first_tok.range.start..rhs_start)?;
    let replacement = format!("{prefix}{checked_ident} ?? {throw_text}");

    Some(TextEdit {
        range: TextRange::new(if_start_tok.range.start, rhs_end),
        replacement,
    })
}

fn extract_if_condition(if_node: &SyntaxNode) -> Option<&SyntaxNode> {
    let mut after_open_paren = false;
    for child in if_node.children() {
        match child {
            SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen => {
                after_open_paren = true;
            }
            SyntaxElement::Token(t) if t.kind == SyntaxKind::CloseParen => break,
            SyntaxElement::Node(n) if after_open_paren => return Some(n),
            _ => {}
        }
    }
    None
}

fn extract_null_equality_ident(cond: &SyntaxNode) -> Option<&str> {
    if cond.kind() != SyntaxKind::BinaryExpression {
        return None;
    }
    let children = cond.children();
    if children.len() != 3 {
        return None;
    }
    let op = children[1].as_token()?;
    if op.text == "==" {
        if let Some(id) = single_ident_element(&children[0])
            && is_null_literal_element(&children[2])
        {
            return Some(id.text.as_str());
        }
        if is_null_literal_element(&children[0])
            && let Some(id) = single_ident_element(&children[2])
        {
            return Some(id.text.as_str());
        }
    } else if op.is_keyword("is")
        && let Some(id) = single_ident_element(&children[0])
        && is_null_literal_element(&children[2])
    {
        return Some(id.text.as_str());
    }
    None
}

fn unwrap_single_statement(
    stmt: &SyntaxNode,
    expected_kind: SyntaxKind,
) -> Option<&SyntaxNode> {
    if stmt.kind() == expected_kind {
        return Some(stmt);
    }
    if stmt.kind() == SyntaxKind::Block {
        let mut inner = stmt.child_nodes().filter(|c| c.kind().is_statement());
        let first = inner.next()?;
        if inner.next().is_none() && first.kind() == expected_kind {
            return Some(first);
        }
    }
    None
}

fn extract_throw_expr_text<'a>(source: &'a str, throw_stmt: &SyntaxNode) -> Option<&'a str> {
    let children = throw_stmt.children();
    // `throw <expr>;` has at least 3 children (`throw`, expr, `;`). Bare `throw;` has 2.
    if children.len() < 3 {
        return None;
    }
    let throw_tok = children.first()?.as_token()?;
    let semi_tok = children.last()?.as_token()?;
    if !throw_tok.is_keyword("throw") || semi_tok.kind != SyntaxKind::Semicolon {
        return None;
    }
    let expr_end = element_trimmed_range(&children[children.len() - 2])?.end;
    let text = source.get(throw_tok.range.start..expr_end)?.trim();
    (!text.is_empty()).then_some(text)
}

// =============================================================================
// 7. `csharp_style_conditional_delegate_call`
// =============================================================================

fn apply_conditional_delegate_call(source: &str, options: &FormatOptions) -> String {
    if options.conditional_delegate_call != Some(true)
        || options.is_rule_disabled("IDE1005", Some("csharp_style_conditional_delegate_call"))
    {
        return source.to_string();
    }

    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        if cst.nodes[node_id].kind != SyntaxKind::IfStatement {
            continue;
        }
        if let Some(edit) = try_simplify_delegate_call(source, &cst, node_id, errors) {
            edits.push(edit);
        }
    }

    apply_edits(source, edits)
}

fn try_simplify_delegate_call(
    source: &str,
    cst: &CstIndex<'_>,
    if_id: usize,
    errors: &[SyntaxError],
) -> Option<TextEdit> {
    let if_node = cst.nodes[if_id].node;
    if overlaps_any_error(if_node.trimmed_range(), errors)
        || if_node.descendants().any(|d| d.kind() == SyntaxKind::Error)
    {
        return None;
    }
    if if_node.child_nodes().any(|c| c.kind() == SyntaxKind::ElseClause) {
        return None;
    }
    let if_first = cst.nodes[if_id].first_tok;
    let if_last = cst.nodes[if_id].last_tok;
    if has_comments_or_directives_inside_tokens(cst, if_first, if_last) {
        return None;
    }

    let cond = extract_if_condition(if_node)?;
    let target_text = extract_not_null_simple_target(source, cond)?;

    let body_stmt = if_node.child_nodes().find(|c| c.kind().is_statement())?;
    let expr_stmt = unwrap_single_statement(body_stmt, SyntaxKind::ExpressionStatement)?;
    let inv = expr_stmt
        .child_nodes()
        .find(|c| c.kind() == SyntaxKind::InvocationExpression)?;
    let inv_children = inv.children();
    if inv_children.len() != 2 {
        return None;
    }
    let callee_range = element_trimmed_range(&inv_children[0])?;
    let callee_text = source.get(callee_range.start..callee_range.end)?.trim();
    let arg_list = inv_children[1].as_node()?;
    if arg_list.kind() != SyntaxKind::ArgumentList {
        return None;
    }

    let matches_direct = callee_text == target_text;
    let matches_invoke = callee_text
        .strip_suffix(".Invoke")
        .is_some_and(|prefix| prefix.trim() == target_text);
    if !matches_direct && !matches_invoke {
        return None;
    }

    let args_range = arg_list.trimmed_range();
    let args_text = source.get(args_range.start..args_range.end)?;
    let start = if_node.first_token()?.range.start;
    let end = if_node.last_token()?.range.end;

    Some(TextEdit {
        range: TextRange::new(start, end),
        replacement: format!("{target_text}?.Invoke{args_text};"),
    })
}

fn extract_not_null_simple_target<'a>(source: &'a str, cond: &SyntaxNode) -> Option<&'a str> {
    if cond.kind() != SyntaxKind::BinaryExpression {
        return None;
    }
    let children = cond.children();
    if children.len() != 3 {
        return None;
    }
    let op = children[1].as_token()?;
    if op.text != "!=" {
        return None;
    }
    let target_elem = if is_null_literal_element(&children[2]) {
        &children[0]
    } else if is_null_literal_element(&children[0]) {
        &children[2]
    } else {
        return None;
    };
    if !is_simple_target_expr(target_elem) {
        return None;
    }
    let range = element_trimmed_range(target_elem)?;
    Some(source.get(range.start..range.end)?.trim())
}

fn is_simple_target_expr(elem: &SyntaxElement) -> bool {
    match elem {
        SyntaxElement::Token(t) => is_ident_like(t) || t.is_keyword("this"),
        SyntaxElement::Node(n) => {
            if n.kind() != SyntaxKind::MemberAccessExpression {
                return false;
            }
            n.children().iter().all(|c| match c {
                SyntaxElement::Token(t) => {
                    is_ident_like(t) || t.kind == SyntaxKind::Dot || t.is_keyword("this")
                }
                SyntaxElement::Node(_) => is_simple_target_expr(c),
            })
        }
    }
}

// =============================================================================
// 8. `csharp_style_var_when_type_is_apparent` & `csharp_style_var_for_built_in_types`
// =============================================================================

fn apply_var_preferences(source: &str, options: &FormatOptions) -> String {
    let eff_apparent = options.var_when_type_is_apparent.filter(|&prefer_var| {
        let rule = if prefer_var { "IDE0007" } else { "IDE0008" };
        !options.is_rule_disabled(rule, Some("csharp_style_var_when_type_is_apparent"))
    });
    let eff_builtin = options.var_for_built_in_types.filter(|&prefer_var| {
        let rule = if prefer_var { "IDE0007" } else { "IDE0008" };
        !options.is_rule_disabled(rule, Some("csharp_style_var_for_built_in_types"))
    });
    if eff_apparent.is_none() && eff_builtin.is_none() {
        return source.to_string();
    }

    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();

    for node_info in &cst.nodes {
        let node = node_info.node;
        if node.kind() != SyntaxKind::LocalDeclarationStatement {
            continue;
        }
        if overlaps_any_error(node.trimmed_range(), errors)
            || node.descendants().any(|d| d.kind() == SyntaxKind::Error)
        {
            continue;
        }

        let children = node.children();
        // Skip `const` and multiple declarators (`int a = 1, b = 2;`).
        if children
            .iter()
            .any(|c| c.as_token().is_some_and(|t| t.is_keyword("const") || t.kind == SyntaxKind::Comma))
        {
            continue;
        }

        // Skip leading modifiers (`ref`, `readonly`, `scoped`).
        let mut idx = 0;
        while idx < children.len()
            && children[idx].as_token().is_some_and(|t| {
                t.kind.is_keyword() && matches!(t.text.as_str(), "ref" | "readonly" | "scoped")
            })
        {
            idx += 1;
        }

        // Expect: [type_elem, ident, "=", init_elem, ";"]
        let Some(type_elem) = children.get(idx) else {
            continue;
        };
        let Some(name_tok) = children.get(idx + 1).and_then(|c| c.as_token()) else {
            continue;
        };
        let Some(eq_tok) = children.get(idx + 2).and_then(|c| c.as_token()) else {
            continue;
        };
        let Some(init_elem) = children.get(idx + 3) else {
            continue;
        };
        if !is_ident_like(name_tok) || eq_tok.text != "=" {
            continue;
        }

        // Never rewrite nullable explicit types (`Foo? x = new Foo();`) to `var` because nullability changes!
        if type_elem
            .as_node()
            .is_some_and(|n| n.kind() == SyntaxKind::NullableType)
        {
            continue;
        }

        let Some(type_range) = element_trimmed_range(type_elem) else {
            continue;
        };
        let Some(type_text) = source.get(type_range.start..type_range.end).map(str::trim) else {
            continue;
        };
        if type_text.is_empty() || type_text == "dynamic" {
            continue;
        }

        let apparent = apparent_type_of_initializer(source, init_elem);
        let literal_builtin = literal_builtin_type_of_initializer(init_elem);

        if type_text == "var" {
            // Convert `var` -> explicit type when preferred (`Some(false)`).
            if let Some(app_ty) = apparent {
                let want_explicit = if is_builtin_type_keyword(&app_ty) {
                    eff_builtin == Some(false)
                        || (eff_builtin.is_none() && eff_apparent == Some(false))
                } else {
                    eff_apparent == Some(false)
                };
                if want_explicit {
                    edits.push(TextEdit {
                        range: type_range,
                        replacement: app_ty,
                    });
                }
            } else if let Some(lit_ty) = literal_builtin
                && eff_builtin == Some(false)
            {
                edits.push(TextEdit {
                    range: type_range,
                    replacement: lit_ty.to_string(),
                });
            }
        } else if is_builtin_type_keyword(type_text) {
            // Built-in explicit type -> `var` when safe (literal or apparent cast/as matches exact type).
            let matches_literal = literal_builtin == Some(type_text);
            let matches_apparent = apparent.as_deref() == Some(type_text);
            let want_var = (eff_builtin == Some(true) && (matches_literal || matches_apparent))
                || (eff_builtin.is_none() && eff_apparent == Some(true) && matches_apparent);
            if want_var {
                edits.push(TextEdit {
                    range: type_range,
                    replacement: "var".to_string(),
                });
            }
        } else if eff_apparent == Some(true) && apparent.as_deref() == Some(type_text) {
            edits.push(TextEdit {
                range: type_range,
                replacement: "var".to_string(),
            });
        }
    }

    apply_edits(source, edits)
}

fn apparent_type_of_initializer(source: &str, init: &SyntaxElement) -> Option<String> {
    let node = init.as_node()?;
    match node.kind() {
        SyntaxKind::ObjectCreationExpression => {
            // `new Type(...)` or `new Type { ... }` (NOT target-typed `new(...)`!)
            let children = node.children();
            let second = children.get(1)?;
            if second.as_node().is_some_and(|n| {
                matches!(
                    n.kind(),
                    SyntaxKind::ArgumentList | SyntaxKind::InitializerExpression
                )
            }) {
                return None;
            }
            let r = element_trimmed_range(second)?;
            let ty = source.get(r.start..r.end)?.trim();
            (!ty.is_empty()).then(|| ty.to_string())
        }
        SyntaxKind::CastExpression => {
            // `(Type)expr`
            let children = node.children();
            let ty_elem = children.get(1)?;
            let r = element_trimmed_range(ty_elem)?;
            let ty = source.get(r.start..r.end)?.trim();
            (!ty.is_empty()).then(|| ty.to_string())
        }
        SyntaxKind::BinaryExpression => {
            // `expr as Type`
            let children = node.children();
            if children.len() == 3
                && children[1].as_token().is_some_and(|t| t.is_keyword("as"))
            {
                let r = element_trimmed_range(&children[2])?;
                let ty = source.get(r.start..r.end)?.trim();
                return (!ty.is_empty()).then(|| ty.to_string());
            }
            None
        }
        SyntaxKind::DefaultExpression => {
            // `default(Type)`
            let children = node.children();
            if children.len() >= 4
                && children[1]
                    .as_token()
                    .is_some_and(|t| t.kind == SyntaxKind::OpenParen)
            {
                let r = element_trimmed_range(&children[2])?;
                let ty = source.get(r.start..r.end)?.trim();
                return (!ty.is_empty()).then(|| ty.to_string());
            }
            None
        }
        _ => None,
    }
}

fn literal_builtin_type_of_initializer(init: &SyntaxElement) -> Option<&'static str> {
    match init {
        SyntaxElement::Token(tok) => literal_token_builtin_type(tok),
        SyntaxElement::Node(node) if node.kind() == SyntaxKind::PrefixUnaryExpression => {
            let children = node.children();
            if children.len() == 2
                && children[0]
                    .as_token()
                    .is_some_and(|t| matches!(t.text.as_str(), "-" | "+"))
                && let Some(tok) = children[1].as_token()
                && tok.kind == SyntaxKind::NumericLiteral
            {
                return literal_token_builtin_type(tok);
            }
            None
        }
        _ => None,
    }
}

fn literal_token_builtin_type(tok: &SyntaxToken) -> Option<&'static str> {
    match tok.kind {
        SyntaxKind::StringLiteral => Some("string"),
        SyntaxKind::CharLiteral => Some("char"),
        SyntaxKind::Keyword if matches!(tok.text.as_str(), "true" | "false") => Some("bool"),
        SyntaxKind::NumericLiteral => {
            let lower = tok.text.to_ascii_lowercase();
            if lower.ends_with("ul") || lower.ends_with("lu") {
                Some("ulong")
            } else if lower.ends_with('u') {
                Some("uint")
            } else if lower.ends_with('l') {
                Some("long")
            } else if lower.ends_with('m') {
                Some("decimal")
            } else if lower.ends_with('f') {
                Some("float")
            } else if lower.ends_with('d')
                || (!lower.starts_with("0x")
                    && !lower.starts_with("0b")
                    && (lower.contains('.') || lower.contains('e')))
            {
                Some("double")
            } else {
                Some("int")
            }
        }
        _ => None,
    }
}

fn is_builtin_type_keyword(ty: &str) -> bool {
    matches!(
        ty,
        "bool"
            | "byte"
            | "sbyte"
            | "char"
            | "decimal"
            | "double"
            | "float"
            | "int"
            | "uint"
            | "nint"
            | "nuint"
            | "long"
            | "ulong"
            | "short"
            | "ushort"
            | "object"
            | "string"
    )
}

// =============================================================================
// 9. `csharp_style_expression_bodied_*`
// =============================================================================

fn apply_expression_bodied_members(source: &str, options: &FormatOptions) -> String {
    let eff_methods = if options.is_rule_disabled("IDE0022", Some("csharp_style_expression_bodied_methods")) {
        ExpressionBodyPreference::Preserve
    } else {
        options.expression_bodied_methods
    };
    let eff_ctors = if options.is_rule_disabled("IDE0021", Some("csharp_style_expression_bodied_constructors")) {
        ExpressionBodyPreference::Preserve
    } else {
        options.expression_bodied_constructors
    };
    let eff_operators = if options.is_rule_disabled("IDE0023", Some("csharp_style_expression_bodied_operators"))
        || options.is_rule_disabled("IDE0024", Some("csharp_style_expression_bodied_operators"))
    {
        ExpressionBodyPreference::Preserve
    } else {
        options.expression_bodied_operators
    };
    let eff_properties = if options.is_rule_disabled("IDE0025", Some("csharp_style_expression_bodied_properties")) {
        ExpressionBodyPreference::Preserve
    } else {
        options.expression_bodied_properties
    };
    let eff_indexers = if options.is_rule_disabled("IDE0026", Some("csharp_style_expression_bodied_indexers")) {
        ExpressionBodyPreference::Preserve
    } else {
        options.expression_bodied_indexers
    };
    let eff_accessors = if options.is_rule_disabled("IDE0027", Some("csharp_style_expression_bodied_accessors")) {
        ExpressionBodyPreference::Preserve
    } else {
        options.expression_bodied_accessors
    };

    // Expression bodies need C# 6 (methods, operators, read-only properties and indexers)
    // or C# 7 (constructors, accessors); converting to block bodies is always possible.
    let gate = |pref: ExpressionBodyPreference, version: u16| match pref {
        ExpressionBodyPreference::True | ExpressionBodyPreference::WhenOnSingleLine
            if !options.language_at_least(version) =>
        {
            ExpressionBodyPreference::Preserve
        }
        other => other,
    };
    let eff_methods = gate(eff_methods, 60);
    let eff_operators = gate(eff_operators, 60);
    let eff_properties = gate(eff_properties, 60);
    let eff_indexers = gate(eff_indexers, 60);
    let eff_ctors = gate(eff_ctors, 70);
    let eff_accessors = gate(eff_accessors, 70);

    let any_member_pref = !matches!(
        (
            eff_methods,
            eff_ctors,
            eff_operators,
            eff_properties,
            eff_indexers,
        ),
        (
            ExpressionBodyPreference::Preserve,
            ExpressionBodyPreference::Preserve,
            ExpressionBodyPreference::Preserve,
            ExpressionBodyPreference::Preserve,
            ExpressionBodyPreference::Preserve,
        )
    );

    let mut current = source.to_string();

    if any_member_pref {
        current = apply_expression_bodied_top_members(
            &current,
            options,
            eff_methods,
            eff_ctors,
            eff_operators,
            eff_properties,
            eff_indexers,
        );
    }

    if eff_accessors != ExpressionBodyPreference::Preserve {
        current = apply_expression_bodied_accessors(&current, options, eff_accessors);
    }

    current
}

/// The byte ranges in `after` of the headers (up to the body) of the declarations whose
/// body the expression-body fixes rewrote (block <-> `=>`). Declarations correspond in
/// document order (the fixes neither add nor remove any); empty when they do not line up.
///
/// Roslyn formats the whole declaration, but the lines of a multi-line body expression keep
/// their indentation (their anchor no longer starts a line), so the body is left to the
/// token-level cleanup; so are rewritten accessors (their accessor list keeps its lines).
fn rewritten_body_declarations(before: &str, after: &str, options: &FormatOptions) -> Vec<(usize, usize)> {
    /// Kind, (has `=>`, has a block or accessor list), header range.
    type Body = (SyntaxKind, (bool, bool), (usize, usize));
    fn bodies(text: &str, options: &FormatOptions) -> Vec<Body> {
        let parsed = crate::parse_source(text, options);
        let cst = CstIndex::build(parsed.syntax());
        let mut out = Vec::new();
        for id in 0..cst.nodes.len() {
            let kind = cst.nodes[id].kind;
            if !matches!(
                kind,
                SyntaxKind::MethodDeclaration
                    | SyntaxKind::ConstructorDeclaration
                    | SyntaxKind::OperatorDeclaration
                    | SyntaxKind::PropertyDeclaration
                    | SyntaxKind::IndexerDeclaration
            ) {
                continue;
            }
            let mut shape = (false, false);
            let mut body_start = None;
            for c in cst.direct_child_nodes_iter(id) {
                match cst.nodes[c].kind {
                    SyntaxKind::ArrowExpressionClause => shape.0 = true,
                    SyntaxKind::Block | SyntaxKind::AccessorList => shape.1 = true,
                    _ => continue,
                }
                body_start.get_or_insert(cst.nodes[c].node.trimmed_range().start);
            }
            let start = cst.nodes[id].node.trimmed_range().start;
            out.push((kind, shape, (start, body_start.unwrap_or(start))));
        }
        out
    }
    let old = bodies(before, options);
    let new = bodies(after, options);
    if old.len() != new.len() || old.iter().zip(&new).any(|(o, n)| o.0 != n.0) {
        return Vec::new();
    }
    old.iter().zip(&new).filter(|(o, n)| o.1 != n.1).map(|(_, n)| n.2).collect()
}

fn apply_expression_bodied_top_members(
    source: &str,
    options: &FormatOptions,
    eff_methods: ExpressionBodyPreference,
    eff_ctors: ExpressionBodyPreference,
    eff_operators: ExpressionBodyPreference,
    eff_properties: ExpressionBodyPreference,
    eff_indexers: ExpressionBodyPreference,
) -> String {
    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);
    let eol = target_eol(source, options);

    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        let kind = cst.nodes[node_id].kind;
        let pref = match kind {
            SyntaxKind::MethodDeclaration => eff_methods,
            SyntaxKind::ConstructorDeclaration => eff_ctors,
            SyntaxKind::OperatorDeclaration => eff_operators,
            SyntaxKind::PropertyDeclaration => eff_properties,
            SyntaxKind::IndexerDeclaration => eff_indexers,
            _ => continue,
        };
        if pref == ExpressionBodyPreference::Preserve {
            continue;
        }
        let node = cst.nodes[node_id].node;
        if overlaps_any_error(node.trimmed_range(), errors)
            || node.descendants().any(|d| d.kind() == SyntaxKind::Error)
        {
            continue;
        }

        let edit = match kind {
            SyntaxKind::MethodDeclaration => {
                convert_method_expression_body(source, &cst, node_id, pref, eol)
            }
            SyntaxKind::ConstructorDeclaration => {
                convert_ctor_expression_body(source, &cst, node_id, pref, eol)
            }
            SyntaxKind::OperatorDeclaration => {
                convert_operator_expression_body(source, &cst, node_id, pref, eol)
            }
            SyntaxKind::PropertyDeclaration | SyntaxKind::IndexerDeclaration => {
                convert_property_or_indexer_expression_body(source, &cst, node_id, pref, eol)
            }
            _ => None,
        };

        if let Some(e) = edit {
            edits.push(e);
        }
    }

    apply_edits(source, edits)
}

fn convert_method_expression_body(
    source: &str,
    cst: &CstIndex<'_>,
    node_id: usize,
    pref: ExpressionBodyPreference,
    eol: &str,
) -> Option<TextEdit> {
    let node = cst.nodes[node_id].node;
    let is_void = is_void_method(node);

    match pref {
        ExpressionBodyPreference::True | ExpressionBodyPreference::WhenOnSingleLine => {
            let block_id = cst
                .direct_child_nodes(node_id)
                .into_iter()
                .find(|&cid| cst.nodes[cid].kind == SyntaxKind::Block)?;
            let expr = extract_single_stmt_arrow_expr(
                source,
                cst,
                block_id,
                is_void,
                pref == ExpressionBodyPreference::WhenOnSingleLine,
            )?;
            let block_first = cst.nodes[block_id].first_tok;
            let replace_start = preceding_token_end(cst, block_first)?;
            let replace_end = cst.nodes[block_id].node.last_token()?.range.end;
            Some(TextEdit {
                range: TextRange::new(replace_start, replace_end),
                replacement: format!(" => {expr};"),
            })
        }
        ExpressionBodyPreference::False => {
            let arrow_id = cst
                .direct_child_nodes(node_id)
                .into_iter()
                .find(|&cid| cst.nodes[cid].kind == SyntaxKind::ArrowExpressionClause)?;
            let expr = extract_arrow_expr_text(source, cst.nodes[arrow_id].node)?;
            let arrow_first = cst.nodes[arrow_id].first_tok;
            let replace_start = preceding_token_end(cst, arrow_first)?;
            let semi_tok = node.last_token()?;
            if semi_tok.kind != SyntaxKind::Semicolon {
                return None;
            }
            let stmt = if is_void || expr.starts_with("throw ") {
                format!("{expr};")
            } else {
                format!("return {expr};")
            };
            Some(TextEdit {
                range: TextRange::new(replace_start, semi_tok.range.end),
                replacement: format!("{eol}{{{eol}{stmt}{eol}}}"),
            })
        }
        ExpressionBodyPreference::Preserve => None,
    }
}

fn convert_ctor_expression_body(
    source: &str,
    cst: &CstIndex<'_>,
    node_id: usize,
    pref: ExpressionBodyPreference,
    eol: &str,
) -> Option<TextEdit> {
    let node = cst.nodes[node_id].node;
    match pref {
        ExpressionBodyPreference::True | ExpressionBodyPreference::WhenOnSingleLine => {
            let block_id = cst
                .direct_child_nodes(node_id)
                .into_iter()
                .find(|&cid| cst.nodes[cid].kind == SyntaxKind::Block)?;
            let expr = extract_single_stmt_arrow_expr(
                source,
                cst,
                block_id,
                true,
                pref == ExpressionBodyPreference::WhenOnSingleLine,
            )?;
            let block_first = cst.nodes[block_id].first_tok;
            let replace_start = preceding_token_end(cst, block_first)?;
            let replace_end = cst.nodes[block_id].node.last_token()?.range.end;
            Some(TextEdit {
                range: TextRange::new(replace_start, replace_end),
                replacement: format!(" => {expr};"),
            })
        }
        ExpressionBodyPreference::False => {
            let arrow_id = cst
                .direct_child_nodes(node_id)
                .into_iter()
                .find(|&cid| cst.nodes[cid].kind == SyntaxKind::ArrowExpressionClause)?;
            let expr = extract_arrow_expr_text(source, cst.nodes[arrow_id].node)?;
            let arrow_first = cst.nodes[arrow_id].first_tok;
            let replace_start = preceding_token_end(cst, arrow_first)?;
            let semi_tok = node.last_token()?;
            if semi_tok.kind != SyntaxKind::Semicolon {
                return None;
            }
            Some(TextEdit {
                range: TextRange::new(replace_start, semi_tok.range.end),
                replacement: format!("{eol}{{{eol}{expr};{eol}}}"),
            })
        }
        ExpressionBodyPreference::Preserve => None,
    }
}

fn convert_operator_expression_body(
    source: &str,
    cst: &CstIndex<'_>,
    node_id: usize,
    pref: ExpressionBodyPreference,
    eol: &str,
) -> Option<TextEdit> {
    let node = cst.nodes[node_id].node;
    match pref {
        ExpressionBodyPreference::True | ExpressionBodyPreference::WhenOnSingleLine => {
            let block_id = cst
                .direct_child_nodes(node_id)
                .into_iter()
                .find(|&cid| cst.nodes[cid].kind == SyntaxKind::Block)?;
            let expr = extract_single_stmt_arrow_expr(
                source,
                cst,
                block_id,
                false,
                pref == ExpressionBodyPreference::WhenOnSingleLine,
            )?;
            let block_first = cst.nodes[block_id].first_tok;
            let replace_start = preceding_token_end(cst, block_first)?;
            let replace_end = cst.nodes[block_id].node.last_token()?.range.end;
            Some(TextEdit {
                range: TextRange::new(replace_start, replace_end),
                replacement: format!(" => {expr};"),
            })
        }
        ExpressionBodyPreference::False => {
            let arrow_id = cst
                .direct_child_nodes(node_id)
                .into_iter()
                .find(|&cid| cst.nodes[cid].kind == SyntaxKind::ArrowExpressionClause)?;
            let expr = extract_arrow_expr_text(source, cst.nodes[arrow_id].node)?;
            let arrow_first = cst.nodes[arrow_id].first_tok;
            let replace_start = preceding_token_end(cst, arrow_first)?;
            let semi_tok = node.last_token()?;
            if semi_tok.kind != SyntaxKind::Semicolon {
                return None;
            }
            let stmt = if expr.starts_with("throw ") {
                format!("{expr};")
            } else {
                format!("return {expr};")
            };
            Some(TextEdit {
                range: TextRange::new(replace_start, semi_tok.range.end),
                replacement: format!("{eol}{{{eol}{stmt}{eol}}}"),
            })
        }
        ExpressionBodyPreference::Preserve => None,
    }
}

fn convert_property_or_indexer_expression_body(
    source: &str,
    cst: &CstIndex<'_>,
    node_id: usize,
    pref: ExpressionBodyPreference,
    eol: &str,
) -> Option<TextEdit> {
    let node = cst.nodes[node_id].node;
    match pref {
        ExpressionBodyPreference::True | ExpressionBodyPreference::WhenOnSingleLine => {
            // Skip properties with initializers (`public int X { get; } = 1;`).
            if node.child_tokens().any(|t| t.text == "=") {
                return None;
            }
            let acc_list_id = cst
                .direct_child_nodes(node_id)
                .into_iter()
                .find(|&cid| cst.nodes[cid].kind == SyntaxKind::AccessorList)?;
            if has_comments_or_directives_inside_tokens(
                cst,
                cst.nodes[acc_list_id].first_tok,
                cst.nodes[acc_list_id].last_tok,
            ) {
                return None;
            }
            let accessors = cst.direct_child_nodes(acc_list_id);
            if accessors.len() != 1 {
                return None;
            }
            let acc_id = accessors[0];
            let acc_node = cst.nodes[acc_id].node;
            // Must be a plain `get` accessor with no attributes or extra modifiers.
            let acc_first = acc_node.first_token()?;
            if !acc_first.is_keyword("get") {
                return None;
            }
            let single_line_only = pref == ExpressionBodyPreference::WhenOnSingleLine;
            let expr = if let Some(block_id) = cst
                .direct_child_nodes(acc_id)
                .into_iter()
                .find(|&cid| cst.nodes[cid].kind == SyntaxKind::Block)
            {
                extract_single_stmt_arrow_expr(source, cst, block_id, false, single_line_only)?
            } else {
                let arrow_id = cst
                    .direct_child_nodes(acc_id)
                    .into_iter()
                    .find(|&cid| cst.nodes[cid].kind == SyntaxKind::ArrowExpressionClause)?;
                let e = extract_arrow_expr_text(source, cst.nodes[arrow_id].node)?;
                if single_line_only && (e.contains('\n') || e.contains('\r')) {
                    return None;
                }
                e
            };

            let replace_start = preceding_token_end(cst, cst.nodes[acc_list_id].first_tok)?;
            let replace_end = cst.nodes[acc_list_id].node.last_token()?.range.end;
            Some(TextEdit {
                range: TextRange::new(replace_start, replace_end),
                replacement: format!(" => {expr};"),
            })
        }
        ExpressionBodyPreference::False => {
            let arrow_id = cst
                .direct_child_nodes(node_id)
                .into_iter()
                .find(|&cid| cst.nodes[cid].kind == SyntaxKind::ArrowExpressionClause)?;
            let expr = extract_arrow_expr_text(source, cst.nodes[arrow_id].node)?;
            let replace_start = preceding_token_end(cst, cst.nodes[arrow_id].first_tok)?;
            let semi_tok = node.last_token()?;
            if semi_tok.kind != SyntaxKind::Semicolon {
                return None;
            }
            let stmt = if expr.starts_with("throw ") {
                format!("{expr};")
            } else {
                format!("return {expr};")
            };
            Some(TextEdit {
                range: TextRange::new(replace_start, semi_tok.range.end),
                replacement: format!("{eol}{{{eol}get{eol}{{{eol}{stmt}{eol}}}{eol}}}"),
            })
        }
        ExpressionBodyPreference::Preserve => None,
    }
}

fn apply_expression_bodied_accessors(
    source: &str,
    options: &FormatOptions,
    pref: ExpressionBodyPreference,
) -> String {
    if pref == ExpressionBodyPreference::Preserve {
        return source.to_string();
    }

    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);
    let eol = target_eol(source, options);

    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        if cst.nodes[node_id].kind != SyntaxKind::AccessorDeclaration {
            continue;
        }
        let acc_node = cst.nodes[node_id].node;
        if overlaps_any_error(acc_node.trimmed_range(), errors)
            || acc_node.descendants().any(|d| d.kind() == SyntaxKind::Error)
        {
            continue;
        }

        let is_get = acc_node.child_tokens().any(|t| t.is_keyword("get"));
        let is_void_like = !is_get;

        match pref {
            ExpressionBodyPreference::True | ExpressionBodyPreference::WhenOnSingleLine => {
                let Some(block_id) = cst
                    .direct_child_nodes(node_id)
                    .into_iter()
                    .find(|&cid| cst.nodes[cid].kind == SyntaxKind::Block)
                else {
                    continue;
                };
                let Some(expr) = extract_single_stmt_arrow_expr(
                    source,
                    &cst,
                    block_id,
                    is_void_like,
                    pref == ExpressionBodyPreference::WhenOnSingleLine,
                ) else {
                    continue;
                };
                let Some(replace_start) = preceding_token_end(&cst, cst.nodes[block_id].first_tok)
                else {
                    continue;
                };
                let Some(replace_end) = cst.nodes[block_id].node.last_token().map(|t| t.range.end)
                else {
                    continue;
                };
                edits.push(TextEdit {
                    range: TextRange::new(replace_start, replace_end),
                    replacement: format!(" => {expr};"),
                });
            }
            ExpressionBodyPreference::False => {
                let Some(arrow_id) = cst
                    .direct_child_nodes(node_id)
                    .into_iter()
                    .find(|&cid| cst.nodes[cid].kind == SyntaxKind::ArrowExpressionClause)
                else {
                    continue;
                };
                let Some(expr) = extract_arrow_expr_text(source, cst.nodes[arrow_id].node) else {
                    continue;
                };
                let Some(replace_start) = preceding_token_end(&cst, cst.nodes[arrow_id].first_tok)
                else {
                    continue;
                };
                let Some(semi_tok) = acc_node.last_token() else {
                    continue;
                };
                if semi_tok.kind != SyntaxKind::Semicolon {
                    continue;
                }
                let stmt = if is_void_like || expr.starts_with("throw ") {
                    format!("{expr};")
                } else {
                    format!("return {expr};")
                };
                edits.push(TextEdit {
                    range: TextRange::new(replace_start, semi_tok.range.end),
                    replacement: format!("{eol}{{{eol}{stmt}{eol}}}"),
                });
            }
            ExpressionBodyPreference::Preserve => {}
        }
    }

    apply_edits(source, edits)
}

fn is_void_method(method_node: &SyntaxNode) -> bool {
    for child in method_node.children() {
        match child {
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::AttributeList => continue,
            SyntaxElement::Token(t) if t.kind.is_keyword() && is_any_modifier_or_event(&t.text) => {
                continue;
            }
            SyntaxElement::Token(t) => return t.is_keyword("void"),
            SyntaxElement::Node(_) => return false,
        }
    }
    false
}

fn extract_single_stmt_arrow_expr<'a>(
    source: &'a str,
    cst: &CstIndex<'_>,
    block_id: usize,
    is_void_like: bool,
    single_line_only: bool,
) -> Option<&'a str> {
    let block_node = cst.nodes[block_id].node;
    if has_comments_or_directives_inside_tokens(
        cst,
        cst.nodes[block_id].first_tok,
        cst.nodes[block_id].last_tok,
    ) {
        return None;
    }

    let stmts: Vec<&SyntaxNode> = block_node
        .child_nodes()
        .filter(|c| c.kind().is_statement())
        .collect();
    if stmts.len() != 1 {
        return None;
    }
    let stmt = stmts[0];

    let expr_text = match stmt.kind() {
        SyntaxKind::ReturnStatement if !is_void_like => {
            let children = stmt.children();
            // `return <expr>;` has 3 children (`return`, expr, `;`). Bare `return;` has 2.
            if children.len() < 3 {
                return None;
            }
            let first_expr = element_trimmed_range(&children[1])?;
            let last_expr = element_trimmed_range(&children[children.len() - 2])?;
            source.get(first_expr.start..last_expr.end)?.trim()
        }
        SyntaxKind::ExpressionStatement if is_void_like => {
            let children = stmt.children();
            if children.len() < 2 {
                return None;
            }
            let expr_range = element_trimmed_range(&children[0])?;
            source.get(expr_range.start..expr_range.end)?.trim()
        }
        SyntaxKind::ThrowStatement => extract_throw_expr_text(source, stmt)?,
        _ => return None,
    };

    if expr_text.is_empty() {
        return None;
    }
    if single_line_only && (expr_text.contains('\n') || expr_text.contains('\r')) {
        return None;
    }
    Some(expr_text)
}

fn extract_arrow_expr_text<'a>(source: &'a str, arrow_node: &SyntaxNode) -> Option<&'a str> {
    let children = arrow_node.children();
    if children.len() < 2 {
        return None;
    }
    let first = element_trimmed_range(&children[1])?;
    let last = element_trimmed_range(children.last()?)?;
    let text = source.get(first.start..last.end)?.trim();
    (!text.is_empty()).then_some(text)
}

fn preceding_token_end(cst: &CstIndex<'_>, tok_idx: usize) -> Option<usize> {
    if tok_idx == 0 || tok_idx >= cst.tokens.len() {
        return None;
    }
    // Don't cross over comments/preprocessor directives attached before `{` or `=>`.
    if cst.has_comment_or_directive_between(tok_idx - 1, tok_idx) {
        return None;
    }
    Some(cst.tokens[tok_idx - 1].token.range.end)
}

fn has_comments_or_directives_inside_tokens(
    cst: &CstIndex<'_>,
    first_tok: usize,
    last_tok: usize,
) -> bool {
    if first_tok + 1 >= last_tok || last_tok > cst.tokens.len() {
        return false;
    }
    for i in first_tok..last_tok - 1 {
        if cst.has_comment_or_directive_between(i, i + 1) {
            return true;
        }
    }
    false
}

fn element_trimmed_range(elem: &SyntaxElement) -> Option<TextRange> {
    match elem {
        SyntaxElement::Token(t) => Some(t.range),
        SyntaxElement::Node(n) => {
            let r = n.trimmed_range();
            (!r.is_empty()).then_some(r)
        }
    }
}

fn is_ident_like(tok: &SyntaxToken) -> bool {
    matches!(tok.kind, SyntaxKind::Identifier | SyntaxKind::ContextualKeyword)
}

fn single_ident_element(elem: &SyntaxElement) -> Option<&SyntaxToken> {
    match elem {
        SyntaxElement::Token(t) if is_ident_like(t) => Some(t),
        _ => None,
    }
}

fn is_null_literal_element(elem: &SyntaxElement) -> bool {
    elem.as_token().is_some_and(|t| t.is_keyword("null"))
}

// =============================================================================
// 10. `csharp_prefer_braces`
// =============================================================================

fn apply_prefer_braces(source: &str, options: &FormatOptions) -> String {
    if options.prefer_braces == PreferBraces::False
        || options.is_rule_disabled("IDE0011", Some("csharp_prefer_braces"))
    {
        return source.to_string();
    }

    let eol = target_eol(source, options);
    let mut current = source.to_string();

    // Iteratively wrap innermost braceless control-flow bodies first so nested statements
    // like `if (a) if (b) Foo();` wrap cleanly without overlapping edits.
    for _ in 0..16 {
        let parsed = crate::parse_source(&current, options);
        let root = parsed.syntax();
        let errors = parsed.errors();
        let cst = CstIndex::build(root);

        let edits = collect_innermost_brace_edits(&current, &cst, errors, options, eol);
        if edits.is_empty() {
            break;
        }
        let next = apply_edits(&current, edits);
        if next == current {
            break;
        }
        current = next;
    }

    current
}

fn collect_innermost_brace_edits(
    source: &str,
    cst: &CstIndex<'_>,
    errors: &[SyntaxError],
    options: &FormatOptions,
    eol: &str,
) -> Vec<TextEdit> {
    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        let Some(body_id) = braceless_control_body(cst, node_id) else {
            continue;
        };

        let node = cst.nodes[node_id].node;
        let body = cst.nodes[body_id].node;

        if overlaps_any_error(node.trimmed_range(), errors)
            || body.descendants().any(|d| d.kind() == SyntaxKind::Error)
        {
            continue;
        }

        // Defer outer statement if its body contains an inner unwrapped target statement.
        if contains_unwrapped_control_body(cst, body_id, options) {
            continue;
        }

        if !should_wrap_body(cst, node_id, body_id, options) {
            continue;
        }

        let body_first_tok = cst.nodes[body_id].first_tok;
        let body_last_tok = cst.nodes[body_id].last_tok;
        if body_first_tok >= body_last_tok || body_last_tok > cst.tokens.len() {
            continue;
        }

        let first_tok = cst.tokens[body_first_tok].token;
        let last_tok = cst.tokens[body_last_tok - 1].token;

        let open_pos = first_tok.range.start;
        let close_pos = trailing_inline_end(last_tok);
        if open_pos >= close_pos || close_pos > source.len() {
            continue;
        }

        let (open_replace_start, open_insert) = if body_first_tok > 0
            && cst.tokens_on_same_line(body_first_tok - 1, body_first_tok)
        {
            let prev_tok = cst.tokens[body_first_tok - 1].token;
            if !cst.has_comment_or_directive_between(body_first_tok - 1, body_first_tok) {
                (prev_tok.range.end, format!("{eol}{{{eol}"))
            } else {
                (open_pos, format!("{eol}{{{eol}"))
            }
        } else {
            (open_pos, format!("{{{eol}"))
        };
        let close_insert = format!("{eol}}}");

        edits.push(TextEdit {
            range: TextRange::new(open_replace_start, open_pos),
            replacement: open_insert,
        });
        edits.push(TextEdit {
            range: TextRange::new(close_pos, close_pos),
            replacement: close_insert,
        });
    }

    edits
}

/// If `node_id` is a target control-flow statement (`if`, `else`, `for`, `foreach`, `while`, `do`)
/// whose embedded body is NOT a `Block` (and for `else`, NOT `else if`), returns the body node ID.
fn braceless_control_body(cst: &CstIndex<'_>, node_id: usize) -> Option<usize> {
    let kind = cst.nodes[node_id].kind;
    if !matches!(
        kind,
        SyntaxKind::IfStatement
            | SyntaxKind::ElseClause
            | SyntaxKind::ForStatement
            | SyntaxKind::ForEachStatement
            | SyntaxKind::WhileStatement
            | SyntaxKind::DoStatement
    ) {
        return None;
    }

    let body_id = cst
        .direct_child_nodes(node_id)
        .into_iter()
        .find(|&cid| cst.nodes[cid].kind.is_statement())?;

    let body_kind = cst.nodes[body_id].kind;
    if body_kind == SyntaxKind::Block {
        return None;
    }
    if kind == SyntaxKind::ElseClause && body_kind == SyntaxKind::IfStatement {
        return None;
    }

    Some(body_id)
}

fn should_wrap_body(
    cst: &CstIndex<'_>,
    node_id: usize,
    body_id: usize,
    options: &FormatOptions,
) -> bool {
    match options.prefer_braces {
        PreferBraces::True => true,
        PreferBraces::False => false,
        PreferBraces::WhenMultiline => {
            let start = cst.nodes[node_id].first_tok;
            let end = cst.nodes[body_id].last_tok.saturating_sub(1);
            cst.has_newline_within(start, end)
        }
    }
}

fn contains_unwrapped_control_body(
    cst: &CstIndex<'_>,
    subtree_root: usize,
    options: &FormatOptions,
) -> bool {
    let end_tok = cst.nodes[subtree_root].last_tok;
    for id in subtree_root..cst.nodes.len() {
        if cst.nodes[id].first_tok >= end_tok {
            break;
        }
        if let Some(body_id) = braceless_control_body(cst, id)
            && should_wrap_body(cst, id, body_id, options)
        {
            return true;
        }
    }
    false
}

// =============================================================================
// Helpers
// =============================================================================

fn has_inline_comment(tok: &SyntaxToken) -> bool {
    for trivia in &tok.trailing_trivia {
        if trivia.kind == SyntaxKind::EndOfLine {
            break;
        }
        if matches!(
            trivia.kind,
            SyntaxKind::SingleLineComment
                | SyntaxKind::MultiLineComment
                | SyntaxKind::XmlDocComment
        ) {
            return true;
        }
    }
    false
}

fn trailing_inline_end(tok: &SyntaxToken) -> usize {
    let mut end = tok.range.end;
    let mut seen_comment = false;
    for trivia in &tok.trailing_trivia {
        if trivia.kind == SyntaxKind::EndOfLine {
            break;
        }
        if matches!(
            trivia.kind,
            SyntaxKind::SingleLineComment
                | SyntaxKind::MultiLineComment
                | SyntaxKind::XmlDocComment
        ) {
            seen_comment = true;
            end = trivia.range.end;
        }
    }
    if seen_comment { end } else { tok.range.end }
}

fn line_start_of(source: &str, byte_pos: usize) -> usize {
    let bytes = source.as_bytes();
    let mut i = byte_pos.min(bytes.len());
    while i > 0 && bytes[i - 1] != b'\n' && bytes[i - 1] != b'\r' {
        i -= 1;
    }
    i
}

// =============================================================================
// 11. `dotnet_style_predefined_type_*` (IDE0049)
// =============================================================================

fn clr_to_predefined(name: &str) -> Option<&'static str> {
    match name {
        "Int32" => Some("int"),
        "String" => Some("string"),
        "Boolean" => Some("bool"),
        "Int64" => Some("long"),
        "Double" => Some("double"),
        "Decimal" => Some("decimal"),
        "Object" => Some("object"),
        "Byte" => Some("byte"),
        "Char" => Some("char"),
        "Single" => Some("float"),
        "Int16" => Some("short"),
        "UInt16" => Some("ushort"),
        "UInt32" => Some("uint"),
        "UInt64" => Some("ulong"),
        "SByte" => Some("sbyte"),
        _ => None,
    }
}

fn apply_predefined_type_names(source: &str, options: &FormatOptions) -> String {
    let want_types = options.predefined_type_for_locals_parameters_members == Some(true)
        && !options.is_rule_disabled(
            "IDE0049",
            Some("dotnet_style_predefined_type_for_locals_parameters_members"),
        );
    let want_member_access = options.predefined_type_for_member_access == Some(true)
        && !options.is_rule_disabled("IDE0049", Some("dotnet_style_predefined_type_for_member_access"));

    if !want_types && !want_member_access {
        return source.to_string();
    }

    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();
    let mut seen_ranges: HashSet<(usize, usize)> = HashSet::new();

    for node_id in 0..cst.nodes.len() {
        let info = &cst.nodes[node_id];
        if info.in_error || info.in_preprocessor_token_tree {
            continue;
        }
        if is_inside_excluded_predefined_context(&cst, node_id) {
            continue;
        }

        let node = info.node;
        let kind = info.kind;

        // A. Member access receiver (`Int32.Parse`, `String.Empty`, `System.Int32.MaxValue`)
        if want_member_access && kind == SyntaxKind::MemberAccessExpression {
            let children = node.children();
            if children.len() == 3
                && children[1].as_token().is_some_and(|t| t.kind == SyntaxKind::Dot)
                && !overlaps_any_error(node.trimmed_range(), errors)
            {
                try_push_predefined_elem(&children[0], errors, &mut seen_ranges, &mut edits);
            }
        }

        if !want_types {
            continue;
        }

        // B. Type positions in declarations, parameters, generics, casts, typeof, default, new, is/as, foreach, enum base
        match kind {
            SyntaxKind::LocalDeclarationStatement => {
                let children = node.children();
                let mut idx = 0;
                while idx < children.len()
                    && children[idx].as_token().is_some_and(|t| {
                        t.kind.is_keyword()
                            && matches!(t.text.as_str(), "const" | "ref" | "readonly" | "scoped")
                    })
                {
                    idx += 1;
                }
                if idx + 1 < children.len() && children[idx + 1].as_token().is_some_and(is_ident_like)
                {
                    collect_type_predefined_edits(
                        &children[idx],
                        errors,
                        &mut seen_ranges,
                        &mut edits,
                    );
                }
            }
            SyntaxKind::FieldDeclaration
            | SyntaxKind::PropertyDeclaration
            | SyntaxKind::IndexerDeclaration => {
                if let Some(ty_elem) = first_member_type_element(node, false) {
                    collect_type_predefined_edits(ty_elem, errors, &mut seen_ranges, &mut edits);
                }
            }
            SyntaxKind::EventDeclaration => {
                if let Some(ty_elem) = first_member_type_element(node, true) {
                    collect_type_predefined_edits(ty_elem, errors, &mut seen_ranges, &mut edits);
                }
            }
            SyntaxKind::MethodDeclaration
            | SyntaxKind::LocalFunctionStatement
            | SyntaxKind::DelegateDeclaration => {
                if let Some(ty_elem) = first_member_type_element(node, true) {
                    collect_type_predefined_edits(ty_elem, errors, &mut seen_ranges, &mut edits);
                }
            }
            SyntaxKind::OperatorDeclaration => {
                let children = node.children();
                let is_conversion = children.iter().any(|c| {
                    c.as_token()
                        .is_some_and(|t| t.is_keyword("implicit") || t.is_keyword("explicit"))
                });
                if is_conversion {
                    if let Some(op_pos) = children
                        .iter()
                        .position(|c| c.as_token().is_some_and(|t| t.is_keyword("operator")))
                        && let Some(ty_elem) = children.get(op_pos + 1)
                    {
                        collect_type_predefined_edits(
                            ty_elem,
                            errors,
                            &mut seen_ranges,
                            &mut edits,
                        );
                    }
                } else if let Some(ty_elem) = first_member_type_element(node, false) {
                    collect_type_predefined_edits(ty_elem, errors, &mut seen_ranges, &mut edits);
                }
            }
            SyntaxKind::Parameter => {
                let children = node.children();
                let mut idx = 0;
                while idx < children.len() {
                    match &children[idx] {
                        SyntaxElement::Node(n) if n.kind() == SyntaxKind::AttributeList => {
                            idx += 1;
                        }
                        SyntaxElement::Token(t)
                            if t.kind.is_keyword()
                                && matches!(
                                    t.text.as_str(),
                                    "this" | "params" | "ref" | "out" | "in" | "scoped" | "readonly"
                                ) =>
                        {
                            idx += 1;
                        }
                        _ => break,
                    }
                }
                if let Some(ty_elem) = children.get(idx) {
                    // Only treat as type if followed by parameter name or inside delegate/tuple param
                    let has_name_after = children
                        .get(idx + 1)
                        .and_then(|c| c.as_token())
                        .is_some_and(is_ident_like);
                    if has_name_after {
                        collect_type_predefined_edits(
                            ty_elem,
                            errors,
                            &mut seen_ranges,
                            &mut edits,
                        );
                    }
                }
            }
            SyntaxKind::ForEachStatement => {
                let children = node.children();
                if let Some(open_p) = children
                    .iter()
                    .position(|c| c.as_token().is_some_and(|t| t.kind == SyntaxKind::OpenParen))
                {
                    let mut idx = open_p + 1;
                    while idx < children.len()
                        && children[idx].as_token().is_some_and(|t| {
                            t.kind.is_keyword() && matches!(t.text.as_str(), "ref" | "readonly")
                        })
                    {
                        idx += 1;
                    }
                    if idx + 1 < children.len()
                        && children[idx + 1].as_token().is_some_and(is_ident_like)
                    {
                        collect_type_predefined_edits(
                            &children[idx],
                            errors,
                            &mut seen_ranges,
                            &mut edits,
                        );
                    }
                }
            }
            SyntaxKind::TypeArgumentList => {
                for child in node.children() {
                    if let Some(tok) = child.as_token()
                        && matches!(tok.text.as_str(), "<" | ">" | ",")
                    {
                        continue;
                    }
                    collect_type_predefined_edits(child, errors, &mut seen_ranges, &mut edits);
                }
            }
            SyntaxKind::CastExpression => {
                if let Some(ty_elem) = node.children().get(1) {
                    collect_type_predefined_edits(ty_elem, errors, &mut seen_ranges, &mut edits);
                }
            }
            SyntaxKind::TypeOfExpression => {
                if let Some(ty_elem) = node.children().get(2) {
                    collect_type_predefined_edits(ty_elem, errors, &mut seen_ranges, &mut edits);
                }
            }
            SyntaxKind::DefaultExpression => {
                let children = node.children();
                if children.len() >= 4
                    && children[1]
                        .as_token()
                        .is_some_and(|t| t.kind == SyntaxKind::OpenParen)
                {
                    collect_type_predefined_edits(
                        &children[2],
                        errors,
                        &mut seen_ranges,
                        &mut edits,
                    );
                }
            }
            SyntaxKind::ObjectCreationExpression | SyntaxKind::ArrayCreationExpression => {
                if let Some(second) = node.children().get(1) {
                    let is_not_type = second.as_node().is_some_and(|n| {
                        matches!(
                            n.kind(),
                            SyntaxKind::ArgumentList | SyntaxKind::InitializerExpression
                        )
                    }) || second
                        .as_token()
                        .is_some_and(|t| t.kind == SyntaxKind::OpenBracket);
                    if !is_not_type {
                        collect_type_predefined_edits(second, errors, &mut seen_ranges, &mut edits);
                    }
                }
            }
            SyntaxKind::BinaryExpression => {
                let children = node.children();
                if children.len() >= 3
                    && let Some(op) = children[1].as_token()
                {
                    if op.is_keyword("as") && children.len() == 3 {
                        collect_type_predefined_edits(
                            &children[2],
                            errors,
                            &mut seen_ranges,
                            &mut edits,
                        );
                    } else if op.is_keyword("is") {
                        if children.len() == 3 {
                            collect_type_predefined_edits(
                                &children[2],
                                errors,
                                &mut seen_ranges,
                                &mut edits,
                            );
                        } else if children.len() == 4 {
                            if children[2].as_token().is_some_and(|t| t.is_keyword("not")) {
                                collect_type_predefined_edits(
                                    &children[3],
                                    errors,
                                    &mut seen_ranges,
                                    &mut edits,
                                );
                            } else if children[3].as_token().is_some_and(is_ident_like) {
                                collect_type_predefined_edits(
                                    &children[2],
                                    errors,
                                    &mut seen_ranges,
                                    &mut edits,
                                );
                            }
                        }
                    }
                }
            }
            SyntaxKind::BaseList if cst.parent_kind(node_id) == Some(SyntaxKind::EnumDeclaration) => {
                for child in node.children() {
                    if child.as_token().is_some_and(|t| t.kind == SyntaxKind::Colon) {
                        continue;
                    }
                    collect_type_predefined_edits(child, errors, &mut seen_ranges, &mut edits);
                }
            }
            _ => {}
        }
    }

    // A CLR name that the file itself declares as a type, type parameter, or using alias
    // (`class String {}`, `void M<Int32>()`, `using Int32 = MyInt;`) does not bind to the
    // `System` type, so rewriting it to the keyword would change the program.
    let declared = file_declared_type_names(&cst);
    if !declared.is_empty() {
        edits.retain(|e| !declared.contains(&source[e.range.start..e.range.end]));
    }

    apply_edits(source, edits)
}

/// Collects type, type-parameter, and using-alias names declared anywhere in the file.
fn file_declared_type_names(cst: &CstIndex<'_>) -> HashSet<String> {
    let mut names = HashSet::new();
    for (node_id, info) in cst.nodes.iter().enumerate() {
        match info.kind {
            SyntaxKind::ClassDeclaration
            | SyntaxKind::StructDeclaration
            | SyntaxKind::RecordDeclaration
            | SyntaxKind::InterfaceDeclaration
            | SyntaxKind::EnumDeclaration
            | SyntaxKind::DelegateDeclaration => {
                for tok_idx in cst.direct_child_tokens_iter(node_id) {
                    let tok = cst.tokens[tok_idx].token;
                    if tok.kind == SyntaxKind::Identifier {
                        names.insert(tok.text.trim_start_matches('@').to_string());
                    }
                }
            }
            SyntaxKind::TypeParameterList => {
                for tok in &cst.tokens[info.first_tok..info.last_tok] {
                    if tok.token.kind == SyntaxKind::Identifier {
                        names.insert(tok.token.text.trim_start_matches('@').to_string());
                    }
                }
            }
            SyntaxKind::UsingDirective => {
                let toks = &cst.tokens[info.first_tok..info.last_tok];
                if let Some(eq) = toks.iter().position(|t| t.token.text == "=")
                    && eq >= 1
                    && toks[eq - 1].token.kind == SyntaxKind::Identifier
                {
                    let alias = toks[eq - 1].token.text.trim_start_matches('@');
                    // `using String = System.String;` still binds to the System type.
                    let target: String = toks[eq + 1..]
                        .iter()
                        .map(|t| t.token.text.as_str())
                        .filter(|t| *t != ";")
                        .collect();
                    let target = target.trim_start_matches("global::");
                    if target != format!("System.{alias}") {
                        names.insert(alias.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    names
}

fn is_inside_excluded_predefined_context(cst: &CstIndex<'_>, mut node_id: usize) -> bool {
    loop {
        let kind = cst.nodes[node_id].kind;
        if matches!(
            kind,
            SyntaxKind::UsingDirective
                | SyntaxKind::NameOfExpression
                | SyntaxKind::AttributeList
                | SyntaxKind::Attribute
        ) {
            return true;
        }
        match cst.nodes[node_id].parent {
            Some(p) => {
                // Skip namespace header name (`namespace Foo.String { ... }`) without skipping members inside it.
                if matches!(
                    cst.nodes[p].kind,
                    SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration
                ) && matches!(
                    kind,
                    SyntaxKind::QualifiedName | SyntaxKind::MemberAccessExpression
                ) {
                    return true;
                }
                node_id = p;
            }
            None => return false,
        }
    }
}

fn first_member_type_element(node: &SyntaxNode, skip_delegate_or_event: bool) -> Option<&SyntaxElement> {
    for child in node.children() {
        match child {
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::AttributeList => continue,
            SyntaxElement::Token(t)
                if t.kind.is_keyword()
                    && (is_any_modifier_or_event(&t.text)
                        || (skip_delegate_or_event && t.is_keyword("delegate"))) =>
            {
                continue;
            }
            _ => return Some(child),
        }
    }
    None
}

fn try_push_predefined_elem(
    elem: &SyntaxElement,
    errors: &[SyntaxError],
    seen: &mut HashSet<(usize, usize)>,
    edits: &mut Vec<TextEdit>,
) {
    match elem {
        SyntaxElement::Token(tok) if tok.kind == SyntaxKind::Identifier => {
            if let Some(kw) = clr_to_predefined(&tok.text)
                && !overlaps_any_error(tok.range, errors)
                && seen.insert((tok.range.start, tok.range.end))
            {
                edits.push(TextEdit {
                    range: tok.range,
                    replacement: kw.to_string(),
                });
            }
        }
        SyntaxElement::Node(n)
            if matches!(
                n.kind(),
                SyntaxKind::QualifiedName | SyntaxKind::MemberAccessExpression
            ) =>
        {
            let ch = n.children();
            if ch.len() == 3
                && ch[0].as_token().is_some_and(|t| t.text == "System")
                && ch[1].as_token().is_some_and(|t| t.kind == SyntaxKind::Dot)
                && let Some(rhs) = ch[2].as_token()
                && rhs.kind == SyntaxKind::Identifier
                && let Some(kw) = clr_to_predefined(&rhs.text)
            {
                let range = n.trimmed_range();
                if !overlaps_any_error(range, errors) && seen.insert((range.start, range.end)) {
                    edits.push(TextEdit {
                        range,
                        replacement: kw.to_string(),
                    });
                }
            }
        }
        _ => {}
    }
}

fn collect_type_predefined_edits(
    elem: &SyntaxElement,
    errors: &[SyntaxError],
    seen: &mut HashSet<(usize, usize)>,
    edits: &mut Vec<TextEdit>,
) {
    match elem {
        SyntaxElement::Token(_) => try_push_predefined_elem(elem, errors, seen, edits),
        SyntaxElement::Node(n) => match n.kind() {
            SyntaxKind::QualifiedName | SyntaxKind::MemberAccessExpression => {
                try_push_predefined_elem(elem, errors, seen, edits);
            }
            SyntaxKind::ArrayType | SyntaxKind::NullableType => {
                if let Some(inner) = n.children().first() {
                    collect_type_predefined_edits(inner, errors, seen, edits);
                }
            }
            SyntaxKind::TupleType => {
                // Inside `(Int32 a, String b)`, only the first element of each comma-separated slot is a type.
                let mut expect_type = true;
                for ch in n.children() {
                    if let Some(tok) = ch.as_token() {
                        if matches!(tok.kind, SyntaxKind::OpenParen | SyntaxKind::Comma) {
                            expect_type = true;
                            continue;
                        }
                        if tok.kind == SyntaxKind::CloseParen {
                            break;
                        }
                    }
                    if expect_type {
                        collect_type_predefined_edits(ch, errors, seen, edits);
                        expect_type = false;
                    }
                }
            }
            _ => {}
        },
    }
}

// =============================================================================
// 12. `csharp_style_prefer_not_pattern` (IDE0083)
// =============================================================================

fn apply_prefer_not_pattern(source: &str, options: &FormatOptions) -> String {
    if options.prefer_not_pattern != Some(true)
        || options.is_rule_disabled("IDE0083", Some("csharp_style_prefer_not_pattern"))
    {
        return source.to_string();
    }

    let mut current = source.to_string();
    for _ in 0..8 {
        let next = apply_prefer_not_pattern_once(&current, options);
        if next == current {
            break;
        }
        current = next;
    }
    current
}

fn apply_prefer_not_pattern_once(source: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        let info = &cst.nodes[node_id];
        if info.kind != SyntaxKind::PrefixUnaryExpression
            || info.in_error
            || info.has_error_descendant
            || info.in_preprocessor_token_tree
        {
            continue;
        }
        if matches!(
            cst.parent_kind(node_id),
            Some(SyntaxKind::PrefixUnaryExpression | SyntaxKind::MemberAccessExpression)
        ) {
            continue;
        }
        let node = info.node;
        if overlaps_any_error(node.trimmed_range(), errors)
            || has_comments_or_directives_inside_tokens(&cst, info.first_tok, info.last_tok)
        {
            continue;
        }
        let children = node.children();
        if children.len() != 2 || children[0].as_token().is_none_or(|t| t.text != "!") {
            continue;
        }
        let Some(paren_node) = children[1].as_node() else {
            continue;
        };
        if paren_node.kind() != SyntaxKind::ParenthesizedExpression {
            continue;
        }
        let p_children = paren_node.children();
        if p_children.len() != 3 {
            continue;
        }
        let Some(is_node) = p_children[1].as_node() else {
            continue;
        };
        if is_node.kind() != SyntaxKind::BinaryExpression {
            continue;
        }
        let is_children = is_node.children();
        if is_children.len() < 3
            || !is_children[1].as_token().is_some_and(|t| t.is_keyword("is"))
        {
            continue;
        }
        let pattern_elems = &is_children[2..];
        // Skip `!(x is not Foo)` (already negated) or patterns with variable declarations (`!(x is Foo f)`).
        if pattern_elems[0].as_token().is_some_and(|t| t.is_keyword("not")) {
            continue;
        }
        if !is_safe_negatable_pattern(pattern_elems) {
            continue;
        }

        let Some(lhs_range) = element_trimmed_range(&is_children[0]) else {
            continue;
        };
        let Some(pat_start) = element_trimmed_range(&pattern_elems[0]).map(|r| r.start) else {
            continue;
        };
        let Some(pat_end) = element_trimmed_range(pattern_elems.last().unwrap()).map(|r| r.end)
        else {
            continue;
        };
        let Some(lhs_text) = source.get(lhs_range.start..lhs_range.end).map(str::trim) else {
            continue;
        };
        let Some(pat_text) = source.get(pat_start..pat_end).map(str::trim) else {
            continue;
        };
        // Avoid `x is not A or B` ambiguity: parenthesize compound `or`/`and` patterns as `!(x is A or B)` -> `x is not (A or B)`.
        let has_top_combinator = pattern_elems.iter().any(|e| {
            e.as_token()
                .is_some_and(|t| t.is_keyword("or") || t.is_keyword("and"))
        });
        let replacement = if has_top_combinator {
            format!("{lhs_text} is not ({pat_text})")
        } else {
            format!("{lhs_text} is not {pat_text}")
        };

        edits.push(TextEdit {
            range: node.trimmed_range(),
            replacement,
        });
    }

    apply_edits(source, edits)
}

fn is_safe_negatable_pattern(pattern_elems: &[SyntaxElement]) -> bool {
    if pattern_elems.is_empty() {
        return false;
    }
    // Single-element pattern (`Foo`, `List<int>`, `null`, `0`, `"abc"`, `true`, `int[]`, `Foo?`): always safe unless `var` or `_`.
    if pattern_elems.len() == 1 {
        if let Some(tok) = pattern_elems[0].as_token()
            && (tok.is_keyword("var") || tok.text == "_")
        {
            return false;
        }
        return true;
    }
    // Relational pattern (`< 0`, `>= 10`): safe (`x is not < 0` -> valid C# 9!).
    if pattern_elems.len() == 2
        && pattern_elems[0]
            .as_token()
            .is_some_and(|t| matches!(t.text.as_str(), "<" | "<=" | ">" | ">="))
    {
        return true;
    }
    // `or` / `and` combinations of simple type/constant/null patterns (no `var`, no `{`/`[`/`(` designations, no `Type ident`).
    let mut expect_atom = true;
    for elem in pattern_elems {
        if expect_atom {
            if let Some(tok) = elem.as_token()
                && (tok.is_keyword("var")
                    || tok.text == "_"
                    || matches!(
                        tok.kind,
                        SyntaxKind::OpenBrace | SyntaxKind::OpenParen | SyntaxKind::OpenBracket
                    ))
            {
                return false;
            }
            expect_atom = false;
        } else if elem
            .as_token()
            .is_some_and(|t| t.is_keyword("or") || t.is_keyword("and"))
        {
            expect_atom = true;
        } else {
            // Trailing identifier designation like `x is Foo f` -> NOT safe!
            return false;
        }
    }
    !expect_atom
}

// =============================================================================
// 13. `dotnet_style_coalesce_expression` (IDE0029 / IDE0030)
// =============================================================================

fn apply_coalesce_expression(source: &str, options: &FormatOptions) -> String {
    if options.coalesce_expression != Some(true)
        || options.is_rule_disabled("IDE0029", Some("dotnet_style_coalesce_expression"))
        || options.is_rule_disabled("IDE0030", Some("dotnet_style_coalesce_expression"))
    {
        return source.to_string();
    }

    let mut current = source.to_string();
    for _ in 0..8 {
        let next = apply_coalesce_expression_once(&current, options);
        if next == current {
            break;
        }
        current = next;
    }
    current
}

fn apply_coalesce_expression_once(source: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        let info = &cst.nodes[node_id];
        if info.kind != SyntaxKind::ConditionalExpression
            || info.in_error
            || info.has_error_descendant
            || info.in_preprocessor_token_tree
        {
            continue;
        }
        let node = info.node;
        if overlaps_any_error(node.trimmed_range(), errors)
            || has_comments_or_directives_inside_tokens(&cst, info.first_tok, info.last_tok)
        {
            continue;
        }
        let children = node.children();
        if children.len() != 5 {
            continue;
        }
        let Some((target_text, is_not_null)) = extract_null_check_simple_target(source, &children[0])
        else {
            continue;
        };

        let (same_branch, fallback_branch) = if is_not_null {
            (&children[2], &children[4])
        } else {
            (&children[4], &children[2])
        };

        let unwrapped_same = unwrap_parens_elem(same_branch);
        if !is_simple_target_expr(unwrapped_same) {
            continue;
        }
        let Some(same_range) = element_trimmed_range(unwrapped_same) else {
            continue;
        };
        let Some(same_text) = source.get(same_range.start..same_range.end) else {
            continue;
        };
        if normalize_ws(same_text) != normalize_ws(target_text) {
            continue;
        }
        if is_null_literal_element(fallback_branch) {
            continue;
        }
        // Skip if fallback has lower precedence than `??` without parens.
        if fallback_branch.as_node().is_some_and(|n| {
            matches!(
                n.kind(),
                SyntaxKind::ConditionalExpression
                    | SyntaxKind::AssignmentExpression
                    | SyntaxKind::LambdaExpression
            )
        }) {
            continue;
        }
        let Some(fb_range) = element_trimmed_range(fallback_branch) else {
            continue;
        };
        let Some(fb_text) = source.get(fb_range.start..fb_range.end).map(str::trim) else {
            continue;
        };

        edits.push(TextEdit {
            range: node.trimmed_range(),
            replacement: format!("{target_text} ?? {fb_text}"),
        });
    }

    apply_edits(source, edits)
}

// =============================================================================
// 14. `dotnet_style_null_propagation` (IDE0031)
// =============================================================================

fn apply_null_propagation(source: &str, options: &FormatOptions) -> String {
    if options.null_propagation != Some(true)
        || options.is_rule_disabled("IDE0031", Some("dotnet_style_null_propagation"))
    {
        return source.to_string();
    }

    let mut current = source.to_string();
    for _ in 0..8 {
        let next = apply_null_propagation_once(&current, options);
        if next == current {
            break;
        }
        current = next;
    }
    current
}

fn apply_null_propagation_once(source: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        let info = &cst.nodes[node_id];
        if info.kind != SyntaxKind::ConditionalExpression
            || info.in_error
            || info.has_error_descendant
            || info.in_preprocessor_token_tree
        {
            continue;
        }
        let node = info.node;
        if overlaps_any_error(node.trimmed_range(), errors)
            || has_comments_or_directives_inside_tokens(&cst, info.first_tok, info.last_tok)
        {
            continue;
        }
        let children = node.children();
        if children.len() != 5 {
            continue;
        }
        let Some((target_text, is_not_null)) = extract_null_check_simple_target(source, &children[0])
        else {
            continue;
        };

        let (access_branch, null_branch) = if is_not_null {
            (&children[2], &children[4])
        } else {
            (&children[4], &children[2])
        };

        if !is_null_literal_element(unwrap_parens_elem(null_branch)) {
            continue;
        }

        let unwrapped_access = unwrap_parens_elem(access_branch);
        let Some(suffix_start) = find_null_prop_split_offset(source, unwrapped_access, target_text)
        else {
            continue;
        };
        let Some(access_range) = element_trimmed_range(unwrapped_access) else {
            continue;
        };
        let Some(suffix) = source.get(suffix_start..access_range.end) else {
            continue;
        };

        edits.push(TextEdit {
            range: node.trimmed_range(),
            replacement: format!("{target_text}?{suffix}"),
        });
    }

    apply_edits(source, edits)
}

/// Walks down a pure postfix access chain (`MemberAccessExpression` / `InvocationExpression` /
/// `ElementAccessExpression`) and returns the byte offset of `.` or `[` immediately following
/// the subexpression matching `target_text`.
fn find_null_prop_split_offset(
    source: &str,
    elem: &SyntaxElement,
    target_text: &str,
) -> Option<usize> {
    let node = elem.as_node()?;
    match node.kind() {
        SyntaxKind::MemberAccessExpression => {
            let ch = node.children();
            if ch.len() != 3 {
                return None;
            }
            let op_tok = ch[1].as_token()?;
            // Check if `ch[0]` matches `target_text` directly!
            if is_simple_target_expr(&ch[0])
                && let Some(r) = element_trimmed_range(&ch[0])
                && let Some(txt) = source.get(r.start..r.end)
                && normalize_ws(txt) == normalize_ws(target_text)
            {
                return (op_tok.kind == SyntaxKind::Dot).then_some(op_tok.range.start);
            }
            find_null_prop_split_offset(source, &ch[0], target_text)
        }
        SyntaxKind::InvocationExpression => {
            let ch = node.children();
            if ch.len() != 2 {
                return None;
            }
            find_null_prop_split_offset(source, &ch[0], target_text)
        }
        SyntaxKind::ElementAccessExpression => {
            let ch = node.children();
            if ch.len() != 2 {
                return None;
            }
            if is_simple_target_expr(&ch[0])
                && let Some(r) = element_trimmed_range(&ch[0])
                && let Some(txt) = source.get(r.start..r.end)
                && normalize_ws(txt) == normalize_ws(target_text)
            {
                let bracket_node = ch[1].as_node()?;
                let open_b = bracket_node.first_token()?;
                return (open_b.kind == SyntaxKind::OpenBracket).then_some(open_b.range.start);
            }
            find_null_prop_split_offset(source, &ch[0], target_text)
        }
        _ => None,
    }
}

/// Extracts `(target_text, is_not_null)` from `x != null`, `null != x`, `x is not null`,
/// `x == null`, `null == x`, or `x is null` (unwrapping outer parentheses).
fn extract_null_check_simple_target<'a>(
    source: &'a str,
    cond_elem: &SyntaxElement,
) -> Option<(&'a str, bool)> {
    let node = unwrap_parens_elem(cond_elem).as_node()?;
    if node.kind() != SyntaxKind::BinaryExpression {
        return None;
    }
    let ch = node.children();
    if ch.len() == 3 {
        let op = ch[1].as_token()?;
        if op.text == "!=" || op.text == "==" {
            let is_not_null = op.text == "!=";
            let target = if is_null_literal_element(&ch[2]) {
                &ch[0]
            } else if is_null_literal_element(&ch[0]) {
                &ch[2]
            } else {
                return None;
            };
            if !is_simple_target_expr(target) {
                return None;
            }
            let r = element_trimmed_range(target)?;
            return Some((source.get(r.start..r.end)?.trim(), is_not_null));
        }
        if op.is_keyword("is")
            && is_null_literal_element(&ch[2])
            && is_simple_target_expr(&ch[0])
        {
            let r = element_trimmed_range(&ch[0])?;
            return Some((source.get(r.start..r.end)?.trim(), false));
        }
    } else if ch.len() == 4
        && ch[1].as_token().is_some_and(|t| t.is_keyword("is"))
        && ch[2].as_token().is_some_and(|t| t.is_keyword("not"))
        && is_null_literal_element(&ch[3])
        && is_simple_target_expr(&ch[0])
    {
        let r = element_trimmed_range(&ch[0])?;
        return Some((source.get(r.start..r.end)?.trim(), true));
    }
    None
}

// =============================================================================
// 15. `dotnet_style_object_initializer` (IDE0017)
// =============================================================================

struct NewLocalDecl<'a> {
    var_name: &'a str,
    replace_start: usize,
    replace_end: usize,
}

fn parse_new_local_decl<'a>(
    cst: &'a CstIndex<'a>,
    decl_id: usize,
    errors: &[SyntaxError],
) -> Option<NewLocalDecl<'a>> {
    let info = &cst.nodes[decl_id];
    if info.kind != SyntaxKind::LocalDeclarationStatement
        || info.in_error
        || info.has_error_descendant
        || info.in_preprocessor_token_tree
    {
        return None;
    }
    let node = info.node;
    if overlaps_any_error(node.trimmed_range(), errors) {
        return None;
    }
    let children = node.children();
    if children.iter().any(|c| {
        c.as_token()
            .is_some_and(|t| t.is_keyword("const") || t.kind == SyntaxKind::Comma)
    }) {
        return None;
    }
    let mut idx = 0;
    while idx < children.len()
        && children[idx].as_token().is_some_and(|t| {
            t.kind.is_keyword() && matches!(t.text.as_str(), "ref" | "readonly" | "scoped")
        })
    {
        idx += 1;
    }
    let name_tok = children.get(idx + 1)?.as_token()?;
    let eq_tok = children.get(idx + 2)?.as_token()?;
    let init_node = children.get(idx + 3)?.as_node()?;
    let semi_tok = children.get(idx + 4)?.as_token()?;
    if !is_ident_like(name_tok)
        || eq_tok.text != "="
        || init_node.kind() != SyntaxKind::ObjectCreationExpression
        || semi_tok.kind != SyntaxKind::Semicolon
        || has_inline_comment(semi_tok)
    {
        return None;
    }
    // Must not already have an `InitializerExpression`.
    if init_node
        .child_nodes()
        .any(|c| c.kind() == SyntaxKind::InitializerExpression)
    {
        return None;
    }
    let init_ch = init_node.children();
    // Named type: `[new, Type, ArgumentList]` vs Target-typed: `[new, ArgumentList]`
    let is_target_typed = init_ch
        .get(1)
        .and_then(|c| c.as_node())
        .is_some_and(|n| n.kind() == SyntaxKind::ArgumentList);
    let arg_list = init_node
        .child_nodes()
        .find(|c| c.kind() == SyntaxKind::ArgumentList)?;
    let arg_range = arg_list.trimmed_range();
    let has_args = arg_list
        .child_nodes()
        .any(|c| c.kind() == SyntaxKind::Argument);

    // Drop empty `()` on named type `new Foo()` -> `new Foo { ... }`, but keep `new()` (target-typed)
    // and keep non-empty `new Foo(a)`.
    let (replace_start, replace_end) = if !is_target_typed && !has_args {
        (arg_range.start, arg_range.end)
    } else {
        (arg_range.end, arg_range.end)
    };

    Some(NewLocalDecl {
        var_name: name_tok.text.as_str(),
        replace_start,
        replace_end,
    })
}

fn apply_object_initializer(source: &str, options: &FormatOptions) -> String {
    if options.object_initializer != Some(true)
        || options.is_rule_disabled("IDE0017", Some("dotnet_style_object_initializer"))
    {
        return source.to_string();
    }

    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        let kind = cst.nodes[node_id].kind;
        if !matches!(kind, SyntaxKind::Block | SyntaxKind::SwitchSection) {
            continue;
        }
        let stmts: Vec<usize> = cst
            .direct_child_nodes_iter(node_id)
            .filter(|&cid| cst.nodes[cid].kind.is_statement())
            .collect();

        let mut i = 0;
        while i + 1 < stmts.len() {
            let Some(decl) = parse_new_local_decl(&cst, stmts[i], errors) else {
                i += 1;
                continue;
            };

            let mut entries: Vec<String> = Vec::new();
            let mut seen_props: HashSet<&str> = HashSet::new();
            let mut j = i + 1;
            while j < stmts.len() {
                let stmt_id = stmts[j];
                if let Some((prop, rhs_text)) =
                    extract_simple_prop_assignment(source, &cst, stmt_id, decl.var_name, errors)
                {
                    if !seen_props.insert(prop) {
                        break;
                    }
                    entries.push(format!("{prop} = {rhs_text}"));
                    j += 1;
                } else {
                    break;
                }
            }

            if !entries.is_empty() {
                let first_abs = cst.nodes[stmts[i + 1]].node.first_token();
                let last_abs = cst.nodes[stmts[j - 1]].node.last_token();
                if let (Some(ft), Some(lt)) = (first_abs, last_abs) {
                    let del_start = statement_delete_start(source, ft.range.start);
                    let del_end = lt.full_range().end;
                    edits.push(TextEdit {
                        range: TextRange::new(decl.replace_start, decl.replace_end),
                        replacement: format!(" {{ {} }}", entries.join(", ")),
                    });
                    edits.push(TextEdit {
                        range: TextRange::new(del_start, del_end),
                        replacement: String::new(),
                    });
                    i = j;
                    continue;
                }
            }
            i += 1;
        }
    }

    apply_edits(source, edits)
}

fn extract_simple_prop_assignment<'a>(
    source: &'a str,
    cst: &CstIndex<'a>,
    stmt_id: usize,
    var_name: &str,
    errors: &[SyntaxError],
) -> Option<(&'a str, &'a str)> {
    let info = &cst.nodes[stmt_id];
    if info.kind != SyntaxKind::ExpressionStatement
        || info.in_error
        || info.has_error_descendant
        || info.in_preprocessor_token_tree
    {
        return None;
    }
    let node = info.node;
    if overlaps_any_error(node.trimmed_range(), errors)
        || has_comments_or_directives_on_stmt(cst, info.first_tok, info.last_tok)
    {
        return None;
    }
    let children = node.children();
    if children.len() != 2 {
        return None;
    }
    let assign = children[0].as_node()?;
    if assign.kind() != SyntaxKind::AssignmentExpression {
        return None;
    }
    let a_ch = assign.children();
    if a_ch.len() != 3 || a_ch[1].as_token().is_none_or(|t| t.text != "=") {
        return None;
    }
    let lhs = a_ch[0].as_node()?;
    if lhs.kind() != SyntaxKind::MemberAccessExpression {
        return None;
    }
    let l_ch = lhs.children();
    if l_ch.len() != 3 {
        return None;
    }
    let recv = l_ch[0].as_token()?;
    let dot = l_ch[1].as_token()?;
    let prop = l_ch[2].as_token()?;
    if !is_ident_like(recv)
        || recv.text != var_name
        || dot.kind != SyntaxKind::Dot
        || !is_ident_like(prop)
    {
        return None;
    }
    let rhs_range = element_trimmed_range(&a_ch[2])?;
    if range_references_ident(cst, info.first_tok, info.last_tok, rhs_range, var_name) {
        return None;
    }
    let rhs_text = source.get(rhs_range.start..rhs_range.end)?.trim();
    (!rhs_text.is_empty()).then_some((prop.text.as_str(), rhs_text))
}

// =============================================================================
// 16. `dotnet_style_collection_initializer` (IDE0028)
// =============================================================================

fn apply_collection_initializer(source: &str, options: &FormatOptions) -> String {
    if options.collection_initializer != Some(true)
        || options.is_rule_disabled("IDE0028", Some("dotnet_style_collection_initializer"))
    {
        return source.to_string();
    }

    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        let kind = cst.nodes[node_id].kind;
        if !matches!(kind, SyntaxKind::Block | SyntaxKind::SwitchSection) {
            continue;
        }
        let stmts: Vec<usize> = cst
            .direct_child_nodes_iter(node_id)
            .filter(|&cid| cst.nodes[cid].kind.is_statement())
            .collect();

        let mut i = 0;
        while i + 1 < stmts.len() {
            let Some(decl) = parse_new_local_decl(&cst, stmts[i], errors) else {
                i += 1;
                continue;
            };

            let mut items: Vec<String> = Vec::new();
            let mut j = i + 1;
            while j < stmts.len() {
                let stmt_id = stmts[j];
                if let Some(item) =
                    extract_collection_add_item(source, &cst, stmt_id, decl.var_name, errors)
                {
                    items.push(item);
                    j += 1;
                } else {
                    break;
                }
            }

            if !items.is_empty() {
                let first_abs = cst.nodes[stmts[i + 1]].node.first_token();
                let last_abs = cst.nodes[stmts[j - 1]].node.last_token();
                if let (Some(ft), Some(lt)) = (first_abs, last_abs) {
                    let del_start = statement_delete_start(source, ft.range.start);
                    let del_end = lt.full_range().end;
                    edits.push(TextEdit {
                        range: TextRange::new(decl.replace_start, decl.replace_end),
                        replacement: format!(" {{ {} }}", items.join(", ")),
                    });
                    edits.push(TextEdit {
                        range: TextRange::new(del_start, del_end),
                        replacement: String::new(),
                    });
                    i = j;
                    continue;
                }
            }
            i += 1;
        }
    }

    apply_edits(source, edits)
}

fn extract_collection_add_item(
    source: &str,
    cst: &CstIndex<'_>,
    stmt_id: usize,
    var_name: &str,
    errors: &[SyntaxError],
) -> Option<String> {
    let info = &cst.nodes[stmt_id];
    if info.kind != SyntaxKind::ExpressionStatement
        || info.in_error
        || info.has_error_descendant
        || info.in_preprocessor_token_tree
    {
        return None;
    }
    let node = info.node;
    if overlaps_any_error(node.trimmed_range(), errors)
        || has_comments_or_directives_on_stmt(cst, info.first_tok, info.last_tok)
    {
        return None;
    }
    let children = node.children();
    if children.len() != 2 {
        return None;
    }
    let inv = children[0].as_node()?;
    if inv.kind() != SyntaxKind::InvocationExpression {
        return None;
    }
    let inv_ch = inv.children();
    if inv_ch.len() != 2 {
        return None;
    }
    let callee = inv_ch[0].as_node()?;
    if callee.kind() != SyntaxKind::MemberAccessExpression {
        return None;
    }
    let c_ch = callee.children();
    if c_ch.len() != 3
        || !c_ch[0]
            .as_token()
            .is_some_and(|t| is_ident_like(t) && t.text == var_name)
        || !c_ch[1].as_token().is_some_and(|t| t.kind == SyntaxKind::Dot)
        || c_ch[2].as_token().is_none_or(|t| t.text != "Add")
    {
        return None;
    }
    let arg_list = inv_ch[1].as_node()?;
    if arg_list.kind() != SyntaxKind::ArgumentList {
        return None;
    }
    let args: Vec<&SyntaxNode> = arg_list
        .child_nodes()
        .filter(|c| c.kind() == SyntaxKind::Argument)
        .collect();
    if args.is_empty() {
        return None;
    }

    let mut arg_texts = Vec::with_capacity(args.len());
    for arg in args {
        // Reject named (`k: v`) or `ref`/`out`/`in` arguments.
        if arg.child_tokens().any(|t| {
            t.kind == SyntaxKind::Colon
                || (t.kind.is_keyword() && matches!(t.text.as_str(), "ref" | "out" | "in"))
        }) {
            return None;
        }
        let r = arg.trimmed_range();
        if range_references_ident(cst, info.first_tok, info.last_tok, r, var_name) {
            return None;
        }
        let text = source.get(r.start..r.end)?.trim();
        if text.is_empty() {
            return None;
        }
        arg_texts.push(text);
    }

    if arg_texts.len() == 1 {
        Some(arg_texts[0].to_string())
    } else {
        Some(format!("{{ {} }}", arg_texts.join(", ")))
    }
}

// =============================================================================
// 17. `csharp_style_pattern_matching_over_is_with_cast_check` (IDE0020 / IDE0038)
// =============================================================================

fn apply_pattern_matching_is_cast(source: &str, options: &FormatOptions) -> String {
    if options.pattern_matching_over_is_with_cast_check != Some(true)
        || options.is_rule_disabled(
            "IDE0020",
            Some("csharp_style_pattern_matching_over_is_with_cast_check"),
        )
        || options.is_rule_disabled(
            "IDE0038",
            Some("csharp_style_pattern_matching_over_is_with_cast_check"),
        )
    {
        return source.to_string();
    }

    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        let info = &cst.nodes[node_id];
        if info.kind != SyntaxKind::IfStatement
            || info.in_error
            || info.has_error_descendant
            || info.in_preprocessor_token_tree
        {
            continue;
        }
        let if_node = info.node;
        if overlaps_any_error(if_node.trimmed_range(), errors) {
            continue;
        }
        let Some(cond_node) = extract_if_condition(if_node) else {
            continue;
        };
        let cond_unwrapped = unwrap_parens_node(cond_node);
        if cond_unwrapped.kind() != SyntaxKind::BinaryExpression {
            continue;
        }
        let c_ch = cond_unwrapped.children();
        if c_ch.len() != 3 || !c_ch[1].as_token().is_some_and(|t| t.is_keyword("is")) {
            continue;
        }
        if !is_simple_target_expr(&c_ch[0]) || !is_type_pattern_candidate(&c_ch[2]) {
            continue;
        }
        let Some(target_range) = element_trimmed_range(&c_ch[0]) else {
            continue;
        };
        let Some(type_range) = element_trimmed_range(&c_ch[2]) else {
            continue;
        };
        let Some(target_text) = source.get(target_range.start..target_range.end) else {
            continue;
        };
        let Some(type_text) = source.get(type_range.start..type_range.end) else {
            continue;
        };

        // Find the `Block` body and its first statement.
        let Some(block_id) = cst
            .direct_child_nodes_iter(node_id)
            .find(|&cid| cst.nodes[cid].kind == SyntaxKind::Block)
        else {
            continue;
        };
        let Some(first_stmt_id) = cst
            .direct_child_nodes_iter(block_id)
            .find(|&cid| cst.nodes[cid].kind.is_statement())
        else {
            continue;
        };
        let fs_info = &cst.nodes[first_stmt_id];
        if fs_info.kind != SyntaxKind::LocalDeclarationStatement
            || has_comments_or_directives_on_stmt(&cst, fs_info.first_tok, fs_info.last_tok)
        {
            continue;
        }
        let fs_node = fs_info.node;
        let fs_ch = fs_node.children();
        if fs_ch.len() != 5 {
            continue;
        }
        let Some(decl_ty_range) = element_trimmed_range(&fs_ch[0]) else {
            continue;
        };
        let Some(decl_ty_text) = source.get(decl_ty_range.start..decl_ty_range.end) else {
            continue;
        };
        let Some(var_tok) = fs_ch[1].as_token() else {
            continue;
        };
        let Some(eq_tok) = fs_ch[2].as_token() else {
            continue;
        };
        let Some(semi_tok) = fs_ch[4].as_token() else {
            continue;
        };
        if !is_ident_like(var_tok) || eq_tok.text != "=" || semi_tok.kind != SyntaxKind::Semicolon {
            continue;
        }

        // Initializer must be `(Type)x` or `x as Type`.
        let matches_cast_or_as = match unwrap_parens_elem(&fs_ch[3]).as_node() {
            Some(cast) if cast.kind() == SyntaxKind::CastExpression => {
                let kch = cast.children();
                kch.len() == 4
                    && element_trimmed_range(&kch[1])
                        .and_then(|r| source.get(r.start..r.end))
                        .is_some_and(|t| normalize_ws(t) == normalize_ws(type_text))
                    && element_trimmed_range(unwrap_parens_elem(&kch[3]))
                        .and_then(|r| source.get(r.start..r.end))
                        .is_some_and(|t| normalize_ws(t) == normalize_ws(target_text))
            }
            Some(bin) if bin.kind() == SyntaxKind::BinaryExpression => {
                let bch = bin.children();
                bch.len() == 3
                    && bch[1].as_token().is_some_and(|t| t.is_keyword("as"))
                    && element_trimmed_range(unwrap_parens_elem(&bch[0]))
                        .and_then(|r| source.get(r.start..r.end))
                        .is_some_and(|t| normalize_ws(t) == normalize_ws(target_text))
                    && element_trimmed_range(&bch[2])
                        .and_then(|r| source.get(r.start..r.end))
                        .is_some_and(|t| normalize_ws(t) == normalize_ws(type_text))
            }
            _ => false,
        };
        if !matches_cast_or_as {
            continue;
        }

        let norm_decl_ty = normalize_ws(decl_ty_text);
        let norm_type = normalize_ws(type_text);
        if norm_decl_ty != "var"
            && norm_decl_ty != norm_type
            && norm_decl_ty != format!("{norm_type}?")
        {
            continue;
        }

        // Guard against shadowing `f` in an attached `else` branch.
        if let Some(else_id) = cst
            .direct_child_nodes_iter(node_id)
            .find(|&cid| cst.nodes[cid].kind == SyntaxKind::ElseClause)
        {
            let e_info = &cst.nodes[else_id];
            if tokens_reference_ident(&cst, e_info.first_tok, e_info.last_tok, &var_tok.text) {
                continue;
            }
        }

        let Some(fs_first) = fs_node.first_token() else {
            continue;
        };
        let del_start = statement_delete_start(source, fs_first.range.start);
        let del_end = semi_tok.full_range().end;

        edits.push(TextEdit {
            range: TextRange::new(type_range.end, type_range.end),
            replacement: format!(" {}", var_tok.text),
        });
        edits.push(TextEdit {
            range: TextRange::new(del_start, del_end),
            replacement: String::new(),
        });
    }

    apply_edits(source, edits)
}

fn is_type_pattern_candidate(elem: &SyntaxElement) -> bool {
    match elem {
        SyntaxElement::Token(t) => {
            t.kind == SyntaxKind::Identifier
                || (t.kind == SyntaxKind::Keyword && is_builtin_type_keyword(&t.text))
        }
        SyntaxElement::Node(n) => matches!(
            n.kind(),
            SyntaxKind::QualifiedName
                | SyntaxKind::GenericName
                | SyntaxKind::ArrayType
                | SyntaxKind::TupleType
        ),
    }
}

// =============================================================================
// 18. `csharp_style_pattern_matching_over_as_with_null_check` (IDE0019)
// =============================================================================

fn apply_pattern_matching_as_null(source: &str, options: &FormatOptions) -> String {
    if options.pattern_matching_over_as_with_null_check != Some(true)
        || options.is_rule_disabled(
            "IDE0019",
            Some("csharp_style_pattern_matching_over_as_with_null_check"),
        )
    {
        return source.to_string();
    }

    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        let kind = cst.nodes[node_id].kind;
        if !matches!(kind, SyntaxKind::Block | SyntaxKind::SwitchSection) {
            continue;
        }
        let stmts: Vec<usize> = cst
            .direct_child_nodes_iter(node_id)
            .filter(|&cid| cst.nodes[cid].kind.is_statement())
            .collect();

        let mut i = 0;
        while i + 1 < stmts.len() {
            if let Some((del_edit, cond_edit)) =
                try_pattern_match_as_null(source, &cst, &stmts, i, errors)
            {
                edits.push(del_edit);
                edits.push(cond_edit);
                i += 2;
            } else {
                i += 1;
            }
        }
    }

    apply_edits(source, edits)
}

fn try_pattern_match_as_null(
    source: &str,
    cst: &CstIndex<'_>,
    stmts: &[usize],
    i: usize,
    errors: &[SyntaxError],
) -> Option<(TextEdit, TextEdit)> {
    let decl_id = stmts[i];
    let if_id = stmts[i + 1];
    let decl_info = &cst.nodes[decl_id];
    let if_info = &cst.nodes[if_id];

    if decl_info.kind != SyntaxKind::LocalDeclarationStatement
        || if_info.kind != SyntaxKind::IfStatement
        || decl_info.in_error
        || decl_info.has_error_descendant
        || if_info.in_error
        || if_info.has_error_descendant
        || decl_info.in_preprocessor_token_tree
        || if_info.in_preprocessor_token_tree
    {
        return None;
    }
    let decl_node = decl_info.node;
    let if_node = if_info.node;
    if overlaps_any_error(decl_node.trimmed_range(), errors)
        || overlaps_any_error(if_node.trimmed_range(), errors)
        || has_comments_or_directives_on_stmt(cst, decl_info.first_tok, decl_info.last_tok)
    {
        return None;
    }

    let d_ch = decl_node.children();
    if d_ch.len() != 5 {
        return None;
    }
    let decl_ty_range = element_trimmed_range(&d_ch[0])?;
    let decl_ty_text = source.get(decl_ty_range.start..decl_ty_range.end)?;
    let var_tok = d_ch[1].as_token()?;
    let eq_tok = d_ch[2].as_token()?;
    let as_node = unwrap_parens_elem(&d_ch[3]).as_node()?;
    let semi_tok = d_ch[4].as_token()?;
    if !is_ident_like(var_tok)
        || eq_tok.text != "="
        || semi_tok.kind != SyntaxKind::Semicolon
        || as_node.kind() != SyntaxKind::BinaryExpression
    {
        return None;
    }
    let a_ch = as_node.children();
    if a_ch.len() != 3 || !a_ch[1].as_token().is_some_and(|t| t.is_keyword("as")) {
        return None;
    }
    let src_expr_range = element_trimmed_range(&a_ch[0])?;
    let as_type_range = element_trimmed_range(&a_ch[2])?;
    let src_expr_text = source.get(src_expr_range.start..src_expr_range.end)?.trim();
    let as_type_text = source.get(as_type_range.start..as_type_range.end)?.trim();
    if src_expr_text.is_empty() || as_type_text.is_empty() {
        return None;
    }
    let norm_decl = normalize_ws(decl_ty_text);
    let norm_as = normalize_ws(as_type_text);
    if norm_decl != "var" && norm_decl != norm_as && norm_decl != format!("{norm_as}?") {
        return None;
    }

    let var_name = var_tok.text.as_str();

    // `if` condition must be `f != null`, `null != f`, or `f is not null`.
    let cond_node = extract_if_condition(if_node)?;
    let (checked_target, is_not_null) =
        extract_null_check_simple_target(source, &SyntaxElement::Node(cond_node.clone()))?;
    if !is_not_null || checked_target != var_name {
        return None;
    }

    // Safety guard: `f` must NOT be referenced in any `else` clause of this `if`,
    // nor in any following statement in the same block!
    if let Some(else_id) = cst
        .direct_child_nodes_iter(if_id)
        .find(|&cid| cst.nodes[cid].kind == SyntaxKind::ElseClause)
    {
        let e_info = &cst.nodes[else_id];
        if tokens_reference_ident(cst, e_info.first_tok, e_info.last_tok, var_name) {
            return None;
        }
    }
    for &later_id in &stmts[i + 2..] {
        let l_info = &cst.nodes[later_id];
        if tokens_reference_ident(cst, l_info.first_tok, l_info.last_tok, var_name) {
            return None;
        }
    }

    let needs_parens = a_ch[0].as_node().is_some_and(|n| {
        matches!(
            n.kind(),
            SyntaxKind::BinaryExpression
                | SyntaxKind::ConditionalExpression
                | SyntaxKind::AssignmentExpression
                | SyntaxKind::LambdaExpression
        )
    });
    let lhs_fmt = if needs_parens {
        format!("({src_expr_text})")
    } else {
        src_expr_text.to_string()
    };

    let decl_first = decl_node.first_token()?;
    let del_start = statement_delete_start(source, decl_first.range.start);
    let del_end = semi_tok.full_range().end;

    Some((
        TextEdit {
            range: TextRange::new(del_start, del_end),
            replacement: String::new(),
        },
        TextEdit {
            range: cond_node.trimmed_range(),
            replacement: format!("{lhs_fmt} is {as_type_text} {var_name}"),
        },
    ))
}

// =============================================================================
// 19. `csharp_style_prefer_index_operator` (IDE0056)
// =============================================================================

fn apply_prefer_index_operator(source: &str, options: &FormatOptions) -> String {
    if options.prefer_index_operator != Some(true)
        || options.is_rule_disabled("IDE0056", Some("csharp_style_prefer_index_operator"))
    {
        return source.to_string();
    }

    let mut current = source.to_string();
    for _ in 0..8 {
        let next = apply_prefer_index_operator_once(&current, options);
        if next == current {
            break;
        }
        current = next;
    }
    current
}

fn apply_prefer_index_operator_once(source: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        let info = &cst.nodes[node_id];
        if info.kind != SyntaxKind::ElementAccessExpression
            || info.in_error
            || info.has_error_descendant
            || info.in_preprocessor_token_tree
        {
            continue;
        }
        let node = info.node;
        if overlaps_any_error(node.trimmed_range(), errors)
            || has_comments_or_directives_inside_tokens(&cst, info.first_tok, info.last_tok)
        {
            continue;
        }
        let ch = node.children();
        if ch.len() != 2 || !is_simple_target_expr(&ch[0]) {
            continue;
        }
        let Some(recv_range) = element_trimmed_range(&ch[0]) else {
            continue;
        };
        let Some(recv_text) = source.get(recv_range.start..recv_range.end) else {
            continue;
        };
        let Some(bracket_list) = ch[1].as_node() else {
            continue;
        };
        if bracket_list.kind() != SyntaxKind::BracketedArgumentList {
            continue;
        }
        let args: Vec<&SyntaxNode> = bracket_list
            .child_nodes()
            .filter(|c| c.kind() == SyntaxKind::Argument)
            .collect();
        if args.len() != 1 {
            continue;
        }
        let arg = args[0];
        if arg.child_tokens().any(|t| t.kind == SyntaxKind::Colon) {
            continue;
        }
        let Some(bin) = arg
            .children()
            .first()
            .and_then(|e| unwrap_parens_elem(e).as_node())
        else {
            continue;
        };
        if bin.kind() != SyntaxKind::BinaryExpression {
            continue;
        }
        let b_ch = bin.children();
        if b_ch.len() != 3 || b_ch[1].as_token().is_none_or(|t| t.text != "-") {
            continue;
        }
        let Some(lhs) = b_ch[0].as_node() else {
            continue;
        };
        if lhs.kind() != SyntaxKind::MemberAccessExpression {
            continue;
        }
        let l_ch = lhs.children();
        if l_ch.len() != 3
            || !l_ch[1].as_token().is_some_and(|t| t.kind == SyntaxKind::Dot)
            || !l_ch[2]
                .as_token()
                .is_some_and(|t| matches!(t.text.as_str(), "Length" | "Count"))
        {
            continue;
        }
        let Some(lhs_recv_range) = element_trimmed_range(&l_ch[0]) else {
            continue;
        };
        let Some(lhs_recv_text) = source.get(lhs_recv_range.start..lhs_recv_range.end) else {
            continue;
        };
        if normalize_ws(lhs_recv_text) != normalize_ws(recv_text) {
            continue;
        }

        let rhs_elem = &b_ch[2];
        let Some(rhs_range) = element_trimmed_range(rhs_elem) else {
            continue;
        };
        let Some(rhs_text) = source.get(rhs_range.start..rhs_range.end).map(str::trim) else {
            continue;
        };
        if rhs_text.is_empty() || rhs_text == "0" || rhs_text.starts_with('-') {
            continue;
        }
        let needs_parens = rhs_elem.as_node().is_some_and(|n| {
            matches!(
                n.kind(),
                SyntaxKind::BinaryExpression | SyntaxKind::ConditionalExpression
            )
        });
        let replacement = if needs_parens {
            format!("^({rhs_text})")
        } else {
            format!("^{rhs_text}")
        };

        edits.push(TextEdit {
            range: arg.trimmed_range(),
            replacement,
        });
    }

    apply_edits(source, edits)
}

// =============================================================================
// 20. `csharp_style_prefer_range_operator` (IDE0057)
// =============================================================================

fn apply_prefer_range_operator(source: &str, options: &FormatOptions) -> String {
    if options.prefer_range_operator != Some(true)
        || options.is_rule_disabled("IDE0057", Some("csharp_style_prefer_range_operator"))
    {
        return source.to_string();
    }

    let mut current = source.to_string();
    for _ in 0..8 {
        let next = apply_prefer_range_operator_once(&current, options);
        if next == current {
            break;
        }
        current = next;
    }
    current
}

fn apply_prefer_range_operator_once(source: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        let info = &cst.nodes[node_id];
        if info.kind != SyntaxKind::InvocationExpression
            || info.in_error
            || info.has_error_descendant
            || info.in_preprocessor_token_tree
        {
            continue;
        }
        let node = info.node;
        if overlaps_any_error(node.trimmed_range(), errors)
            || has_comments_or_directives_inside_tokens(&cst, info.first_tok, info.last_tok)
        {
            continue;
        }
        let ch = node.children();
        if ch.len() != 2 {
            continue;
        }
        let Some(callee) = ch[0].as_node() else {
            continue;
        };
        if callee.kind() != SyntaxKind::MemberAccessExpression {
            continue;
        }
        let c_ch = callee.children();
        if c_ch.len() != 3 {
            continue;
        }
        let Some(dot_tok) = c_ch[1].as_token() else {
            continue;
        };
        if dot_tok.kind != SyntaxKind::Dot
            || c_ch[2].as_token().is_none_or(|t| t.text != "Substring")
        {
            continue;
        }
        // Receiver must be primary-precedence and not `base`.
        let receiver_ok = match &c_ch[0] {
            SyntaxElement::Token(t) => {
                !t.is_keyword("base")
                    && (is_ident_like(t) || t.kind == SyntaxKind::StringLiteral || t.is_keyword("this"))
            }
            SyntaxElement::Node(n) => matches!(
                n.kind(),
                SyntaxKind::MemberAccessExpression
                    | SyntaxKind::InvocationExpression
                    | SyntaxKind::ElementAccessExpression
                    | SyntaxKind::ParenthesizedExpression
            ),
        };
        if !receiver_ok {
            continue;
        }

        let Some(arg_list) = ch[1].as_node() else {
            continue;
        };
        if arg_list.kind() != SyntaxKind::ArgumentList {
            continue;
        }
        let args: Vec<&SyntaxNode> = arg_list
            .child_nodes()
            .filter(|c| c.kind() == SyntaxKind::Argument)
            .collect();
        if args.is_empty() || args.len() > 2 {
            continue;
        }
        if args.iter().any(|a| {
            a.child_tokens().any(|t| {
                t.kind == SyntaxKind::Colon
                    || (t.kind.is_keyword() && matches!(t.text.as_str(), "ref" | "out" | "in"))
            })
        }) {
            continue;
        }

        let replace_range = TextRange::new(dot_tok.range.start, arg_list.trimmed_range().end);

        if args.len() == 1 {
            let r0 = args[0].trimmed_range();
            let Some(start_text) = source.get(r0.start..r0.end).map(str::trim) else {
                continue;
            };
            if start_text.is_empty() {
                continue;
            }
            edits.push(TextEdit {
                range: replace_range,
                replacement: format!("[{start_text}..]"),
            });
        } else {
            let r0 = args[0].trimmed_range();
            let r1 = args[1].trimmed_range();
            let Some(start_text) = source.get(r0.start..r0.end).map(str::trim) else {
                continue;
            };
            let Some(len_text) = source.get(r1.start..r1.end).map(str::trim) else {
                continue;
            };
            if start_text == "0" && !len_text.is_empty() {
                edits.push(TextEdit {
                    range: replace_range,
                    replacement: format!("[..{len_text}]"),
                });
            }
        }
    }

    apply_edits(source, edits)
}

// =============================================================================
// 21. `dotnet_style_qualification_for_*` (IDE0003)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemberKindHint {
    Field,
    Property,
    Method,
    Event,
    UnknownFieldOrProperty,
}

fn apply_remove_this_qualification(source: &str, options: &FormatOptions) -> String {
    let rem_field = options.qualification_for_field == Some(false)
        && !options.is_rule_disabled("IDE0003", Some("dotnet_style_qualification_for_field"));
    let rem_prop = options.qualification_for_property == Some(false)
        && !options.is_rule_disabled("IDE0003", Some("dotnet_style_qualification_for_property"));
    let rem_method = options.qualification_for_method == Some(false)
        && !options.is_rule_disabled("IDE0003", Some("dotnet_style_qualification_for_method"));
    let rem_event = options.qualification_for_event == Some(false)
        && !options.is_rule_disabled("IDE0003", Some("dotnet_style_qualification_for_event"));

    if !rem_field && !rem_prop && !rem_method && !rem_event {
        return source.to_string();
    }

    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();

    for node_id in 0..cst.nodes.len() {
        let info = &cst.nodes[node_id];
        if info.kind != SyntaxKind::MemberAccessExpression
            || info.in_error
            || info.has_error_descendant
            || info.in_preprocessor_token_tree
        {
            continue;
        }
        let node = info.node;
        if overlaps_any_error(node.trimmed_range(), errors) {
            continue;
        }
        let ch = node.children();
        if ch.len() != 3 {
            continue;
        }
        let Some(this_tok) = ch[0].as_token() else {
            continue;
        };
        let Some(dot_tok) = ch[1].as_token() else {
            continue;
        };
        if !this_tok.is_keyword("this") || dot_tok.kind != SyntaxKind::Dot {
            continue;
        }
        let (member_name, member_start) = match &ch[2] {
            SyntaxElement::Token(t) if is_ident_like(t) => (t.text.as_str(), t.range.start),
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::GenericName => {
                let Some(ft) = n.first_token() else {
                    continue;
                };
                if !is_ident_like(ft) {
                    continue;
                }
                (ft.text.as_str(), ft.range.start)
            }
            _ => continue,
        };

        // Ensure no comments/directives between `this` and the member name.
        if info.first_tok + 2 < info.last_tok
            && (cst.has_comment_or_directive_between(info.first_tok, info.first_tok + 1)
                || cst.has_comment_or_directive_between(info.first_tok + 1, info.first_tok + 2))
        {
            continue;
        }

        let member_kind = classify_this_member(&cst, node_id, member_name);
        let allowed = match member_kind {
            MemberKindHint::Field => rem_field,
            MemberKindHint::Property => rem_prop,
            MemberKindHint::Method => rem_method,
            MemberKindHint::Event => rem_event,
            MemberKindHint::UnknownFieldOrProperty => {
                (rem_field && (rem_prop || member_name.starts_with('_')))
                    || (member_name
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_uppercase())
                        && rem_prop)
            }
        };
        if !allowed {
            continue;
        }

        if is_shadowed_in_enclosing_scope(&cst, node_id, member_name) {
            continue;
        }

        edits.push(TextEdit {
            range: TextRange::new(this_tok.range.start, member_start),
            replacement: String::new(),
        });
    }

    apply_edits(source, edits)
}

fn classify_this_member(cst: &CstIndex<'_>, ma_id: usize, member_name: &str) -> MemberKindHint {
    // 1. Check enclosing type's direct member declarations for an exact match.
    let mut curr = cst.nodes[ma_id].parent;
    while let Some(id) = curr {
        let k = cst.nodes[id].kind;
        if matches!(
            k,
            SyntaxKind::ClassDeclaration
                | SyntaxKind::StructDeclaration
                | SyntaxKind::RecordDeclaration
        ) {
            for child_id in cst.direct_child_nodes_iter(id) {
                let ck = cst.nodes[child_id].kind;
                let cnode = cst.nodes[child_id].node;
                match ck {
                    SyntaxKind::FieldDeclaration
                        if field_or_event_declares_name(cnode, member_name) =>
                    {
                        return MemberKindHint::Field;
                    }
                    SyntaxKind::PropertyDeclaration
                        if property_declares_name(cnode, member_name) =>
                    {
                        return MemberKindHint::Property;
                    }
                    SyntaxKind::MethodDeclaration if method_declares_name(cnode, member_name) => {
                        return MemberKindHint::Method;
                    }
                    SyntaxKind::EventDeclaration
                        if field_or_event_declares_name(cnode, member_name)
                            || property_declares_name(cnode, member_name) =>
                    {
                        return MemberKindHint::Event;
                    }
                    _ => {}
                }
            }
            break;
        }
        curr = cst.nodes[id].parent;
    }

    // 2. Fallback syntactic classification for inherited/partial members.
    if let Some(parent_id) = cst.nodes[ma_id].parent {
        let pk = cst.nodes[parent_id].kind;
        let p_ch = cst.nodes[parent_id].node.children();
        let is_first_child = p_ch
            .first()
            .and_then(|e| e.as_node())
            .is_some_and(|n| n.range() == cst.nodes[ma_id].node.range());
        if pk == SyntaxKind::InvocationExpression && is_first_child {
            return MemberKindHint::Method;
        }
        if pk == SyntaxKind::AssignmentExpression
            && is_first_child
            && p_ch
                .get(1)
                .and_then(|e| e.as_token())
                .is_some_and(|t| matches!(t.text.as_str(), "+=" | "-="))
        {
            return MemberKindHint::Event;
        }
    }

    MemberKindHint::UnknownFieldOrProperty
}

fn field_or_event_declares_name(node: &SyntaxNode, name: &str) -> bool {
    let ch = node.children();
    let mut after_type = false;
    let mut expect_name = false;
    for child in ch {
        match child {
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::AttributeList => continue,
            SyntaxElement::Token(t)
                if !after_type && t.kind.is_keyword() && is_any_modifier_or_event(&t.text) =>
            {
                continue;
            }
            _ if !after_type => {
                after_type = true;
                expect_name = true;
            }
            SyntaxElement::Token(t) if expect_name && is_ident_like(t) => {
                if t.text == name {
                    return true;
                }
                expect_name = false;
            }
            SyntaxElement::Token(t) if t.kind == SyntaxKind::Comma => {
                expect_name = true;
            }
            _ => {}
        }
    }
    false
}

fn property_declares_name(node: &SyntaxNode, name: &str) -> bool {
    let mut after_type = false;
    for child in node.children() {
        match child {
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::AttributeList => continue,
            SyntaxElement::Token(t)
                if !after_type && t.kind.is_keyword() && is_any_modifier_or_event(&t.text) =>
            {
                continue;
            }
            _ if !after_type => {
                after_type = true;
            }
            SyntaxElement::Token(t) if is_ident_like(t) => return t.text == name,
            _ => return false,
        }
    }
    false
}

fn method_declares_name(node: &SyntaxNode, name: &str) -> bool {
    let mut after_type = false;
    for child in node.children() {
        match child {
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::AttributeList => continue,
            SyntaxElement::Token(t)
                if !after_type && t.kind.is_keyword() && is_any_modifier_or_event(&t.text) =>
            {
                continue;
            }
            _ if !after_type => {
                after_type = true;
            }
            SyntaxElement::Token(t) if is_ident_like(t) => return t.text == name,
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::GenericName => {
                return n.first_token().is_some_and(|t| t.text == name);
            }
            _ => return false,
        }
    }
    false
}

fn is_shadowed_in_enclosing_scope(cst: &CstIndex<'_>, ma_id: usize, name: &str) -> bool {
    let mut curr = cst.nodes[ma_id].parent;
    let mut enclosing_member_id: Option<usize> = None;

    while let Some(id) = curr {
        let k = cst.nodes[id].kind;
        match k {
            SyntaxKind::LambdaExpression if lambda_declares_param(cst.nodes[id].node, name) => {
                return true;
            }
            SyntaxKind::AccessorDeclaration
                if name == "value"
                    && cst.nodes[id].node.child_tokens().any(|t| {
                        t.kind.is_keyword()
                            && matches!(t.text.as_str(), "set" | "init" | "add" | "remove")
                    }) =>
            {
                return true;
            }
            SyntaxKind::MethodDeclaration
            | SyntaxKind::ConstructorDeclaration
            | SyntaxKind::OperatorDeclaration
            | SyntaxKind::IndexerDeclaration
            | SyntaxKind::LocalFunctionStatement
            | SyntaxKind::PropertyDeclaration
            | SyntaxKind::EventDeclaration => {
                if member_declares_param(cst.nodes[id].node, name) {
                    return true;
                }
                if enclosing_member_id.is_none() {
                    enclosing_member_id = Some(id);
                }
            }
            SyntaxKind::ClassDeclaration
            | SyntaxKind::StructDeclaration
            | SyntaxKind::RecordDeclaration => {
                // Primary constructor parameters are in scope throughout the type body!
                if member_declares_param(cst.nodes[id].node, name) {
                    return true;
                }
                break;
            }
            _ => {}
        }
        curr = cst.nodes[id].parent;
    }

    // Without a semantic model we cannot tell whether a bare `name` inside the enclosing
    // member binds to the field or to a local declared by any of the many C# constructs
    // that introduce locals (`case int name:`, recursive patterns, deconstruction, query
    // range variables, `using var`, `for` loops, ...). Any unqualified occurrence of the
    // identifier therefore blocks the rewrite.
    if let Some(member_id) = enclosing_member_id
        && member_has_unqualified_identifier(cst, member_id, name)
    {
        return true;
    }

    // Check all local declarations, foreach vars, catch vars, inline `out Type name`, and pattern vars
    // inside the enclosing member body.
    if let Some(member_id) = enclosing_member_id {
        let end_tok = cst.nodes[member_id].last_tok;
        for node_info in &cst.nodes[member_id + 1..] {
            if node_info.first_tok >= end_tok {
                break;
            }
            let node = node_info.node;
            match node_info.kind {
                SyntaxKind::LocalDeclarationStatement
                    if field_or_event_declares_name(node, name) =>
                {
                    return true;
                }
                SyntaxKind::ForEachStatement => {
                    let ch = node.children();
                    if let Some(in_pos) = ch
                        .iter()
                        .position(|c| c.as_token().is_some_and(|t| t.is_keyword("in")))
                        && in_pos >= 1
                        && ch[in_pos - 1]
                            .as_token()
                            .is_some_and(|t| is_ident_like(t) && t.text == name)
                    {
                        return true;
                    }
                }
                SyntaxKind::CatchClause => {
                    if let Some(close_p) = node
                        .children()
                        .iter()
                        .position(|c| c.as_token().is_some_and(|t| t.kind == SyntaxKind::CloseParen))
                        && close_p >= 2
                        && node.children()[close_p - 1]
                            .as_token()
                            .is_some_and(|t| is_ident_like(t) && t.text == name)
                    {
                        return true;
                    }
                }
                SyntaxKind::Argument => {
                    // Inline `out Type name` declaration
                    let ch = node.children();
                    if ch.len() >= 3
                        && ch.iter().any(|c| c.as_token().is_some_and(|t| t.is_keyword("out")))
                        && ch
                            .last()
                            .and_then(|c| c.as_token())
                            .is_some_and(|t| is_ident_like(t) && t.text == name)
                    {
                        return true;
                    }
                }
                SyntaxKind::BinaryExpression => {
                    // Pattern variable declaration: `x is Type name`
                    let ch = node.children();
                    if ch.len() >= 4
                        && ch[1].as_token().is_some_and(|t| t.is_keyword("is"))
                        && ch
                            .last()
                            .and_then(|c| c.as_token())
                            .is_some_and(|t| is_ident_like(t) && t.text == name)
                    {
                        return true;
                    }
                }
                _ => {}
            }
        }
    }

    false
}

/// Returns `true` when `name` appears inside the member as an identifier that is not the
/// right-hand side of a member access (`x.name`, `x?.name`, `x->name`, `x::name`).
fn member_has_unqualified_identifier(cst: &CstIndex<'_>, member_id: usize, name: &str) -> bool {
    let node = &cst.nodes[member_id];
    let mut prev: Option<&SyntaxToken> = None;
    for info in &cst.tokens[node.first_tok..node.last_tok] {
        let tok = info.token;
        if is_ident_like(tok)
            && tok.text.trim_start_matches('@') == name
            && !prev.is_some_and(|p| {
                p.kind == SyntaxKind::Dot
                    || (p.kind == SyntaxKind::Operator && matches!(p.text.as_str(), "?." | "->" | "::"))
            })
        {
            return true;
        }
        prev = Some(tok);
    }
    false
}

fn member_declares_param(node: &SyntaxNode, name: &str) -> bool {
    for child in node.child_nodes() {
        if matches!(
            child.kind(),
            SyntaxKind::ParameterList | SyntaxKind::BracketedParameterList
        ) {
            for param in child.child_nodes() {
                if param.kind() == SyntaxKind::Parameter && parameter_declares_name(param, name) {
                    return true;
                }
            }
        }
    }
    false
}

fn lambda_declares_param(lambda: &SyntaxNode, name: &str) -> bool {
    if member_declares_param(lambda, name) {
        return true;
    }
    // Single unparenthesized parameter: `x => ...` or `async x => ...`
    for child in lambda.children() {
        if let Some(tok) = child.as_token() {
            if tok.text == "=>" {
                break;
            }
            if is_ident_like(tok)
                && !tok.is_keyword("async")
                && !tok.is_keyword("static")
                && tok.text == name
            {
                return true;
            }
        }
    }
    false
}

fn parameter_declares_name(param: &SyntaxNode, name: &str) -> bool {
    let ch = param.children();
    // In `Parameter`, the parameter name is the identifier immediately before `=` (default value) or the last token.
    let end = ch
        .iter()
        .position(|c| c.as_token().is_some_and(|t| t.text == "="))
        .unwrap_or(ch.len());
    end >= 1
        && ch[end - 1]
            .as_token()
            .is_some_and(|t| is_ident_like(t) && t.text == name)
}

// =============================================================================
// Shared helpers for modern style rules
// =============================================================================

fn unwrap_parens_elem(mut elem: &SyntaxElement) -> &SyntaxElement {
    while let SyntaxElement::Node(n) = elem {
        if n.kind() == SyntaxKind::ParenthesizedExpression && n.children().len() == 3 {
            elem = &n.children()[1];
        } else {
            break;
        }
    }
    elem
}

fn unwrap_parens_node(mut node: &SyntaxNode) -> &SyntaxNode {
    while node.kind() == SyntaxKind::ParenthesizedExpression && node.children().len() == 3 {
        if let SyntaxElement::Node(inner) = &node.children()[1] {
            node = inner;
        } else {
            break;
        }
    }
    node
}

fn normalize_ws(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn statement_delete_start(source: &str, tok_start: usize) -> usize {
    let ls = line_start_of(source, tok_start);
    if source[ls..tok_start].chars().all(|c| c == ' ' || c == '\t') {
        ls
    } else {
        tok_start
    }
}

fn has_comments_or_directives_on_stmt(
    cst: &CstIndex<'_>,
    first_tok: usize,
    last_tok: usize,
) -> bool {
    if first_tok >= last_tok || last_tok > cst.tokens.len() {
        return false;
    }
    let ft = cst.tokens[first_tok].token;
    if ft.leading_trivia.iter().any(|t| {
        matches!(
            t.kind,
            SyntaxKind::SingleLineComment
                | SyntaxKind::MultiLineComment
                | SyntaxKind::XmlDocComment
                | SyntaxKind::PreprocessorDirective
        )
    }) {
        return true;
    }
    let lt = cst.tokens[last_tok - 1].token;
    if has_inline_comment(lt)
        || lt
            .trailing_trivia
            .iter()
            .any(|t| t.kind == SyntaxKind::PreprocessorDirective)
    {
        return true;
    }
    has_comments_or_directives_inside_tokens(cst, first_tok, last_tok)
}

fn range_references_ident(
    cst: &CstIndex<'_>,
    stmt_first: usize,
    stmt_last: usize,
    range: TextRange,
    ident: &str,
) -> bool {
    for ti in stmt_first..stmt_last.min(cst.tokens.len()) {
        let tok = cst.tokens[ti].token;
        if tok.range.start < range.start || tok.range.end > range.end {
            continue;
        }
        if is_ident_like(tok) && tok.text == ident {
            let preceded_by_dot = ti > stmt_first
                && cst.tokens[ti - 1].token.range.start >= range.start
                && matches!(
                    cst.tokens[ti - 1].token.text.as_str(),
                    "." | "?." | "->" | "::"
                );
            if !preceded_by_dot {
                return true;
            }
        }
    }
    false
}

fn tokens_reference_ident(
    cst: &CstIndex<'_>,
    first_tok: usize,
    last_tok: usize,
    ident: &str,
) -> bool {
    for ti in first_tok..last_tok.min(cst.tokens.len()) {
        let tok = cst.tokens[ti].token;
        if is_ident_like(tok) && tok.text == ident {
            let preceded_by_dot = ti > 0
                && matches!(
                    cst.tokens[ti - 1].token.text.as_str(),
                    "." | "?." | "->" | "::"
                );
            if !preceded_by_dot {
                return true;
            }
        }
    }
    false
}


// =============================================================================
// 22. `dotnet_style_prefer_compound_assignment` (IDE0054 / IDE0074)
// =============================================================================

/// `x = x op y` -> `x op= y` and `x = x ± 1` -> `x++` / `x--` / `++x` / `--x`, as
/// Roslyn's `AbstractUseCompoundAssignmentDiagnosticAnalyzer` reports them and
/// `AbstractUseCompoundAssignmentCodeFixProvider` rewrites them.
///
/// The result is final text: the fix builds the new assignment from the old tokens
/// (`compoundOperator.WithTriviaFrom(equalsToken)`, the right operand with its leading
/// whitespace and line breaks skipped), so the code-fix cleanup has nothing to format but
/// the gap next to a new `++` / `--`, which is written here.
fn apply_prefer_compound_assignment(source: &str, options: &FormatOptions) -> String {
    if options.prefer_compound_assignment != Some(true) {
        return source.to_string();
    }
    let allow_binary = !options.is_rule_disabled(
        "IDE0054",
        Some("dotnet_style_prefer_compound_assignment"),
    );
    // `x = x ?? y` is reported by the same analyzer (IDE0054, not IDE0074, which is
    // `x ?? (x = y)`), and only from C# 8 (`AbstractUseCompoundAssignmentDiagnosticAnalyzer`
    // `IsSupported`).
    let allow_coalesce = allow_binary && options.language_at_least(80);
    if !allow_binary {
        return source.to_string();
    }

    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);
    let events = file_event_names(&cst);
    let unit_constants = file_unit_constants(&cst);

    let mut edits = Vec::new();

    for (node_id, node_info) in cst.nodes.iter().enumerate() {
        if node_info.kind != SyntaxKind::AssignmentExpression
            || node_info.in_error
            || node_info.has_error_descendant
            || node_info.in_preprocessor_token_tree
        {
            continue;
        }
        if overlaps_any_error(node_info.node.trimmed_range(), errors) {
            continue;
        }
        // `new Point { X = X + 1 }`, `p with { X = X + 1 }`: the left side names a member of
        // the created object (`IsMemberInitializerNamedAssignmentIdentifier`).
        if matches!(
            cst.parent_kind(node_id),
            Some(SyntaxKind::InitializerExpression | SyntaxKind::AnonymousObjectCreationExpression)
        ) {
            continue;
        }

        let ch = node_info.node.children();
        if ch.len() != 3 {
            continue;
        }
        let Some(assign_op) = ch[1].as_token() else {
            continue;
        };
        if assign_op.text != "=" {
            continue;
        }

        // `IsSideEffectFree`: `a.b.c` of locals, parameters, fields, `this` / `base`. A
        // field-like event binds to the event, which is not side-effect free.
        let lhs = &ch[0];
        if !is_side_effect_free_target(lhs) {
            continue;
        }
        if lhs_names_event(lhs, &events) {
            continue;
        }

        // The right side, inside any parentheses (`WalkDownParentheses`).
        let rhs = unwrap_parens_elem(&ch[2]);
        let Some(rhs_node) = rhs.as_node() else {
            continue;
        };
        if rhs_node.kind() != SyntaxKind::BinaryExpression {
            continue;
        }
        let bin_ch = rhs_node.children();
        if bin_ch.len() != 3 {
            continue;
        }
        let Some(bin_op) = bin_ch[1].as_token() else {
            continue;
        };
        // `Utilities.Kinds`: no `>>>`.
        let is_supported = match bin_op.text.as_str() {
            "??" => allow_coalesce && bin_ch[2].as_node().is_none_or(|n| n.kind() != SyntaxKind::ThrowExpression),
            "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^" | "<<" | ">>" => true,
            _ => false,
        };
        if !is_supported {
            continue;
        }

        // `AreEquivalent(assignmentLeft, binaryLeft)`: the same tokens, trivia aside.
        if !same_tokens(lhs, &bin_ch[0]) {
            continue;
        }

        // The fix drops the trivia of the tokens it removes; never drop a directive.
        if crate::compound_coalesce::has_directive_inside(&cst, node_info.first_tok, node_info.last_tok) {
            continue;
        }
        // What the file declares: an event, a method, a property under the top level, or a
        // `dynamic` qualifier (whose members do not bind) is not side effect free.
        if crate::compound_coalesce::is_known_side_effecting_target(&cst, lhs, node_id) {
            continue;
        }

        let (Some(lhs_range), Some(rhs_outer_range)) = (element_trimmed_range(lhs), element_trimmed_range(&ch[2]))
        else {
            continue;
        };
        let Some(lhs_text) = source.get(lhs_range.start..lhs_range.end) else {
            continue;
        };

        // `x = x + 1` is `x++` (`x = x - 1`, `x = x + -1`: `x--`) when the right operand's
        // constant value is 1 or -1 (`TryGetIncrementOrDecrement`) and the operator is
        // built-in. Constants: literals (int, long, double, decimal, `(1)`, `0x1`, `1.0`;
        // checked for strings and enums too) and the numeric `const`s of the file in scope.
        // User-defined operators need binding: those stay `+=` / `-=`.
        if matches!(bin_op.text.as_str(), "+" | "-")
            && let Some(sign) = unit_literal_sign(&bin_ch[2]).or_else(|| unit_constants.sign_of(&cst, node_id, &bin_ch[2]))
        {
            let op = if (sign > 0) == (bin_op.text == "+") { "++" } else { "--" };
            // `PreferPostfix`: `x++` as a statement or a `for` incrementor, else `++x` (the
            // value may be read).
            let postfix = match cst.parent_kind(node_id) {
                Some(SyntaxKind::ExpressionStatement) => true,
                Some(SyntaxKind::ForStatement) => is_for_incrementor(&cst, node_id),
                _ => false,
            };
            let replacement = if postfix {
                // `Postfix(left)`: the left side keeps its trailing trivia; the cleanup
                // formats the gap before the new `++`, which keeps comments.
                let trailing = last_token_of(lhs).map(|t| &t.trailing_trivia[..]).unwrap_or(&[]);
                let keep = trailing
                    .iter()
                    .any(|t| matches!(t.kind, SyntaxKind::SingleLineComment | SyntaxKind::MultiLineComment));
                let trailing_text: String =
                    if keep { trailing.iter().map(|t| t.text.as_str()).collect() } else { String::new() };
                format!("{lhs_text}{trailing_text}{op}")
            } else {
                format!("{op}{lhs_text}")
            };
            edits.push(TextEdit {
                range: TextRange::new(lhs_range.start, rhs_outer_range.end),
                replacement,
            });
            continue;
        }

        // `Assignment(kind, left, compoundOperator.WithTriviaFrom(equalsToken), rightExpr)`,
        // where `rightExpr` loses the whitespace and line breaks that start its leading
        // trivia (`PrepareRightExpressionLeadingTrivia`). The binary's left operand, its
        // operator and the parentheses around it go, with their trivia.
        let right = &bin_ch[2];
        let (Some(right_first), Some(right_last)) = (first_token_of(right), last_token_of(right)) else {
            continue;
        };
        let eq_trailing: String = assign_op.trailing_trivia.iter().map(|t| t.text.as_str()).collect();
        let right_leading: String = right_first
            .leading_trivia
            .iter()
            .skip_while(|t| matches!(t.kind, SyntaxKind::Whitespace | SyntaxKind::EndOfLine))
            .map(|t| t.text.as_str())
            .collect();
        edits.push(TextEdit {
            range: TextRange::new(assign_op.range.start, right_first.range.start),
            replacement: format!("{}={eq_trailing}{right_leading}", bin_op.text),
        });
        let right_full_end = right_last.full_range().end;
        let outer_full_end = last_token_of(&ch[2]).map_or(right_full_end, |t| t.full_range().end);
        if outer_full_end > right_full_end {
            edits.push(TextEdit {
                range: TextRange::new(right_full_end, outer_full_end),
                replacement: String::new(),
            });
        }
    }

    apply_edits(source, edits)
}

/// The first token of `element`.
fn first_token_of(element: &SyntaxElement) -> Option<&SyntaxToken> {
    match element {
        SyntaxElement::Token(t) => Some(t),
        SyntaxElement::Node(n) => n.first_token(),
    }
}

/// The last token of `element`.
fn last_token_of(element: &SyntaxElement) -> Option<&SyntaxToken> {
    match element {
        SyntaxElement::Token(t) => Some(t),
        SyntaxElement::Node(n) => n.last_token(),
    }
}

/// The token texts of `element`, without trivia.
fn token_texts(element: &SyntaxElement) -> Vec<&str> {
    match element {
        SyntaxElement::Token(t) => vec![t.text.as_str()],
        SyntaxElement::Node(n) => n.tokens().map(|t| t.text.as_str()).collect(),
    }
}

/// `SyntaxFacts.AreEquivalent`: the same tokens, whatever their trivia.
fn same_tokens(a: &SyntaxElement, b: &SyntaxElement) -> bool {
    token_texts(a) == token_texts(b)
}

/// `UseCompoundAssignmentUtilities.IsSideEffectFree` without binding: `x`, `this.x`,
/// `base.x`, `field`, `a.b.c` (dotted names of identifiers), maybe parenthesized.
fn is_side_effect_free_target(elem: &SyntaxElement) -> bool {
    match elem {
        SyntaxElement::Token(t) => is_ident_like(t),
        SyntaxElement::Node(n) => match n.kind() {
            SyntaxKind::ParenthesizedExpression => {
                let c = n.children();
                c.len() == 3 && is_side_effect_free_target(&c[1])
            }
            SyntaxKind::MemberAccessExpression => {
                let c = n.children();
                c.len() == 3
                    && c[1].as_token().is_some_and(|t| t.kind == SyntaxKind::Dot)
                    && c[2].as_token().is_some_and(is_ident_like)
                    && match &c[0] {
                        SyntaxElement::Token(t) => is_ident_like(t) || t.is_keyword("this") || t.is_keyword("base"),
                        inner @ SyntaxElement::Node(_) => is_side_effect_free_target(inner),
                    }
            }
            _ => false,
        },
    }
}

/// `x` or `this.x` naming a field-like or custom event of the file: Roslyn binds it to the
/// event, which `IsSideEffectFreeSymbol` rejects.
fn lhs_names_event(lhs: &SyntaxElement, events: &HashSet<String>) -> bool {
    let name = match lhs {
        SyntaxElement::Token(t) => Some(t.text.as_str()),
        SyntaxElement::Node(n) if n.kind() == SyntaxKind::MemberAccessExpression => {
            let c = n.children();
            match (c.first().and_then(SyntaxElement::as_token), c.get(2).and_then(SyntaxElement::as_token)) {
                (Some(q), Some(name)) if q.is_keyword("this") => Some(name.text.as_str()),
                _ => None,
            }
        }
        _ => None,
    };
    name.is_some_and(|n| events.contains(n))
}

/// The names the event declarations of the file declare.
fn file_event_names(cst: &CstIndex<'_>) -> HashSet<String> {
    let mut names = HashSet::new();
    for info in &cst.nodes {
        if info.kind != SyntaxKind::EventDeclaration {
            continue;
        }
        // `event T a, b;` / `event T E { add; remove; }`: the identifiers after the type,
        // before `=`, `{` or `;`, each followed by `,`, `;`, `=` or `{`.
        let ch = info.node.children();
        for (i, c) in ch.iter().enumerate() {
            let Some(t) = c.as_token() else { continue };
            if t.kind != SyntaxKind::Identifier {
                continue;
            }
            let next = ch.get(i + 1);
            let ends = match next {
                Some(SyntaxElement::Token(n)) => matches!(n.text.as_str(), "," | ";" | "=" | "{"),
                Some(SyntaxElement::Node(n)) => n.kind() == SyntaxKind::AccessorList,
                None => false,
            };
            if ends {
                names.insert(t.text.clone());
            }
        }
    }
    names
}

/// The assignment `node_id` is one of the incrementors of its `for` statement (after the
/// second `;`).
fn is_for_incrementor(cst: &CstIndex<'_>, node_id: usize) -> bool {
    let Some(parent) = cst.nodes[node_id].parent else {
        return false;
    };
    let start = cst.nodes[node_id].node.trimmed_range().start;
    let semicolons: Vec<usize> = cst
        .direct_child_tokens_of_kind(parent, SyntaxKind::Semicolon)
        .into_iter()
        .map(|i| cst.tokens[i].token.range.start)
        .collect();
    semicolons.len() >= 2 && start > semicolons[1]
}

/// The numeric `const` fields and locals of a file whose value is the literal 1 or -1.
struct UnitConstants {
    /// (declaring node: a type declaration or a block, name, sign).
    decls: Vec<(usize, String, i8)>,
}

/// `TryGetIncrementOrDecrement`'s constant types.
fn is_unit_constant_type(text: &str) -> bool {
    matches!(
        text,
        "sbyte" | "short" | "int" | "long" | "byte" | "ushort" | "uint" | "ulong" | "float" | "double" | "decimal"
    )
}

fn file_unit_constants(cst: &CstIndex<'_>) -> UnitConstants {
    let mut decls = Vec::new();
    for info in &cst.nodes {
        if !matches!(info.kind, SyntaxKind::FieldDeclaration | SyntaxKind::LocalDeclarationStatement) {
            continue;
        }
        let ch = info.node.children();
        let Some(const_pos) = ch.iter().position(|c| c.as_token().is_some_and(|t| t.is_keyword("const"))) else {
            continue;
        };
        let Some(ty) = ch.get(const_pos + 1).and_then(SyntaxElement::as_token) else {
            continue;
        };
        if !is_unit_constant_type(&ty.text) {
            continue;
        }
        let Some(owner) = info.parent else { continue };
        // `name = value` pairs separated by `,`.
        let mut i = const_pos + 2;
        while i + 2 < ch.len() {
            let (Some(name), Some(eq)) = (ch[i].as_token(), ch[i + 1].as_token()) else {
                break;
            };
            if name.kind != SyntaxKind::Identifier || eq.text != "=" {
                break;
            }
            if let Some(sign) = unit_literal_sign(&ch[i + 2]) {
                decls.push((owner, name.text.clone(), sign));
            }
            i += 4;
        }
    }
    UnitConstants { decls }
}

impl UnitConstants {
    /// The sign of `element`, a name of a unit constant declared in a type or block that
    /// contains the assignment `node_id`, or `Type.Name` for a type of the file.
    fn sign_of(&self, cst: &CstIndex<'_>, node_id: usize, element: &SyntaxElement) -> Option<i8> {
        if self.decls.is_empty() {
            return None;
        }
        match element {
            SyntaxElement::Token(t) if t.kind == SyntaxKind::Identifier => {
                let mut ancestor = cst.nodes[node_id].parent;
                while let Some(a) = ancestor {
                    let mut found = self.decls.iter().filter(|(owner, name, _)| *owner == a && *name == t.text);
                    if let Some((_, _, sign)) = found.next() {
                        return Some(*sign);
                    }
                    ancestor = cst.nodes[a].parent;
                }
                None
            }
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::MemberAccessExpression => {
                let c = n.children();
                let (Some(ty), Some(name)) = (c.first()?.as_token(), c.get(2)?.as_token()) else {
                    return None;
                };
                if c.len() != 3 || ty.kind != SyntaxKind::Identifier {
                    return None;
                }
                let signs: Vec<i8> = self
                    .decls
                    .iter()
                    .filter(|(owner, n, _)| *n == name.text && type_declaration_name(cst.nodes[*owner].node) == Some(ty.text.as_str()))
                    .map(|d| d.2)
                    .collect();
                (signs.len() == 1).then(|| signs[0])
            }
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::ParenthesizedExpression && n.children().len() == 3 => {
                self.sign_of(cst, node_id, &n.children()[1])
            }
            _ => None,
        }
    }
}

/// `Some(1)` / `Some(-1)` when `element` is a numeric literal of value 1, maybe in
/// parentheses or under unary `+` / `-`.
fn unit_literal_sign(element: &csfmt_syntax::SyntaxElement) -> Option<i8> {
    match element {
        csfmt_syntax::SyntaxElement::Token(t) => {
            (t.kind == SyntaxKind::NumericLiteral && numeric_literal_is_one(&t.text)).then_some(1)
        }
        csfmt_syntax::SyntaxElement::Node(n) => {
            let children = n.children();
            match n.kind() {
                SyntaxKind::ParenthesizedExpression if children.len() == 3 => unit_literal_sign(&children[1]),
                SyntaxKind::PrefixUnaryExpression if children.len() == 2 => {
                    let sign = match children[0].as_token().map(|t| t.text.as_str()) {
                        Some("-") => -1,
                        Some("+") => 1,
                        _ => return None,
                    };
                    unit_literal_sign(&children[1]).map(|s| s * sign)
                }
                _ if children.len() == 1 => unit_literal_sign(&children[0]),
                _ => None,
            }
        }
    }
}

/// `1`, `1L`, `1u`, `1.0`, `1e0`, `1f`, `1m`, `0x1`, `0b1`, `1_0`-free spellings of one.
fn numeric_literal_is_one(text: &str) -> bool {
    let lower = text.to_ascii_lowercase().replace('_', "");
    if let Some(digits) = lower.strip_prefix("0x") {
        let digits = digits.trim_end_matches(['u', 'l']);
        return u128::from_str_radix(digits, 16) == Ok(1);
    }
    if let Some(digits) = lower.strip_prefix("0b") {
        let digits = digits.trim_end_matches(['u', 'l']);
        return u128::from_str_radix(digits, 2) == Ok(1);
    }
    let number = lower.trim_end_matches(['u', 'l', 'f', 'd', 'm']);
    number.parse::<f64>() == Ok(1.0)
}

// =============================================================================
// 23. `csharp_style_prefer_switch_expression` (IDE0066)
// =============================================================================

fn apply_prefer_switch_expression(source: &str, options: &FormatOptions) -> String {
    if options.prefer_switch_expression != Some(true)
        || options.is_rule_disabled("IDE0066", Some("csharp_style_prefer_switch_expression"))
    {
        return source.to_string();
    }

    let mut current = source.to_string();
    for _ in 0..3 {
        let next = apply_prefer_switch_expression_once(&current, options);
        if next == current {
            break;
        }
        current = next;
    }
    current
}

fn apply_prefer_switch_expression_once(source: &str, options: &FormatOptions) -> String {
    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);
    let eol = target_eol(source, options);
    let indent_unit = options.indent_unit();

    let mut edits = Vec::new();

    for (node_id, node_info) in cst.nodes.iter().enumerate() {
        if node_info.kind != SyntaxKind::SwitchStatement
            || node_info.in_error
            || node_info.has_error_descendant
            || node_info.in_preprocessor_token_tree
        {
            continue;
        }
        if overlaps_any_error(node_info.node.trimmed_range(), errors) {
            continue;
        }
        if has_comments_or_directives_inside_tokens(&cst, node_info.first_tok, node_info.last_tok) {
            continue;
        }

        if let Some(edit) = try_convert_switch_statement(
            source,
            &cst,
            node_id,
            eol,
            &indent_unit,
        ) {
            edits.push(edit);
        }
    }

    apply_edits(source, edits)
}

fn try_convert_switch_statement(
    source: &str,
    cst: &CstIndex<'_>,
    node_id: usize,
    eol: &str,
    indent_unit: &str,
) -> Option<TextEdit> {
    let node = cst.nodes[node_id].node;
    let (open_paren_idx, close_paren_idx) =
        cst.delim_pair(node_id, SyntaxKind::OpenParen, SyntaxKind::CloseParen)?;
    let (_open_brace_idx, close_brace_idx) = cst.brace_pair(node_id)?;
    let switch_tok = node.first_token()?;
    let open_paren = cst.tokens[open_paren_idx].token;
    let close_paren = cst.tokens[close_paren_idx].token;
    let close_brace = cst.tokens[close_brace_idx].token;

    // Extract governing expression between `(` and `)`.
    let gov_raw = source
        .get(open_paren.range.end..close_paren.range.start)?
        .trim();
    if gov_raw.is_empty() {
        return None;
    }

    let gov_elems: Vec<&SyntaxElement> = node
        .children()
        .iter()
        .filter(|e| {
            element_trimmed_range(e).is_some_and(|r| {
                r.start >= open_paren.range.end && r.end <= close_paren.range.start
            })
        })
        .collect();
    if gov_elems.is_empty() {
        return None;
    }

    let needs_parens = !(gov_elems.len() == 1
        && match gov_elems[0] {
            SyntaxElement::Token(_) => true,
            SyntaxElement::Node(n) => matches!(
                n.kind(),
                SyntaxKind::MemberAccessExpression
                    | SyntaxKind::InvocationExpression
                    | SyntaxKind::ElementAccessExpression
                    | SyntaxKind::ParenthesizedExpression
                    | SyntaxKind::TupleExpression
                    | SyntaxKind::TypeOfExpression
                    | SyntaxKind::NameOfExpression
                    | SyntaxKind::DefaultExpression
            ),
        });
    let gov_expr = if needs_parens {
        format!("({gov_raw})")
    } else {
        gov_raw.to_string()
    };

    // Collect all switch sections; abort if any unexpected node appears inside `{ ... }`.
    let mut sections = Vec::new();
    for child_id in cst.direct_child_nodes_iter(node_id) {
        let cinfo = &cst.nodes[child_id];
        if cinfo.first_tok > close_paren_idx && cinfo.last_tok <= close_brace_idx {
            if cinfo.kind != SyntaxKind::SwitchSection {
                return None;
            }
            sections.push(cinfo.node);
        }
    }
    if sections.is_empty() {
        return None;
    }

    let mut arms: Vec<(String, String)> = Vec::with_capacity(sections.len());
    let mut default_arm: Option<(String, String)> = None;
    let mut has_return = false;

    for section in sections {
        let mut labels = Vec::new();
        let mut stmts = Vec::new();
        for child in section.children() {
            let SyntaxElement::Node(n) = child else {
                return None;
            };
            if n.kind() == SyntaxKind::SwitchLabel {
                if !stmts.is_empty() {
                    return None;
                }
                labels.push(n);
            } else {
                stmts.push(n);
            }
        }
        if labels.is_empty() || stmts.len() != 1 {
            return None;
        }

        let stmt = stmts[0];
        let arm_value = match stmt.kind() {
            SyntaxKind::ReturnStatement => {
                let expr = extract_return_or_throw_expr(source, stmt, "return")?;
                has_return = true;
                expr.to_string()
            }
            SyntaxKind::ThrowStatement => {
                let expr = extract_return_or_throw_expr(source, stmt, "throw")?;
                format!("throw {expr}")
            }
            _ => return None,
        };

        if labels.len() == 1 {
            let label = labels[0];
            let first = label.first_token()?;
            if first.is_keyword("default") {
                if default_arm.is_some() {
                    return None;
                }
                default_arm = Some(("_".to_string(), arm_value));
            } else if first.is_keyword("case") {
                let colon = label.last_token()?;
                if colon.kind != SyntaxKind::Colon {
                    return None;
                }
                let pat_text = source.get(first.range.end..colon.range.start)?.trim();
                if pat_text.is_empty() {
                    return None;
                }
                arms.push((pat_text.to_string(), arm_value));
            } else {
                return None;
            }
        } else {
            // Multiple consecutive labels: combine with `or` only if every label is a
            // simple constant pattern without `when` and without `default:`.
            let mut combined = Vec::with_capacity(labels.len());
            for label in labels {
                let ch = label.children();
                if ch.len() != 3 {
                    return None;
                }
                let first = ch[0].as_token()?;
                let colon = ch[2].as_token()?;
                if !first.is_keyword("case") || colon.kind != SyntaxKind::Colon {
                    return None;
                }
                if !is_simple_constant_pattern_elem(&ch[1]) {
                    return None;
                }
                let r = element_trimmed_range(&ch[1])?;
                let pat_text = source.get(r.start..r.end)?.trim();
                if pat_text.is_empty() {
                    return None;
                }
                combined.push(pat_text);
            }
            arms.push((combined.join(" or "), arm_value));
        }
    }

    if !has_return {
        return None;
    }
    if let Some(def) = default_arm {
        arms.push(def);
    }

    let mut replacement = format!("return {gov_expr} switch{eol}{{");
    for (pat, val) in &arms {
        replacement.push_str(&format!("{eol}{indent_unit}{pat} => {val},"));
    }
    replacement.push_str(&format!("{eol}}};"));

    Some(TextEdit {
        range: TextRange::new(switch_tok.range.start, close_brace.range.end),
        replacement,
    })
}

fn extract_return_or_throw_expr<'a>(
    source: &'a str,
    stmt: &SyntaxNode,
    kw: &str,
) -> Option<&'a str> {
    let ch = stmt.children();
    if ch.len() < 3 {
        return None;
    }
    let first = ch.first()?.as_token()?;
    let last = ch.last()?.as_token()?;
    if !first.is_keyword(kw) || last.kind != SyntaxKind::Semicolon {
        return None;
    }
    let expr = source.get(first.range.end..last.range.start)?.trim();
    (!expr.is_empty()).then_some(expr)
}

fn is_simple_constant_pattern_elem(elem: &SyntaxElement) -> bool {
    match elem {
        SyntaxElement::Token(t) => {
            matches!(
                t.kind,
                SyntaxKind::NumericLiteral
                    | SyntaxKind::StringLiteral
                    | SyntaxKind::CharLiteral
                    | SyntaxKind::Identifier
                    | SyntaxKind::ContextualKeyword
            ) && t.text != "_"
                && t.text != "var"
                || t.is_keyword("true")
                || t.is_keyword("false")
                || t.is_keyword("null")
        }
        SyntaxElement::Node(n) => match n.kind() {
            SyntaxKind::MemberAccessExpression | SyntaxKind::QualifiedName => {
                n.children().iter().all(|c| match c {
                    SyntaxElement::Token(t) => is_ident_like(t) || t.kind == SyntaxKind::Dot,
                    SyntaxElement::Node(_) => is_simple_constant_pattern_elem(c),
                })
            }
            SyntaxKind::PrefixUnaryExpression => {
                let ch = n.children();
                ch.len() == 2
                    && ch[0]
                        .as_token()
                        .is_some_and(|t| matches!(t.text.as_str(), "+" | "-"))
                    && ch[1]
                        .as_token()
                        .is_some_and(|t| t.kind == SyntaxKind::NumericLiteral)
            }
            SyntaxKind::NameOfExpression => true,
            _ => false,
        },
    }
}

// =============================================================================
// 24. `dotnet_style_readonly_field` (IDE0044)
// =============================================================================

fn apply_readonly_field(source: &str, options: &FormatOptions) -> String {
    if options.readonly_field != Some(true)
        || options.is_rule_disabled("IDE0044", Some("dotnet_style_readonly_field"))
    {
        return source.to_string();
    }

    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut edits = Vec::new();

    for (type_id, type_info) in cst.nodes.iter().enumerate() {
        if !matches!(
            type_info.kind,
            SyntaxKind::ClassDeclaration
                | SyntaxKind::StructDeclaration
                | SyntaxKind::RecordDeclaration
        ) {
            continue;
        }
        if type_info.in_error
            || type_info.has_error_descendant
            || type_info.in_preprocessor_token_tree
            || overlaps_any_error(type_info.node.trimmed_range(), errors)
        {
            continue;
        }

        // Skip `partial` types: other partial parts may mutate private fields.
        let is_partial = cst
            .direct_child_tokens_iter(type_id)
            .any(|ti| cst.tokens[ti].token.is_keyword("partial"));
        if is_partial {
            continue;
        }

        // Skip types containing conditional compilation directives (`#if`/`#elif`/`#else`),
        // since inactive branches could hide assignments to private fields.
        if type_has_conditional_preprocessor(&cst, type_info.first_tok, type_info.last_tok) {
            continue;
        }

        // Collect candidate private non-readonly, non-const, non-static, non-volatile fields.
        let mut candidates: Vec<(usize, Vec<String>)> = Vec::new();
        for child_id in cst.direct_child_nodes_iter(type_id) {
            if cst.nodes[child_id].kind != SyntaxKind::FieldDeclaration {
                continue;
            }
            if let Some((type_start, names)) = extract_readonly_field_candidate(cst.nodes[child_id].node) {
                candidates.push((type_start, names));
            }
        }
        if candidates.is_empty() {
            continue;
        }

        let type_name = type_declaration_name(type_info.node);
        let (struct_this_reassigned, mutated) =
            collect_mutated_fields_in_type(&cst, type_id, type_name);
        if type_info.kind == SyntaxKind::StructDeclaration && struct_this_reassigned {
            continue;
        }

        for (type_start, names) in candidates {
            if names.iter().all(|name| !mutated.contains(name)) {
                edits.push(TextEdit {
                    range: TextRange::new(type_start, type_start),
                    replacement: "readonly ".to_string(),
                });
            }
        }
    }

    apply_edits(source, edits)
}

fn type_has_conditional_preprocessor(
    cst: &CstIndex<'_>,
    first_tok: usize,
    last_tok: usize,
) -> bool {
    for entry in &cst.tokens[first_tok..last_tok.min(cst.tokens.len())] {
        for trivia in entry
            .token
            .leading_trivia
            .iter()
            .chain(entry.token.trailing_trivia.iter())
        {
            if trivia.kind == SyntaxKind::PreprocessorDirective {
                let dir = trivia
                    .text
                    .trim_start()
                    .trim_start_matches('#')
                    .trim_start();
                if dir.starts_with("if") || dir.starts_with("elif") || dir.starts_with("else") {
                    return true;
                }
            }
        }
    }
    false
}

fn type_declaration_name(node: &SyntaxNode) -> Option<&str> {
    let mut after_type_kw = false;
    for child in node.children() {
        if let SyntaxElement::Token(t) = child {
            if !after_type_kw {
                if t.is_keyword("class") || t.is_keyword("struct") || t.is_keyword("record") {
                    after_type_kw = true;
                }
            } else if t.is_keyword("class") || t.is_keyword("struct") {
                // `record class Foo` / `record struct Foo`
                continue;
            } else if is_ident_like(t) {
                return Some(t.text.as_str());
            } else {
                return None;
            }
        }
    }
    None
}

/// If `field_node` is a private (explicit or implicit) instance field without
/// `readonly`, `const`, `static`, `volatile`, `ref`, or `fixed`, returns
/// `(type_start_byte_offset, declarator_names)`.
fn extract_readonly_field_candidate(field_node: &SyntaxNode) -> Option<(usize, Vec<String>)> {
    let mut type_start: Option<usize> = None;
    let mut names = Vec::new();
    let mut expect_name = false;

    for child in field_node.children() {
        match child {
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::AttributeList => continue,
            SyntaxElement::Token(t)
                if type_start.is_none() && t.kind.is_keyword() && is_any_modifier_or_event(&t.text) =>
            {
                match t.text.as_str() {
                    "public" | "protected" | "internal" | "file" | "readonly" | "const"
                    | "static" | "volatile" | "ref" | "fixed" | "event" => return None,
                    _ => {}
                }
            }
            other if type_start.is_none() => {
                let r = element_trimmed_range(other)?;
                type_start = Some(r.start);
                expect_name = true;
            }
            SyntaxElement::Token(t) if expect_name && is_ident_like(t) => {
                names.push(t.text.clone());
                expect_name = false;
            }
            SyntaxElement::Token(t) if t.kind == SyntaxKind::Comma => {
                expect_name = true;
            }
            _ => {}
        }
    }

    let type_start = type_start?;
    if names.is_empty() {
        return None;
    }
    Some((type_start, names))
}

fn collect_mutated_fields_in_type(
    cst: &CstIndex<'_>,
    type_id: usize,
    type_name: Option<&str>,
) -> (bool, HashSet<String>) {
    let mut mutated = HashSet::new();
    let mut struct_this_reassigned = false;
    let type_last_tok = cst.nodes[type_id].last_tok;

    for (offset, node_info) in cst.nodes[type_id + 1..].iter().enumerate() {
        if node_info.first_tok >= type_last_tok {
            break;
        }
        let node_id = type_id + 1 + offset;
        let in_ctor = is_in_same_type_instance_ctor(cst, node_id, type_id);

        match node_info.kind {
            SyntaxKind::AssignmentExpression => {
                let ch = node_info.node.children();
                if ch.len() != 3 {
                    continue;
                }
                if cst.parent_kind(node_id) == Some(SyntaxKind::InitializerExpression) {
                    // Only treat initializer member assignment as a mutation if the initializer
                    // could target the same type (`new SameType { _x = 1 }`, `new() { ... }`, `with { ... }`).
                    if initializer_could_target_type(cst, node_id, type_name)
                        && let Some(tok) = unwrap_parens_elem(&ch[0]).as_token()
                        && is_ident_like(tok)
                    {
                        mutated.insert(tok.text.clone());
                    }
                    continue;
                }

                let mut targets = Vec::new();
                collect_assignment_targets(&ch[0], &mut targets);
                for target in targets {
                    record_target_mutation(
                        target,
                        in_ctor,
                        false,
                        &mut struct_this_reassigned,
                        &mut mutated,
                    );
                }
            }
            SyntaxKind::PrefixUnaryExpression => {
                let ch = node_info.node.children();
                if ch.len() == 2
                    && let Some(op) = ch[0].as_token()
                {
                    if matches!(op.text.as_str(), "++" | "--") {
                        record_target_mutation(
                            &ch[1],
                            in_ctor,
                            false,
                            &mut struct_this_reassigned,
                            &mut mutated,
                        );
                    } else if matches!(op.text.as_str(), "ref" | "&") {
                        record_target_mutation(
                            &ch[1],
                            in_ctor,
                            true,
                            &mut struct_this_reassigned,
                            &mut mutated,
                        );
                    }
                }
            }
            SyntaxKind::PostfixUnaryExpression => {
                let ch = node_info.node.children();
                if ch.len() == 2
                    && ch[1]
                        .as_token()
                        .is_some_and(|op| matches!(op.text.as_str(), "++" | "--"))
                {
                    record_target_mutation(
                        &ch[0],
                        in_ctor,
                        false,
                        &mut struct_this_reassigned,
                        &mut mutated,
                    );
                }
            }
            SyntaxKind::Argument => {
                let ch = node_info.node.children();
                if let Some(mod_pos) = ch
                    .iter()
                    .position(|c| c.as_token().is_some_and(|t| t.is_keyword("ref") || t.is_keyword("out")))
                {
                    let rest = &ch[mod_pos + 1..];
                    // Skip `ref readonly expr` and inline `out Type name` declarations.
                    let is_ref_readonly = rest
                        .first()
                        .and_then(|c| c.as_token())
                        .is_some_and(|t| t.is_keyword("readonly"));
                    if !is_ref_readonly && rest.len() == 1 {
                        record_target_mutation(
                            &rest[0],
                            in_ctor,
                            false,
                            &mut struct_this_reassigned,
                            &mut mutated,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    (struct_this_reassigned, mutated)
}

fn is_in_same_type_instance_ctor(cst: &CstIndex<'_>, node_id: usize, type_id: usize) -> bool {
    let mut curr = cst.nodes[node_id].parent;
    while let Some(id) = curr {
        if id == type_id {
            return false;
        }
        match cst.nodes[id].kind {
            SyntaxKind::LambdaExpression
            | SyntaxKind::LocalFunctionStatement
            | SyntaxKind::ClassDeclaration
            | SyntaxKind::StructDeclaration
            | SyntaxKind::RecordDeclaration => return false,
            SyntaxKind::ConstructorDeclaration => {
                if cst.nodes[id].parent != Some(type_id) {
                    return false;
                }
                let is_static_ctor = cst
                    .direct_child_tokens_iter(id)
                    .any(|ti| cst.tokens[ti].token.is_keyword("static"));
                return !is_static_ctor;
            }
            _ => {}
        }
        curr = cst.nodes[id].parent;
    }
    false
}

fn initializer_could_target_type(
    cst: &CstIndex<'_>,
    assign_id: usize,
    type_name: Option<&str>,
) -> bool {
    let Some(init_id) = cst.nodes[assign_id].parent else {
        return true;
    };
    let Some(owner_id) = cst.nodes[init_id].parent else {
        return true;
    };
    if cst.nodes[owner_id].kind != SyntaxKind::ObjectCreationExpression {
        return true;
    }
    // In `ObjectCreationExpression`, children are `["new", optional type_elem, ...]`.
    let ch = cst.nodes[owner_id].node.children();
    if ch.len() < 2 {
        return true;
    }
    let Some(expected_name) = type_name else {
        return true;
    };
    match &ch[1] {
        // Target-typed `new() { ... }` or `new { ... }` has `ArgumentList` or `InitializerExpression` here.
        SyntaxElement::Node(n)
            if matches!(
                n.kind(),
                SyntaxKind::ArgumentList | SyntaxKind::InitializerExpression
            ) =>
        {
            true
        }
        SyntaxElement::Token(t) if is_ident_like(t) => t.text == expected_name,
        SyntaxElement::Node(n) if n.kind() == SyntaxKind::GenericName => {
            n.first_token().is_none_or(|t| t.text == expected_name)
        }
        SyntaxElement::Node(n) if n.kind() == SyntaxKind::QualifiedName => {
            n.last_token().is_none_or(|t| t.text == expected_name)
        }
        _ => true,
    }
}

fn collect_assignment_targets<'a>(elem: &'a SyntaxElement, out: &mut Vec<&'a SyntaxElement>) {
    let unwrapped = unwrap_parens_elem(elem);
    if let SyntaxElement::Node(n) = unwrapped
        && n.kind() == SyntaxKind::TupleExpression
    {
        for child in n.children() {
            match child {
                SyntaxElement::Token(t)
                    if matches!(
                        t.kind,
                        SyntaxKind::OpenParen | SyntaxKind::CloseParen | SyntaxKind::Comma
                    ) || t.is_keyword("var") => {}
                other => collect_assignment_targets(other, out),
            }
        }
        return;
    }
    out.push(unwrapped);
}

fn record_target_mutation(
    elem: &SyntaxElement,
    in_ctor: bool,
    always_disqualify: bool,
    struct_this_reassigned: &mut bool,
    mutated: &mut HashSet<String>,
) {
    let unwrapped = unwrap_parens_elem(elem);
    match unwrapped {
        SyntaxElement::Token(t) if t.is_keyword("this") && (!in_ctor || always_disqualify) => {
            *struct_this_reassigned = true;
        }
        SyntaxElement::Token(t) if is_ident_like(t) && (!in_ctor || always_disqualify) => {
            mutated.insert(t.text.clone());
        }
        SyntaxElement::Node(n) if n.kind() == SyntaxKind::MemberAccessExpression => {
            let ch = n.children();
            if ch.len() == 3
                && ch[1].as_token().is_some_and(|t| t.kind == SyntaxKind::Dot)
                && let Some(member_tok) = ch[2].as_token().filter(|t| is_ident_like(t))
            {
                let is_this_recv = unwrap_parens_elem(&ch[0])
                    .as_token()
                    .is_some_and(|t| t.is_keyword("this"));
                // Only `this._field` inside the same type's instance constructor is allowed;
                // `other._field = ...` is illegal on a `readonly` field even in a constructor!
                if !is_this_recv || !in_ctor || always_disqualify {
                    mutated.insert(member_tok.text.clone());
                }
            }
        }
        _ => {}
    }
}

// =============================================================================
// 25. `dotnet_style_explicit_tuple_names` (IDE0033)
// =============================================================================

type TupleScope = HashMap<String, Option<Vec<Option<String>>>>;

fn apply_explicit_tuple_names(source: &str, options: &FormatOptions) -> String {
    if options.explicit_tuple_names != Some(true)
        || options.is_rule_disabled("IDE0033", Some("dotnet_style_explicit_tuple_names"))
    {
        return source.to_string();
    }

    let parsed = crate::parse_source(source, options);
    let root = parsed.syntax();
    let errors = parsed.errors();
    let cst = CstIndex::build(root);

    let mut scopes: Vec<TupleScope> = Vec::new();
    let mut edits = Vec::new();

    if !cst.nodes.is_empty() {
        visit_tuple_scope(&cst, 0, errors, &mut scopes, &mut edits);
    }

    apply_edits(source, edits)
}

fn lookup_tuple_binding<'a>(
    scopes: &'a [TupleScope],
    name: &str,
) -> Option<&'a [Option<String>]> {
    for scope in scopes.iter().rev() {
        if let Some(entry) = scope.get(name) {
            return entry.as_deref();
        }
    }
    None
}

fn insert_tuple_binding(
    scopes: &mut [TupleScope],
    name: String,
    tuple_names: Option<Vec<Option<String>>>,
) {
    if let Some(scope) = scopes.last_mut() {
        scope.insert(name, tuple_names);
    }
}

fn visit_tuple_scope(
    cst: &CstIndex<'_>,
    node_id: usize,
    errors: &[SyntaxError],
    scopes: &mut Vec<TupleScope>,
    edits: &mut Vec<TextEdit>,
) {
    let info = &cst.nodes[node_id];
    if info.in_error || info.in_preprocessor_token_tree {
        return;
    }

    match info.kind {
        // Never rewrite `nameof(pair.Item1)` since it changes the string value.
        SyntaxKind::NameOfExpression => {}

        SyntaxKind::ClassDeclaration
        | SyntaxKind::StructDeclaration
        | SyntaxKind::RecordDeclaration => {
            scopes.push(HashMap::new());
            register_member_parameters(info.node, scopes);
            for child_id in cst.direct_child_nodes_iter(node_id) {
                visit_tuple_scope(cst, child_id, errors, scopes, edits);
            }
            scopes.pop();
        }

        SyntaxKind::MethodDeclaration
        | SyntaxKind::ConstructorDeclaration
        | SyntaxKind::OperatorDeclaration
        | SyntaxKind::IndexerDeclaration
        | SyntaxKind::LocalFunctionStatement => {
            scopes.push(HashMap::new());
            register_member_parameters(info.node, scopes);
            for child_id in cst.direct_child_nodes_iter(node_id) {
                if !matches!(
                    cst.nodes[child_id].kind,
                    SyntaxKind::ParameterList | SyntaxKind::BracketedParameterList
                ) {
                    visit_tuple_scope(cst, child_id, errors, scopes, edits);
                }
            }
            scopes.pop();
        }

        SyntaxKind::PropertyDeclaration | SyntaxKind::EventDeclaration => {
            scopes.push(HashMap::new());
            for child_id in cst.direct_child_nodes_iter(node_id) {
                visit_tuple_scope(cst, child_id, errors, scopes, edits);
            }
            scopes.pop();
        }

        SyntaxKind::AccessorDeclaration => {
            scopes.push(HashMap::new());
            if info.node.child_tokens().any(|t| {
                t.kind.is_keyword()
                    && matches!(t.text.as_str(), "set" | "init" | "add" | "remove")
            }) {
                insert_tuple_binding(scopes, "value".to_string(), None);
            }
            for child_id in cst.direct_child_nodes_iter(node_id) {
                visit_tuple_scope(cst, child_id, errors, scopes, edits);
            }
            scopes.pop();
        }

        SyntaxKind::LambdaExpression => {
            scopes.push(HashMap::new());
            register_lambda_parameters(info.node, scopes);
            for child_id in cst.direct_child_nodes_iter(node_id) {
                if cst.nodes[child_id].kind != SyntaxKind::ParameterList {
                    visit_tuple_scope(cst, child_id, errors, scopes, edits);
                }
            }
            scopes.pop();
        }

        SyntaxKind::Block | SyntaxKind::SwitchSection => {
            scopes.push(HashMap::new());
            for child_id in cst.direct_child_nodes_iter(node_id) {
                visit_tuple_scope(cst, child_id, errors, scopes, edits);
            }
            scopes.pop();
        }

        SyntaxKind::ForStatement | SyntaxKind::UsingStatement | SyntaxKind::FixedStatement => {
            scopes.push(HashMap::new());
            register_header_local_declaration(info.node, scopes);
            for child_id in cst.direct_child_nodes_iter(node_id) {
                visit_tuple_scope(cst, child_id, errors, scopes, edits);
            }
            scopes.pop();
        }

        SyntaxKind::ForEachStatement => {
            scopes.push(HashMap::new());
            let ch = info.node.children();
            let in_pos = ch
                .iter()
                .position(|c| c.as_token().is_some_and(|t| t.is_keyword("in")));

            // Visit the collection expression before binding the loop variable.
            let children: Vec<usize> = cst.direct_child_nodes_iter(node_id).collect();
            let in_range_end = in_pos
                .and_then(|p| ch[p].as_token())
                .map(|t| t.range.end);
            let close_paren_end = cst
                .delim_pair(node_id, SyntaxKind::OpenParen, SyntaxKind::CloseParen)
                .map(|(_, c)| cst.tokens[c].token.range.end);

            if let (Some(in_end), Some(cp_end)) = (in_range_end, close_paren_end) {
                for &child_id in &children {
                    let r = cst.nodes[child_id].node.trimmed_range();
                    if r.start >= in_end && r.end <= cp_end {
                        visit_tuple_scope(cst, child_id, errors, scopes, edits);
                    }
                }
            }

            register_foreach_variable(info.node, scopes);

            if let Some(cp_end) = close_paren_end {
                for &child_id in &children {
                    if cst.nodes[child_id].node.trimmed_range().start >= cp_end {
                        visit_tuple_scope(cst, child_id, errors, scopes, edits);
                    }
                }
            }
            scopes.pop();
        }

        SyntaxKind::CatchClause => {
            scopes.push(HashMap::new());
            let ch = info.node.children();
            if let Some(close_p) = ch
                .iter()
                .position(|c| c.as_token().is_some_and(|t| t.kind == SyntaxKind::CloseParen))
                && close_p >= 2
                && let Some(var_tok) = ch[close_p - 1].as_token().filter(|t| is_ident_like(t))
            {
                insert_tuple_binding(scopes, var_tok.text.clone(), None);
            }
            for child_id in cst.direct_child_nodes_iter(node_id) {
                visit_tuple_scope(cst, child_id, errors, scopes, edits);
            }
            scopes.pop();
        }

        SyntaxKind::LocalDeclarationStatement => {
            // Visit initializer expressions before inserting the new local bindings.
            for child_id in cst.direct_child_nodes_iter(node_id) {
                visit_tuple_scope(cst, child_id, errors, scopes, edits);
            }
            register_local_declaration_vars(info.node.children(), scopes);
        }

        SyntaxKind::Argument => {
            for child_id in cst.direct_child_nodes_iter(node_id) {
                visit_tuple_scope(cst, child_id, errors, scopes, edits);
            }
            // Inline `out Type name` declaration.
            let ch = info.node.children();
            if let Some(out_pos) = ch
                .iter()
                .position(|c| c.as_token().is_some_and(|t| t.is_keyword("out")))
                && out_pos + 2 < ch.len()
                && let Some(var_tok) = ch[out_pos + 2].as_token().filter(|t| is_ident_like(t))
            {
                let tuple_names = extract_tuple_elem_names(&ch[out_pos + 1]);
                insert_tuple_binding(scopes, var_tok.text.clone(), tuple_names);
            }
        }

        SyntaxKind::BinaryExpression => {
            for child_id in cst.direct_child_nodes_iter(node_id) {
                visit_tuple_scope(cst, child_id, errors, scopes, edits);
            }
            // Pattern variable declaration: `x is Type name`
            let ch = info.node.children();
            if ch.len() >= 4
                && ch[1].as_token().is_some_and(|t| t.is_keyword("is"))
                && let Some(var_tok) = ch.last().and_then(|c| c.as_token()).filter(|t| is_ident_like(t))
            {
                let tuple_names = if ch.len() == 4 {
                    extract_tuple_elem_names(&ch[2])
                } else {
                    None
                };
                insert_tuple_binding(scopes, var_tok.text.clone(), tuple_names);
            }
        }

        SyntaxKind::MemberAccessExpression => {
            for child_id in cst.direct_child_nodes_iter(node_id) {
                visit_tuple_scope(cst, child_id, errors, scopes, edits);
            }
            let ch = info.node.children();
            if !overlaps_any_error(info.node.trimmed_range(), errors)
                && ch.len() == 3
                && let Some(recv_tok) = ch[0].as_token().filter(|t| is_ident_like(t))
                && ch[1].as_token().is_some_and(|t| t.kind == SyntaxKind::Dot)
                && let Some(member_tok) = ch[2].as_token().filter(|t| is_ident_like(t))
                && let Some(item_idx) = parse_tuple_item_index(&member_tok.text)
                && let Some(elem_names) = lookup_tuple_binding(scopes, &recv_tok.text)
                && let Some(Some(explicit_name)) = elem_names.get(item_idx - 1)
                && explicit_name != &member_tok.text
            {
                edits.push(TextEdit {
                    range: member_tok.range,
                    replacement: explicit_name.clone(),
                });
            }
        }

        _ => {
            for child_id in cst.direct_child_nodes_iter(node_id) {
                visit_tuple_scope(cst, child_id, errors, scopes, edits);
            }
        }
    }
}

fn register_member_parameters(node: &SyntaxNode, scopes: &mut [TupleScope]) {
    for child in node.child_nodes() {
        if matches!(
            child.kind(),
            SyntaxKind::ParameterList | SyntaxKind::BracketedParameterList
        ) {
            for param in child.child_nodes() {
                if param.kind() == SyntaxKind::Parameter {
                    register_parameter(param, scopes);
                }
            }
        }
    }
}

fn register_lambda_parameters(lambda: &SyntaxNode, scopes: &mut [TupleScope]) {
    let mut found_param_list = false;
    for child in lambda.child_nodes() {
        if child.kind() == SyntaxKind::ParameterList {
            found_param_list = true;
            for param in child.child_nodes() {
                if param.kind() == SyntaxKind::Parameter {
                    register_parameter(param, scopes);
                }
            }
        }
    }
    if !found_param_list {
        for child in lambda.children() {
            if let Some(tok) = child.as_token() {
                if tok.text == "=>" {
                    break;
                }
                if is_ident_like(tok) && !tok.is_keyword("async") && !tok.is_keyword("static") {
                    insert_tuple_binding(scopes, tok.text.clone(), None);
                }
            }
        }
    }
}

fn register_parameter(param: &SyntaxNode, scopes: &mut [TupleScope]) {
    let ch = param.children();
    let end = ch
        .iter()
        .position(|c| c.as_token().is_some_and(|t| t.text == "="))
        .unwrap_or(ch.len());
    if end == 0 {
        return;
    }
    let Some(name_tok) = ch[end - 1].as_token().filter(|t| is_ident_like(t)) else {
        return;
    };
    let tuple_names = if end >= 2 {
        extract_tuple_elem_names(&ch[end - 2])
    } else {
        None
    };
    insert_tuple_binding(scopes, name_tok.text.clone(), tuple_names);
}

fn register_local_declaration_vars(children: &[SyntaxElement], scopes: &mut [TupleScope]) {
    let mut ty_elem: Option<&SyntaxElement> = None;
    let mut expect_name = false;

    for child in children {
        match child {
            SyntaxElement::Token(t)
                if ty_elem.is_none()
                    && t.kind.is_keyword()
                    && matches!(t.text.as_str(), "const" | "ref" | "readonly" | "scoped") =>
            {
                continue;
            }
            other if ty_elem.is_none() => {
                ty_elem = Some(other);
                expect_name = true;
            }
            SyntaxElement::Token(t) if expect_name && is_ident_like(t) => {
                let tuple_names = ty_elem.and_then(extract_tuple_elem_names);
                insert_tuple_binding(scopes, t.text.clone(), tuple_names);
                expect_name = false;
            }
            SyntaxElement::Token(t) if t.kind == SyntaxKind::Comma => {
                expect_name = true;
            }
            SyntaxElement::Token(t) if t.kind == SyntaxKind::Semicolon => {
                break;
            }
            _ => {}
        }
    }
}

fn register_header_local_declaration(node: &SyntaxNode, scopes: &mut [TupleScope]) {
    let ch = node.children();
    let Some(open_p) = ch
        .iter()
        .position(|c| c.as_token().is_some_and(|t| t.kind == SyntaxKind::OpenParen))
    else {
        return;
    };
    let header_end = ch[open_p + 1..]
        .iter()
        .position(|c| {
            c.as_token()
                .is_some_and(|t| matches!(t.kind, SyntaxKind::Semicolon | SyntaxKind::CloseParen))
        })
        .map(|rel| open_p + 1 + rel)
        .unwrap_or(ch.len());
    let header = &ch[open_p + 1..header_end];
    // Only register when the header looks like a declaration (`[mods] Type name [= init]`).
    let mut idx = 0;
    while idx < header.len()
        && header[idx].as_token().is_some_and(|t| {
            t.kind.is_keyword()
                && matches!(t.text.as_str(), "const" | "ref" | "readonly" | "scoped")
        })
    {
        idx += 1;
    }
    if idx + 1 < header.len()
        && header[idx + 1]
            .as_token()
            .is_some_and(is_ident_like)
    {
        register_local_declaration_vars(&header[idx..], scopes);
    }
}

fn register_foreach_variable(node: &SyntaxNode, scopes: &mut [TupleScope]) {
    let ch = node.children();
    let Some(open_p) = ch
        .iter()
        .position(|c| c.as_token().is_some_and(|t| t.kind == SyntaxKind::OpenParen))
    else {
        return;
    };
    let Some(in_pos) = ch[open_p + 1..]
        .iter()
        .position(|c| c.as_token().is_some_and(|t| t.is_keyword("in")))
        .map(|rel| open_p + 1 + rel)
    else {
        return;
    };

    let mut idx = open_p + 1;
    while idx < in_pos
        && ch[idx]
            .as_token()
            .is_some_and(|t| t.is_keyword("ref") || t.is_keyword("readonly"))
    {
        idx += 1;
    }

    if idx + 1 < in_pos
        && let Some(var_tok) = ch[in_pos - 1].as_token().filter(|t| is_ident_like(t))
    {
        let tuple_names = extract_tuple_elem_names(&ch[idx]);
        insert_tuple_binding(scopes, var_tok.text.clone(), tuple_names);
    } else if idx < in_pos {
        // Deconstruction `foreach (var (a, b) in ...)` or `foreach ((int a, int b) in ...)`:
        // shadow all bound identifiers so outer tuple names aren't confused.
        for elem in &ch[idx..in_pos] {
            if let SyntaxElement::Node(n) = elem {
                for tok in n.tokens() {
                    if is_ident_like(tok) && tok.text != "var" {
                        insert_tuple_binding(scopes, tok.text.clone(), None);
                    }
                }
            }
        }
    }
}

fn extract_tuple_elem_names(ty_elem: &SyntaxElement) -> Option<Vec<Option<String>>> {
    let SyntaxElement::Node(n) = ty_elem else {
        return None;
    };
    if n.kind() != SyntaxKind::TupleType {
        return None;
    }

    let ch = n.children();
    if ch.len() < 4 {
        return None;
    }
    if !ch
        .first()
        .and_then(|c| c.as_token())
        .is_some_and(|t| t.kind == SyntaxKind::OpenParen)
        || !ch
            .last()
            .and_then(|c| c.as_token())
            .is_some_and(|t| t.kind == SyntaxKind::CloseParen)
    {
        return None;
    }

    let inner = &ch[1..ch.len() - 1];
    let mut names = Vec::new();
    let mut current_parts: Vec<&SyntaxElement> = Vec::new();

    for elem in inner {
        if elem.as_token().is_some_and(|t| t.kind == SyntaxKind::Comma) {
            names.push(extract_single_tuple_elem_name(&current_parts)?);
            current_parts.clear();
        } else {
            current_parts.push(elem);
        }
    }
    if !current_parts.is_empty() {
        names.push(extract_single_tuple_elem_name(&current_parts)?);
    }

    if names.len() >= 2 && names.iter().any(Option::is_some) {
        Some(names)
    } else {
        None
    }
}

fn extract_single_tuple_elem_name(parts: &[&SyntaxElement]) -> Option<Option<String>> {
    match parts.len() {
        1 => Some(None),
        2 => {
            let name_tok = parts[1].as_token().filter(|t| is_ident_like(t))?;
            Some(Some(name_tok.text.clone()))
        }
        _ => None,
    }
}

fn parse_tuple_item_index(member_name: &str) -> Option<usize> {
    let rest = member_name.strip_prefix("Item")?;
    if rest.is_empty() || rest.starts_with('0') {
        return None;
    }
    let idx = rest.parse::<usize>().ok()?;
    (idx >= 1).then_some(idx)
}
