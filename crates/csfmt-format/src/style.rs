//! The code-style fixes of `csfmt style` ([`crate::FormatMode::CodeStyle`]), each gated by its
//! effective severity like `dotnet format style`:
//! - `csharp_using_directive_placement` (`IDE0065`)
//! - `csharp_style_namespace_declarations` (`IDE0160` / `IDE0161`)
//! - `dotnet_style_require_accessibility_modifiers` (`IDE0040`)
//! - `csharp_preferred_modifier_order` (`IDE0036`)
//! - `dotnet_style_prefer_compound_assignment` (`IDE0054`, `IDE0074` in `compound_coalesce.rs`)
//! - `csharp_style_expression_bodied_*` (`IDE0021`..`IDE0027`, `IDE0061` in `expression_body.rs`)
//! - `csharp_prefer_braces` (`IDE0011`, in `add_braces.rs`)
//! - `csharp_prefer_simple_using_statement` (`IDE0063`, in `simple_using.rs`)
//!
//! Rules that need semantic analysis are not applied: `csfmt` reports them when they are
//! enabled (see `csfmt_config::roslyn_rules`).

use std::collections::HashSet;

use csfmt_config::{AccessibilityModifierPreference, FormatOptions, NamespaceDeclarationPreference};
use csfmt_syntax::{SyntaxElement, SyntaxError, SyntaxKind, SyntaxNode, SyntaxToken, TextRange};

use crate::changes::ChangeTracker;
use crate::code_style::{ELASTIC_LEADING, ELASTIC_TRAILING};
use crate::TextEdit;
use crate::cst::{CstIndex, apply_edits, overlaps_any_error};

/// The code-style diagnostics `csfmt style` fixes, as `dotnet format style` does. Rules that
/// need semantic analysis (binding, types, data flow) are not among them.
pub const APPLIED_CODE_STYLE_RULES: &[&str] = &[
    "IDE0011", "IDE0021", "IDE0022", "IDE0023", "IDE0024", "IDE0025", "IDE0026", "IDE0027",
    "IDE0036", "IDE0040", "IDE0054", "IDE0061", "IDE0063", "IDE0065", "IDE0074", "IDE0160",
    "IDE0161",
];

/// Applies the code-style fixes of `dotnet format style`, in its order. A rule's output goes
/// through the fix cleanup ([`crate::code_style::format_fix`]), which formats the whitespace
/// around the tokens the fix created, unless the fix lays out its own whitespace.
pub(crate) fn apply_style_rules(
    source: &str,
    options: &FormatOptions,
    mut tracker: Option<&mut ChangeTracker>,
) -> String {
    let resolved = options.with_roslyn_style_defaults();
    let options = &resolved;
    let mut current = source.to_string();
    let record = |current: &mut String, next: String, id: &str, desc: &str, tracker: &mut Option<&mut ChangeTracker>| {
        if next != *current {
            if let Some(t) = tracker.as_deref_mut() {
                t.record_rule(current, &next, id, desc);
            }
            *current = next;
        }
    };

    // 1. IDE0065 before IDE0161/IDE0160: the usings move out of (or into) the namespace as it
    // was written, and the namespace is converted afterwards.
    // `MisplacedUsingDirectivesCodeFixProvider`: the moved directives keep their trivia and
    // carry `Formatter.Annotation`: they are formatted.
    if let Some((next, moved)) = crate::misplaced_usings::move_misplaced_usings(&current, options) {
        let next = crate::code_style::format_spans(&next, options, &moved);
        record(&mut current, next, "IDE0065", "Fix using directive placement.", &mut tracker);
    }

    // 2. Namespace declaration style (block-scoped <-> file-scoped): Roslyn's text-level
    // conversion, with no formatting pass.
    if options.namespace_declarations != NamespaceDeclarationPreference::Preserve {
        let next = apply_namespace_declaration_style_text(&current, options);
        record(&mut current, next, "IDE0161", "Convert namespace declaration style.", &mut tracker);
    }

    // 3. Accessibility modifiers (IDE0040). The fix formats only around the keywords it adds.
    let next = apply_require_accessibility_modifiers(&current, options);
    record(&mut current, next, "IDE0040", "Add accessibility modifiers.", &mut tracker);

    // 4. Preferred modifier order (IDE0036). The fix moves keywords between the original
    //    tokens' trivia: nothing is formatted.
    let next = apply_preferred_modifier_order(&current, options);
    record(&mut current, next, "IDE0036", "Order modifiers.", &mut tracker);

    // 5. Compound assignment (`x = x + y` -> `x += y`, IDE0054). The fix reuses the old
    //    tokens' trivia: its output is final.
    let next = apply_prefer_compound_assignment(&current, options);
    record(&mut current, next, "IDE0054", "Use compound assignment.", &mut tracker);

    // 6. `x ?? (x = y)` -> `x ??= y`, `if (x == null) x = y;` -> `x ??= y;` (IDE0074)
    let next = crate::compound_coalesce::apply_compound_coalesce_expression(&current, options);
    let next = crate::compound_coalesce::apply_compound_coalesce_if(&next, options);
    record(&mut current, next, "IDE0074", "Use compound assignment.", &mut tracker);

    // 7. Expression-bodied members (IDE0021..IDE0027, IDE0061): one fix-all pass per
    //    diagnostic id, each with its cleanup.
    current = crate::expression_body::apply_expression_body_rules(&current, options, tracker.as_deref_mut());

    // 8. Braces on control-flow statements (IDE0011).
    let next = crate::add_braces::add_braces(&current, options);
    if next != current {
        let next = crate::code_style::format_fix(&next, options, &[], &[]);
        record(&mut current, next, "IDE0011", "Add braces.", &mut tracker);
    }

    // 9. Simple using statements (IDE0063). The fix annotates the new statements with
    //    `Formatter.Annotation`: they are formatted in full.
    let (next, expanded) = crate::simple_using::apply_simple_using_statement(&current, options);
    if next != current {
        let next = crate::code_style::format_around_edits_with(&current, &next, options, &expanded);
        record(&mut current, next, "IDE0063", "Use simple 'using' statement.", &mut tracker);
    }

    current
}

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
    /// `false` for a raw string with errors ([`raw_string_lines_are_valid`]).
    valid: bool,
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
                let valid = !raw || raw_string_lines_are_valid(&t.text);
                let holes = if !raw && t.text.starts_with(['$', '@']) && t.text.contains('$') {
                    interpolation_holes(&t.text, t.range.start)
                } else {
                    Vec::new()
                };
                StringLiteralSpan { start: t.range.start, end: t.range.end, raw, valid, holes }
            })
            .collect();
        Self { spans }
    }

    /// The literal `pos` is strictly inside, outside its interpolation holes: its end and
    /// whether it is a raw string.
    fn containing(&self, pos: usize) -> Option<(usize, bool)> {
        self.literal_at(pos).map(|l| (l.end, l.raw))
    }

    fn literal_at(&self, pos: usize) -> Option<&StringLiteralSpan> {
        self.spans
            .iter()
            .find(|l| l.start < pos && pos < l.end && !l.holes.iter().any(|&(hs, he)| hs <= pos && pos < he))
    }
}

/// `ContainsDiagnostics` of a multi-line raw string, for the line rule (CS9003): every
/// content line that is not blank starts with the whitespace before the closing `"""`.
fn raw_string_lines_are_valid(text: &str) -> bool {
    let lines: Vec<&str> = text.split(['\n', '\r']).collect();
    let [_, content @ .., closing] = &lines[..] else { return true };
    let indentation = &closing[..closing.len() - closing.trim_start_matches([' ', '\t']).len()];
    content.iter().all(|line| line.trim().is_empty() || line.starts_with(indentation))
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
        if let Some(literal) = strings.literal_at(start) {
            // Only a multi-line raw string without errors whose closing line can be dedented
            // that much.
            let closing_line = starts.iter().rev().find(|&&s| s <= literal.end).copied().unwrap_or(0);
            if !literal.raw || !literal.valid || common(closing_line) != indentation.len() {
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
    // A file-scoped namespace inside a block-scoped one (an error) is converted too: its body
    // ends at the outer namespace's `}`.
    let Some(fs_ns) = root.descendants().find(|c| c.kind() == SyntaxKind::FileScopedNamespaceDeclaration)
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

// =============================================================================
// 2. `csharp_using_directive_placement`
// =============================================================================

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
/// so the fix cleanup formats only around it.
fn apply_require_accessibility_modifiers(source: &str, options: &FormatOptions) -> String {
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
    crate::code_style::format_fix(&added, options, &[], &[])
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
                    Some(SyntaxKind::ClassDeclaration | SyntaxKind::StructDeclaration | SyntaxKind::RecordDeclaration | SyntaxKind::UnionDeclaration) => {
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
pub(crate) fn in_generated_code_declaration(cst: &CstIndex<'_>, node_id: usize) -> bool {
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

pub(crate) fn has_generated_code_attribute(cst: &CstIndex<'_>, node_id: usize) -> bool {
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
            | SyntaxKind::UnionDeclaration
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
        // New keywords with elastic trivia, but the first one takes the declaration's
        // leading trivia (`PreserveTrivia`).
        let mut replacement = String::new();
        for (i, keyword) in access.split(' ').enumerate() {
            if i > 0 {
                replacement.push(ELASTIC_LEADING);
            }
            replacement.push_str(keyword);
            replacement.push(ELASTIC_TRAILING);
            replacement.push(' ');
        }
        edits.push(TextEdit { range: TextRange::new(insert_pos, insert_pos), replacement });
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
        // C# 15's `closed` is an identifier token here (the parser reads it as a modifier
        // before a type declaration, like Roslyn's contextual `ClosedKeyword`).
        let closed = tok.kind == SyntaxKind::Identifier && tok.text == "closed" && kind.is_type_declaration();
        if !closed && (!tok.kind.is_keyword() || !is_member_modifier(&tok.text)) {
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
    if kind == SyntaxKind::OperatorDeclaration {
        // `static int I<C>.operator +(C x)`: the specifier ends with a `.` before `operator`.
        let tokens: Vec<&SyntaxToken> = cst.nodes[node_id].node.tokens().collect();
        return tokens
            .iter()
            .position(|t| t.is_keyword("operator"))
            .is_some_and(|i| i > 0 && tokens[i - 1].text == ".");
    }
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
            .all(|m| SyntaxKind::is_reserved_keyword(m) || SyntaxKind::is_contextual_keyword(m) || m == "closed")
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

// =============================================================================
// 6. `csharp_style_throw_expression`
// =============================================================================

// =============================================================================
// 7. `csharp_style_conditional_delegate_call`
// =============================================================================

// =============================================================================
// 8. `csharp_style_var_when_type_is_apparent` & `csharp_style_var_for_built_in_types`
// =============================================================================

// =============================================================================
// 9. `csharp_style_expression_bodied_*`
// =============================================================================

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

// =============================================================================
// 10. `csharp_prefer_braces`
// =============================================================================

// `dotnet format style`: Roslyn's fix-all and cleanup (`crate::add_braces`).

// =============================================================================
// Helpers
// =============================================================================

// =============================================================================
// 11. `dotnet_style_predefined_type_*` (IDE0049)
// =============================================================================

// =============================================================================
// 12. `csharp_style_prefer_not_pattern` (IDE0083)
// =============================================================================

// =============================================================================
// 13. `dotnet_style_coalesce_expression` (IDE0029 / IDE0030)
// =============================================================================

// =============================================================================
// 14. `dotnet_style_null_propagation` (IDE0031)
// =============================================================================

// =============================================================================
// 15. `dotnet_style_object_initializer` (IDE0017)
// =============================================================================

// =============================================================================
// 16. `dotnet_style_collection_initializer` (IDE0028)
// =============================================================================

// =============================================================================
// 17. `csharp_style_pattern_matching_over_is_with_cast_check` (IDE0020 / IDE0038)
// =============================================================================

// =============================================================================
// 18. `csharp_style_pattern_matching_over_as_with_null_check` (IDE0019)
// =============================================================================

// =============================================================================
// 19. `csharp_style_prefer_index_operator` (IDE0056)
// =============================================================================

// =============================================================================
// 20. `csharp_style_prefer_range_operator` (IDE0057)
// =============================================================================

// =============================================================================
// 21. `dotnet_style_qualification_for_*` (IDE0003)
// =============================================================================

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
    let operators = file_operators_without_step(&cst);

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
        // A user-defined `+` / `-` gives `++` / `--` only if its type declares that operator
        // too. Without binding, a type of the file that declares the binary operator but not
        // the step one makes it `+=` / `-=`, which compiles either way.
        let step = if matches!(bin_op.text.as_str(), "+" | "-") {
            unit_literal_sign(&bin_ch[2])
                .or_else(|| unit_constants.sign_of(&cst, node_id, &bin_ch[2]))
                .map(|sign| if (sign > 0) == (bin_op.text == "+") { "++" } else { "--" })
                .filter(|op| !operators.contains(&(bin_op.text.clone(), *op)))
        } else {
            None
        };
        if let Some(op) = step {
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

/// `(binary, step)` pairs (`("+", "++")`, `("-", "--")`, `("+", "--")`, `("-", "++")`) for
/// which a type of the file declares `operator <binary>` but not `operator <step>`.
fn file_operators_without_step(cst: &CstIndex<'_>) -> HashSet<(String, &'static str)> {
    let mut out = HashSet::new();
    for info in &cst.nodes {
        if !info.kind.is_type_declaration() {
            continue;
        }
        let declared: HashSet<&str> = info
            .node
            .child_nodes()
            .filter(|n| n.kind() == SyntaxKind::OperatorDeclaration)
            .filter_map(|n| {
                let tokens: Vec<&SyntaxToken> = n.tokens().collect();
                let i = tokens.iter().position(|t| t.is_keyword("operator"))?;
                tokens.get(i + 1).map(|t| t.text.as_str())
            })
            .collect();
        for binary in ["+", "-"] {
            if declared.contains(binary) {
                for step in ["++", "--"] {
                    if !declared.contains(step) {
                        out.insert((binary.to_string(), step));
                    }
                }
            }
        }
    }
    out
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
                // `(long)1`: a constant of a numeric type (`TryGetIncrementOrDecrement` takes
                // -1 of signed types only).
                SyntaxKind::CastExpression if children.len() == 4 => {
                    let ty = children[1].as_token().map(|t| t.text.as_str())?;
                    let unsigned = matches!(ty, "byte" | "ushort" | "uint" | "ulong");
                    let signed = matches!(ty, "sbyte" | "short" | "int" | "long" | "float" | "double" | "decimal");
                    if !unsigned && !signed {
                        return None;
                    }
                    unit_literal_sign(&children[3]).filter(|&s| s > 0 || signed)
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

// =============================================================================
// 24. `dotnet_style_readonly_field` (IDE0044)
// =============================================================================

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

// =============================================================================
// 25. `dotnet_style_explicit_tuple_names` (IDE0033)
// =============================================================================

