use crate::{SyntaxKind, SyntaxToken, SyntaxTrivia, TextRange};

const MAX_INTERPOLATION_DEPTH: usize = 32;

/// Tokenizes C# source text into `SyntaxToken`s with attached leading/trailing trivia.
///
/// Follows Roslyn's trivia attachment rules:
/// - Horizontal whitespace, inline comments, and the first end-of-line after a token
///   attach as `trailing_trivia` of that token.
/// - Everything on subsequent lines before the next token attaches as `leading_trivia`
///   of the next token (or the terminal `Eof` token).
pub fn tokenize(source: &str) -> Vec<SyntaxToken> {
    tokenize_with_symbols(source, None)
}

/// A top-level interpolation hole of an interpolated string token (`$"..{x,5:N2}.."`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterpolationHole {
    /// Offset just after the opening brace(s).
    pub start: usize,
    /// Offset where the expression ends: the alignment `,`, the format `:` or the closing
    /// brace(s).
    pub expression_end: usize,
    /// Offset of the closing brace(s).
    pub close: usize,
}

/// The top-level interpolation holes of the text of an interpolated string token, with
/// offsets into `text`. Returns nothing for other tokens.
pub fn interpolation_holes(text: &str) -> Vec<InterpolationHole> {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut dollars = 0;
    let mut verbatim = false;
    loop {
        match bytes.get(i) {
            Some(b'$') => dollars += 1,
            Some(b'@') => verbatim = true,
            _ => break,
        }
        i += 1;
    }
    let mut holes = Vec::new();
    if dollars == 0 {
        return holes;
    }
    let quotes = bytes[i..].iter().take_while(|&&b| b == b'"').count();
    let mut lexer = Lexer::new(text);
    if quotes >= 3 && !verbatim {
        lexer.pos = i + quotes;
        while !lexer.is_eof() {
            if lexer.peek() == Some(b'{') {
                let run_start = lexer.pos;
                while lexer.peek() == Some(b'{') {
                    lexer.pos += 1;
                }
                if lexer.pos - run_start >= dollars {
                    let start = lexer.pos;
                    let (expression_end, close) = lexer.lex_raw_interpolation_hole(dollars, 1);
                    let expression_end = alignment_comma(text, start, expression_end, close);
                    holes.push(InterpolationHole { start, expression_end, close });
                }
                continue;
            }
            if lexer.peek() == Some(b'"') {
                let run_start = lexer.pos;
                while lexer.peek() == Some(b'"') {
                    lexer.pos += 1;
                }
                if lexer.pos - run_start >= quotes {
                    break;
                }
            } else {
                lexer.advance_char();
            }
        }
        return holes;
    }
    if dollars != 1 || quotes == 0 {
        return holes;
    }
    lexer.pos = i + 1;
    while let Some(b) = lexer.peek() {
        if b == b'{' {
            if lexer.peek_n(1) == Some(b'{') {
                lexer.pos += 2;
            } else {
                lexer.pos += 1;
                let start = lexer.pos;
                let (expression_end, close) = lexer.lex_interpolated_hole(verbatim, 1);
                let expression_end = alignment_comma(text, start, expression_end, close);
                holes.push(InterpolationHole { start, expression_end, close });
            }
        } else if b == b'}' {
            lexer.pos += if lexer.peek_n(1) == Some(b'}') { 2 } else { 1 };
        } else if verbatim {
            if b == b'"' {
                lexer.pos += 1;
                if lexer.peek() == Some(b'"') {
                    lexer.pos += 1;
                } else {
                    break;
                }
            } else {
                lexer.advance_char();
            }
        } else if b == b'\\' {
            lexer.pos += 1;
            if lexer.peek().is_some_and(|n| n != b'\r' && n != b'\n') {
                lexer.advance_char();
            }
        } else if b == b'"' || b == b'\r' || b == b'\n' {
            break;
        } else {
            lexer.advance_char();
        }
    }
    holes
}

/// The end of a hole's expression when the lexer stopped it at a top-level `,`. Roslyn's lexer
/// only finds the hole's format `:` and closing brace; its parser reads the expression and
/// takes a `,` after it as the alignment. A comma between type arguments
/// (`{F<A, B>()}`) is part of the expression, so the hole is read again with the parser
/// when the text before the comma has a `<`.
fn alignment_comma(text: &str, start: usize, expression_end: usize, close: usize) -> usize {
    if text.as_bytes().get(expression_end) != Some(&b',')
        || !text[start..expression_end].contains('<')
    {
        return expression_end;
    }
    match crate::parser::interpolation_expression_end(&text[start..close]) {
        Some(end) if start + end > expression_end => start + end,
        _ => expression_end,
    }
}

/// Tokenizes C# source like [`tokenize`], optionally evaluating preprocessor
/// conditionals against a set of defined symbols.
///
/// With `Some(symbols)`, `#if`/`#elif`/`#else`/`#endif` are evaluated exactly like the C#
/// compiler (honoring `#define`/`#undef`), and every line of an inactive branch is
/// emitted as [`SyntaxKind::DisabledText`] trivia instead of tokens. With `None`, all
/// branches are tokenized (the historical behavior used for whole-file analysis).
pub fn tokenize_with_symbols(source: &str, symbols: Option<&[String]>) -> Vec<SyntaxToken> {
    tokenize_with_directives(source, symbols).0
}

/// [`tokenize_with_symbols`], with the [`BranchDirectives`] it evaluated on the way (empty
/// without symbols).
pub(crate) fn tokenize_with_directives(
    source: &str,
    symbols: Option<&[String]>,
) -> (Vec<SyntaxToken>, BranchDirectives) {
    let mut lexer = Lexer::new(source);
    lexer.pp = symbols.map(|s| Preprocessor::new(s.iter().cloned().collect()));
    let tokens = lex_all(&mut lexer);
    let directives = lexer
        .pp
        .map(|pp| BranchDirectives {
            taken: pp.taken_branches,
            bad: pp.bad_directives,
        })
        .unwrap_or_default();
    (tokens, directives)
}

/// What Roslyn's directive parser makes of the branching and region directives of a source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchDirectives {
    /// Start offsets of the `#if`, `#elif` and `#else` directives whose branch is taken
    /// (Roslyn's `BranchingDirectiveTriviaSyntax.BranchTaken`), in order.
    pub taken: Vec<usize>,
    /// Start offsets of the `#elif`, `#else`, `#endif` and `#endregion` directives that are
    /// bad directives (`BadDirectiveTrivia`) because they do not close the innermost open
    /// `#if` group or `#region` (see `Preprocessor::process`), in order.
    pub bad: Vec<usize>,
}

/// The [`BranchDirectives`] of `source` for `symbols`.
pub fn branch_directives(source: &str, symbols: &[String]) -> BranchDirectives {
    tokenize_with_directives(source, Some(symbols)).1
}

fn lex_all(lexer: &mut Lexer<'_>) -> Vec<SyntaxToken> {
    let source = lexer.src;
    let mut tokens = Vec::new();

    loop {
        let leading_trivia = lexer.lex_leading_trivia();
        let start = lexer.pos;

        if lexer.is_eof() {
            tokens.push(SyntaxToken {
                kind: SyntaxKind::Eof,
                text: String::new(),
                range: TextRange::new(start, start),
                leading_trivia,
                trailing_trivia: Vec::new(),
            });
            break;
        }

        let kind = lexer.lex_token();
        let end = lexer.pos;
        debug_assert!(end > start, "lexer must always make forward progress");
        let text = source[start..end].to_string();
        let trailing_trivia = lexer.lex_trailing_trivia();

        tokens.push(SyntaxToken {
            kind,
            text,
            range: TextRange::new(start, end),
            leading_trivia,
            trailing_trivia,
        });
    }

    tokens
}

struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    at_line_start: bool,
    pp: Option<Preprocessor>,
}

/// One open `#if` group or `#region`.
#[derive(Debug, Clone, Copy)]
struct ConditionalFrame {
    /// A `#region` (it does not change which code is active).
    region: bool,
    /// Whether the enclosing region is active.
    parent_active: bool,
    /// Whether some branch of this group has already been taken.
    taken: bool,
    /// Whether the current branch is active.
    active: bool,
    /// Whether the group's `#else` was seen.
    in_else: bool,
}

/// Evaluates preprocessor conditionals the way the C# compiler does.
#[derive(Debug, Clone)]
struct Preprocessor {
    symbols: std::collections::HashSet<String>,
    /// Open `#if` groups and `#region`s (active or not), innermost last: Roslyn's
    /// `DirectiveStack`.
    stack: Vec<ConditionalFrame>,
    /// Start offsets of the branching directives whose branch was taken.
    taken_branches: Vec<usize>,
    /// Start offsets of the bad `#elif`, `#else`, `#endif` and `#endregion` directives.
    bad_directives: Vec<usize>,
}

impl Preprocessor {
    fn new(symbols: std::collections::HashSet<String>) -> Self {
        Self {
            symbols,
            stack: Vec::new(),
            taken_branches: Vec::new(),
            bad_directives: Vec::new(),
        }
    }

    fn active(&self) -> bool {
        self.stack.last().is_none_or(|f| f.active)
    }

    /// Updates the conditional state for one directive line (text starting at `#`, at
    /// offset `start`). Like Roslyn's `DirectiveParser`, `#if` groups and regions must
    /// nest: `#elif`, `#else` and `#endif` only apply when the innermost open directive is
    /// an `#if` group (`#elif`/`#else` not after its `#else`), `#endregion` when it is a
    /// `#region`; otherwise they are bad directives and change nothing, so an `#endif`
    /// after a `#region` opened in an inactive branch leaves the rest of the file inactive.
    fn process(&mut self, start: usize, directive: &str) {
        let body = directive.trim_start_matches('#').trim_start();
        let keyword_end = body
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(body.len());
        let keyword = &body[..keyword_end];
        let rest = strip_directive_comment(&body[keyword_end..]);
        let top = self.stack.last().copied();
        let open_branch = top.is_some_and(|f| !f.region && !f.in_else);
        let mut valid = true;
        match keyword {
            "if" => {
                let parent_active = self.active();
                let value = parent_active && self.eval(rest);
                self.stack.push(ConditionalFrame {
                    region: false,
                    parent_active,
                    taken: value,
                    active: value,
                    in_else: false,
                });
            }
            "elif" if open_branch => {
                let value_needed = top.is_some_and(|f| f.parent_active && !f.taken);
                let value = value_needed && self.eval(rest);
                if let Some(frame) = self.stack.last_mut() {
                    frame.active = value;
                    frame.taken |= value;
                }
            }
            "else" if open_branch => {
                if let Some(frame) = self.stack.last_mut() {
                    frame.active = frame.parent_active && !frame.taken;
                    frame.taken = true;
                    frame.in_else = true;
                }
            }
            "endif" if top.is_some_and(|f| !f.region) => {
                self.stack.pop();
            }
            "region" => {
                let active = self.active();
                self.stack.push(ConditionalFrame {
                    region: true,
                    parent_active: active,
                    taken: active,
                    active,
                    in_else: false,
                });
            }
            "endregion" if top.is_some_and(|f| f.region) => {
                self.stack.pop();
            }
            "elif" | "else" | "endif" | "endregion" => {
                valid = false;
                self.bad_directives.push(start);
            }
            _ => {}
        }
        if valid
            && matches!(keyword, "if" | "elif" | "else")
            && self.stack.last().is_some_and(|f| f.active)
        {
            self.taken_branches.push(start);
        }
        match keyword {
            "define" if self.active() => {
                if let Some(name) = rest.split_whitespace().next() {
                    self.symbols.insert(name.to_string());
                }
            }
            "undef" if self.active() => {
                if let Some(name) = rest.split_whitespace().next() {
                    self.symbols.remove(name);
                }
            }
            _ => {}
        }
    }

    fn eval(&self, expr: &str) -> bool {
        let tokens = tokenize_pp_expression(expr);
        let mut pos = 0;
        let value = self.eval_or(&tokens, &mut pos);
        value.unwrap_or(false)
    }

    fn eval_or(&self, t: &[String], pos: &mut usize) -> Option<bool> {
        let mut value = self.eval_and(t, pos)?;
        while t.get(*pos).is_some_and(|s| s == "||") {
            *pos += 1;
            let rhs = self.eval_and(t, pos)?;
            value = value || rhs;
        }
        Some(value)
    }

    fn eval_and(&self, t: &[String], pos: &mut usize) -> Option<bool> {
        let mut value = self.eval_equality(t, pos)?;
        while t.get(*pos).is_some_and(|s| s == "&&") {
            *pos += 1;
            let rhs = self.eval_equality(t, pos)?;
            value = value && rhs;
        }
        Some(value)
    }

    fn eval_equality(&self, t: &[String], pos: &mut usize) -> Option<bool> {
        let mut value = self.eval_unary(t, pos)?;
        while let Some(op) = t.get(*pos).filter(|s| *s == "==" || *s == "!=") {
            let is_eq = op == "==";
            *pos += 1;
            let rhs = self.eval_unary(t, pos)?;
            value = if is_eq { value == rhs } else { value != rhs };
        }
        Some(value)
    }

    fn eval_unary(&self, t: &[String], pos: &mut usize) -> Option<bool> {
        let tok = t.get(*pos)?;
        *pos += 1;
        match tok.as_str() {
            "!" => self.eval_unary(t, pos).map(|v| !v),
            "(" => {
                let value = self.eval_or(t, pos)?;
                if t.get(*pos).is_some_and(|s| s == ")") {
                    *pos += 1;
                }
                Some(value)
            }
            "true" => Some(true),
            "false" => Some(false),
            name => Some(self.symbols.contains(name)),
        }
    }
}

/// Removes a trailing `// comment` from a directive's argument text.
fn strip_directive_comment(text: &str) -> &str {
    match text.find("//") {
        Some(idx) => text[..idx].trim(),
        None => text.trim(),
    }
}

fn tokenize_pp_expression(expr: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = expr.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '(' || c == ')' {
            out.push(c.to_string());
            i += 1;
        } else if (c == '&' || c == '|' || c == '=') && chars.get(i + 1) == Some(&c) {
            out.push(format!("{c}{c}"));
            i += 2;
        } else if c == '!' && chars.get(i + 1) == Some(&'=') {
            out.push("!=".to_string());
            i += 2;
        } else if c == '!' {
            out.push("!".to_string());
            i += 1;
        } else {
            let start = i;
            while i < chars.len()
                && !chars[i].is_whitespace()
                && !matches!(chars[i], '(' | ')' | '!' | '&' | '|' | '=')
            {
                i += 1;
            }
            if i == start {
                i += 1;
                continue;
            }
            out.push(chars[start..i].iter().collect());
        }
    }
    out
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            at_line_start: true,
            pp: None,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_n(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek_char(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn advance_char(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn lex_leading_trivia(&mut self) -> Vec<SyntaxTrivia> {
        let mut out = Vec::new();
        while !self.is_eof() {
            if let Some(trivia) = self.try_lex_trivia(true) {
                out.push(trivia);
            } else {
                break;
            }
        }
        out
    }

    fn lex_trailing_trivia(&mut self) -> Vec<SyntaxTrivia> {
        let mut out = Vec::new();
        while !self.is_eof() {
            let Some(trivia) = self.try_lex_trivia(false) else {
                break;
            };
            let is_eol = trivia.kind == SyntaxKind::EndOfLine;
            out.push(trivia);
            if is_eol {
                break;
            }
        }
        out
    }

    fn try_lex_trivia(&mut self, allow_preprocessor: bool) -> Option<SyntaxTrivia> {
        let start = self.pos;
        let b = self.peek()?;

        // Inactive preprocessor branch: every line up to the next directive is disabled text.
        if allow_preprocessor
            && self.at_line_start
            && self.pp.as_ref().is_some_and(|pp| !pp.active())
            && !self.line_starts_with_directive()
        {
            self.skip_disabled_lines();
            return Some(self.make_trivia(SyntaxKind::DisabledText, start));
        }

        // Horizontal whitespace (spaces, tabs, form feed, vertical tab, Unicode Zs)
        if is_horizontal_whitespace_start(self.rest()) {
            while let Some(ch) = self.peek_char() {
                if is_horizontal_whitespace(ch) {
                    self.pos += ch.len_utf8();
                } else {
                    break;
                }
            }
            return Some(self.make_trivia(SyntaxKind::Whitespace, start));
        }

        // End of line (\r\n, \n, \r, Unicode line separators)
        if b == b'\r' || b == b'\n' {
            if b == b'\r' && self.peek_n(1) == Some(b'\n') {
                self.pos += 2;
            } else {
                self.pos += 1;
            }
            self.at_line_start = true;
            return Some(self.make_trivia(SyntaxKind::EndOfLine, start));
        }
        if let Some(ch @ ('\u{0085}' | '\u{2028}' | '\u{2029}')) = self.peek_char() {
            self.pos += ch.len_utf8();
            self.at_line_start = true;
            return Some(self.make_trivia(SyntaxKind::EndOfLine, start));
        }

        // Single-line and XML doc comments
        if b == b'/' && self.peek_n(1) == Some(b'/') {
            let is_xml = self.peek_n(2) == Some(b'/') && self.peek_n(3) != Some(b'/');
            self.pos += 2;
            self.skip_to_eol();
            self.at_line_start = false;
            let kind = if is_xml {
                SyntaxKind::XmlDocComment
            } else {
                SyntaxKind::SingleLineComment
            };
            return Some(self.make_trivia(kind, start));
        }

        // Multi-line comment
        if b == b'/' && self.peek_n(1) == Some(b'*') {
            self.skip_multiline_comment();
            self.at_line_start = false;
            return Some(self.make_trivia(SyntaxKind::MultiLineComment, start));
        }

        // Preprocessor directive at start of line (optionally preceded by horizontal whitespace)
        if allow_preprocessor && self.at_line_start && b == b'#' {
            self.skip_to_eol();
            self.at_line_start = false;
            if let Some(pp) = self.pp.as_mut() {
                pp.process(start, &self.src[start..self.pos]);
            }
            return Some(self.make_trivia(SyntaxKind::PreprocessorDirective, start));
        }

        // A `#` after other text on its line (`F(a #, b);`): Roslyn's lexer still reads a
        // directive there (`LexDirectiveAndExcludedTrivia` with `isAfterNonWhitespaceOnLine`),
        // a bad directive that takes the rest of the line, in leading or trailing trivia.
        if b == b'#' && !self.at_line_start {
            self.skip_to_eol();
            return Some(self.make_trivia(SyntaxKind::PreprocessorDirective, start));
        }

        None
    }

    /// Returns `true` when the current line is a preprocessor directive. Like Roslyn's
    /// lexer (`LexDisabledText`), an inactive branch ends at every line whose first
    /// non-whitespace character is `#`: `#region`, `#pragma` and even a lone `#` inside it
    /// are directives (parsed but not applied), not disabled text.
    fn line_starts_with_directive(&self) -> bool {
        self.rest()
            .trim_start_matches(|c: char| is_horizontal_whitespace(c) || c == '\u{feff}')
            .starts_with('#')
    }

    /// Consumes whole lines (including their line breaks) until the next line that starts
    /// with a preprocessor directive, or the end of input.
    fn skip_disabled_lines(&mut self) {
        loop {
            self.skip_to_eol();
            if self.is_eof() {
                break;
            }
            // Consume the line break.
            if self.peek() == Some(b'\r') && self.peek_n(1) == Some(b'\n') {
                self.pos += 2;
            } else {
                self.advance_char();
            }
            self.at_line_start = true;
            if self.is_eof() || self.line_starts_with_directive() {
                break;
            }
        }
    }

    fn skip_to_eol(&mut self) {
        while let Some(b) = self.peek() {
            if b == b'\r' || b == b'\n' {
                break;
            }
            if !b.is_ascii()
                && matches!(self.peek_char(), Some('\u{0085}' | '\u{2028}' | '\u{2029}'))
            {
                break;
            }
            self.advance_char();
        }
    }

    fn skip_multiline_comment(&mut self) {
        self.pos += 2; // "/*"
        while !self.is_eof() {
            if self.peek() == Some(b'*') && self.peek_n(1) == Some(b'/') {
                self.pos += 2;
                break;
            }
            self.advance_char();
        }
    }

    fn make_trivia(&self, kind: SyntaxKind, start: usize) -> SyntaxTrivia {
        SyntaxTrivia {
            kind,
            text: self.src[start..self.pos].to_string(),
            range: TextRange::new(start, self.pos),
        }
    }

    fn lex_token(&mut self) -> SyntaxKind {
        self.at_line_start = false;
        let b = self.bytes[self.pos];

        // 1. Raw string literals ("""...""" or $$"""...""")
        if self.try_lex_raw_string(0) {
            return SyntaxKind::StringLiteral;
        }

        // 2. Normal, verbatim, interpolated, and verbatim-interpolated strings
        if self.try_lex_string(0) {
            return SyntaxKind::StringLiteral;
        }

        // 3. Character literal
        if b == b'\'' {
            self.lex_char_literal();
            return SyntaxKind::CharLiteral;
        }

        // 4. Numeric literals (including leading-dot floats like `.5` and `.5e-3f`)
        if b.is_ascii_digit() || (b == b'.' && self.peek_n(1).is_some_and(|n| n.is_ascii_digit())) {
            self.lex_numeric_literal();
            return SyntaxKind::NumericLiteral;
        }

        // 5. Verbatim identifier (@class, @event, @unicodeIdent)
        if b == b'@' && self.is_ident_start_at(self.pos + 1) {
            self.pos += 1;
            self.consume_ident_chars();
            return SyntaxKind::Identifier;
        }

        // 6. Normal identifier, reserved keyword, or contextual keyword
        if self.is_ident_start_at(self.pos) {
            let start = self.pos;
            self.consume_ident_chars();
            let text = &self.src[start..self.pos];
            return if SyntaxKind::is_reserved_keyword(text) {
                SyntaxKind::Keyword
            } else if SyntaxKind::is_contextual_keyword(text) {
                SyntaxKind::ContextualKeyword
            } else {
                SyntaxKind::Identifier
            };
        }

        // 7. Multi-character operators (longest match first)
        if let Some(len) = self.match_multi_char_operator() {
            self.pos += len;
            return SyntaxKind::Operator;
        }

        // 8. Single-character punctuation & operators
        match b {
            b'{' => {
                self.pos += 1;
                SyntaxKind::OpenBrace
            }
            b'}' => {
                self.pos += 1;
                SyntaxKind::CloseBrace
            }
            b'(' => {
                self.pos += 1;
                SyntaxKind::OpenParen
            }
            b')' => {
                self.pos += 1;
                SyntaxKind::CloseParen
            }
            b'[' => {
                self.pos += 1;
                SyntaxKind::OpenBracket
            }
            b']' => {
                self.pos += 1;
                SyntaxKind::CloseBracket
            }
            b';' => {
                self.pos += 1;
                SyntaxKind::Semicolon
            }
            b',' => {
                self.pos += 1;
                SyntaxKind::Comma
            }
            b'.' => {
                self.pos += 1;
                SyntaxKind::Dot
            }
            b':' => {
                self.pos += 1;
                SyntaxKind::Colon
            }
            b'=' | b'+' | b'-' | b'*' | b'/' | b'%' | b'!' | b'<' | b'>' | b'&' | b'|' | b'^'
            | b'~' | b'?' => {
                self.pos += 1;
                SyntaxKind::Operator
            }
            _ => {
                self.advance_char();
                SyntaxKind::Unknown
            }
        }
    }

    fn match_multi_char_operator(&self) -> Option<usize> {
        let rest = self.bytes.get(self.pos..)?;
        if rest.starts_with(b">>>=") {
            return Some(4);
        }
        if rest.starts_with(b"<<=")
            || rest.starts_with(b">>=")
            || rest.starts_with(b">>>")
            || rest.starts_with(b"??=")
        {
            return Some(3);
        }
        if rest.len() >= 2 {
            match (rest[0], rest[1]) {
                (b'=', b'=' | b'>')
                | (b'!', b'=')
                | (b'<', b'=' | b'<')
                | (b'>', b'=' | b'>')
                | (b'&', b'&' | b'=')
                | (b'|', b'|' | b'=')
                | (b'+', b'+' | b'=')
                | (b'-', b'-' | b'=' | b'>')
                | (b'*' | b'/' | b'%' | b'^', b'=')
                | (b'?', b'?' | b'.' | b'[')
                | (b':', b':')
                | (b'.', b'.') => return Some(2),
                _ => {}
            }
        }
        None
    }

    fn lex_char_literal(&mut self) {
        self.pos += 1; // opening '\''
        while let Some(b) = self.peek() {
            if b == b'\r' || b == b'\n' {
                break;
            }
            if b == b'\\' {
                self.pos += 1;
                if let Some(next) = self.peek()
                    && next != b'\r'
                    && next != b'\n'
                {
                    self.advance_char();
                }
            } else if b == b'\'' {
                self.pos += 1;
                break;
            } else {
                self.advance_char();
            }
        }
    }

    fn lex_numeric_literal(&mut self) {
        // Hexadecimal literal: 0x... / 0X...
        if self.peek() == Some(b'0') && matches!(self.peek_n(1), Some(b'x' | b'X')) {
            self.pos += 2;
            while matches!(self.peek(), Some(b) if b.is_ascii_hexdigit() || b == b'_') {
                self.pos += 1;
            }
            self.consume_integer_suffix();
            return;
        }

        // Binary literal: 0b... / 0B...
        if self.peek() == Some(b'0') && matches!(self.peek_n(1), Some(b'b' | b'B')) {
            self.pos += 2;
            while matches!(self.peek(), Some(b'0' | b'1' | b'_')) {
                self.pos += 1;
            }
            self.consume_integer_suffix();
            return;
        }

        // Decimal integer or floating-point literal
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            while matches!(self.peek(), Some(b) if b.is_ascii_digit() || b == b'_') {
                self.pos += 1;
            }
        } else {
            while matches!(self.peek(), Some(b) if b.is_ascii_digit() || b == b'_') {
                self.pos += 1;
            }
            // Fractional part: only consume '.' if immediately followed by a digit
            // (so `1.ToString()` and `1..5` are not mislexed as floats).
            if self.peek() == Some(b'.') && self.peek_n(1).is_some_and(|n| n.is_ascii_digit()) {
                is_float = true;
                self.pos += 1;
                while matches!(self.peek(), Some(b) if b.is_ascii_digit() || b == b'_') {
                    self.pos += 1;
                }
            }
        }

        // Exponent part: e/E [+-]? digits
        if matches!(self.peek(), Some(b'e' | b'E')) {
            let has_sign = matches!(self.peek_n(1), Some(b'+' | b'-'));
            let digit_offset = if has_sign { 2 } else { 1 };
            if self
                .peek_n(digit_offset)
                .is_some_and(|n| n.is_ascii_digit() || n == b'_')
            {
                is_float = true;
                self.pos += digit_offset;
                while matches!(self.peek(), Some(b) if b.is_ascii_digit() || b == b'_') {
                    self.pos += 1;
                }
            }
        }

        // Type suffix
        if is_float {
            if matches!(self.peek(), Some(b'f' | b'F' | b'd' | b'D' | b'm' | b'M')) {
                self.pos += 1;
            }
        } else if matches!(self.peek(), Some(b'f' | b'F' | b'd' | b'D' | b'm' | b'M')) {
            self.pos += 1;
        } else {
            self.consume_integer_suffix();
        }
    }

    fn consume_integer_suffix(&mut self) {
        match (self.peek(), self.peek_n(1)) {
            (Some(b'u' | b'U'), Some(b'l' | b'L')) | (Some(b'l' | b'L'), Some(b'u' | b'U')) => {
                self.pos += 2;
            }
            (Some(b'u' | b'U' | b'l' | b'L'), _) => {
                self.pos += 1;
            }
            _ => {}
        }
    }

    fn is_ident_start_at(&self, idx: usize) -> bool {
        let Some(rest) = self.src.get(idx..) else {
            return false;
        };
        let Some(ch) = rest.chars().next() else {
            return false;
        };
        if ch == '\\' {
            return rest.starts_with("\\u") || rest.starts_with("\\U");
        }
        is_ident_start_char(ch)
    }

    fn consume_ident_chars(&mut self) {
        if self.peek() == Some(b'\\') {
            self.consume_unicode_escape();
        } else if let Some(ch) = self.peek_char() {
            self.pos += ch.len_utf8();
        }
        while !self.is_eof() {
            if self.peek() == Some(b'\\')
                && (self.rest().starts_with("\\u") || self.rest().starts_with("\\U"))
            {
                self.consume_unicode_escape();
            } else if let Some(ch) = self.peek_char()
                && is_ident_continue_char(ch)
            {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    fn consume_unicode_escape(&mut self) {
        let hex_len = if self.rest().starts_with("\\U") {
            8
        } else if self.rest().starts_with("\\u") {
            4
        } else {
            return;
        };
        self.pos += 2;
        for _ in 0..hex_len {
            if self.peek().is_some_and(|b| b.is_ascii_hexdigit()) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn try_lex_raw_string(&mut self, depth: usize) -> bool {
        let start = self.pos;
        let mut idx = start;
        while self.bytes.get(idx) == Some(&b'$') {
            idx += 1;
        }
        let dollar_count = idx - start;
        let quote_start = idx;
        while self.bytes.get(idx) == Some(&b'"') {
            idx += 1;
        }
        let quote_count = idx - quote_start;
        if quote_count < 3 {
            return false;
        }

        self.pos = idx;
        while !self.is_eof() {
            // Raw interpolated hole: `dollar_count` or more `{` starts an interpolation
            if dollar_count > 0 && depth < MAX_INTERPOLATION_DEPTH && self.peek() == Some(b'{') {
                let brace_start = self.pos;
                while self.peek() == Some(b'{') {
                    self.pos += 1;
                }
                if self.pos - brace_start >= dollar_count {
                    self.lex_raw_interpolation_hole(dollar_count, depth + 1);
                }
                continue;
            }

            if self.peek() == Some(b'"') {
                let run_start = self.pos;
                while self.peek() == Some(b'"') {
                    self.pos += 1;
                }
                if self.pos - run_start >= quote_count {
                    if dollar_count == 0 {
                        self.try_consume_utf8_suffix();
                    }
                    return true;
                }
            } else {
                self.advance_char();
            }
        }
        true
    }

    /// Scans a raw interpolation hole after its opening braces. Returns the offset where the
    /// expression ends (alignment `,`, format `:` or closing braces) and the offset of the
    /// closing braces.
    fn lex_raw_interpolation_hole(&mut self, dollar_count: usize, depth: usize) -> (usize, usize) {
        let mut brace_depth: usize = 0;
        let mut paren_depth: usize = 0;
        let mut bracket_depth: usize = 0;
        let mut expr_end: Option<usize> = None;

        while !self.is_eof() {
            if depth < MAX_INTERPOLATION_DEPTH
                && (self.try_lex_raw_string(depth) || self.try_lex_string(depth))
            {
                continue;
            }
            match self.peek() {
                Some(b'\'') => self.lex_char_literal(),
                Some(b'/') if self.peek_n(1) == Some(b'/') => self.skip_to_eol(),
                Some(b'/') if self.peek_n(1) == Some(b'*') => self.skip_multiline_comment(),
                Some(b'(') => {
                    paren_depth += 1;
                    self.pos += 1;
                }
                Some(b')') => {
                    paren_depth = paren_depth.saturating_sub(1);
                    self.pos += 1;
                }
                Some(b'[') => {
                    bracket_depth += 1;
                    self.pos += 1;
                }
                Some(b']') => {
                    bracket_depth = bracket_depth.saturating_sub(1);
                    self.pos += 1;
                }
                Some(b'{') => {
                    brace_depth += 1;
                    self.pos += 1;
                }
                Some(b',') if brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 => {
                    expr_end.get_or_insert(self.pos);
                    self.pos += 1;
                }
                Some(b':')
                    if brace_depth == 0
                        && paren_depth == 0
                        && bracket_depth == 0
                        && self.peek_n(1) != Some(b':') =>
                {
                    // Format specifier inside raw interpolated string: scan until closing `}` run
                    let expr_end = *expr_end.get_or_insert(self.pos);
                    self.pos += 1;
                    while !self.is_eof() {
                        if self.peek() == Some(b'}') {
                            let run_start = self.pos;
                            while self.peek() == Some(b'}') && self.pos - run_start < dollar_count {
                                self.pos += 1;
                            }
                            if self.pos - run_start == dollar_count {
                                return (expr_end, run_start);
                            }
                        } else {
                            self.advance_char();
                        }
                    }
                    return (expr_end, self.pos);
                }
                Some(b'}') => {
                    if brace_depth > 0 {
                        brace_depth -= 1;
                        self.pos += 1;
                    } else if paren_depth == 0 && bracket_depth == 0 {
                        let mut count = 0;
                        while self.peek_n(count) == Some(b'}') && count < dollar_count {
                            count += 1;
                        }
                        if count == dollar_count {
                            let close = self.pos;
                            self.pos += dollar_count;
                            return (expr_end.unwrap_or(close), close);
                        }
                        self.pos += 1;
                    } else {
                        self.pos += 1;
                    }
                }
                _ => {
                    self.advance_char();
                }
            }
        }
        (expr_end.unwrap_or(self.pos), self.pos)
    }

    fn try_lex_string(&mut self, depth: usize) -> bool {
        let rest = self.rest();
        let (prefix_len, is_verbatim, is_interpolated) =
            if rest.starts_with("$@\"") || rest.starts_with("@$\"") {
                (3, true, true)
            } else if rest.starts_with("@\"") {
                (2, true, false)
            } else if rest.starts_with("$\"") {
                (2, false, true)
            } else if rest.starts_with('"') {
                (1, false, false)
            } else {
                return false;
            };

        self.pos += prefix_len;

        if !is_interpolated {
            self.lex_simple_string_body(is_verbatim);
            self.try_consume_utf8_suffix();
            return true;
        }

        // Interpolated string body ($"...", $@"...", @$"...")
        while let Some(b) = self.peek() {
            if b == b'{' {
                if self.peek_n(1) == Some(b'{') {
                    self.pos += 2; // escaped "{{"
                } else {
                    self.pos += 1;
                    if depth < MAX_INTERPOLATION_DEPTH {
                        self.lex_interpolated_hole(is_verbatim, depth + 1);
                    }
                }
            } else if b == b'}' {
                if self.peek_n(1) == Some(b'}') {
                    self.pos += 2; // escaped "}}"
                } else {
                    self.pos += 1;
                }
            } else if is_verbatim {
                if b == b'"' {
                    self.pos += 1;
                    if self.peek() == Some(b'"') {
                        self.pos += 1; // escaped ""
                    } else {
                        break;
                    }
                } else {
                    self.advance_char();
                }
            } else if b == b'\\' {
                self.pos += 1;
                if let Some(next) = self.peek()
                    && next != b'\r'
                    && next != b'\n'
                {
                    self.advance_char();
                }
            } else if b == b'"' {
                self.pos += 1;
                break;
            } else if b == b'\r' || b == b'\n' {
                // Unterminated non-verbatim interpolated string: stop before newline
                break;
            } else {
                self.advance_char();
            }
        }

        true
    }

    fn lex_simple_string_body(&mut self, is_verbatim: bool) {
        while let Some(b) = self.peek() {
            if is_verbatim {
                if b == b'"' {
                    self.pos += 1;
                    if self.peek() == Some(b'"') {
                        self.pos += 1;
                    } else {
                        break;
                    }
                } else {
                    self.advance_char();
                }
            } else if b == b'\\' {
                self.pos += 1;
                if let Some(next) = self.peek()
                    && next != b'\r'
                    && next != b'\n'
                {
                    self.advance_char();
                }
            } else if b == b'"' {
                self.pos += 1;
                break;
            } else if b == b'\r' || b == b'\n' {
                // Unterminated regular string: recover at line boundary
                break;
            } else {
                self.advance_char();
            }
        }
    }

    /// Scans an interpolation hole after its `{`. Returns the offset where the expression
    /// ends (alignment `,`, format `:` or `}`) and the offset of the closing `}`.
    fn lex_interpolated_hole(&mut self, is_verbatim: bool, depth: usize) -> (usize, usize) {
        let mut brace_depth: usize = 1;
        let mut paren_depth: usize = 0;
        let mut bracket_depth: usize = 0;
        let mut expr_end: Option<usize> = None;

        while !self.is_eof() {
            if depth < MAX_INTERPOLATION_DEPTH
                && (self.try_lex_raw_string(depth) || self.try_lex_string(depth))
            {
                continue;
            }
            match self.peek() {
                Some(b'\'') => self.lex_char_literal(),
                Some(b'/') if self.peek_n(1) == Some(b'/') => self.skip_to_eol(),
                Some(b'/') if self.peek_n(1) == Some(b'*') => self.skip_multiline_comment(),
                Some(b'(') => {
                    paren_depth += 1;
                    self.pos += 1;
                }
                Some(b')') => {
                    paren_depth = paren_depth.saturating_sub(1);
                    self.pos += 1;
                }
                Some(b'[') => {
                    bracket_depth += 1;
                    self.pos += 1;
                }
                Some(b']') => {
                    bracket_depth = bracket_depth.saturating_sub(1);
                    self.pos += 1;
                }
                Some(b'{') => {
                    brace_depth += 1;
                    self.pos += 1;
                }
                Some(b',') if brace_depth == 1 && paren_depth == 0 && bracket_depth == 0 => {
                    expr_end.get_or_insert(self.pos);
                    self.pos += 1;
                }
                Some(b'}') => {
                    let close = self.pos;
                    self.pos += 1;
                    brace_depth -= 1;
                    if brace_depth == 0 {
                        return (expr_end.unwrap_or(close), close);
                    }
                }
                Some(b':')
                    if brace_depth == 1
                        && paren_depth == 0
                        && bracket_depth == 0
                        && self.peek_n(1) != Some(b':') =>
                {
                    // Format specifier clause `:...}`
                    let expr_end = *expr_end.get_or_insert(self.pos);
                    self.pos += 1;
                    while let Some(fb) = self.peek() {
                        if fb == b'}' {
                            let close = self.pos;
                            self.pos += 1;
                            return (expr_end, close);
                        } else if is_verbatim {
                            if fb == b'"' {
                                if self.peek_n(1) == Some(b'"') {
                                    self.pos += 2;
                                } else {
                                    // Unclosed format clause hitting closing quote
                                    return (expr_end, self.pos);
                                }
                            } else {
                                self.advance_char();
                            }
                        } else if fb == b'\\' {
                            self.pos += 1;
                            if let Some(next) = self.peek()
                                && next != b'\r'
                                && next != b'\n'
                            {
                                self.advance_char();
                            }
                        } else if fb == b'"' || fb == b'\r' || fb == b'\n' {
                            return (expr_end, self.pos);
                        } else {
                            self.advance_char();
                        }
                    }
                    return (expr_end, self.pos);
                }
                _ => {
                    self.advance_char();
                }
            }
        }
        (expr_end.unwrap_or(self.pos), self.pos)
    }

    fn try_consume_utf8_suffix(&mut self) {
        if matches!(self.peek(), Some(b'u' | b'U'))
            && self.peek_n(1) == Some(b'8')
            && !self
                .src
                .get(self.pos + 2..)
                .and_then(|s| s.chars().next())
                .is_some_and(is_ident_continue_char)
        {
            self.pos += 2;
        }
    }
}

/// Whether `ch` is C# horizontal whitespace (space, tab, vertical tab, form feed or a
/// Unicode `Zs` character such as U+00A0). Like Roslyn's `SyntaxFacts.IsWhitespace`, a byte
/// order mark (U+FEFF) and ^Z (U+001A) count too.
pub fn is_horizontal_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\x0B' | '\x0C' | '\u{1A}' | '\u{00A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}')
}

fn is_horizontal_whitespace_start(rest: &str) -> bool {
    rest.chars().next().is_some_and(is_horizontal_whitespace)
}

fn is_ident_start_char(ch: char) -> bool {
    ch.is_alphabetic() || ch == '_'
}

fn is_ident_continue_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}
