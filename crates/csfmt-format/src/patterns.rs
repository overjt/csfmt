//! Pattern structure recovered from csfmt's flat pattern holders.
//!
//! csfmt's parser writes the tokens of a pattern (`x is (> 1) or C(1, 2) { P: [1, .. var r] }`)
//! directly into the node that holds it (the `is` `BinaryExpression`, a `SwitchLabel` or a
//! `SwitchExpressionArm`); only operands, types and constants are nested nodes. Roslyn's
//! spacing rules depend on the pattern node each structural token belongs to
//! (`RelationalPattern`, `AndPattern`, `ParenthesizedPattern`, `PositionalPatternClause`,
//! `ListPattern`, `SlicePattern`, ...), so this module re-parses the holders' direct children
//! and records that role per token.

use csfmt_syntax::SyntaxKind;

use crate::cst::CstIndex;

/// The pattern node a token belongs to in Roslyn's tree, for the tokens whose spacing
/// depends on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PatternRole {
    /// The operator of a `RelationalPattern` (`< 3`).
    Relational,
    /// The `and` / `or` of an `AndPattern` / `OrPattern`.
    Combinator,
    /// The `not` of a `NotPattern`.
    Not,
    /// `(` of a `ParenthesizedPattern`.
    ParenOpen,
    /// `)` of a `ParenthesizedPattern`.
    ParenClose,
    /// `(` of a `PositionalPatternClause`; `leading` when it is the first token of its
    /// `RecursivePattern` (no type before it: `(1, 2)`, not `C(1, 2)`).
    PositionalOpen { leading: bool },
    /// `)` of a `PositionalPatternClause`.
    PositionalClose,
    /// `,` of a `PositionalPatternClause` or a `PropertyPatternClause`.
    SubpatternComma,
    /// `[` of a `ListPattern`.
    ListOpen,
    /// `]` of a `ListPattern`.
    ListClose,
    /// `,` of a `ListPattern`.
    ListComma,
    /// `..` of a `SlicePattern`.
    Slice,
}

/// Per-token pattern roles (indexed like `CstIndex::tokens`).
pub(crate) struct PatternRoles {
    roles: Vec<Option<PatternRole>>,
}

impl PatternRoles {
    pub(crate) fn build(cst: &CstIndex<'_>) -> Self {
        let mut roles = vec![None; cst.tokens.len()];
        for holder in 0..cst.nodes.len() {
            let Some(start) = pattern_start(cst, holder) else {
                continue;
            };
            let elems = direct_elements(cst, holder);
            let Some(pos) = elems.iter().position(|e| e.first == start) else {
                continue;
            };
            let mut parser = Parser {
                cst,
                elems: &elems,
                limit: elems.len(),
                roles: &mut roles,
            };
            parser.pattern(pos);
        }
        Self { roles }
    }

    pub(crate) fn get(&self, tok: usize) -> Option<PatternRole> {
        self.roles.get(tok).copied().flatten()
    }
}

/// The first token of the pattern held directly by `node`, if it holds one.
fn pattern_start(cst: &CstIndex<'_>, node: usize) -> Option<usize> {
    let n = &cst.nodes[node];
    match n.kind {
        SyntaxKind::BinaryExpression => cst
            .direct_child_tokens_iter(node)
            .find(|&t| cst.tokens[t].token.is_keyword("is"))
            .map(|t| t + 1),
        SyntaxKind::SwitchLabel => cst
            .direct_child_tokens_iter(node)
            .next()
            .filter(|&t| cst.tokens[t].token.is_keyword("case"))
            .map(|t| t + 1),
        SyntaxKind::SwitchExpressionArm => Some(n.first_tok),
        _ => None,
    }
    .filter(|&t| t < n.last_tok)
}

/// A direct child of a pattern holder: one token, or a nested node starting at `first`.
struct Elem {
    first: usize,
    tok: bool,
}

fn direct_elements(cst: &CstIndex<'_>, holder: usize) -> Vec<Elem> {
    let mut out = Vec::new();
    let mut t = cst.nodes[holder].first_tok;
    let end = cst.nodes[holder].last_tok;
    while t < end {
        let mut node = cst.tokens[t].parent;
        if node == holder {
            out.push(Elem { first: t, tok: true });
            t += 1;
            continue;
        }
        while let Some(parent) = cst.nodes[node].parent {
            if parent == holder {
                break;
            }
            node = parent;
        }
        let node_end = cst.nodes[node].last_tok.max(t + 1);
        out.push(Elem {
            first: t,
            tok: false,
        });
        t = node_end;
    }
    out
}

struct Parser<'p, 'c> {
    cst: &'p CstIndex<'c>,
    elems: &'p [Elem],
    /// Exclusive end (in `elems`) of the region being parsed.
    limit: usize,
    roles: &'p mut Vec<Option<PatternRole>>,
}

impl Parser<'_, '_> {
    /// The token kind of element `e` when it is a direct token.
    fn kind(&self, e: usize) -> Option<SyntaxKind> {
        (e < self.limit && self.elems[e].tok).then(|| self.cst.tokens[self.elems[e].first].token.kind)
    }

    fn text(&self, e: usize) -> Option<&str> {
        (e < self.limit && self.elems[e].tok)
            .then(|| self.cst.tokens[self.elems[e].first].token.text.as_str())
    }

    fn is_word(&self, e: usize, word: &str) -> bool {
        self.text(e) == Some(word)
            && matches!(
                self.kind(e),
                Some(SyntaxKind::ContextualKeyword | SyntaxKind::Identifier | SyntaxKind::Keyword)
            )
    }

    fn set(&mut self, e: usize, role: PatternRole) {
        let tok = self.elems[e].first;
        self.roles[tok] = Some(role);
    }

    /// The element closing the delimiter opened at element `open`.
    fn matching(&self, open: usize) -> Option<usize> {
        let mut depth = 0usize;
        for e in open..self.limit {
            match self.kind(e) {
                Some(SyntaxKind::OpenParen | SyntaxKind::OpenBracket | SyntaxKind::OpenBrace) => {
                    depth += 1
                }
                Some(SyntaxKind::CloseParen | SyntaxKind::CloseBracket | SyntaxKind::CloseBrace) => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(e);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Splits `[start, end)` at its top-level commas: `(segment start, segment end, comma)`.
    fn segments(&self, start: usize, end: usize) -> Vec<(usize, usize, Option<usize>)> {
        let mut out = Vec::new();
        let mut depth = 0usize;
        let mut seg = start;
        for e in start..end {
            match self.kind(e) {
                Some(SyntaxKind::OpenParen | SyntaxKind::OpenBracket | SyntaxKind::OpenBrace) => {
                    depth += 1
                }
                Some(SyntaxKind::CloseParen | SyntaxKind::CloseBracket | SyntaxKind::CloseBrace) => {
                    depth = depth.saturating_sub(1)
                }
                Some(SyntaxKind::Comma) if depth == 0 => {
                    out.push((seg, e, Some(e)));
                    seg = e + 1;
                }
                _ => {}
            }
        }
        if seg < end {
            out.push((seg, end, None));
        }
        out
    }

    /// Parses `[start, end)` as a nested region with its own limit.
    fn sub_pattern(&mut self, start: usize, end: usize) {
        let saved = std::mem::replace(&mut self.limit, end);
        self.pattern(start);
        self.limit = saved;
    }

    /// `pattern or pattern`; returns the element after the pattern.
    fn pattern(&mut self, start: usize) -> Option<usize> {
        let mut next = self.conjunction(start)?;
        while self.is_word(next, "or") {
            self.set(next, PatternRole::Combinator);
            next = self.conjunction(next + 1)?;
        }
        Some(next)
    }

    fn conjunction(&mut self, start: usize) -> Option<usize> {
        let mut next = self.negation(start)?;
        while self.is_word(next, "and") {
            self.set(next, PatternRole::Combinator);
            next = self.negation(next + 1)?;
        }
        Some(next)
    }

    fn negation(&mut self, start: usize) -> Option<usize> {
        if self.is_word(start, "not") && start + 1 < self.limit && !self.ends_pattern(start + 1)
        {
            self.set(start, PatternRole::Not);
            return self.negation(start + 1);
        }
        self.primary(start)
    }

    /// Whether element `e` cannot start or continue a pattern (`)`, `,`, `=>`, `:` ...).
    fn ends_pattern(&self, e: usize) -> bool {
        e >= self.limit
            || matches!(
                self.kind(e),
                Some(
                    SyntaxKind::CloseParen
                        | SyntaxKind::CloseBracket
                        | SyntaxKind::CloseBrace
                        | SyntaxKind::Comma
                        | SyntaxKind::Colon
                        | SyntaxKind::Semicolon
                )
            )
            || self.text(e) == Some("=>")
    }

    fn is_combinator(&self, e: usize) -> bool {
        ["and", "or", "not", "when"].iter().any(|w| self.is_word(e, w))
    }

    /// Skips a designation (`x`, `_`) at `e`.
    fn designation(&self, e: usize) -> usize {
        match self.kind(e) {
            Some(SyntaxKind::Identifier | SyntaxKind::ContextualKeyword)
                if !self.is_combinator(e) || self.ends_pattern(e + 1) =>
            {
                e + 1
            }
            _ => e,
        }
    }

    fn primary(&mut self, start: usize) -> Option<usize> {
        if start >= self.limit {
            return None;
        }
        if !self.elems[start].tok {
            // A type or constant (a nested node), maybe followed by recursive clauses.
            return self.after_type(start + 1);
        }
        match self.kind(start)? {
            SyntaxKind::OpenParen => {
                let close = self.matching(start)?;
                let segments = self.segments(start + 1, close);
                let after = close + 1;
                let single_unnamed = segments.len() == 1
                    && segments[0].2.is_none()
                    && !self.is_named(segments[0].0, segments[0].1);
                if single_unnamed
                    && self.kind(after) != Some(SyntaxKind::OpenBrace)
                    && self.designation(after) == after
                {
                    self.set(start, PatternRole::ParenOpen);
                    self.set(close, PatternRole::ParenClose);
                    self.sub_pattern(start + 1, close);
                    return Some(after);
                }
                self.positional_clause(start, close, true);
                self.after_clauses(after)
            }
            SyntaxKind::OpenBracket => {
                let close = self.matching(start)?;
                self.set(start, PatternRole::ListOpen);
                self.set(close, PatternRole::ListClose);
                for (s, e, comma) in self.segments(start + 1, close) {
                    if let Some(comma) = comma {
                        self.set(comma, PatternRole::ListComma);
                    }
                    if self.text(s) == Some("..") {
                        self.set(s, PatternRole::Slice);
                        if s + 1 < e {
                            self.sub_pattern(s + 1, e);
                        }
                    } else {
                        self.sub_pattern(s, e);
                    }
                }
                Some(self.designation(close + 1))
            }
            SyntaxKind::OpenBrace => {
                let close = self.matching(start)?;
                self.property_clause(start, close);
                Some(self.designation(close + 1))
            }
            SyntaxKind::Operator
                if matches!(self.text(start), Some("<" | "<=" | ">" | ">=")) =>
            {
                self.set(start, PatternRole::Relational);
                // The operand: one constant (a token or a nested expression).
                Some(start + 2)
            }
            _ => {
                if self.is_word(start, "var") {
                    if self.kind(start + 1) == Some(SyntaxKind::OpenParen) {
                        return Some(self.matching(start + 1)? + 1);
                    }
                    return Some(self.designation(start + 1));
                }
                self.after_type(start + 1)
            }
        }
    }

    /// After a type or constant: an optional positional clause, property clause and
    /// designation.
    fn after_type(&mut self, mut next: usize) -> Option<usize> {
        if self.kind(next) == Some(SyntaxKind::OpenParen) {
            let close = self.matching(next)?;
            self.positional_clause(next, close, false);
            next = close + 1;
        }
        self.after_clauses(next)
    }

    fn after_clauses(&mut self, mut next: usize) -> Option<usize> {
        if self.kind(next) == Some(SyntaxKind::OpenBrace) {
            let close = self.matching(next)?;
            self.property_clause(next, close);
            next = close + 1;
        }
        Some(self.designation(next))
    }

    /// `name:` (or `A.B:` in a property clause) at the start of `[s, e)`; returns the first
    /// element of its pattern.
    fn name_colon(&self, s: usize, e: usize) -> usize {
        let mut t = s;
        while t + 1 < e && matches!(self.kind(t), Some(SyntaxKind::Identifier | SyntaxKind::ContextualKeyword)) {
            match self.kind(t + 1) {
                Some(SyntaxKind::Colon) => return t + 2,
                Some(SyntaxKind::Dot) => t += 2,
                _ => break,
            }
        }
        // `A.B:` parsed as one member access node.
        if !self.elems[s].tok && s + 1 < e && self.kind(s + 1) == Some(SyntaxKind::Colon) {
            return s + 2;
        }
        s
    }

    fn is_named(&self, s: usize, e: usize) -> bool {
        self.name_colon(s, e) != s
    }

    fn subpatterns(&mut self, open: usize, close: usize) {
        for (s, e, comma) in self.segments(open + 1, close) {
            if let Some(comma) = comma {
                self.set(comma, PatternRole::SubpatternComma);
            }
            let p = self.name_colon(s, e);
            if p < e {
                self.sub_pattern(p, e);
            }
        }
    }

    fn positional_clause(&mut self, open: usize, close: usize, leading: bool) {
        self.set(open, PatternRole::PositionalOpen { leading });
        self.set(close, PatternRole::PositionalClose);
        self.subpatterns(open, close);
    }

    fn property_clause(&mut self, open: usize, close: usize) {
        self.subpatterns(open, close);
    }
}
