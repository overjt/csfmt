//! Shared CST indexing, line-mapping, and text-edit utilities for formatter passes.

use csfmt_config::{EndOfLine, FormatOptions};
use csfmt_syntax::{SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken, TextRange};

use crate::TextEdit;

/// Indexed view over a `SyntaxNode` with parent pointers, O(1) delimiter & newline queries,
/// and intrusive O(degree) child iterators.
pub(crate) struct CstIndex<'a> {
    pub nodes: Vec<IndexedNode<'a>>,
    pub tokens: Vec<IndexedToken<'a>>,
    pub eof: Option<&'a SyntaxToken>,
    /// Prefix count of tokens whose body text contains `\n` or `\r` (len = `tokens.len() + 1`).
    tok_nl_prefix: Vec<u32>,
    /// Prefix count of adjacent token pairs `(i, i + 1)` NOT on the same line (len = `tokens.len().max(1)`).
    gap_nl_prefix: Vec<u32>,
}

pub(crate) struct IndexedNode<'a> {
    pub node: &'a SyntaxNode,
    pub kind: SyntaxKind,
    pub parent: Option<usize>,
    /// Inclusive start index in `CstIndex::tokens`.
    pub first_tok: usize,
    /// Exclusive end index in `CstIndex::tokens`.
    pub last_tok: usize,
    first_child_node: Option<usize>,
    next_sibling_node: Option<usize>,
    first_direct_tok: Option<usize>,
    brace_pair: Option<(usize, usize)>,
    /// The `{` of a brace pair whose `}` is missing (see [`CstIndex::unclosed_brace`]).
    unclosed_brace: Option<usize>,
    paren_pair: Option<(usize, usize)>,
    bracket_pair: Option<(usize, usize)>,
    pub in_error: bool,
    pub has_error_descendant: bool,
    pub in_preprocessor_token_tree: bool,
}

pub(crate) struct IndexedToken<'a> {
    pub token: &'a SyntaxToken,
    pub parent: usize,
    next_sibling_tok: Option<usize>,
}

impl<'a> CstIndex<'a> {
    pub fn build(root: &'a SyntaxNode) -> Self {
        let mut index = Self {
            nodes: Vec::new(),
            tokens: Vec::new(),
            eof: None,
            tok_nl_prefix: Vec::new(),
            gap_nl_prefix: Vec::new(),
        };
        index.visit(root, None, false, false);

        let n = index.tokens.len();
        let mut tok_nl_prefix = Vec::with_capacity(n + 1);
        tok_nl_prefix.push(0);
        let mut tok_nl = 0u32;
        for entry in &index.tokens {
            if entry.token.text.contains('\n') || entry.token.text.contains('\r') {
                tok_nl += 1;
            }
            tok_nl_prefix.push(tok_nl);
        }

        let mut gap_nl_prefix = Vec::with_capacity(n.max(1));
        gap_nl_prefix.push(0);
        let mut gap_nl = 0u32;
        for i in 0..n.saturating_sub(1) {
            if !compute_tokens_on_same_line(index.tokens[i].token, index.tokens[i + 1].token) {
                gap_nl += 1;
            }
            gap_nl_prefix.push(gap_nl);
        }

        index.tok_nl_prefix = tok_nl_prefix;
        index.gap_nl_prefix = gap_nl_prefix;

        // A flat pattern holder (`p is A { } or B { }`) can hold several separate brace
        // pairs: its first `{` and last `}` are then not a pair.
        for node_id in 0..index.nodes.len() {
            if !is_flat_pattern_holder(index.nodes[node_id].kind) {
                continue;
            }
            let Some((open, close)) = index.nodes[node_id].brace_pair else {
                continue;
            };
            let mut depth = 0usize;
            let mut matched_close = None;
            for tok_idx in index.direct_child_tokens_iter(node_id) {
                match index.tokens[tok_idx].token.kind {
                    SyntaxKind::OpenBrace if tok_idx >= open => depth += 1,
                    SyntaxKind::CloseBrace if depth > 0 => {
                        depth -= 1;
                        if depth == 0 {
                            matched_close = Some(tok_idx);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if matched_close != Some(close) {
                index.nodes[node_id].brace_pair = None;
            }
        }
        index
    }

    fn visit(
        &mut self,
        node: &'a SyntaxNode,
        parent: Option<usize>,
        parent_in_error: bool,
        parent_in_preproc_tt: bool,
    ) -> usize {
        let kind = node.kind();
        let in_error = parent_in_error || kind == SyntaxKind::Error;
        let is_preproc_tt = kind == SyntaxKind::TokenTree && !is_pointer_token_tree(node);
        let in_preprocessor_token_tree = parent_in_preproc_tt || is_preproc_tt;

        let node_id = self.nodes.len();
        let first_tok = self.tokens.len();
        self.nodes.push(IndexedNode {
            node,
            kind,
            parent,
            first_tok,
            last_tok: first_tok,
            first_child_node: None,
            next_sibling_node: None,
            first_direct_tok: None,
            brace_pair: None,
            unclosed_brace: None,
            paren_pair: None,
            bracket_pair: None,
            in_error,
            has_error_descendant: kind == SyntaxKind::Error,
            in_preprocessor_token_tree,
        });

        let mut last_child_node: Option<usize> = None;
        let mut last_direct_tok: Option<usize> = None;
        let mut open_brace = None;
        let mut close_brace = None;
        let mut open_paren = None;
        let mut close_paren = None;
        let mut open_bracket = None;
        let mut close_bracket = None;
        let mut has_error_desc = kind == SyntaxKind::Error;
        // Whether a member follows the last `}`: in a type declaration, that `}` is skipped
        // (the parser's recovery for a `}` typed before members) and the type's is missing.
        let mut close_brace_before_node = false;

        for child in node.children() {
            match child {
                SyntaxElement::Node(child_node) => {
                    let child_id = self.visit(
                        child_node,
                        Some(node_id),
                        in_error,
                        in_preprocessor_token_tree,
                    );
                    if self.nodes[child_id].has_error_descendant {
                        has_error_desc = true;
                    }
                    close_brace_before_node = close_brace.is_some();
                    if let Some(prev) = last_child_node {
                        self.nodes[prev].next_sibling_node = Some(child_id);
                    } else {
                        self.nodes[node_id].first_child_node = Some(child_id);
                    }
                    last_child_node = Some(child_id);
                }
                SyntaxElement::Token(tok) => {
                    if tok.kind == SyntaxKind::Eof {
                        self.eof = Some(tok);
                    } else {
                        let tok_idx = self.tokens.len();
                        self.tokens.push(IndexedToken {
                            token: tok,
                            parent: node_id,
                            next_sibling_tok: None,
                        });
                        if let Some(prev) = last_direct_tok {
                            self.tokens[prev].next_sibling_tok = Some(tok_idx);
                        } else {
                            self.nodes[node_id].first_direct_tok = Some(tok_idx);
                        }
                        last_direct_tok = Some(tok_idx);

                        match tok.kind {
                            SyntaxKind::OpenBrace if open_brace.is_none() => {
                                open_brace = Some(tok_idx);
                            }
                            SyntaxKind::CloseBrace => {
                                close_brace = Some(tok_idx);
                                close_brace_before_node = false;
                            }
                            SyntaxKind::OpenParen if open_paren.is_none() => {
                                open_paren = Some(tok_idx);
                            }
                            SyntaxKind::CloseParen => close_paren = Some(tok_idx),
                            SyntaxKind::OpenBracket if open_bracket.is_none() => {
                                open_bracket = Some(tok_idx);
                            }
                            SyntaxKind::CloseBracket => close_bracket = Some(tok_idx),
                            _ => {}
                        }
                    }
                }
            }
        }

        let last_tok = self.tokens.len();
        let slot = &mut self.nodes[node_id];
        slot.last_tok = last_tok;
        slot.has_error_descendant = has_error_desc;
        if close_brace_before_node
            && matches!(
                kind,
                SyntaxKind::ClassDeclaration
                    | SyntaxKind::StructDeclaration
                    | SyntaxKind::UnionDeclaration
                    | SyntaxKind::RecordDeclaration
                    | SyntaxKind::InterfaceDeclaration
            )
        {
            close_brace = None;
        }
        match (open_brace, close_brace) {
            (Some(o), Some(c)) => slot.brace_pair = Some((o, c)),
            (Some(o), None) => slot.unclosed_brace = Some(o),
            _ => {}
        }
        if let (Some(o), Some(c)) = (open_paren, close_paren) {
            slot.paren_pair = Some((o, c));
        }
        if let (Some(o), Some(c)) = (open_bracket, close_bracket) {
            slot.bracket_pair = Some((o, c));
        }
        node_id
    }

    /// Writes ancestor node IDs from root down to `node_id` (inclusive) into `buf`.
    pub fn fill_path_from_root(&self, mut node_id: usize, buf: &mut Vec<usize>) {
        buf.clear();
        loop {
            buf.push(node_id);
            match self.nodes[node_id].parent {
                Some(p) => node_id = p,
                None => break,
            }
        }
        buf.reverse();
    }

    pub fn parent_kind(&self, node_id: usize) -> Option<SyntaxKind> {
        self.nodes[node_id].parent.map(|p| self.nodes[p].kind)
    }

    /// Returns `true` if `prev_idx` and `next_idx` (where `next_idx == prev_idx + 1`)
    /// have no `EndOfLine` trivia between them (O(1) via precomputed prefix table).
    pub fn tokens_on_same_line(&self, prev_idx: usize, next_idx: usize) -> bool {
        debug_assert_eq!(prev_idx + 1, next_idx);
        self.gap_nl_prefix[next_idx] == self.gap_nl_prefix[prev_idx]
    }

    /// Returns `true` if there is any comment or preprocessor directive between `prev_idx` and `next_idx`.
    pub fn has_comment_or_directive_between(&self, prev_idx: usize, next_idx: usize) -> bool {
        debug_assert_eq!(prev_idx + 1, next_idx);
        let prev = self.tokens[prev_idx].token;
        let next = self.tokens[next_idx].token;
        prev.trailing_trivia
            .iter()
            .chain(next.leading_trivia.iter())
            .any(|t| {
                matches!(
                    t.kind,
                    SyntaxKind::SingleLineComment
                        | SyntaxKind::MultiLineComment
                        | SyntaxKind::XmlDocComment
                        | SyntaxKind::PreprocessorDirective
                )
            })
    }

    /// Returns `true` if any newline occurs strictly between `start_tok` and `end_tok` (inclusive of token bodies).
    /// Runs in O(1) time via precomputed prefix sums.
    pub fn has_newline_within(&self, start_tok: usize, end_tok: usize) -> bool {
        if start_tok >= end_tok || end_tok >= self.tokens.len() {
            return false;
        }
        self.tok_nl_prefix[end_tok + 1] > self.tok_nl_prefix[start_tok]
            || self.gap_nl_prefix[end_tok] > self.gap_nl_prefix[start_tok]
    }

    /// Whether the node ends with a missing token of Roslyn's tree
    /// ([`SyntaxNode::ends_with_missing_token`]) that is on a later line than its last real
    /// token: the missing token follows that token's trailing trivia, so it starts the line
    /// of the next token and the node spans a line break.
    pub fn ends_with_missing_token_on_a_later_line(&self, node_id: usize) -> bool {
        let node = &self.nodes[node_id];
        node.node.ends_with_missing_token()
            && node.last_tok > node.first_tok
            && self.has_line_break_between(node.last_tok - 1, node.last_tok)
    }

    /// Like [`Self::has_newline_within`], but ignores line breaks inside tokens (multi-line
    /// string literals): only the trivia between `start_tok` and `end_tok` counts.
    pub fn has_line_break_between(&self, start_tok: usize, end_tok: usize) -> bool {
        if start_tok >= end_tok || end_tok >= self.tokens.len() {
            return false;
        }
        self.gap_nl_prefix[end_tok] > self.gap_nl_prefix[start_tok]
    }

    /// Returns `true` if token `tok_idx` is inside a `SyntaxKind::Error` node (O(1)).
    pub fn is_in_error_node(&self, tok_idx: usize) -> bool {
        self.nodes[self.tokens[tok_idx].parent].in_error
    }

    /// Returns `true` if `node_id` or any ancestor is a preprocessor `#else`/`#elif` `TokenTree` (O(1)).
    pub fn is_in_preprocessor_token_tree(&self, node_id: usize) -> bool {
        self.nodes[node_id].in_preprocessor_token_tree
    }

    /// Iterates direct child token indices of `node_id` in source order (O(direct token count)).
    pub fn direct_child_tokens_iter(&self, node_id: usize) -> DirectChildTokensIter<'_> {
        DirectChildTokensIter {
            tokens: &self.tokens,
            curr: self.nodes[node_id].first_direct_tok,
        }
    }

    /// Finds the direct child token indices of `node_id` matching `kind` (O(direct token count)).
    pub fn direct_child_tokens_of_kind(&self, node_id: usize, kind: SyntaxKind) -> Vec<usize> {
        self.direct_child_tokens_iter(node_id)
            .filter(|&tok_idx| self.tokens[tok_idx].token.kind == kind)
            .collect()
    }

    /// Iterates direct child node IDs of `node_id` in source order (O(direct child count)).
    pub fn direct_child_nodes_iter(&self, node_id: usize) -> DirectChildNodesIter<'_> {
        DirectChildNodesIter {
            nodes: &self.nodes,
            curr: self.nodes[node_id].first_child_node,
        }
    }

    /// Returns the direct child node IDs of `node_id` in source order (O(direct child count)).
    pub fn direct_child_nodes(&self, node_id: usize) -> Vec<usize> {
        self.direct_child_nodes_iter(node_id).collect()
    }

    /// Finds the direct child `OpenBrace` and `CloseBrace` token indices of `node_id` (O(1)).
    pub fn brace_pair(&self, node_id: usize) -> Option<(usize, usize)> {
        self.nodes[node_id].brace_pair
    }

    /// The `{` of `node_id` when its `}` is missing: Roslyn's parser puts a zero-width
    /// missing `}` at the end of the node, and its brace rules still apply
    /// (`IsValidBracketOrBracePair` only needs a real `{`). The pair ends before the token
    /// after the node (`nodes[node_id].last_tok`).
    pub fn unclosed_brace(&self, node_id: usize) -> Option<usize> {
        self.nodes[node_id].unclosed_brace
    }

    /// Finds the direct child delimiter pair of `node_id` (O(1) for `()`, `[]`, `{}`).
    pub fn delim_pair(
        &self,
        node_id: usize,
        open_kind: SyntaxKind,
        close_kind: SyntaxKind,
    ) -> Option<(usize, usize)> {
        match (open_kind, close_kind) {
            (SyntaxKind::OpenParen, SyntaxKind::CloseParen) => self.nodes[node_id].paren_pair,
            (SyntaxKind::OpenBracket, SyntaxKind::CloseBracket) => self.nodes[node_id].bracket_pair,
            (SyntaxKind::OpenBrace, SyntaxKind::CloseBrace) => self.nodes[node_id].brace_pair,
            _ => {
                let mut open = None;
                let mut close = None;
                for tok_idx in self.direct_child_tokens_iter(node_id) {
                    let k = self.tokens[tok_idx].token.kind;
                    if k == open_kind && open.is_none() {
                        open = Some(tok_idx);
                    } else if k == close_kind {
                        close = Some(tok_idx);
                    }
                }
                Some((open?, close?))
            }
        }
    }
}

pub(crate) struct DirectChildNodesIter<'a> {
    nodes: &'a [IndexedNode<'a>],
    curr: Option<usize>,
}

impl Iterator for DirectChildNodesIter<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<Self::Item> {
        let id = self.curr?;
        self.curr = self.nodes[id].next_sibling_node;
        Some(id)
    }
}

pub(crate) struct DirectChildTokensIter<'a> {
    tokens: &'a [IndexedToken<'a>],
    curr: Option<usize>,
}

impl Iterator for DirectChildTokensIter<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<Self::Item> {
        let id = self.curr?;
        self.curr = self.tokens[id].next_sibling_tok;
        Some(id)
    }
}

fn is_pointer_token_tree(node: &SyntaxNode) -> bool {
    let children = node.children();
    children.len() == 2 && children[1].as_token().is_some_and(|t| t.text == "*")
}

fn compute_tokens_on_same_line(prev: &SyntaxToken, next: &SyntaxToken) -> bool {
    !prev.has_trailing_newline()
        && !next.has_leading_newline()
        && !prev
            .trailing_trivia
            .iter()
            .chain(next.leading_trivia.iter())
            .any(|t| {
                t.kind == SyntaxKind::MultiLineComment
                    && (t.text.contains('\n') || t.text.contains('\r'))
            })
}

/// Fast byte-offset-to-line index for a source string.
pub(crate) struct LineMap<'a> {
    pub source: &'a str,
    /// Byte offsets of each line's start.
    pub starts: Vec<usize>,
    /// Byte offsets of each line's content end (before its EOL).
    pub content_ends: Vec<usize>,
    /// Byte offsets of each line's full end (after its EOL).
    pub full_ends: Vec<usize>,
}

impl<'a> LineMap<'a> {
    pub fn new(source: &'a str) -> Self {
        let mut starts = Vec::new();
        let mut content_ends = Vec::new();
        let mut full_ends = Vec::new();

        let bytes = source.as_bytes();
        let mut pos = 0;
        let mut start = 0;

        while pos < bytes.len() {
            if bytes[pos] == b'\r' {
                starts.push(start);
                content_ends.push(pos);
                pos += if bytes.get(pos + 1) == Some(&b'\n') {
                    2
                } else {
                    1
                };
                full_ends.push(pos);
                start = pos;
            } else if bytes[pos] == b'\n' {
                starts.push(start);
                content_ends.push(pos);
                pos += 1;
                full_ends.push(pos);
                start = pos;
            } else {
                pos += 1;
            }
        }

        if start < bytes.len() || starts.is_empty() {
            starts.push(start);
            content_ends.push(bytes.len());
            full_ends.push(bytes.len());
        }

        Self {
            source,
            starts,
            content_ends,
            full_ends,
        }
    }

    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    pub fn line_of(&self, byte_offset: usize) -> usize {
        match self.starts.binary_search(&byte_offset) {
            Ok(idx) => idx,
            Err(idx) => idx.saturating_sub(1),
        }
    }

    pub fn line_content(&self, line: usize) -> &'a str {
        &self.source[self.starts[line]..self.content_ends[line]]
    }

    pub fn line_eol(&self, line: usize) -> &'a str {
        &self.source[self.content_ends[line]..self.full_ends[line]]
    }
}

/// Applies non-overlapping byte-range `TextEdit`s to `source`.
pub(crate) fn apply_edits(source: &str, mut edits: Vec<TextEdit>) -> String {
    if edits.is_empty() {
        return source.to_string();
    }
    edits.sort_by_key(|e| (e.range.start, e.range.end));

    let mut out = String::with_capacity(source.len());
    let mut cursor = 0usize;

    for edit in edits {
        if edit.range.start < cursor
            || edit.range.end > source.len()
            || edit.range.start > edit.range.end
        {
            continue;
        }
        out.push_str(&source[cursor..edit.range.start]);
        out.push_str(&edit.replacement);
        cursor = edit.range.end;
    }

    out.push_str(&source[cursor..]);
    out
}

/// Detects the dominant or first line ending in `source`, defaulting to `\n`.
pub(crate) fn detect_eol(source: &str) -> &'static str {
    let bytes = source.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'\r' {
            return if bytes.get(i + 1) == Some(&b'\n') {
                "\r\n"
            } else {
                "\r"
            };
        }
        if bytes[i] == b'\n' {
            return "\n";
        }
    }
    "\n"
}

/// Resolves the target line ending string from `options` and `source`.
pub(crate) fn target_eol(source: &str, options: &FormatOptions) -> &'static str {
    match options.end_of_line {
        EndOfLine::Lf => "\n",
        EndOfLine::CrLf => "\r\n",
        EndOfLine::Cr => "\r",
        EndOfLine::Preserve => detect_eol(source),
    }
}

/// Tokens that directly follow a zero-width missing token of Roslyn's tree (a token the
/// parser expected and did not find: `Recovery::MissingToken`).
///
/// Roslyn's format engine applies no space or line operation to a token pair with a missing
/// token (`ApplySpaceAndWrappingOperationsBody`: "in error case, we leave code as user
/// wrote"). As a missing token has no trivia, the whole gap between the real tokens around it
/// keeps its line breaks and the column of the next token.
pub(crate) struct MissingTokens {
    /// Indexed by token index in `CstIndex::tokens`, `tokens.len()` standing for end of file.
    /// Empty when the tree has no missing token.
    before: Vec<bool>,
    /// Same indexing: the missing token is a `,` between two arguments or parameters
    /// (`csfmt_syntax::MISSING_LIST_COMMA`), after which no formatting rule gives the next
    /// token a line operation.
    list_comma_before: Vec<bool>,
}

impl MissingTokens {
    pub(crate) fn build(cst: &CstIndex<'_>, errors: &[csfmt_syntax::SyntaxError]) -> Self {
        let mut before = Vec::new();
        let mut list_comma_before = Vec::new();
        for error in errors.iter().filter(|e| e.recovery == csfmt_syntax::Recovery::MissingToken) {
            let offset = error.range.start;
            let idx = cst.tokens.partition_point(|t| t.token.range.start < offset);
            let found = if idx < cst.tokens.len() {
                cst.tokens[idx].token.range.start == offset
            } else {
                cst.eof.is_some_and(|eof| eof.range.start == offset)
            };
            if found {
                if before.is_empty() {
                    before = vec![false; cst.tokens.len() + 1];
                }
                before[idx] = true;
                if error.message == csfmt_syntax::MISSING_LIST_COMMA {
                    if list_comma_before.is_empty() {
                        list_comma_before = vec![false; cst.tokens.len() + 1];
                    }
                    list_comma_before[idx] = true;
                }
            }
        }
        Self { before, list_comma_before }
    }

    /// Whether the missing token before token `idx` is a `,` between two arguments or
    /// parameters.
    pub(crate) fn list_comma_before(&self, idx: usize) -> bool {
        self.list_comma_before.get(idx).copied().unwrap_or(false)
    }

    /// Whether a missing token sits between token `idx - 1` and token `idx`.
    pub(crate) fn before(&self, idx: usize) -> bool {
        self.before.get(idx).copied().unwrap_or(false)
    }
}

/// Tokens the parser stepped over (`Recovery::SkippedToken`), which Roslyn's tree holds as
/// `SkippedTokensTrivia` of the next token.
///
/// The trivia between two real tokens that contains skipped tokens is left exactly as written
/// (`ContainsSkippedTokensOrText` makes `ComplexTrivia` refuse every change): the gaps on both
/// sides of a skipped token keep their text, trailing whitespace included, and so does the
/// indentation of a line that starts with one or right after one.
///
/// A gap holding a directive after other text on its line (`F(a #, b);`, a bad directive
/// that takes the rest of the line) is left as written the same way.
pub(crate) struct SkippedTokens {
    /// Indexed by token index in `CstIndex::tokens`; empty when no token was skipped.
    skipped: Vec<bool>,
    /// Indexed by the index of the token after the gap (`tokens.len()`: end of file); empty
    /// when no gap holds a mid-line directive.
    mid_line_directive: Vec<bool>,
}

impl SkippedTokens {
    /// `source` is the text of `cst`.
    pub(crate) fn build(
        cst: &CstIndex<'_>,
        source: &str,
        errors: &[csfmt_syntax::SyntaxError],
    ) -> Self {
        let mut mid_line_directive = Vec::new();
        // (Most files have no directive: searching the text is much cheaper than their trivia.)
        let gaps = if source.contains('#') { cst.tokens.len() + 1 } else { 0 };
        for idx in 0..gaps {
            let leading = match cst.tokens.get(idx) {
                Some(entry) => &entry.token.leading_trivia,
                None => match cst.eof {
                    Some(eof) => &eof.leading_trivia,
                    None => continue,
                },
            };
            let trailing = idx.checked_sub(1).map(|i| &cst.tokens[i].token.trailing_trivia);
            if gap_has_mid_line_directive(idx == 0, trailing.into_iter().flatten().chain(leading)) {
                if mid_line_directive.is_empty() {
                    mid_line_directive = vec![false; cst.tokens.len() + 1];
                }
                mid_line_directive[idx] = true;
            }
        }
        let mut skipped = Vec::new();
        for error in errors.iter().filter(|e| e.recovery == csfmt_syntax::Recovery::SkippedToken) {
            let offset = error.range.start;
            let idx = cst.tokens.partition_point(|t| t.token.range.start < offset);
            if idx < cst.tokens.len() && cst.tokens[idx].token.range.start == offset {
                if skipped.is_empty() {
                    skipped = vec![false; cst.tokens.len()];
                }
                skipped[idx] = true;
            }
        }
        Self {
            skipped,
            mid_line_directive,
        }
    }

    pub(crate) fn is_skipped(&self, idx: usize) -> bool {
        self.skipped.get(idx).copied().unwrap_or(false)
    }

    /// Whether the gap between token `idx - 1` and token `idx` is skipped-tokens trivia (or
    /// holds a mid-line directive).
    pub(crate) fn keeps_gap_before(&self, idx: usize) -> bool {
        self.is_skipped(idx)
            || (idx > 0 && self.is_skipped(idx - 1))
            || self.mid_line_directive.get(idx).copied().unwrap_or(false)
    }
}

/// Whether a gap's trivia holds a directive that does not start its line (only whitespace
/// before it since the last line break, or the start of the file).
fn gap_has_mid_line_directive<'t>(
    at_file_start: bool,
    trivia: impl Iterator<Item = &'t csfmt_syntax::SyntaxTrivia>,
) -> bool {
    let mut line_start = at_file_start;
    for t in trivia {
        match t.kind {
            SyntaxKind::EndOfLine => line_start = true,
            SyntaxKind::Whitespace => {}
            SyntaxKind::DisabledText => line_start = t.text.ends_with(['\n', '\r']),
            SyntaxKind::PreprocessorDirective if !line_start => return true,
            _ => line_start = false,
        }
    }
    false
}

/// Returns `true` if `range` overlaps any `SyntaxError` range.
pub(crate) fn overlaps_any_error(range: TextRange, errors: &[csfmt_syntax::SyntaxError]) -> bool {
    errors.iter().any(|e| {
        if e.range.is_empty() {
            range.start <= e.range.start && e.range.start <= range.end
        } else {
            range.start < e.range.end && e.range.start < range.end
        }
    })
}

/// Brace pairs of property patterns (`o is T { P: 1 }`, `case { P: { Q: 2 } }:`), which the
/// parser keeps as flat tokens inside the enclosing expression, arm or label.
pub(crate) struct PatternBraces {
    /// `(open, close)` token indices, sorted by `open`.
    pub(crate) pairs: Vec<(usize, usize)>,
    /// `(open, after)` for a property pattern whose `}` is missing (Roslyn's parser puts a
    /// missing `}` at the end of the pattern): `after` is the token right after the missing
    /// `}`. Sorted by `open`.
    pub(crate) unclosed: Vec<(usize, usize)>,
}

impl PatternBraces {
    pub(crate) fn build(cst: &CstIndex<'_>, missing: &MissingTokens) -> Self {
        let mut pairs = Vec::new();
        let mut unclosed = Vec::new();
        for node_id in 0..cst.nodes.len() {
            if !is_flat_pattern_holder(cst.nodes[node_id].kind) {
                continue;
            }
            let mut stack = Vec::new();
            for tok_idx in cst.direct_child_tokens_iter(node_id) {
                match cst.tokens[tok_idx].token.kind {
                    SyntaxKind::OpenBrace => stack.push(tok_idx),
                    SyntaxKind::CloseBrace => {
                        if let Some(open) = stack.pop() {
                            pairs.push((open, tok_idx));
                        }
                    }
                    _ => {}
                }
            }
            // The innermost unmatched `{` ends with its pattern, at a missing `}` (before the
            // token after the holder, or before the `:` of a `case` label).
            if let Some(&open) = stack.last()
                && let Some(after) =
                    (open + 1..=cst.nodes[node_id].last_tok).find(|&t| missing.before(t))
            {
                unclosed.push((open, after));
            }
        }
        pairs.sort_unstable();
        unclosed.sort_unstable();
        Self { pairs, unclosed }
    }

    /// Whether the property pattern opened at `open_idx` ends in a missing `}`.
    pub(crate) fn is_unclosed(&self, open_idx: usize) -> bool {
        self.unclosed.binary_search_by_key(&open_idx, |&(open, _)| open).is_ok()
    }

    /// The innermost pair whose braces enclose `tok_idx` (or whose `{`/`}` is `tok_idx`). For
    /// a pattern whose `}` is missing, the second index is the token after the missing `}`
    /// (see [`PatternBraces::is_unclosed`]), which the pattern does not enclose.
    pub(crate) fn innermost(&self, tok_idx: usize) -> Option<(usize, usize)> {
        let closed = innermost_in(&self.pairs, tok_idx + 1, |_, close| tok_idx <= close);
        let unclosed = innermost_in(&self.unclosed, tok_idx + 1, |_, after| tok_idx < after);
        closed.into_iter().chain(unclosed).max_by_key(|&(open, _)| open)
    }

    /// The innermost pair strictly enclosing the pair opened at `open_idx`.
    pub(crate) fn enclosing(&self, open_idx: usize) -> Option<(usize, usize)> {
        let encloses = |_, close: usize| open_idx < close;
        let closed = innermost_in(&self.pairs, open_idx, encloses);
        let unclosed = innermost_in(&self.unclosed, open_idx, encloses);
        closed.into_iter().chain(unclosed).max_by_key(|&(open, _)| open)
    }
}

/// The pair of `pairs` (sorted by open) opened before `open_end` with the largest open index
/// that satisfies `encloses`.
fn innermost_in(
    pairs: &[(usize, usize)],
    open_end: usize,
    encloses: impl Fn(usize, usize) -> bool,
) -> Option<(usize, usize)> {
    let end = pairs.partition_point(|&(open, _)| open < open_end);
    pairs[..end].iter().rev().find(|&&(open, close)| encloses(open, close)).copied()
}

fn is_flat_pattern_holder(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::BinaryExpression | SyntaxKind::SwitchExpressionArm | SyntaxKind::SwitchLabel
    )
}

/// Multi-line collection and array initializers (`new List<int> {\n 1,2\n}`,
/// `int[] a = {\n...}`, `Items = {\n...}`) and collection expressions (`[\n a,  b\n]`).
/// Roslyn applies no whitespace formatting inside them: indentation, spacing and line
/// breaks between the delimiters (and the gap before the opening one) are left exactly
/// as written. Nested object initializers (`Data = {\n...}`) too; other object
/// initializers and anonymous types are formatted normally.
pub(crate) struct FrozenInitializers {
    /// Outermost `(open, close)` brace token indices, sorted by `open`.
    ranges: Vec<(usize, usize)>,
}

impl FrozenInitializers {
    pub(crate) fn build(cst: &CstIndex<'_>) -> Self {
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for node_id in 0..cst.nodes.len() {
            let pair = if cst.nodes[node_id].kind == SyntaxKind::CollectionExpression {
                cst.delim_pair(node_id, SyntaxKind::OpenBracket, SyntaxKind::CloseBracket)
            } else if is_collection_initializer(cst, node_id)
                || (cst.nodes[node_id].kind == SyntaxKind::InitializerExpression
                    && cst.parent_kind(node_id) == Some(SyntaxKind::AssignmentExpression))
            {
                // (A nested object initializer, `Items = {\n a = 1\n}`, is not formatted
                // either.)
                cst.brace_pair(node_id)
            } else {
                None
            };
            let Some((open, close)) = pair else {
                continue;
            };
            // Roslyn's `SuppressFormattingRule` suppresses an initializer from the token
            // before its `{` (`AddSuppressAllOperationIfOnMultipleLine`): a line break before
            // `{` freezes it too. (A collection expression's starts at `[`.)
            let first = if cst.nodes[node_id].kind == SyntaxKind::CollectionExpression {
                open
            } else {
                open.saturating_sub(1)
            };
            if cst.has_line_break_between(first, close) {
                ranges.push((open, close));
            }
        }
        ranges.sort_unstable();
        // Keep only outermost ranges (nested ones are covered).
        let mut outer: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
        for r in ranges {
            if outer.last().is_none_or(|&(_, close)| r.0 > close) {
                outer.push(r);
            }
        }
        Self { ranges: outer }
    }

    /// The outermost frozen `(open, close)` pairs, sorted by `open`.
    pub(crate) fn outer_ranges(&self) -> &[(usize, usize)] {
        &self.ranges
    }

    /// The outermost frozen `(open, close)` pair holding token `tok_idx`.
    pub(crate) fn range_of(&self, tok_idx: usize) -> Option<(usize, usize)> {
        let end = self.ranges.partition_point(|&(open, _)| open <= tok_idx);
        end.checked_sub(1)
            .map(|i| self.ranges[i])
            .filter(|&(_, close)| tok_idx <= close)
    }

    /// `true` when the gap before token `next_idx` must not be touched.
    pub(crate) fn freezes_gap_before(&self, next_idx: usize) -> bool {
        self.range_of(next_idx).is_some()
    }

    /// `true` when token `tok_idx` lies after a frozen `{` (up to and including its `}`).
    pub(crate) fn freezes_inside(&self, tok_idx: usize) -> bool {
        self.range_of(tok_idx).is_some_and(|(open, _)| tok_idx > open)
    }

    /// `true` when a line starting with token `tok_idx` keeps its original indentation:
    /// any token after `{` up to and including `}`, or the `{` itself.
    pub(crate) fn freezes_line_starting_at(&self, tok_idx: usize) -> bool {
        self.range_of(tok_idx).is_some()
    }

    /// `true` when token `tok_idx` is the `{` or `}` of an outermost frozen range.
    pub(crate) fn is_outer_delimiter(&self, tok_idx: usize) -> bool {
        self.range_of(tok_idx)
            .is_some_and(|(open, close)| tok_idx == open || tok_idx == close)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// For a token starting a line inside an outermost multi-line collection expression:
    /// whether it is the first token after `[` or the `]`. Roslyn's suppress operation
    /// spans `[`..`]` and its spacing suppression is looked up edge-exclusively
    /// (`FormattingContext.IsSpacingSuppressed`), so those two token pairs are not
    /// suppressed: with no line operation, they move with their anchor.
    /// (A `]` after a trailing `,` has a line operation, `TokenBasedFormattingRule`'s
    /// `IsCommaInCollectionExpression`: it stays.)
    pub(crate) fn is_collection_expression_edge(&self, cst: &CstIndex<'_>, tok_idx: usize) -> bool {
        self.range_of(tok_idx).is_some_and(|(open, close)| {
            cst.tokens[open].token.kind == SyntaxKind::OpenBracket
                && (tok_idx == open + 1
                    || (tok_idx == close
                        && close > open + 1
                        && cst.tokens[close - 1].token.kind != SyntaxKind::Comma))
        })
    }

    /// Whether token `tok_idx` is the `[` of an outermost frozen collection expression:
    /// Roslyn's suppress operation starts at it, so the line it starts is formatted as usual.
    pub(crate) fn is_collection_expression_open(&self, cst: &CstIndex<'_>, tok_idx: usize) -> bool {
        self.range_of(tok_idx).is_some_and(|(open, _)| {
            open == tok_idx && cst.tokens[open].token.kind == SyntaxKind::OpenBracket
        })
    }
}

/// Parameters with attributes that span several lines (`[Foo(1)]\n int x`):
/// `SuppressFormattingRule` adds `AddSuppressAllOperationIfOnMultipleLine` from the first
/// attribute's `[` to the parameter's last token, so neither spacing nor line operations touch
/// the gaps inside (`FormattingContext.IsSpacingSuppressed` / `IsWrappingSuppressed` on the
/// span between two tokens, edge-exclusive: the gap before `[` is formatted). Anchor and base
/// token deltas look at the token pair instead (`IsSpacingSuppressed(pairIndex)`), which is
/// not suppressed for the pair after `[` nor the one before the last token: such a line still
/// moves with its anchor.
#[derive(Default)]
pub(crate) struct SuppressedParameters {
    /// `(open bracket, last token)` index pairs, sorted, outermost only.
    ranges: Vec<(usize, usize)>,
}

impl SuppressedParameters {
    /// `symbols_known`: the parse evaluated the conditional directives with the project's
    /// symbols, as Roslyn does (otherwise every `#if` branch was read as code).
    pub(crate) fn build(cst: &CstIndex<'_>, symbols_known: bool) -> Self {
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for (id, node) in cst.nodes.iter().enumerate() {
            if node.kind != SyntaxKind::Parameter || node.in_error || node.last_tok <= node.first_tok {
                continue;
            }
            let Some(attributes) = cst
                .direct_child_nodes_iter(id)
                .find(|&c| cst.nodes[c].kind == SyntaxKind::AttributeList)
            else {
                continue;
            };
            let open = cst.nodes[attributes].first_tok;
            let last = node.last_tok - 1;
            // (Without the project's symbols, not when the `[` is inside a conditional branch
            // that ends within the parameter: the attributes may be in a branch Roslyn reads
            // as disabled text. Only line breaks between tokens count,
            // `TwoTokensOriginallyOnSameLine`: not those inside a multi-line raw string.)
            if cst.tokens[open].token.kind == SyntaxKind::OpenBracket
                && cst.has_line_break_between(open, last)
                && (symbols_known || !leaves_conditional_branch(cst, open, last))
            {
                ranges.push((open, last));
            }
        }
        ranges.sort_unstable();
        let mut outer: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
        for r in ranges {
            if outer.last().is_none_or(|&(_, last)| r.0 > last) {
                outer.push(r);
            }
        }
        Self { ranges: outer }
    }

    fn range_of(&self, tok_idx: usize) -> Option<(usize, usize)> {
        let end = self.ranges.partition_point(|&(open, _)| open <= tok_idx);
        end.checked_sub(1)
            .map(|i| self.ranges[i])
            .filter(|&(_, last)| tok_idx <= last)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Whether the gap before token `next_idx` is suppressed (spacing and line operations).
    pub(crate) fn suppresses_gap_before(&self, next_idx: usize) -> bool {
        self.range_of(next_idx).is_some_and(|(open, _)| next_idx > open)
    }

    /// Whether the token pair ending at `next_idx` is suppressed for anchors and deltas.
    pub(crate) fn suppresses_pair_before(&self, next_idx: usize) -> bool {
        self.range_of(next_idx)
            .is_some_and(|(open, last)| next_idx > open + 1 && next_idx < last)
    }
}

/// Whether a conditional directive between tokens `open` and `last` closes or switches a
/// branch opened before `open` (`#endif`, `#else` or `#elif` without its `#if` in between).
fn leaves_conditional_branch(cst: &CstIndex<'_>, open: usize, last: usize) -> bool {
    let mut depth = 0usize;
    for entry in &cst.tokens[open + 1..=last] {
        for trivia in &entry.token.leading_trivia {
            if trivia.kind != SyntaxKind::PreprocessorDirective {
                continue;
            }
            let body = trivia.text.trim_start().trim_start_matches('#').trim_start();
            let keyword = &body[..body.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(body.len())];
            match keyword {
                "if" => depth += 1,
                "endif" if depth > 0 => depth -= 1,
                "endif" | "else" | "elif" if depth == 0 => return true,
                _ => {}
            }
        }
    }
    false
}

/// `true` for an `InitializerExpression` that Roslyn classifies as a collection, array or
/// complex-element initializer (not an object initializer or anonymous type).
pub(crate) fn is_collection_initializer(cst: &CstIndex<'_>, node_id: usize) -> bool {
    if cst.nodes[node_id].kind != SyntaxKind::InitializerExpression {
        return false;
    }
    let parent = cst.parent_kind(node_id);
    if matches!(
        parent,
        Some(SyntaxKind::AnonymousObjectCreationExpression | SyntaxKind::WithExpression)
    ) {
        return false;
    }
    // An array creation's initializer (`new[] { a = x }`, `stackalloc`) or a declaration's
    // (`int[] a = { b = 1 };`) is an array initializer even when its elements are
    // assignments: the parser decides by the parent, not by the elements.
    if matches!(
        parent,
        Some(
            SyntaxKind::ArrayCreationExpression
                | SyntaxKind::LocalDeclarationStatement
                | SyntaxKind::FieldDeclaration
                | SyntaxKind::PropertyDeclaration
        )
    ) {
        return true;
    }
    let mut has_children = cst.direct_child_tokens_iter(node_id).any(|t| {
        !matches!(
            cst.tokens[t].token.kind,
            SyntaxKind::OpenBrace | SyntaxKind::CloseBrace
        )
    });
    // Roslyn's parser makes an object initializer of `{ A = 1 }` only after `new T` / `new()`
    // or `A =` (a nested one); elsewhere (`new[] { a = 1 }`, `int[] x = { a = 1 }`) it is an
    // array initializer holding assignments.
    let may_be_object = matches!(
        parent,
        Some(SyntaxKind::ObjectCreationExpression | SyntaxKind::AssignmentExpression)
    );
    for child in cst.direct_child_nodes_iter(node_id) {
        has_children = true;
        if may_be_object && cst.nodes[child].kind == SyntaxKind::AssignmentExpression {
            return false;
        }
    }
    // `new T { }` is an (empty) object initializer.
    has_children || parent != Some(SyntaxKind::ObjectCreationExpression)
}
