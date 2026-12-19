//! Roslyn `.editorconfig` naming convention verification (`dotnet_naming_rule.*`, `IDE1006`).
//!
//! Pure syntactic extraction of C# symbols from the lossless `csfmt-syntax` CST,
//! evaluated against resolved [`csfmt_config::NamingRule`] rules with Roslyn-compatible
//! specificity ordering, C# default accessibility rules, and suppression support.

use std::cmp::Reverse;

use csfmt_config::{
    FormatOptions, NamingRule, Severity, SymbolAccessibility, SymbolKind, SymbolModifier,
};
use csfmt_syntax::{LineIndex, SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken};

use crate::suppressions::SuppressionMap;
use crate::{LintDiagnostic, LintSeverity};

/// Roslyn diagnostic ID for naming rule violations.
pub(crate) const NAMING_RULE_ID: &str = "IDE1006";
/// Human-readable kebab-case alias recognized in `LintConfig` and `// csfmt-ignore`.
pub(crate) const NAMING_RULE_NAME: &str = "naming-convention";

/// Evaluates all `.editorconfig` naming rules configured in `options` against `root`.
pub(crate) fn run_naming_rules(
    root: &SyntaxNode,
    line_index: &LineIndex,
    options: &FormatOptions,
    suppressions: &SuppressionMap,
) -> Vec<LintDiagnostic> {
    if options.diagnostic_severity(NAMING_RULE_ID) == Some(Severity::None) {
        return Vec::new();
    }

    let rules = options.naming_rules();
    if rules.is_empty() {
        return Vec::new();
    }

    run_naming_rules_with_resolved(root, line_index, &rules, suppressions)
}

/// Evaluates an already-resolved slice of [`NamingRule`]s against `root`.
pub(crate) fn run_naming_rules_with_resolved(
    root: &SyntaxNode,
    line_index: &LineIndex,
    rules: &[NamingRule],
    suppressions: &SuppressionMap,
) -> Vec<LintDiagnostic> {
    if rules.is_empty() {
        return Vec::new();
    }

    // Order rules by Roslyn specificity (more required modifiers, narrower symbol kinds,
    // narrower accessibilities), preserving declaration order as a stable tie-breaker.
    let mut ordered: Vec<(usize, &NamingRule)> = rules.iter().enumerate().collect();
    ordered.sort_by_key(|(decl_idx, rule)| rule_specificity_key(rule, *decl_idx));
    let ordered_rules: Vec<&NamingRule> = ordered.into_iter().map(|(_, r)| r).collect();

    let mut checker = NamingChecker {
        rules: &ordered_rules,
        line_index,
        suppressions,
        diagnostics: Vec::new(),
    };
    checker.visit_node(root, ContainerKind::TopLevel, None);
    checker
        .diagnostics
        .sort_by_key(|d| (d.range.start, d.range.end, d.rule_id));
    checker.diagnostics
}

/// Computes a sort key where smaller values indicate higher specificity / priority.
fn rule_specificity_key(
    rule: &NamingRule,
    decl_idx: usize,
) -> (Reverse<usize>, Reverse<bool>, usize, usize, usize) {
    let mod_count = count_distinct_modifiers(&rule.symbols.required_modifiers);
    let has_const = rule.symbols.required_modifiers.contains(&SymbolModifier::Const);

    let kind_count = if rule.symbols.applicable_kinds.is_empty()
        || rule.symbols.applicable_kinds.contains(&SymbolKind::All)
    {
        usize::MAX
    } else {
        count_distinct(&rule.symbols.applicable_kinds)
    };

    let acc_count = if rule.symbols.applicable_accessibilities.is_empty()
        || rule
            .symbols
            .applicable_accessibilities
            .contains(&SymbolAccessibility::All)
    {
        usize::MAX
    } else {
        count_distinct(&rule.symbols.applicable_accessibilities)
    };

    (Reverse(mod_count), Reverse(has_const), kind_count, acc_count, decl_idx)
}

fn count_distinct_modifiers(mods: &[SymbolModifier]) -> usize {
    let mut seen: Vec<SymbolModifier> = Vec::with_capacity(mods.len());
    for &m in mods {
        if m != SymbolModifier::All && !seen.contains(&m) {
            seen.push(m);
        }
    }
    seen.len()
}

fn count_distinct<T: Copy + PartialEq>(items: &[T]) -> usize {
    let mut seen: Vec<T> = Vec::with_capacity(items.len());
    for &item in items {
        if !seen.contains(&item) {
            seen.push(item);
        }
    }
    seen.len()
}

/// Enclosing declaration container determining implicit C# default accessibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContainerKind {
    /// Compilation unit or namespace: top-level types default to `internal`.
    TopLevel,
    /// `class`, `struct`, or `record`: members and nested types default to `private`.
    ClassOrStruct,
    /// `interface`: members and nested types default to `public`.
    Interface,
}

impl ContainerKind {
    const fn default_type_accessibility(self) -> SymbolAccessibility {
        match self {
            Self::TopLevel => SymbolAccessibility::Internal,
            Self::ClassOrStruct => SymbolAccessibility::Private,
            Self::Interface => SymbolAccessibility::Public,
        }
    }

    const fn default_member_accessibility(self) -> SymbolAccessibility {
        match self {
            Self::TopLevel | Self::ClassOrStruct => SymbolAccessibility::Private,
            Self::Interface => SymbolAccessibility::Public,
        }
    }
}

struct NamingChecker<'a> {
    rules: &'a [&'a NamingRule],
    line_index: &'a LineIndex,
    suppressions: &'a SuppressionMap,
    diagnostics: Vec<LintDiagnostic>,
}

impl<'a> NamingChecker<'a> {
    fn visit_node(
        &mut self,
        node: &SyntaxNode,
        container: ContainerKind,
        parent_kind: Option<SyntaxKind>,
    ) {
        let kind = node.kind();

        match kind {
            SyntaxKind::CompilationUnit
            | SyntaxKind::NamespaceDeclaration
            | SyntaxKind::FileScopedNamespaceDeclaration => {
                self.visit_children(node, ContainerKind::TopLevel, Some(kind));
                return;
            }
            SyntaxKind::ClassDeclaration => {
                self.check_simple_type(node, SymbolKind::Class, "class", container);
                self.visit_children(node, ContainerKind::ClassOrStruct, Some(kind));
                return;
            }
            SyntaxKind::StructDeclaration => {
                self.check_simple_type(node, SymbolKind::Struct, "struct", container);
                self.visit_children(node, ContainerKind::ClassOrStruct, Some(kind));
                return;
            }
            SyntaxKind::RecordDeclaration => {
                self.check_record_type(node, container);
                self.visit_children(node, ContainerKind::ClassOrStruct, Some(kind));
                return;
            }
            SyntaxKind::InterfaceDeclaration => {
                self.check_simple_type(node, SymbolKind::Interface, "interface", container);
                self.visit_children(node, ContainerKind::Interface, Some(kind));
                return;
            }
            SyntaxKind::EnumDeclaration => {
                self.check_simple_type(node, SymbolKind::Enum, "enum", container);
                return;
            }
            SyntaxKind::DelegateDeclaration => {
                self.check_delegate(node, container);
                self.visit_children(node, container, Some(kind));
                return;
            }
            SyntaxKind::MethodDeclaration => {
                self.check_method_or_property(node, SymbolKind::Method, container);
            }
            SyntaxKind::PropertyDeclaration => {
                self.check_method_or_property(node, SymbolKind::Property, container);
            }
            SyntaxKind::FieldDeclaration => {
                self.check_field(node, container);
            }
            SyntaxKind::EventDeclaration => {
                self.check_event(node, container);
            }
            SyntaxKind::LocalFunctionStatement => {
                self.check_local_function(node);
            }
            SyntaxKind::ParameterList if parent_kind == Some(SyntaxKind::RecordDeclaration) => {
                // Positional record parameters (e.g. `record Person(string FirstName)`)
                // synthesize public properties in C# and follow property naming rules.
                for param in node.children_by_kind(SyntaxKind::Parameter) {
                    if let Some(name_tok) = extract_parameter_name(param) {
                        self.check_symbol(
                            SymbolKind::Property,
                            SymbolAccessibility::Public,
                            &[],
                            name_tok,
                        );
                    }
                    // Still visit default value expressions inside the parameter.
                    self.visit_children(param, container, Some(SyntaxKind::Parameter));
                }
                return;
            }
            SyntaxKind::Parameter => {
                if let Some(name_tok) = extract_parameter_name(node) {
                    self.check_symbol(
                        SymbolKind::Parameter,
                        SymbolAccessibility::Local,
                        &[],
                        name_tok,
                    );
                }
            }
            _ => {}
        }

        self.visit_children(node, container, Some(kind));
    }

    fn visit_children(
        &mut self,
        node: &SyntaxNode,
        container: ContainerKind,
        parent_kind: Option<SyntaxKind>,
    ) {
        for child in node.child_nodes() {
            self.visit_node(child, container, parent_kind);
        }
    }

    fn check_simple_type(
        &mut self,
        node: &SyntaxNode,
        sym_kind: SymbolKind,
        decl_keyword: &str,
        container: ContainerKind,
    ) {
        let children = node.children();
        let mut idx = skip_attribute_lists(children, 0);
        let mut mod_tokens = Vec::new();
        let mut found_kw = false;
        while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
            if tok.is_keyword(decl_keyword) {
                idx += 1;
                found_kw = true;
                break;
            }
            mod_tokens.push(tok);
            idx += 1;
        }
        if !found_kw {
            return;
        }
        let Some(SyntaxElement::Token(name_tok)) = children.get(idx) else {
            return;
        };
        if !is_ident_like(name_tok) {
            return;
        }
        let (acc, mods) = extract_modifiers(&mod_tokens, container.default_type_accessibility());
        self.check_symbol(sym_kind, acc, &mods, name_tok);
    }

    fn check_record_type(&mut self, node: &SyntaxNode, container: ContainerKind) {
        let children = node.children();
        let mut idx = skip_attribute_lists(children, 0);
        let mut mod_tokens = Vec::new();
        let mut found_kw = false;
        while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
            if tok.is_keyword("record") {
                idx += 1;
                found_kw = true;
                break;
            }
            mod_tokens.push(tok);
            idx += 1;
        }
        if !found_kw {
            return;
        }

        let mut sym_kind = SymbolKind::Class;
        if let Some(SyntaxElement::Token(tok)) = children.get(idx) {
            if tok.is_keyword("struct") {
                sym_kind = SymbolKind::Struct;
                idx += 1;
            } else if tok.is_keyword("class") {
                idx += 1;
            }
        }

        let Some(SyntaxElement::Token(name_tok)) = children.get(idx) else {
            return;
        };
        if !is_ident_like(name_tok) {
            return;
        }
        let (acc, mods) = extract_modifiers(&mod_tokens, container.default_type_accessibility());
        self.check_symbol(sym_kind, acc, &mods, name_tok);
    }

    fn check_delegate(&mut self, node: &SyntaxNode, container: ContainerKind) {
        let children = node.children();
        let mut idx = skip_attribute_lists(children, 0);
        let mut mod_tokens = Vec::new();
        let mut found_kw = false;
        while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
            if tok.is_keyword("delegate") {
                idx += 1;
                found_kw = true;
                break;
            }
            mod_tokens.push(tok);
            idx += 1;
        }
        if !found_kw {
            return;
        }

        // Optional `ref` / `ref readonly` return modifier.
        if let Some(SyntaxElement::Token(tok)) = children.get(idx)
            && tok.is_keyword("ref")
        {
            idx += 1;
            if let Some(SyntaxElement::Token(ro)) = children.get(idx)
                && ro.is_keyword("readonly")
            {
                idx += 1;
            }
        }

        // Skip the single return-type element.
        if idx >= children.len() {
            return;
        }
        idx += 1;

        let Some(SyntaxElement::Token(name_tok)) = children.get(idx) else {
            return;
        };
        if !is_ident_like(name_tok) {
            return;
        }
        let (acc, mods) = extract_modifiers(&mod_tokens, container.default_type_accessibility());
        self.check_symbol(SymbolKind::Delegate, acc, &mods, name_tok);
    }

    fn check_method_or_property(
        &mut self,
        node: &SyntaxNode,
        sym_kind: SymbolKind,
        container: ContainerKind,
    ) {
        let children = node.children();
        let mut idx = skip_attribute_lists(children, 0);
        let mut mod_tokens = Vec::new();
        while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
            if is_member_modifier(tok) {
                mod_tokens.push(tok);
                idx += 1;
            } else {
                break;
            }
        }

        // Skip the single member type element.
        if idx >= children.len() {
            return;
        }
        idx += 1;

        // If the member name element is a `QualifiedName` node (e.g. `IDisposable.Dispose`),
        // it is an explicit interface implementation and must be excluded.
        let Some(SyntaxElement::Token(name_tok)) = children.get(idx) else {
            return;
        };
        if !is_ident_like(name_tok) {
            return;
        }

        let (acc, mods) = extract_modifiers(&mod_tokens, container.default_member_accessibility());
        self.check_symbol(sym_kind, acc, &mods, name_tok);
    }

    fn check_field(&mut self, node: &SyntaxNode, container: ContainerKind) {
        let children = node.children();
        let mut idx = skip_attribute_lists(children, 0);
        let mut mod_tokens = Vec::new();
        while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
            if is_member_modifier(tok) {
                mod_tokens.push(tok);
                idx += 1;
            } else {
                break;
            }
        }

        // Skip the single field type element.
        if idx >= children.len() {
            return;
        }
        idx += 1;

        let (acc, mods) = extract_modifiers(&mod_tokens, container.default_member_accessibility());

        // First declarator name.
        if let Some(SyntaxElement::Token(name_tok)) = children.get(idx)
            && is_ident_like(name_tok)
        {
            self.check_symbol(SymbolKind::Field, acc, &mods, name_tok);
            idx += 1;
        }

        // Additional comma-separated declarators: `int a = 1, b = 2, c;`
        while idx < children.len() {
            if let SyntaxElement::Token(tok) = &children[idx]
                && tok.kind == SyntaxKind::Comma
                && let Some(SyntaxElement::Token(name_tok)) = children.get(idx + 1)
                && is_ident_like(name_tok)
            {
                self.check_symbol(SymbolKind::Field, acc, &mods, name_tok);
                idx += 2;
                continue;
            }
            idx += 1;
        }
    }

    fn check_event(&mut self, node: &SyntaxNode, container: ContainerKind) {
        let children = node.children();
        let mut idx = skip_attribute_lists(children, 0);
        let mut mod_tokens = Vec::new();
        let mut found_kw = false;
        while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
            if tok.is_keyword("event") {
                idx += 1;
                found_kw = true;
                break;
            }
            mod_tokens.push(tok);
            idx += 1;
        }
        if !found_kw {
            return;
        }

        // Skip the single event delegate type element.
        if idx >= children.len() {
            return;
        }
        idx += 1;

        // Explicit interface event (`event Action IFoo.Changed { ... }`) has a `QualifiedName`
        // node here and is excluded.
        let Some(SyntaxElement::Token(first_name)) = children.get(idx) else {
            return;
        };
        if !is_ident_like(first_name) {
            return;
        }

        let (acc, mods) = extract_modifiers(&mod_tokens, container.default_member_accessibility());
        self.check_symbol(SymbolKind::Event, acc, &mods, first_name);
        idx += 1;

        // Additional comma-separated field-like event declarators: `event Action Started, Stopped;`
        while idx < children.len() {
            if let SyntaxElement::Token(tok) = &children[idx]
                && tok.kind == SyntaxKind::Comma
                && let Some(SyntaxElement::Token(name_tok)) = children.get(idx + 1)
                && is_ident_like(name_tok)
            {
                self.check_symbol(SymbolKind::Event, acc, &mods, name_tok);
                idx += 2;
                continue;
            }
            idx += 1;
        }
    }

    fn check_local_function(&mut self, node: &SyntaxNode) {
        let children = node.children();
        let mut idx = skip_attribute_lists(children, 0);
        let mut mod_tokens = Vec::new();
        while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
            if is_local_function_modifier(tok) {
                mod_tokens.push(tok);
                idx += 1;
            } else {
                break;
            }
        }

        // Skip the single return-type element.
        if idx >= children.len() {
            return;
        }
        idx += 1;

        let Some(SyntaxElement::Token(name_tok)) = children.get(idx) else {
            return;
        };
        if !is_ident_like(name_tok) {
            return;
        }
        let (_, mods) = extract_modifiers(&mod_tokens, SymbolAccessibility::Local);
        self.check_symbol(
            SymbolKind::LocalFunction,
            SymbolAccessibility::Local,
            &mods,
            name_tok,
        );
    }

    fn check_symbol(
        &mut self,
        kind: SymbolKind,
        accessibility: SymbolAccessibility,
        modifiers: &[SymbolModifier],
        name_tok: &SyntaxToken,
    ) {
        let ident = name_tok.text.as_str();
        if is_discard_identifier(ident) {
            return;
        }

        let Some(rule) = self
            .rules
            .iter()
            .copied()
            .find(|r| r.symbols.matches_symbol(kind, accessibility, modifiers))
        else {
            return;
        };

        let Some(severity) = map_severity(rule.severity) else {
            return;
        };

        if rule.style.matches(ident) {
            return;
        }

        let (line, column) = self.line_index.line_col_one_based(name_tok.range.start);
        if self.suppressions.is_suppressed(
            NAMING_RULE_ID,
            NAMING_RULE_NAME,
            name_tok.range.start,
            line,
        ) {
            return;
        }

        let suggestion = rule.style.suggest(ident);
        let message = if suggestion != ident {
            format!(
                "Naming rule violation ({}): '{}' should be '{}'",
                rule.name, ident, suggestion
            )
        } else {
            format!(
                "Naming rule violation ({}): '{}' does not match style '{}'",
                rule.name, ident, rule.style.name
            )
        };

        self.diagnostics.push(LintDiagnostic {
            rule_id: NAMING_RULE_ID,
            severity,
            message,
            range: name_tok.range,
            line,
            column,
            fix: None,
        });
    }
}

fn map_severity(severity: Severity) -> Option<LintSeverity> {
    match severity {
        Severity::None => None,
        Severity::Error => Some(LintSeverity::Error),
        Severity::Warning => Some(LintSeverity::Warning),
        Severity::Suggestion | Severity::Silent => Some(LintSeverity::Info),
    }
}

fn skip_attribute_lists(children: &[SyntaxElement], mut idx: usize) -> usize {
    while let Some(SyntaxElement::Node(n)) = children.get(idx) {
        if n.kind() == SyntaxKind::AttributeList {
            idx += 1;
        } else {
            break;
        }
    }
    idx
}

fn is_ident_like(tok: &SyntaxToken) -> bool {
    matches!(tok.kind, SyntaxKind::Identifier | SyntaxKind::ContextualKeyword)
}

fn is_discard_identifier(ident: &str) -> bool {
    let bare = ident.strip_prefix('@').unwrap_or(ident);
    bare == "_"
}

fn is_member_modifier(tok: &SyntaxToken) -> bool {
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

fn is_local_function_modifier(tok: &SyntaxToken) -> bool {
    tok.kind.is_keyword()
        && matches!(
            tok.text.as_str(),
            "static" | "async" | "unsafe" | "extern" | "ref" | "readonly"
        )
}

fn is_parameter_modifier(tok: &SyntaxToken) -> bool {
    tok.kind.is_keyword()
        && matches!(
            tok.text.as_str(),
            "this" | "params" | "ref" | "out" | "in" | "scoped" | "readonly"
        )
}

fn extract_modifiers(
    tokens: &[&SyntaxToken],
    default_acc: SymbolAccessibility,
) -> (SymbolAccessibility, Vec<SymbolModifier>) {
    let mut has_public = false;
    let mut has_internal = false;
    let mut has_protected = false;
    let mut has_private = false;
    let mut has_file = false;
    let mut modifiers = Vec::new();

    for tok in tokens {
        if !tok.kind.is_keyword() {
            continue;
        }
        match tok.text.as_str() {
            "public" => has_public = true,
            "internal" => has_internal = true,
            "protected" => has_protected = true,
            "private" => has_private = true,
            "file" => has_file = true,
            "static" => push_unique(&mut modifiers, SymbolModifier::Static),
            "readonly" => push_unique(&mut modifiers, SymbolModifier::ReadOnly),
            "const" => {
                // In C# / Roslyn, `const` fields are implicitly `static`.
                push_unique(&mut modifiers, SymbolModifier::Const);
                push_unique(&mut modifiers, SymbolModifier::Static);
            }
            "abstract" => push_unique(&mut modifiers, SymbolModifier::Abstract),
            "async" => push_unique(&mut modifiers, SymbolModifier::Async),
            _ => {}
        }
    }

    let acc = if has_protected && has_internal {
        SymbolAccessibility::ProtectedInternal
    } else if has_private && has_protected {
        SymbolAccessibility::PrivateProtected
    } else if has_public {
        SymbolAccessibility::Public
    } else if has_internal {
        SymbolAccessibility::Internal
    } else if has_protected {
        SymbolAccessibility::Protected
    } else if has_private {
        SymbolAccessibility::Private
    } else if has_file {
        SymbolAccessibility::Internal
    } else {
        default_acc
    };

    (acc, modifiers)
}

fn push_unique<T: Copy + PartialEq>(vec: &mut Vec<T>, val: T) {
    if !vec.contains(&val) {
        vec.push(val);
    }
}

fn extract_parameter_name(param: &SyntaxNode) -> Option<&SyntaxToken> {
    let children = param.children();
    let mut idx = skip_attribute_lists(children, 0);
    while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
        if is_parameter_modifier(tok) {
            idx += 1;
        } else {
            break;
        }
    }

    // Collect elements before optional default value `= <expr>`.
    let mut end = idx;
    while end < children.len() {
        if let SyntaxElement::Token(tok) = &children[end]
            && tok.kind == SyntaxKind::Operator
            && tok.text == "="
        {
            break;
        }
        end += 1;
    }

    let header = &children[idx..end];
    match header.len() {
        // Untyped lambda parameter: `(x, y) => ...`
        1 => header[0].as_token().filter(|tok| is_ident_like(tok)),
        // Typed parameter: `(int x = 0)`
        n if n >= 2 => header[n - 1].as_token().filter(|tok| is_ident_like(tok)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::Path;

    use csfmt_config::{FormatOptions, MemoryConfigFs, resolve_options};

    use crate::{LintConfig, LintDiagnostic, LintSeverity, lint_naming, lint_str_with_options};

    fn options_from_editorconfig(content: &str) -> FormatOptions {
        let mut fs = MemoryConfigFs::default();
        fs.insert("/repo/.editorconfig", content);
        resolve_options(Path::new("/repo/src/Test.cs"), &fs)
    }

    fn diag_summary(diags: &[LintDiagnostic]) -> Vec<(&'static str, LintSeverity, usize, usize, &str)> {
        diags
            .iter()
            .map(|d| (d.rule_id, d.severity, d.line, d.column, d.message.as_str()))
            .collect()
    }

    // =========================================================================
    // 1. Interfaces (I + PascalCase)
    // =========================================================================

    #[test]
    fn interfaces_must_begin_with_i_and_pascal_case() {
        let opts = options_from_editorconfig(
            r#"
root = true
[*.cs]
dotnet_naming_rule.interface_should_be_begins_with_i.severity = error
dotnet_naming_rule.interface_should_be_begins_with_i.symbols = interface_symbols
dotnet_naming_rule.interface_should_be_begins_with_i.style = begins_with_i
dotnet_naming_symbols.interface_symbols.applicable_kinds = interface
dotnet_naming_symbols.interface_symbols.applicable_accessibilities = *
dotnet_naming_style.begins_with_i.required_prefix = I
dotnet_naming_style.begins_with_i.capitalization = pascal_case
"#,
        );

        let src = r#"public interface IPolicy {}
public interface Policy {}
interface InternalService {}
class Outer {
    interface badNested {}
    public interface IGoodNested {}
}
"#;
        let diags = lint_naming(src, &opts);
        assert_eq!(diags.len(), 3, "diagnostics: {diags:?}");

        assert_eq!(diags[0].rule_id, "IDE1006");
        assert_eq!(diags[0].severity, LintSeverity::Error);
        assert_eq!((diags[0].line, diags[0].column), (2, 18));
        assert_eq!(&src[diags[0].range.start..diags[0].range.end], "Policy");
        assert_eq!(
            diags[0].message,
            "Naming rule violation (interface_should_be_begins_with_i): 'Policy' should be 'IPolicy'"
        );
        assert!(diags[0].fix.is_none());

        assert_eq!((diags[1].line, diags[1].column), (3, 11));
        assert_eq!(
            diags[1].message,
            "Naming rule violation (interface_should_be_begins_with_i): 'InternalService' should be 'IInternalService'"
        );

        assert_eq!((diags[2].line, diags[2].column), (5, 15));
        assert_eq!(
            diags[2].message,
            "Naming rule violation (interface_should_be_begins_with_i): 'badNested' should be 'IBadNested'"
        );
    }

    // =========================================================================
    // 2. Private fields (_camelCase) + multi-declarators + complex field types
    // =========================================================================

    #[test]
    fn private_fields_underscore_camel_case_and_multi_declarators() {
        let opts = options_from_editorconfig(
            r#"
root = true
[*.cs]
dotnet_naming_rule.private_fields_underscore.severity = warning
dotnet_naming_rule.private_fields_underscore.symbols = private_fields
dotnet_naming_rule.private_fields_underscore.style = underscore_camel
dotnet_naming_symbols.private_fields.applicable_kinds = field
dotnet_naming_symbols.private_fields.applicable_accessibilities = private
dotnet_naming_style.underscore_camel.required_prefix = _
dotnet_naming_style.underscore_camel.capitalization = camel_case
"#,
        );

        let src = r#"public class Box {
    private int _good;
    private readonly string? _goodNullable;
    private int[] BadArray;
    private (int A, string B) BadTuple;
    int implicitPrivate = 1, _okSecond = 2, BadThird = 3;
    public int PublicIgnored;
    internal int InternalIgnored;
    protected int ProtectedIgnored;
}
"#;
        let diags = lint_naming(src, &opts);
        assert_eq!(diags.len(), 4, "diagnostics: {diags:?}");

        assert_eq!(&src[diags[0].range.start..diags[0].range.end], "BadArray");
        assert_eq!((diags[0].line, diags[0].column), (4, 19));
        assert_eq!(
            diags[0].message,
            "Naming rule violation (private_fields_underscore): 'BadArray' should be '_badArray'"
        );

        assert_eq!(&src[diags[1].range.start..diags[1].range.end], "BadTuple");
        assert_eq!((diags[1].line, diags[1].column), (5, 31));

        assert_eq!(
            &src[diags[2].range.start..diags[2].range.end],
            "implicitPrivate"
        );
        assert_eq!((diags[2].line, diags[2].column), (6, 9));
        assert_eq!(
            diags[2].message,
            "Naming rule violation (private_fields_underscore): 'implicitPrivate' should be '_implicitPrivate'"
        );

        assert_eq!(&src[diags[3].range.start..diags[3].range.end], "BadThird");
        assert_eq!((diags[3].line, diags[3].column), (6, 45));
        assert_eq!(
            diags[3].message,
            "Naming rule violation (private_fields_underscore): 'BadThird' should be '_badThird'"
        );
    }

    // =========================================================================
    // 3. Real Polly/.editorconfig static fields rule + rule specificity order
    // =========================================================================

    #[test]
    fn polly_static_fields_rule_and_specificity_over_general_private_fields() {
        // Intentionally declare the LESS specific private_fields rule FIRST to verify
        // Roslyn specificity ordering still selects static_fields_should_have_prefix first!
        let opts = options_from_editorconfig(
            r#"
root = true
[*.cs]
dotnet_naming_rule.private_fields_should_have_underscore.severity = warning
dotnet_naming_rule.private_fields_should_have_underscore.symbols = private_fields
dotnet_naming_rule.private_fields_should_have_underscore.style = underscore_camel
dotnet_naming_symbols.private_fields.applicable_kinds = field
dotnet_naming_symbols.private_fields.applicable_accessibilities = private
dotnet_naming_style.underscore_camel.required_prefix = _
dotnet_naming_style.underscore_camel.capitalization = camel_case

# Real Polly/.editorconfig static field rule
dotnet_naming_rule.static_fields_should_have_prefix.severity = warning
dotnet_naming_rule.static_fields_should_have_prefix.symbols  = static_fields
dotnet_naming_rule.static_fields_should_have_prefix.style    = static_prefix_style
dotnet_naming_symbols.static_fields.applicable_kinds   = field
dotnet_naming_symbols.static_fields.required_modifiers = static
dotnet_naming_symbols.static_fields.applicable_accessibilities = private, internal, private_protected
dotnet_naming_style.static_prefix_style.required_prefix =
dotnet_naming_style.static_prefix_style.capitalization = pascal_case
"#,
        );

        let src = r#"public class ResiliencePipeline {
    private static readonly int DefaultTimeout = 30;
    private static int _badStatic = 1;
    internal static string badInternalStatic = "x";
    private protected static int badPrivateProtected = 2;
    protected private static int badReversedMods = 3;
    public static int publicNotCovered = 4;
    private const int DefaultRetries = 3;
    private int _validInstance;
    private int BadInstance;
}
"#;
        let diags = lint_naming(src, &opts);
        assert_eq!(diags.len(), 5, "diagnostics: {diags:?}");

        assert_eq!(
            diags[0].message,
            "Naming rule violation (static_fields_should_have_prefix): '_badStatic' should be 'BadStatic'"
        );
        assert_eq!((diags[0].line, diags[0].column), (3, 24));

        assert_eq!(
            diags[1].message,
            "Naming rule violation (static_fields_should_have_prefix): 'badInternalStatic' should be 'BadInternalStatic'"
        );
        assert_eq!((diags[1].line, diags[1].column), (4, 28));

        assert_eq!(
            diags[2].message,
            "Naming rule violation (static_fields_should_have_prefix): 'badPrivateProtected' should be 'BadPrivateProtected'"
        );
        assert_eq!((diags[2].line, diags[2].column), (5, 34));

        assert_eq!(
            diags[3].message,
            "Naming rule violation (static_fields_should_have_prefix): 'badReversedMods' should be 'BadReversedMods'"
        );
        assert_eq!((diags[3].line, diags[3].column), (6, 34));

        assert_eq!(
            diags[4].message,
            "Naming rule violation (private_fields_should_have_underscore): 'BadInstance' should be '_badInstance'"
        );
        assert_eq!((diags[4].line, diags[4].column), (10, 17));
    }

    // =========================================================================
    // 4. Async methods & local functions (*Async suffix)
    // =========================================================================

    #[test]
    fn async_methods_and_local_functions_require_async_suffix() {
        let opts = options_from_editorconfig(
            r#"
root = true
[*.cs]
dotnet_naming_rule.async_methods_end_in_async.severity = suggestion
dotnet_naming_rule.async_methods_end_in_async.symbols = async_methods
dotnet_naming_rule.async_methods_end_in_async.style = end_in_async
dotnet_naming_symbols.async_methods.applicable_kinds = method, local_function
dotnet_naming_symbols.async_methods.applicable_accessibilities = public, internal, private, protected, protected_internal, private_protected, local
dotnet_naming_symbols.async_methods.required_modifiers = async
dotnet_naming_style.end_in_async.required_suffix = Async
dotnet_naming_style.end_in_async.capitalization = pascal_case
"#,
        );

        let src = r#"public class Worker {
    public async Task ExecuteAsync() => await Task.Yield();
    public async Task<int> FetchData() => await Task.FromResult(1);
    public void SyncMethod() {}

    void Run() {
        async Task helper() => await Task.Yield();
        static async Task GoodLocalAsync() => await Task.Yield();
        void syncLocal() {}
    }
}
"#;
        let diags = lint_naming(src, &opts);
        assert_eq!(diags.len(), 2, "diagnostics: {diags:?}");

        assert_eq!(diags[0].severity, LintSeverity::Info);
        assert_eq!((diags[0].line, diags[0].column), (3, 28));
        assert_eq!(
            diags[0].message,
            "Naming rule violation (async_methods_end_in_async): 'FetchData' should be 'FetchDataAsync'"
        );

        assert_eq!(diags[1].severity, LintSeverity::Info);
        assert_eq!((diags[1].line, diags[1].column), (7, 20));
        assert_eq!(
            diags[1].message,
            "Naming rule violation (async_methods_end_in_async): 'helper' should be 'HelperAsync'"
        );
    }

    // =========================================================================
    // 5. Constants (ALL_UPPER and PascalCase) beat static/private field rules
    // =========================================================================

    #[test]
    fn constants_all_upper_and_pascal_case_rules() {
        let upper_opts = options_from_editorconfig(
            r#"
root = true
[*.cs]
dotnet_naming_rule.static_fields.severity = warning
dotnet_naming_rule.static_fields.symbols = static_fields
dotnet_naming_rule.static_fields.style = s_camel
dotnet_naming_symbols.static_fields.applicable_kinds = field
dotnet_naming_symbols.static_fields.applicable_accessibilities = private
dotnet_naming_symbols.static_fields.required_modifiers = static
dotnet_naming_style.s_camel.required_prefix = s_
dotnet_naming_style.s_camel.capitalization = camel_case

dotnet_naming_rule.constants_all_upper.severity = error
dotnet_naming_rule.constants_all_upper.symbols = const_fields
dotnet_naming_rule.constants_all_upper.style = all_upper_snake
dotnet_naming_symbols.const_fields.applicable_kinds = field
dotnet_naming_symbols.const_fields.applicable_accessibilities = *
dotnet_naming_symbols.const_fields.required_modifiers = const
dotnet_naming_style.all_upper_snake.capitalization = all_upper
dotnet_naming_style.all_upper_snake.word_separator = _
"#,
        );

        let src = r#"public class Limits {
    public const int MAX_RETRIES = 5;
    private const int maxRetries = 5;
    private static int s_count = 0;
    private static int BadStatic = 0;
}
"#;
        let diags = lint_naming(src, &upper_opts);
        assert_eq!(diags.len(), 2, "diagnostics: {diags:?}");

        assert_eq!(diags[0].severity, LintSeverity::Error);
        assert_eq!(
            diags[0].message,
            "Naming rule violation (constants_all_upper): 'maxRetries' should be 'MAX_RETRIES'"
        );

        assert_eq!(diags[1].severity, LintSeverity::Warning);
        assert_eq!(
            diags[1].message,
            "Naming rule violation (static_fields): 'BadStatic' should be 's_badStatic'"
        );

        // Also test PascalCase constants
        let pascal_opts = options_from_editorconfig(
            r#"
root = true
[*.cs]
dotnet_naming_rule.constants_pascal.severity = warning
dotnet_naming_rule.constants_pascal.symbols = const_fields
dotnet_naming_rule.constants_pascal.style = pascal
dotnet_naming_symbols.const_fields.applicable_kinds = field
dotnet_naming_symbols.const_fields.applicable_accessibilities = *
dotnet_naming_symbols.const_fields.required_modifiers = const
dotnet_naming_style.pascal.capitalization = pascal_case
"#,
        );
        let src2 = "class C { const int GoodConst = 1; const int bad_const = 2; }\n";
        let diags2 = lint_naming(src2, &pascal_opts);
        assert_eq!(diags2.len(), 1);
        assert_eq!(
            diags2[0].message,
            "Naming rule violation (constants_pascal): 'bad_const' should be 'BadConst'"
        );
    }

    // =========================================================================
    // 6. Parameters (camelCase), record positional props, discards
    // =========================================================================

    #[test]
    fn parameters_camel_case_and_record_positional_properties() {
        let opts = options_from_editorconfig(
            r#"
root = true
[*.cs]
dotnet_naming_rule.parameters_camel.severity = warning
dotnet_naming_rule.parameters_camel.symbols = params
dotnet_naming_rule.parameters_camel.style = camel
dotnet_naming_symbols.params.applicable_kinds = parameter
dotnet_naming_symbols.params.applicable_accessibilities = local
dotnet_naming_style.camel.capitalization = camel_case

dotnet_naming_rule.public_properties_pascal.severity = warning
dotnet_naming_rule.public_properties_pascal.symbols = pub_props
dotnet_naming_rule.public_properties_pascal.style = pascal
dotnet_naming_symbols.pub_props.applicable_kinds = property
dotnet_naming_symbols.pub_props.applicable_accessibilities = public
dotnet_naming_style.pascal.capitalization = pascal_case
"#,
        );

        let src = r#"public delegate void Handler(int GoodArg, string okArg);
public record Person(string FirstName, int badProp);
public class Service(int BadPrimaryParam) {
    public Service(string BadCtorParam, int _) {}
    public int this[int BadIndex] => 0;
    public void Run(int ok, ref string BadRef, params int[] _) {
        Func<int, int, int> f = (_, BadLambda) => BadLambda;
        void Local(int BadLocalParam) {}
    }
    public static Service operator +(Service Left, Service right) => right;
}
"#;
        let diags = lint_naming(src, &opts);
        let flagged: Vec<&str> = diags
            .iter()
            .map(|d| &src[d.range.start..d.range.end])
            .collect();
        assert_eq!(
            flagged,
            vec![
                "GoodArg",
                "badProp",
                "BadPrimaryParam",
                "BadCtorParam",
                "BadIndex",
                "BadRef",
                "BadLambda",
                "BadLocalParam",
                "Left",
            ],
            "diagnostics: {diags:?}"
        );
        // Verify record positional parameter `badProp` was checked against property rule, not parameter rule!
        assert!(diags[1].message.contains("public_properties_pascal"));
        assert!(diags[1].message.contains("'BadProp'"));
    }

    // =========================================================================
    // 7. Implicit C# default accessibilities (top-level, class, interface)
    // =========================================================================

    #[test]
    fn implicit_csharp_default_accessibilities_are_respected() {
        let opts = options_from_editorconfig(
            r#"
root = true
[*.cs]
# Top-level types default to internal
dotnet_naming_rule.internal_types_pascal.severity = warning
dotnet_naming_rule.internal_types_pascal.symbols = internal_types
dotnet_naming_rule.internal_types_pascal.style = pascal
dotnet_naming_symbols.internal_types.applicable_kinds = class, struct, enum, delegate
dotnet_naming_symbols.internal_types.applicable_accessibilities = internal
dotnet_naming_style.pascal.capitalization = pascal_case

# Interface members default to public
dotnet_naming_rule.public_members_pascal.severity = error
dotnet_naming_rule.public_members_pascal.symbols = public_members
dotnet_naming_rule.public_members_pascal.style = pascal
dotnet_naming_symbols.public_members.applicable_kinds = method, property, event
dotnet_naming_symbols.public_members.applicable_accessibilities = public

# Class/struct/record members default to private
dotnet_naming_rule.private_methods_camel.severity = suggestion
dotnet_naming_rule.private_methods_camel.symbols = private_methods
dotnet_naming_rule.private_methods_camel.style = camel
dotnet_naming_symbols.private_methods.applicable_kinds = method
dotnet_naming_symbols.private_methods.applicable_accessibilities = private
dotnet_naming_style.camel.capitalization = camel_case
"#,
        );

        let src = r#"namespace Demo;

class badTopClass {
    void BadImplicitPrivateMethod() {}
    public void badExplicitPublicMethod() {}
    class nestedPrivateClassIgnoredByInternalRule {}
}

struct badTopStruct {}
record badTopRecordClass();
record struct badTopRecordStruct();
enum badTopEnum { A }
delegate ref readonly int badTopDelegate();

public interface IService {
    void badInterfaceMethod();
    int badInterfaceProp { get; }
    event Action badInterfaceEvent;
    private void BadExplicitPrivateInInterface() {}
}
"#;
        let diags = lint_naming(src, &opts);
        let summary: Vec<(&str, LintSeverity)> = diags
            .iter()
            .map(|d| (&src[d.range.start..d.range.end], d.severity))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("badTopClass", LintSeverity::Warning),
                ("BadImplicitPrivateMethod", LintSeverity::Info),
                ("badExplicitPublicMethod", LintSeverity::Error),
                ("badTopStruct", LintSeverity::Warning),
                ("badTopRecordClass", LintSeverity::Warning),
                ("badTopRecordStruct", LintSeverity::Warning),
                ("badTopEnum", LintSeverity::Warning),
                ("badTopDelegate", LintSeverity::Warning),
                ("badInterfaceMethod", LintSeverity::Error),
                ("badInterfaceProp", LintSeverity::Error),
                ("badInterfaceEvent", LintSeverity::Error),
                ("BadExplicitPrivateInInterface", LintSeverity::Info),
            ],
            "diagnostics: {diags:?}"
        );
    }

    // =========================================================================
    // 8. Exclusions: explicit interface impl, ctors, dtors, operators, discards
    // =========================================================================

    #[test]
    fn excludes_explicit_interface_impls_ctors_dtors_operators_and_discards() {
        let opts = options_from_editorconfig(
            r#"
root = true
[*.cs]
dotnet_naming_rule.everything_pascal.severity = warning
dotnet_naming_rule.everything_pascal.symbols = all_syms
dotnet_naming_rule.everything_pascal.style = pascal
dotnet_naming_symbols.all_syms.applicable_kinds = method, property, event, field, parameter
dotnet_naming_symbols.all_syms.applicable_accessibilities = *
dotnet_naming_style.pascal.capitalization = pascal_case
"#,
        );

        let src = r#"public class lower_ctor : IDisposable {
    public lower_ctor() {}
    ~lower_ctor() {}
    public static int operator +(lower_ctor A, lower_ctor B) => 0;
    public static implicit operator int(lower_ctor X) => 0;
    void IDisposable.dispose() {}
    int IFoo<int>.lowerProp => 1;
    event Action IFoo.lowerEvent { add {} remove {} }
    private int _ = 0;
    public void GoodMethod(int _) {}
    public event Action GoodEvent, badSecondEvent;
}
"#;
        let diags = lint_naming(src, &opts);
        assert_eq!(diags.len(), 1, "diagnostics: {diags:?}");
        assert_eq!(
            &src[diags[0].range.start..diags[0].range.end],
            "badSecondEvent"
        );
    }

    // =========================================================================
    // 9. Severity::None, Silent, and dotnet_diagnostic.IDE1006.severity
    // =========================================================================

    #[test]
    fn respects_severity_none_silent_and_global_ide1006_severity() {
        let opts = options_from_editorconfig(
            r#"
root = true
[*.cs]
# Specific rule disables checks on static fields with severity = none
dotnet_naming_rule.ignore_static_fields.severity = none
dotnet_naming_rule.ignore_static_fields.symbols = static_fields
dotnet_naming_rule.ignore_static_fields.style = pascal
dotnet_naming_symbols.static_fields.applicable_kinds = field
dotnet_naming_symbols.static_fields.required_modifiers = static
dotnet_naming_symbols.static_fields.applicable_accessibilities = *
dotnet_naming_style.pascal.capitalization = pascal_case

# General rule with silent -> LintSeverity::Info
dotnet_naming_rule.other_fields.severity = silent
dotnet_naming_rule.other_fields.symbols = all_fields
dotnet_naming_rule.other_fields.style = pascal
dotnet_naming_symbols.all_fields.applicable_kinds = field
dotnet_naming_symbols.all_fields.applicable_accessibilities = *
"#,
        );

        let src = r#"class C {
    private static int bad_static;
    private int bad_instance;
}
"#;
        let diags = lint_naming(src, &opts);
        assert_eq!(diags.len(), 1, "diagnostics: {diags:?}");
        assert_eq!(diags[0].severity, LintSeverity::Info);
        assert_eq!(
            &src[diags[0].range.start..diags[0].range.end],
            "bad_instance"
        );

        // Global IDE1006 disablement via dotnet_diagnostic.IDE1006.severity = none
        let mut disabled_opts = opts;
        disabled_opts.apply_property("dotnet_diagnostic.IDE1006.severity", "none");
        assert!(lint_naming(src, &disabled_opts).is_empty());
    }

    // =========================================================================
    // 10. Suppressions: // csfmt-ignore, // csfmt-ignore IDE1006, #pragma, <auto-generated>
    // =========================================================================

    #[test]
    fn respects_csfmt_ignore_pragma_ide1006_and_auto_generated() {
        let opts = options_from_editorconfig(
            r#"
root = true
[*.cs]
dotnet_naming_rule.classes_pascal.severity = warning
dotnet_naming_rule.classes_pascal.symbols = classes
dotnet_naming_rule.classes_pascal.style = pascal
dotnet_naming_symbols.classes.applicable_kinds = class
dotnet_naming_symbols.classes.applicable_accessibilities = *
dotnet_naming_style.pascal.capitalization = pascal_case
"#,
        );

        let src = r#"class badOne {} // csfmt-ignore
// csfmt-ignore
class badTwo {}
// csfmt-ignore IDE1006 -- legacy wire name
class badThree {}
// csfmt-ignore CSL001
class badFour {}
#pragma warning disable IDE1006 // Naming Styles
class badFive {}
#pragma warning restore IDE1006
class badSix {}
#pragma warning disable all
class badSeven {}
#pragma warning restore all
class badEight {}
"#;
        let diags = lint_naming(src, &opts);
        let names: Vec<(&str, usize)> = diags
            .iter()
            .map(|d| (&src[d.range.start..d.range.end], d.line))
            .collect();
        assert_eq!(
            names,
            vec![("badFour", 7), ("badSix", 11), ("badEight", 15)],
            "diagnostics: {diags:?}"
        );

        // <auto-generated> skips naming checks completely
        let auto_gen = "// <auto-generated>\n// Generated code\n// </auto-generated>\nclass badGen {}\n";
        assert!(lint_naming(auto_gen, &opts).is_empty());
    }

    // =========================================================================
    // 11. lint_str_with_options integration + CRLF line/col + LintConfig
    // =========================================================================

    #[test]
    fn lint_str_with_options_combines_and_sorts_csl_and_ide1006_respecting_config() {
        let opts = options_from_editorconfig(
            r#"
root = true
[*.cs]
dotnet_naming_rule.interface_i.severity = error
dotnet_naming_rule.interface_i.symbols = ifaces
dotnet_naming_rule.interface_i.style = prefix_i
dotnet_naming_symbols.ifaces.applicable_kinds = interface
dotnet_naming_symbols.ifaces.applicable_accessibilities = *
dotnet_naming_style.prefix_i.required_prefix = I
dotnet_naming_style.prefix_i.capitalization = pascal_case
"#,
        );

        let src = "public interface BadIface {}\r\nclass C {\r\n    void M() {\r\n        var t = DateTime.Now;\r\n    }\r\n}\r\npublic interface AlsoBad {}\r\n";

        let combined = lint_str_with_options(src, &LintConfig::default(), &opts);
        let summary = diag_summary(&combined);
        assert_eq!(summary.len(), 3, "summary: {summary:?}");
        assert_eq!(
            (summary[0].0, summary[0].1, summary[0].2, summary[0].3),
            ("IDE1006", LintSeverity::Error, 1, 18)
        );
        assert_eq!(
            (summary[1].0, summary[1].1, summary[1].2, summary[1].3),
            ("CSL006", LintSeverity::Info, 4, 17)
        );
        assert_eq!(
            (summary[2].0, summary[2].1, summary[2].2, summary[2].3),
            ("IDE1006", LintSeverity::Error, 7, 18)
        );

        // Disabling IDE1006 leaves only CSL006
        let mut no_ide1006 = LintConfig::default();
        no_ide1006.disabled_rules.insert("IDE1006".to_string());
        assert!(!no_ide1006.is_rule_enabled("IDE1006"));
        let only_csl = lint_str_with_options(src, &no_ide1006, &opts);
        assert_eq!(
            only_csl.iter().map(|d| d.rule_id).collect::<Vec<_>>(),
            vec!["CSL006"]
        );

        // Disabling via kebab-case alias also works
        let mut no_alias = LintConfig::default();
        no_alias
            .disabled_rules
            .insert("naming-convention".to_string());
        assert!(!no_alias.is_rule_enabled("IDE1006"));
        let only_csl_2 = lint_str_with_options(src, &no_alias, &opts);
        assert_eq!(
            only_csl_2.iter().map(|d| d.rule_id).collect::<Vec<_>>(),
            vec!["CSL006"]
        );

        // enabled_only = {IDE1006} runs only naming rules
        let mut only_ide = HashSet::new();
        only_ide.insert("IDE1006".to_string());
        let cfg_only_ide = LintConfig {
            disabled_rules: HashSet::new(),
            enabled_only: Some(only_ide),
        };
        let ide_only_diags = lint_str_with_options(src, &cfg_only_ide, &opts);
        assert_eq!(
            ide_only_diags.iter().map(|d| d.rule_id).collect::<Vec<_>>(),
            vec!["IDE1006", "IDE1006"]
        );
    }

    // =========================================================================
    // 12. Resilient on empty, no-rules, unicode, and malformed inputs
    // =========================================================================

    #[test]
    fn naming_linter_is_resilient_on_empty_default_and_malformed_inputs() {
        let default_opts = FormatOptions::default();
        assert!(lint_naming("class bad {}", &default_opts).is_empty());

        let opts = options_from_editorconfig(
            r#"
root = true
[*.cs]
dotnet_naming_rule.all_pascal.severity = warning
dotnet_naming_rule.all_pascal.symbols = all
dotnet_naming_rule.all_pascal.style = pascal
dotnet_naming_symbols.all.applicable_kinds = *
dotnet_naming_symbols.all.applicable_accessibilities = *
dotnet_naming_style.pascal.capitalization = pascal_case
"#,
        );

        for input in [
            "",
            "   \n\t",
            "class { ??? \"unterminated",
            "delegate ; event ; record ;",
            "void M(int, string =) {}",
        ] {
            let _ = lint_naming(input, &opts);
        }
    }
}
