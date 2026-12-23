use crate::SyntaxKind;

/// Half-open byte span `[start, end)` within a source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextRange {
    pub start: usize,
    pub end: usize,
}

impl TextRange {
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    pub const fn len(self) -> usize {
        self.end.saturating_sub(self.start)
    }

    pub const fn is_empty(self) -> bool {
        self.start >= self.end
    }

    pub const fn contains(self, offset: usize) -> bool {
        self.start <= offset && offset < self.end
    }
}

/// Syntax diagnostic emitted when error recovery triggers during parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    pub message: String,
    pub range: TextRange,
    /// What the parser did to recover, as Roslyn's parser would.
    pub recovery: Recovery,
}

/// How the parser recovered from a [`SyntaxError`], in terms of Roslyn's tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Recovery {
    /// Nothing that maps to a token of Roslyn's tree.
    #[default]
    None,
    /// The parser expected a token here and went on as if it were present: Roslyn puts a
    /// zero-width *missing* token right before `range.start` (`EatToken` with the wrong kind).
    MissingToken,
    /// The parser could not use the token at `range` and stepped over it: Roslyn makes such a
    /// token `SkippedTokensTrivia` of the next token.
    SkippedToken,
    /// The token at `range` is kept in Roslyn's tree, with a diagnostic: a `;` that stands
    /// for the `,` between the members of an initializer or an enum
    /// (`EatTokenEvenWithIncorrectKind`), or a `;` after the block body of a member
    /// (`EatTokenWithPrejudice`). The formatter treats it as the token it is.
    KeptToken,
}

/// Leading or trailing trivia attached to a `SyntaxToken` (Roslyn model).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxTrivia {
    pub kind: SyntaxKind,
    pub text: String,
    pub range: TextRange,
}

/// A leaf token with its exact leading and trailing trivia.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxToken {
    pub kind: SyntaxKind,
    pub text: String,
    pub range: TextRange,
    pub leading_trivia: Vec<SyntaxTrivia>,
    pub trailing_trivia: Vec<SyntaxTrivia>,
}

impl SyntaxToken {
    /// Returns the full byte range covering leading trivia, the token text, and trailing trivia.
    pub fn full_range(&self) -> TextRange {
        let start = self
            .leading_trivia
            .first()
            .map(|t| t.range.start)
            .unwrap_or(self.range.start);
        let end = self
            .trailing_trivia
            .last()
            .map(|t| t.range.end)
            .unwrap_or(self.range.end);
        TextRange::new(start, end)
    }

    /// Returns `true` if any leading trivia piece is an `EndOfLine`.
    pub fn has_leading_newline(&self) -> bool {
        self.leading_trivia
            .iter()
            .any(|t| t.kind == SyntaxKind::EndOfLine)
    }

    /// Returns `true` if any trailing trivia piece is an `EndOfLine`.
    pub fn has_trailing_newline(&self) -> bool {
        self.trailing_trivia
            .iter()
            .any(|t| t.kind == SyntaxKind::EndOfLine)
    }

    /// Returns `true` if this token is a reserved or contextual keyword matching `text`.
    pub fn is_keyword(&self, text: &str) -> bool {
        self.kind.is_keyword() && self.text == text
    }

    /// Returns the full source text of this token including leading and trailing trivia.
    pub fn full_text(&self) -> String {
        let mut out = String::with_capacity(self.full_range().len());
        self.write_full_text(&mut out);
        out
    }

    pub fn write_full_text(&self, out: &mut String) {
        for trivia in &self.leading_trivia {
            out.push_str(&trivia.text);
        }
        out.push_str(&self.text);
        for trivia in &self.trailing_trivia {
            out.push_str(&trivia.text);
        }
    }
}

/// Child element of a `SyntaxNode`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyntaxElement {
    Node(SyntaxNode),
    Token(SyntaxToken),
}

impl SyntaxElement {
    pub fn kind(&self) -> SyntaxKind {
        match self {
            SyntaxElement::Node(node) => node.kind,
            SyntaxElement::Token(tok) => tok.kind,
        }
    }

    pub fn range(&self) -> TextRange {
        match self {
            SyntaxElement::Node(node) => node.range,
            SyntaxElement::Token(tok) => tok.full_range(),
        }
    }

    pub fn as_node(&self) -> Option<&SyntaxNode> {
        match self {
            SyntaxElement::Node(node) => Some(node),
            SyntaxElement::Token(_) => None,
        }
    }

    pub fn as_token(&self) -> Option<&SyntaxToken> {
        match self {
            SyntaxElement::Token(tok) => Some(tok),
            SyntaxElement::Node(_) => None,
        }
    }

    fn full_start(&self) -> usize {
        self.range().start
    }

    fn full_end(&self) -> usize {
        self.range().end
    }
}

/// A lossless composite node in the C# CST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxNode {
    kind: SyntaxKind,
    range: TextRange,
    children: Vec<SyntaxElement>,
    /// Roslyn's node ends with a missing token (see [`SyntaxNode::ends_with_missing_token`]).
    missing_end: bool,
}

impl SyntaxNode {
    pub(crate) fn new(kind: SyntaxKind, children: Vec<SyntaxElement>) -> Self {
        let start = children
            .first()
            .map(SyntaxElement::full_start)
            .unwrap_or(0);
        let end = children.last().map(SyntaxElement::full_end).unwrap_or(start);
        Self {
            kind,
            range: TextRange::new(start, end),
            children,
            missing_end: false,
        }
    }

    /// The same node with another kind.
    pub(crate) fn with_kind(mut self, kind: SyntaxKind) -> Self {
        self.kind = kind;
        self
    }

    /// The node's children, to rebuild it with other children.
    pub(crate) fn into_children(self) -> Vec<SyntaxElement> {
        self.children
    }

    /// Marks this node as ending with a missing token in Roslyn's tree.
    pub(crate) fn with_missing_end(mut self) -> Self {
        self.missing_end = true;
        self
    }

    /// Whether Roslyn's node ends with a zero-width *missing* token that csfmt's tree does
    /// not hold (`GetLastToken(includeZeroWidth: true)` is missing). Such a token sits after
    /// the trailing trivia of the node's last real token, so a node followed by a line break
    /// spans that line break. Only set where the formatter needs it (query expressions).
    pub fn ends_with_missing_token(&self) -> bool {
        self.missing_end
    }

    pub fn kind(&self) -> SyntaxKind {
        self.kind
    }

    /// Full byte range of this node including leading/trailing trivia of its tokens.
    pub fn range(&self) -> TextRange {
        self.range
    }

    /// Byte range from the start of the first non-EOF token's text to the end of the last
    /// non-EOF token's text (excluding outer leading/trailing trivia).
    pub fn trimmed_range(&self) -> TextRange {
        let first = self.tokens().find(|t| t.kind != SyntaxKind::Eof);
        let last = self
            .tokens()
            .filter(|t| t.kind != SyntaxKind::Eof)
            .last();
        match (first, last) {
            (Some(f), Some(l)) => TextRange::new(f.range.start, l.range.end),
            _ => self.range,
        }
    }

    pub fn children(&self) -> &[SyntaxElement] {
        &self.children
    }

    /// Iterates over direct child `SyntaxNode`s in source order.
    pub fn child_nodes(&self) -> impl Iterator<Item = &SyntaxNode> {
        self.children.iter().filter_map(SyntaxElement::as_node)
    }

    /// Iterates over direct child `SyntaxToken`s in source order.
    pub fn child_tokens(&self) -> impl Iterator<Item = &SyntaxToken> {
        self.children.iter().filter_map(SyntaxElement::as_token)
    }

    /// Returns the first direct child `SyntaxNode` with the given `kind`.
    pub fn first_child_by_kind(&self, kind: SyntaxKind) -> Option<&SyntaxNode> {
        self.child_nodes().find(|n| n.kind == kind)
    }

    /// Iterates over direct child `SyntaxNode`s matching `kind`.
    pub fn children_by_kind(&self, kind: SyntaxKind) -> impl Iterator<Item = &SyntaxNode> {
        self.child_nodes().filter(move |n| n.kind == kind)
    }

    /// Pre-order traversal over `self` and all descendant `SyntaxNode`s.
    pub fn descendants(&self) -> Descendants<'_> {
        Descendants { stack: vec![self] }
    }

    /// Iterates over all leaf `SyntaxToken`s under this node in source order.
    pub fn tokens(&self) -> Tokens<'_> {
        Tokens {
            stack: vec![self.children.iter()],
        }
    }

    /// Returns the first leaf `SyntaxToken` in this subtree, if any.
    pub fn first_token(&self) -> Option<&SyntaxToken> {
        for child in &self.children {
            match child {
                SyntaxElement::Token(tok) => return Some(tok),
                SyntaxElement::Node(node) => {
                    if let Some(tok) = node.first_token() {
                        return Some(tok);
                    }
                }
            }
        }
        None
    }

    /// Returns the last leaf `SyntaxToken` in this subtree, if any.
    pub fn last_token(&self) -> Option<&SyntaxToken> {
        for child in self.children.iter().rev() {
            match child {
                SyntaxElement::Token(tok) => return Some(tok),
                SyntaxElement::Node(node) => {
                    if let Some(tok) = node.last_token() {
                        return Some(tok);
                    }
                }
            }
        }
        None
    }

    /// Reconstructs the exact source text covered by this node, including all trivia.
    pub fn text(&self) -> String {
        let mut out = String::with_capacity(self.range.len());
        self.write_text(&mut out);
        out
    }

    /// Reconstructs the source text of this node excluding leading trivia of its first token
    /// and trailing trivia of its last token.
    pub fn trimmed_text(&self) -> String {
        let tokens: Vec<&SyntaxToken> = self
            .tokens()
            .filter(|t| t.kind != SyntaxKind::Eof)
            .collect();
        if tokens.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        for (i, tok) in tokens.iter().enumerate() {
            if i > 0 {
                for trivia in &tok.leading_trivia {
                    out.push_str(&trivia.text);
                }
            }
            out.push_str(&tok.text);
            if i + 1 < tokens.len() {
                for trivia in &tok.trailing_trivia {
                    out.push_str(&trivia.text);
                }
            }
        }
        out
    }

    /// Collects all non-trivia token slices in source order (excluding `Eof`).
    pub fn non_trivia_tokens(&self) -> Vec<(SyntaxKind, &str)> {
        let mut tokens = Vec::new();
        self.collect_tokens(&mut tokens);
        tokens
    }

    fn collect_tokens<'a>(&'a self, out: &mut Vec<(SyntaxKind, &'a str)>) {
        for child in &self.children {
            match child {
                SyntaxElement::Node(node) => node.collect_tokens(out),
                SyntaxElement::Token(tok) if tok.kind != SyntaxKind::Eof => {
                    out.push((tok.kind, tok.text.as_str()));
                }
                SyntaxElement::Token(_) => {}
            }
        }
    }

    fn write_text(&self, out: &mut String) {
        for child in &self.children {
            match child {
                SyntaxElement::Node(node) => node.write_text(out),
                SyntaxElement::Token(token) => token.write_full_text(out),
            }
        }
    }
}

/// Pre-order iterator over a `SyntaxNode` and all its descendant nodes.
pub struct Descendants<'a> {
    stack: Vec<&'a SyntaxNode>,
}

impl<'a> Iterator for Descendants<'a> {
    type Item = &'a SyntaxNode;

    fn next(&mut self) -> Option<Self::Item> {
        let node = self.stack.pop()?;
        for child in node.children.iter().rev() {
            if let SyntaxElement::Node(child_node) = child {
                self.stack.push(child_node);
            }
        }
        Some(node)
    }
}

/// Source-order iterator over all leaf `SyntaxToken`s under a `SyntaxNode`.
pub struct Tokens<'a> {
    stack: Vec<std::slice::Iter<'a, SyntaxElement>>,
}

impl<'a> Iterator for Tokens<'a> {
    type Item = &'a SyntaxToken;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let iter = self.stack.last_mut()?;
            match iter.next() {
                Some(SyntaxElement::Token(tok)) => return Some(tok),
                Some(SyntaxElement::Node(node)) => {
                    self.stack.push(node.children.iter());
                }
                None => {
                    self.stack.pop();
                }
            }
        }
    }
}
