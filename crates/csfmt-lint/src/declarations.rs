//! The parts of a C# declaration that name a symbol: modifiers, type and name tokens.

use csfmt_config::{SymbolAccessibility, SymbolKind};
use csfmt_syntax::{SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken};

/// The name element of a member.
#[derive(Clone, Copy)]
pub(crate) enum MemberName<'a> {
    Simple(&'a SyntaxToken),
    /// `I<int>.M`: an explicit interface implementation.
    Explicit(&'a SyntaxNode),
}

/// A method, property, event, field, constructor, operator, indexer or local function.
pub(crate) struct MemberHeader<'a> {
    pub(crate) modifiers: Vec<&'a SyntaxToken>,
    pub(crate) ty: Option<&'a SyntaxElement>,
    /// `None` for constructors, operators and indexers.
    pub(crate) name: Option<MemberName<'a>>,
    /// The names after the first one in `int a, b;`.
    pub(crate) more_names: Vec<&'a SyntaxToken>,
}

impl MemberHeader<'_> {
    pub(crate) fn has(&self, modifier: &str) -> bool {
        has_modifier(&self.modifiers, modifier)
    }

    /// `readonly` as a modifier of the member and not of its type (`ref readonly int`).
    pub(crate) fn is_readonly(&self) -> bool {
        self.modifiers.iter().position(|m| m.text == "readonly").is_some_and(|readonly| {
            self.modifiers.iter().position(|m| m.text == "ref").is_none_or(|by_ref| readonly < by_ref)
        })
    }
}

pub(crate) struct TypeHeader<'a> {
    pub(crate) modifiers: Vec<&'a SyntaxToken>,
    pub(crate) kind: SymbolKind,
    pub(crate) name: &'a SyntaxToken,
}

pub(crate) fn has_modifier(modifiers: &[&SyntaxToken], modifier: &str) -> bool {
    modifiers.iter().any(|m| m.text == modifier)
}

/// The accessibility the modifiers state.
pub(crate) fn stated_accessibility(modifiers: &[&SyntaxToken]) -> Option<SymbolAccessibility> {
    let has = |m| has_modifier(modifiers, m);
    Some(match (has("protected"), has("internal"), has("private")) {
        (true, true, _) => SymbolAccessibility::ProtectedInternal,
        (true, _, true) => SymbolAccessibility::PrivateProtected,
        (true, ..) => SymbolAccessibility::Protected,
        _ if has("public") => SymbolAccessibility::Public,
        (_, true, _) => SymbolAccessibility::Internal,
        (_, _, true) => SymbolAccessibility::Private,
        _ if has("file") => SymbolAccessibility::Internal,
        _ => return None,
    })
}

/// `symbol.Name`: without `@`, unicode escapes decoded.
pub(crate) fn symbol_name(token: &SyntaxToken) -> String {
    let text = token.text.strip_prefix('@').unwrap_or(&token.text);
    if !text.contains('\\') {
        return text.to_string();
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let digits = if rest[at + 1..].starts_with('U') { 8 } else { 4 };
        let end = at + 2 + digits;
        let decoded = rest
            .get(at + 2..end)
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
            .and_then(char::from_u32);
        let Some(c) = decoded else {
            return text.to_string();
        };
        out.push(c);
        rest = &rest[end..];
    }
    out + rest
}

pub(crate) fn is_ident_like(tok: &SyntaxToken) -> bool {
    matches!(tok.kind, SyntaxKind::Identifier | SyntaxKind::ContextualKeyword)
}

pub(crate) fn skip_attribute_lists(children: &[SyntaxElement], mut idx: usize) -> usize {
    while let Some(SyntaxElement::Node(n)) = children.get(idx) {
        if n.kind() == SyntaxKind::AttributeList {
            idx += 1;
        } else {
            break;
        }
    }
    idx
}

pub(crate) fn is_member_modifier(tok: &SyntaxToken) -> bool {
    tok.kind.is_keyword()
        && matches!(
            tok.text.as_str(),
            "public"
                | "private"
                | "protected"
                | "internal"
                | "static"
                | "abstract"
                | "sealed"
                | "partial"
                | "unsafe"
                | "new"
                | "readonly"
                | "ref"
                | "file"
                | "extern"
                | "virtual"
                | "override"
                | "volatile"
                | "async"
                | "const"
                | "required"
                | "scoped"
                | "fixed"
        )
}

fn take_modifiers<'a>(children: &'a [SyntaxElement], idx: &mut usize) -> Vec<&'a SyntaxToken> {
    *idx = skip_attribute_lists(children, *idx);
    let mut modifiers = Vec::new();
    while let Some(SyntaxElement::Token(tok)) = children.get(*idx)
        && is_member_modifier(tok)
    {
        modifiers.push(tok);
        *idx += 1;
    }
    modifiers
}

/// The header of a class, struct, record, interface or enum.
pub(crate) fn type_header(node: &SyntaxNode) -> Option<TypeHeader<'_>> {
    let (keyword, mut kind) = match node.kind() {
        SyntaxKind::ClassDeclaration => ("class", SymbolKind::Class),
        SyntaxKind::StructDeclaration => ("struct", SymbolKind::Struct),
        SyntaxKind::RecordDeclaration => ("record", SymbolKind::Class),
        SyntaxKind::InterfaceDeclaration => ("interface", SymbolKind::Interface),
        SyntaxKind::EnumDeclaration => ("enum", SymbolKind::Enum),
        _ => return None,
    };
    let children = node.children();
    let mut idx = skip_attribute_lists(children, 0);
    let mut modifiers = Vec::new();
    loop {
        let tok = children.get(idx)?.as_token()?;
        idx += 1;
        if tok.is_keyword(keyword) {
            break;
        }
        modifiers.push(tok);
    }
    let mut name = children.get(idx)?.as_token()?;
    if keyword == "record" && (name.is_keyword("struct") || name.is_keyword("class")) {
        if name.text == "struct" {
            kind = SymbolKind::Struct;
        }
        name = children.get(idx + 1)?.as_token()?;
    }
    is_ident_like(name).then_some(TypeHeader { modifiers, kind, name })
}

/// The header of a delegate: modifiers and name.
pub(crate) fn delegate_header(node: &SyntaxNode) -> Option<TypeHeader<'_>> {
    let children = node.children();
    let mut idx = 0;
    let modifiers = take_modifiers(children, &mut idx);
    children.get(idx)?.as_token().filter(|t| t.is_keyword("delegate"))?;
    idx += 1;
    while children.get(idx)?.as_token().is_some_and(|t| t.is_keyword("ref") || t.is_keyword("readonly")) {
        idx += 1;
    }
    // The return type is one element.
    let name = children.get(idx + 1)?.as_token()?;
    is_ident_like(name).then_some(TypeHeader { modifiers, kind: SymbolKind::Delegate, name })
}

pub(crate) fn member_header(node: &SyntaxNode) -> MemberHeader<'_> {
    let children = node.children();
    let mut idx = 0;
    let modifiers = take_modifiers(children, &mut idx);
    let mut header = MemberHeader { modifiers, ty: None, name: None, more_names: Vec::new() };
    match node.kind() {
        SyntaxKind::ConstructorDeclaration | SyntaxKind::DestructorDeclaration => return header,
        SyntaxKind::OperatorDeclaration | SyntaxKind::IndexerDeclaration => {
            // `static int I<C>.operator +(...)`, `int I.this[int i]`.
            header.name = children[idx..]
                .iter()
                .filter_map(SyntaxElement::as_node)
                .find(|n| {
                    n.kind() == SyntaxKind::QualifiedName
                        && n.last_token().is_some_and(|t| t.text == "." || t.text == "this")
                })
                .map(MemberName::Explicit);
            return header;
        }
        SyntaxKind::EventDeclaration
            if children.get(idx).and_then(SyntaxElement::as_token).is_some_and(|t| t.is_keyword("event")) =>
        {
            idx += 1;
        }
        _ => {}
    }
    header.ty = children.get(idx);
    header.name = match children.get(idx + 1) {
        Some(SyntaxElement::Token(tok)) if is_ident_like(tok) => Some(MemberName::Simple(tok)),
        Some(SyntaxElement::Node(n)) if n.kind() == SyntaxKind::QualifiedName => Some(MemberName::Explicit(n)),
        _ => None,
    };
    if matches!(node.kind(), SyntaxKind::FieldDeclaration | SyntaxKind::EventDeclaration) {
        header.more_names = children[(idx + 2).min(children.len())..]
            .windows(2)
            .filter_map(|pair| match pair {
                [SyntaxElement::Token(comma), SyntaxElement::Token(name)]
                    if comma.kind == SyntaxKind::Comma && is_ident_like(name) =>
                {
                    Some(name)
                }
                _ => None,
            })
            .collect();
    }
    header
}

/// The member has a body or, for a property or event, an accessor with one (or an
/// initializer).
pub(crate) fn has_implementation(node: &SyntaxNode) -> bool {
    node.children().iter().any(|child| match child {
        SyntaxElement::Token(t) => t.kind == SyntaxKind::Operator && t.text == "=",
        SyntaxElement::Node(n) => match n.kind() {
            SyntaxKind::Block | SyntaxKind::ArrowExpressionClause => true,
            SyntaxKind::AccessorList => n.child_nodes().any(has_implementation),
            _ => false,
        },
    })
}

/// The name token of a parameter.
pub(crate) fn extract_parameter_name(param: &SyntaxNode) -> Option<&SyntaxToken> {
    parameter_parts(param).1.last()?.as_token().filter(|tok| is_ident_like(tok))
}

/// The modifiers of a parameter and its type and name elements (only the name in a lambda).
pub(crate) fn parameter_parts(param: &SyntaxNode) -> (Vec<&SyntaxToken>, &[SyntaxElement]) {
    let children = param.children();
    let mut idx = skip_attribute_lists(children, 0);
    let mut modifiers = Vec::new();
    while let Some(SyntaxElement::Token(tok)) = children.get(idx)
        && tok.kind.is_keyword()
        && matches!(tok.text.as_str(), "this" | "params" | "ref" | "out" | "in" | "scoped" | "readonly")
    {
        modifiers.push(tok);
        idx += 1;
    }
    let end = children[idx..]
        .iter()
        .position(|c| c.as_token().is_some_and(|t| t.kind == SyntaxKind::Operator && t.text == "="))
        .map_or(children.len(), |i| idx + i);
    (modifiers, &children[idx..end])
}

/// The names of a `TypeParameterList`.
pub(crate) fn extract_type_parameter_tokens(tp_list: &SyntaxNode) -> Vec<&SyntaxToken> {
    tp_list.child_tokens().filter(|t| is_ident_like(t)).collect()
}
