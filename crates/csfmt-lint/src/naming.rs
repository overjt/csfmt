//! Roslyn `.editorconfig` naming convention verification (`dotnet_naming_rule.*`, `IDE1006`).
//!
//! Emulates Roslyn's `NamingStyleDiagnosticAnalyzer` on the `csfmt-syntax` CST: which symbols
//! it looks at, their accessibility and modifiers, the first rule that applies to them, and
//! where it reports. [`crate::naming_project`] answers what other files decide.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use csfmt_config::{FormatOptions, NamingRule, Severity, SymbolAccessibility, SymbolKind, SymbolModifier};
use csfmt_syntax::{
    LineIndex, SyntaxElement, SyntaxError, SyntaxKind, SyntaxNode, SyntaxToken, TextRange, parse,
};

use crate::declarations::{
    MemberHeader, MemberName, delegate_header, extract_parameter_name, extract_type_parameter_tokens, has_implementation,
    has_modifier, is_ident_like, is_member_modifier, member_header, skip_attribute_lists, stated_accessibility,
    symbol_name, type_header,
};
use crate::naming_project::{
    Member, MergedType, NamingProject, NamingWorkspace, SymbolId, join, member_id, namespace_name_tokens,
    suppresses, type_parameters, with_arity,
};
use crate::rules::extract_interpolation_holes;
use crate::suppressions::SuppressionMap;
use crate::{LintDiagnostic, LintSeverity};

/// Roslyn diagnostic ID for naming rule violations.
pub(crate) const NAMING_RULE_ID: &str = "IDE1006";
/// Human-readable kebab-case alias recognized in `LintConfig` and `// csfmt-ignore`.
pub(crate) const NAMING_RULE_NAME: &str = "naming-convention";

/// An atomic intra-file rename operation for a single eligible `IDE1006` diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RenamePlan {
    /// Index into the diagnostic vector returned alongside this plan.
    pub(crate) diag_idx: usize,
    pub(crate) description: String,
    pub(crate) decl_range: TextRange,
    pub(crate) new_name: String,
    /// Sorted, deduplicated byte ranges of the declaration token and all references.
    pub(crate) edits: Vec<TextRange>,
}

/// The violations of the naming rules of `options` in `root`.
///
/// `file` and `workspace` say where the source comes from: a partial type, an interface or a
/// `[assembly: SuppressMessage]` in another file can decide whether a name is reported.
pub(crate) fn run_naming_rules(
    root: &SyntaxNode,
    source: &str,
    line_index: &LineIndex,
    options: &FormatOptions,
    suppressions: &SuppressionMap,
    origin: Option<(&Path, &dyn NamingWorkspace)>,
) -> Vec<LintDiagnostic> {
    let Some(checker) = check(root, source, line_index, options, suppressions, origin, false) else {
        return Vec::new();
    };
    let mut diagnostics = checker.diagnostics;
    diagnostics.sort_by_key(|d| (d.range.start, d.range.end, d.rule_id));
    diagnostics
}

/// Like [`run_naming_rules`], with safe intra-file [`RenamePlan`]s for eligible diagnostics.
pub(crate) fn run_naming_rules_with_renames(
    root: &SyntaxNode,
    source: &str,
    syntax_errors: &[SyntaxError],
    line_index: &LineIndex,
    options: &FormatOptions,
    suppressions: &SuppressionMap,
) -> (Vec<LintDiagnostic>, Vec<RenamePlan>) {
    let Some(checker) = check(root, source, line_index, options, suppressions, None, true) else {
        return (Vec::new(), Vec::new());
    };
    let plans = resolve_rename_plans(&checker.pending_renames, syntax_errors);
    (checker.diagnostics, plans)
}

fn check<'a>(
    root: &'a SyntaxNode,
    source: &'a str,
    line_index: &'a LineIndex,
    options: &FormatOptions,
    suppressions: &'a SuppressionMap,
    origin: Option<(&'a Path, &'a dyn NamingWorkspace)>,
    collect_renames: bool,
) -> Option<NamingChecker<'a>> {
    if options.is_diagnostic_filtered_out(NAMING_RULE_ID) {
        return None;
    }
    let configured = options.configured_severity(NAMING_RULE_ID);
    if configured == Some(Severity::None) {
        return None;
    }
    let mut checker = NamingChecker {
        root,
        source,
        rules: options.naming_rules(),
        configured_severity: configured,
        line_index,
        suppressions,
        origin,
        project: OnceCell::new(),
        collect_renames,
        types: Vec::new(),
        namespace: String::new(),
        members: Vec::new(),
        declared: HashSet::new(),
        suppressed: 0,
        parameters: Owner::Symbol(SymbolAccessibility::Local),
        type_parameters: Owner::Symbol(SymbolAccessibility::Local),
        block_stack: Vec::new(),
        callable_stack: Vec::new(),
        diagnostics: Vec::new(),
        pending_renames: Vec::new(),
    };
    checker.visit_node(root, ContainerKind::TopLevel, None);
    Some(checker)
}

/// What encloses a declaration: decides its default accessibility and which exclusions apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContainerKind {
    /// Compilation unit or namespace: top-level types default to `internal`.
    TopLevel,
    /// `class`, `struct`, or `record`: members and nested types default to `private`.
    ClassOrStruct,
    /// `interface`: members and nested types default to `public`.
    Interface,
    /// `extension(...)` block.
    Extension,
}

impl ContainerKind {
    const fn default_type_accessibility(self) -> SymbolAccessibility {
        match self {
            Self::TopLevel => SymbolAccessibility::Internal,
            Self::ClassOrStruct | Self::Extension => SymbolAccessibility::Private,
            Self::Interface => SymbolAccessibility::Public,
        }
    }

    const fn default_member_accessibility(self) -> SymbolAccessibility {
        match self {
            Self::TopLevel | Self::ClassOrStruct | Self::Extension => SymbolAccessibility::Private,
            Self::Interface => SymbolAccessibility::Public,
        }
    }
}

/// The symbol whose accessibility a parameter or type parameter has.
#[derive(Debug, Clone, Copy)]
enum Owner {
    Symbol(SymbolAccessibility),
    /// The primary constructor of the innermost type.
    PrimaryConstructor,
    /// The innermost type.
    Type,
}

struct TypeContext<'a> {
    node: &'a SyntaxNode,
    name: Option<&'a str>,
    /// As in [`NamingProject`].
    key: String,
    is_partial: bool,
    /// What this declaration alone says.
    own: MergedType,
    default_accessibility: SymbolAccessibility,
    /// Roslyn reports the type (and its type parameters) here and not at another part.
    is_first: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RenameKind {
    PrivateMember { is_static: bool },
    LocalFunction,
    Parameter,
}

#[derive(Clone)]
struct RenameCandidate<'a> {
    kind: RenameKind,
    scope_node: &'a SyntaxNode,
    enclosing_type_range: Option<TextRange>,
    enclosing_type_name: Option<&'a str>,
    named_arg_check_node: Option<&'a SyntaxNode>,
    outer_scopes: Vec<&'a SyntaxNode>,
}

struct PendingRename<'a> {
    diag_idx: usize,
    kind: RenameKind,
    old_name: String,
    new_name: String,
    decl_range: TextRange,
    scope_node: &'a SyntaxNode,
    enclosing_type_range: Option<TextRange>,
    enclosing_type_name: Option<&'a str>,
    named_arg_check_node: Option<&'a SyntaxNode>,
    outer_scopes: Vec<&'a SyntaxNode>,
}

struct NamingChecker<'a> {
    root: &'a SyntaxNode,
    source: &'a str,
    rules: Vec<NamingRule>,
    /// `dotnet_diagnostic.IDE1006.severity`: replaces the severity of every rule but `none`.
    configured_severity: Option<Severity>,
    line_index: &'a LineIndex,
    suppressions: &'a SuppressionMap,
    origin: Option<(&'a Path, &'a dyn NamingWorkspace)>,
    /// The project and the position of this file in it.
    project: OnceCell<(Arc<NamingProject>, usize)>,
    collect_renames: bool,
    types: Vec<TypeContext<'a>>,
    namespace: String,
    /// The members around the current node, outermost first.
    members: Vec<SymbolId>,
    /// The namespaces and partial types already seen in this file.
    declared: HashSet<String>,
    /// How many enclosing declarations have a `[SuppressMessage]`.
    suppressed: usize,
    parameters: Owner,
    type_parameters: Owner,
    block_stack: Vec<&'a SyntaxNode>,
    callable_stack: Vec<&'a SyntaxNode>,
    diagnostics: Vec<LintDiagnostic>,
    pending_renames: Vec<PendingRename<'a>>,
}

impl<'a> NamingChecker<'a> {
    fn visit_node(
        &mut self,
        node: &'a SyntaxNode,
        container: ContainerKind,
        parameter_owner: Option<&RenameCandidate<'a>>,
    ) {
        // `GetDeclaredSymbol` of a lambda is not a symbol attributes suppress.
        let suppresses = node.kind() != SyntaxKind::LambdaExpression
            && node.kind() != SyntaxKind::CompilationUnit
            && suppresses(node);
        self.suppressed += usize::from(suppresses);
        self.visit_declaration(node, container, parameter_owner);
        self.suppressed -= usize::from(suppresses);
    }

    fn visit_declaration(
        &mut self,
        node: &'a SyntaxNode,
        container: ContainerKind,
        parameter_owner: Option<&RenameCandidate<'a>>,
    ) {
        match node.kind() {
            SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration => {
                let outer = self.namespace.clone();
                self.check_namespace(node);
                self.visit_children(node, ContainerKind::TopLevel);
                self.namespace = outer;
            }
            SyntaxKind::ClassDeclaration
            | SyntaxKind::StructDeclaration
            | SyntaxKind::RecordDeclaration
            | SyntaxKind::InterfaceDeclaration => self.visit_type(node, container),
            SyntaxKind::EnumDeclaration => {
                if let Some(header) = type_header(node) {
                    let accessibility = stated_accessibility(&header.modifiers)
                        .unwrap_or(container.default_type_accessibility());
                    self.members.push(self.type_id(node, header.name));
                    self.check_symbol(SymbolKind::Enum, accessibility, &[], header.name, None);
                    self.members.pop();
                }
            }
            SyntaxKind::DelegateDeclaration => {
                let Some(header) = delegate_header(node) else {
                    return;
                };
                let accessibility =
                    stated_accessibility(&header.modifiers).unwrap_or(container.default_type_accessibility());
                self.members.push(self.type_id(node, header.name));
                self.check_symbol(SymbolKind::Delegate, accessibility, &[], header.name, None);
                // Its parameters are those of the public `Invoke` method.
                self.with_owners(Owner::Symbol(SymbolAccessibility::Public), Owner::Symbol(accessibility), |c| {
                    c.visit_children(node, container);
                });
                self.members.pop();
            }
            SyntaxKind::UnionDeclaration => {}
            SyntaxKind::ExtensionDeclaration => {
                let public = Owner::Symbol(SymbolAccessibility::Public);
                self.with_owners(public, public, |c| c.visit_children(node, ContainerKind::Extension));
            }
            SyntaxKind::MethodDeclaration
            | SyntaxKind::PropertyDeclaration
            | SyntaxKind::EventDeclaration
            | SyntaxKind::FieldDeclaration
            | SyntaxKind::ConstructorDeclaration
            | SyntaxKind::DestructorDeclaration
            | SyntaxKind::OperatorDeclaration
            | SyntaxKind::IndexerDeclaration => self.visit_member(node, container),
            SyntaxKind::LocalFunctionStatement => {
                let owner = self.check_local_function(node);
                let local = Owner::Symbol(SymbolAccessibility::Local);
                self.with_owners(local, local, |c| c.visit_callable(node, container, owner.as_ref()));
            }
            SyntaxKind::LambdaExpression => {
                let owner = self.lambda_param_owner(node);
                if node.first_child_by_kind(SyntaxKind::ParameterList).is_none() {
                    for name in extract_lambda_param_tokens(node) {
                        self.check_symbol(SymbolKind::Parameter, SymbolAccessibility::Local, &[], name, owner.as_ref());
                    }
                }
                let local = Owner::Symbol(SymbolAccessibility::Local);
                self.with_owners(local, local, |c| c.visit_callable(node, container, owner.as_ref()));
            }
            SyntaxKind::AccessorDeclaration => {
                self.callable_stack.push(node);
                self.visit_children(node, container);
                self.callable_stack.pop();
            }
            SyntaxKind::CompilationUnit | SyntaxKind::Block | SyntaxKind::SwitchSection => {
                if node.kind() == SyntaxKind::CompilationUnit {
                    self.check_implicit_program(node);
                }
                self.block_stack.push(node);
                self.visit_children(node, container);
                self.block_stack.pop();
            }
            SyntaxKind::TypeParameterList => {
                if matches!(self.type_parameters, Owner::Type) && self.types.last().is_some_and(|t| !t.is_first) {
                    return;
                }
                for name in extract_type_parameter_tokens(node) {
                    let accessibility = self.owner_accessibility(self.type_parameters);
                    self.check_symbol(SymbolKind::TypeParameter, accessibility, &[], name, None);
                }
            }
            SyntaxKind::Parameter => {
                if let Some(name) = extract_parameter_name(node) {
                    let primary = matches!(self.parameters, Owner::PrimaryConstructor);
                    if primary
                        && self.types.last().is_some_and(|t| t.node.kind() == SyntaxKind::RecordDeclaration)
                    {
                        self.check_positional_property(name);
                    } else {
                        let accessibility = self.owner_accessibility(self.parameters);
                        self.check_symbol(SymbolKind::Parameter, accessibility, &[], name, parameter_owner);
                    }
                }
                self.visit_children(node, container);
            }
            SyntaxKind::ParameterList | SyntaxKind::BracketedParameterList => {
                for child in node.child_nodes() {
                    self.visit_node(child, container, parameter_owner);
                }
            }
            _ => {
                self.check_locals(node);
                self.visit_children(node, container);
            }
        }
    }

    fn visit_children(&mut self, node: &'a SyntaxNode, container: ContainerKind) {
        for child in node.child_nodes() {
            self.visit_node(child, container, None);
        }
    }

    /// The children of a method, local function or lambda; `owner` is for its parameters.
    fn visit_callable(&mut self, node: &'a SyntaxNode, container: ContainerKind, owner: Option<&RenameCandidate<'a>>) {
        self.callable_stack.push(node);
        for child in node.child_nodes() {
            let owner = owner.filter(|_| child.kind() == SyntaxKind::ParameterList);
            self.visit_node(child, container, owner);
        }
        self.callable_stack.pop();
    }

    fn with_owners(&mut self, parameters: Owner, type_parameters: Owner, visit: impl FnOnce(&mut Self)) {
        let outer = (self.parameters, self.type_parameters);
        (self.parameters, self.type_parameters) = (parameters, type_parameters);
        visit(self);
        (self.parameters, self.type_parameters) = outer;
    }

    fn owner_accessibility(&self, owner: Owner) -> SymbolAccessibility {
        match (owner, self.types.last()) {
            (Owner::Symbol(accessibility), _) => accessibility,
            (Owner::PrimaryConstructor, Some(ty)) if self.merged(ty).is_abstract => SymbolAccessibility::Protected,
            (Owner::Type, Some(ty)) => self.merged(ty).accessibility.unwrap_or(ty.default_accessibility),
            _ => SymbolAccessibility::Public,
        }
    }

    /// The project of the file, or one of just this file. `usize` is the file's position.
    fn project(&self) -> &(Arc<NamingProject>, usize) {
        self.project.get_or_init(|| {
            self.origin
                .and_then(|(path, workspace)| {
                    let project = workspace.project()?;
                    let file = project.file(path)?;
                    Some((project, file))
                })
                .unwrap_or_else(|| (Arc::new(NamingProject::single_file(self.root)), 0))
        })
    }

    /// What all the parts of a type say.
    fn merged(&self, ty: &TypeContext<'a>) -> MergedType {
        if ty.is_partial { self.project().0.merged_type(&ty.key) } else { ty.own }
    }

    /// Some rule for symbols of this kind rejects the name. Everything else about the symbol
    /// only matters then.
    fn may_violate(&self, kind: SymbolKind, name: &SyntaxToken) -> bool {
        let name = symbol_name(name);
        !is_special_discard_name(&name)
            && self.rules.iter().any(|rule| {
                rule.severity != Severity::None
                    && rule.symbols.applicable_kinds.contains(&kind)
                    && rule.style.failure_reason(&name).is_some()
            })
    }

    fn current_outer_scopes(&self) -> Vec<&'a SyntaxNode> {
        self.callable_stack.iter().chain(&self.block_stack).copied().collect()
    }

    fn check_namespace(&mut self, node: &'a SyntaxNode) {
        for name in namespace_name_tokens(node) {
            self.namespace = join(&self.namespace, &symbol_name(name));
            if self.declared.insert(self.namespace.clone()) && self.may_violate(SymbolKind::Namespace, name) {
                let (project, file) = self.project();
                if project.declares_namespace_first(&self.namespace, *file) {
                    self.check_symbol(
                        SymbolKind::Namespace,
                        SymbolAccessibility::Public,
                        &[SymbolModifier::Static],
                        name,
                        None,
                    );
                }
            }
        }
    }

    fn visit_type(&mut self, node: &'a SyntaxNode, container: ContainerKind) {
        let Some(header) = type_header(node) else {
            return;
        };
        let is_partial = has_modifier(&header.modifiers, "partial");
        let key = self.type_id(node, header.name).name;
        let is_interface = header.kind == SymbolKind::Interface;
        let mut context = TypeContext {
            node,
            name: Some(header.name.text.as_str()),
            is_partial,
            own: MergedType {
                accessibility: stated_accessibility(&header.modifiers),
                is_abstract: has_modifier(&header.modifiers, "abstract"),
                is_static: has_modifier(&header.modifiers, "static"),
            },
            default_accessibility: container.default_type_accessibility(),
            is_first: !is_partial || self.declared.insert(key.clone()),
            key,
        };
        let names_matter = self.may_violate(header.kind, header.name)
            || node
                .first_child_by_kind(SyntaxKind::TypeParameterList)
                .is_some_and(|list| {
                    extract_type_parameter_tokens(list)
                        .into_iter()
                        .any(|name| self.may_violate(SymbolKind::TypeParameter, name))
                });
        if is_partial && context.is_first && names_matter {
            let (project, file) = self.project();
            context.is_first = project.declares_type_first(&context.key, *file);
        }
        let outer_blocks = std::mem::take(&mut self.block_stack);
        let outer_callables = std::mem::take(&mut self.callable_stack);
        let outer_members = std::mem::take(&mut self.members);
        self.types.push(context);
        if let Some(context) = self.types.last()
            && context.is_first
            && self.may_violate(header.kind, header.name)
        {
            let merged = self.merged(context);
            let mut modifiers = Vec::new();
            if merged.is_static {
                modifiers.push(SymbolModifier::Static);
            }
            if merged.is_abstract || is_interface {
                modifiers.push(SymbolModifier::Abstract);
            }
            let accessibility = merged.accessibility.unwrap_or(context.default_accessibility);
            self.check_symbol(header.kind, accessibility, &modifiers, header.name, None);
        }
        let inner = if is_interface { ContainerKind::Interface } else { ContainerKind::ClassOrStruct };
        self.with_owners(Owner::PrimaryConstructor, Owner::Type, |c| c.visit_children(node, inner));
        self.types.pop();
        self.block_stack = outer_blocks;
        self.callable_stack = outer_callables;
        self.members = outer_members;
    }

    /// The documentation id of a type in the innermost type or namespace.
    fn type_id(&self, node: &SyntaxNode, name: &SyntaxToken) -> SymbolId {
        let name = with_arity(&self.member_name(&symbol_name(name), 0), type_parameters(node).len());
        SymbolId { name, parameters: None }
    }

    /// The documentation id of a member of the innermost type.
    fn member_name(&self, name: &str, arity: usize) -> String {
        let parent = self.types.last().map_or(self.namespace.as_str(), |t| t.key.as_str());
        member_id(parent, name, arity)
    }

    fn visit_member(&mut self, node: &'a SyntaxNode, container: ContainerKind) {
        let header = member_header(node);
        let is_explicit = matches!(header.name, Some(MemberName::Explicit(_)));
        let kind = node.kind();
        let accessibility = match kind {
            _ if is_explicit => SymbolAccessibility::Private,
            SyntaxKind::OperatorDeclaration => SymbolAccessibility::Public,
            _ => stated_accessibility(&header.modifiers).unwrap_or(container.default_member_accessibility()),
        };
        let own_name = match (kind, header.name) {
            (_, Some(MemberName::Simple(name))) => symbol_name(name),
            (SyntaxKind::ConstructorDeclaration, _) => "#ctor".to_string(),
            (SyntaxKind::IndexerDeclaration, _) => "Item".to_string(),
            _ => String::new(),
        };
        let parameters = node
            .first_child_by_kind(SyntaxKind::ParameterList)
            .map(|list| list.children_by_kind(SyntaxKind::Parameter).count())
            .filter(|_| kind != SyntaxKind::IndexerDeclaration);
        let id = |c: &Self, name: &str| SymbolId { name: c.member_name(name, type_parameters(node).len()), parameters };

        let symbol_kind = match kind {
            SyntaxKind::MethodDeclaration => Some(SymbolKind::Method),
            SyntaxKind::PropertyDeclaration => Some(SymbolKind::Property),
            SyntaxKind::EventDeclaration => Some(SymbolKind::Event),
            SyntaxKind::FieldDeclaration => Some(SymbolKind::Field),
            _ => None,
        };
        if let (Some(symbol_kind), Some(MemberName::Simple(first))) = (symbol_kind, header.name) {
            let modifiers = member_modifiers(node, symbol_kind, &header, container);
            let rename = self.member_rename(symbol_kind, accessibility, &modifiers, &header, first);
            for name in std::iter::once(first).chain(header.more_names.iter().copied()) {
                self.members.push(id(self, &symbol_name(name)));
                if self.may_violate(symbol_kind, name)
                    && self.is_analyzed(node, symbol_kind, accessibility, &modifiers, &header, name, container)
                {
                    self.check_symbol(symbol_kind, accessibility, &modifiers, name, rename.as_ref());
                }
                self.members.pop();
            }
        }

        let owner = self.member_parameter_rename(node, accessibility, &header);
        self.members.push(id(self, &own_name));
        let symbol = Owner::Symbol(accessibility);
        self.with_owners(symbol, symbol, |c| c.visit_callable(node, container, owner.as_ref()));
        self.members.pop();
    }

    /// Roslyn's analyzer looks at the member: not at overrides, implementations of interface
    /// members, `extern` members, the entry point and members a source generator implements.
    #[expect(clippy::too_many_arguments, reason = "the facts of one declaration")]
    fn is_analyzed(
        &self,
        node: &SyntaxNode,
        kind: SymbolKind,
        accessibility: SymbolAccessibility,
        modifiers: &[SymbolModifier],
        header: &MemberHeader<'_>,
        name: &SyntaxToken,
        container: ContainerKind,
    ) -> bool {
        if header.has("extern") || kind == SymbolKind::Method && is_entry_point(header, name) {
            return false;
        }
        if kind == SymbolKind::Field {
            return true;
        }
        let is_static = modifiers.contains(&SymbolModifier::Static);
        let in_class = container == ContainerKind::ClassOrStruct;
        if in_class && !is_static && header.has("override") {
            return false;
        }
        let Some(ty) = self.types.last() else {
            return true;
        };
        let name = symbol_name(name);
        let implements = in_class && !is_static && accessibility == SymbolAccessibility::Public;
        if !implements && !header.has("partial") {
            return true;
        }
        let Some(member) = Member::declared(node).into_iter().find(|m| m.name == name) else {
            return true;
        };
        let returns_void =
            header.ty.and_then(SyntaxElement::as_token).is_some_and(|t| t.is_keyword("void"));
        if self.project().0.is_implemented_by_generator(&ty.key, &member, returns_void) {
            return false;
        }
        !(implements && self.implements_interface(&ty.key, &member))
    }

    fn implements_interface(&self, key: &str, member: &Member) -> bool {
        self.project().0.implements_interface(key, member, |interface, member| {
            self.origin.is_none_or(|(_, workspace)| workspace.may_have_external_member(interface, member))
        })
    }

    /// A positional record parameter is checked as the property it declares.
    fn check_positional_property(&mut self, name: &'a SyntaxToken) {
        if !self.may_violate(SymbolKind::Property, name) {
            return;
        }
        let Some(ty) = self.types.last() else {
            return;
        };
        let property = symbol_name(name);
        if self.project().0.synthesizes_property(&ty.key, &property)
            && !self.implements_interface(&ty.key, &Member::positional_property(&property))
        {
            self.members.push(SymbolId { name: self.member_name(&property, 0), parameters: None });
            self.check_symbol(SymbolKind::Property, SymbolAccessibility::Public, &[], name, None);
            self.members.pop();
        }
    }

    /// The locals `node` itself declares.
    fn check_locals(&mut self, node: &'a SyntaxNode) {
        let children = node.children();
        let is_token = |c: &SyntaxElement, text: &str| c.as_token().is_some_and(|t| t.text == text);
        let position = |text: &str| children.iter().position(|c| is_token(c, text));
        let mut constant = false;
        let mut names = Vec::new();
        match node.kind() {
            // `await task;` can be read as a declaration.
            SyntaxKind::LocalDeclarationStatement if !children.first().is_some_and(|c| is_token(c, "await")) => {
                constant = children.first().is_some_and(|c| is_token(c, "const"));
                names = parse_local_decl_slice(children).0;
            }
            SyntaxKind::UsingStatement | SyntaxKind::ForStatement | SyntaxKind::FixedStatement => {
                let start = match position("(") {
                    Some(open) => open + 1,
                    None => position("using").map_or(0, |i| i + 1),
                };
                if looks_like_local_decl_slice(&children[start..]) || node.kind() == SyntaxKind::FixedStatement {
                    names = parse_local_decl_slice(&children[start..]).0;
                }
            }
            // The visit of a tuple expression in the header reports its names.
            SyntaxKind::ForEachStatement
                if !children.iter().take_while(|c| !is_token(c, "in")).any(
                    |c| matches!(c, SyntaxElement::Node(n) if n.kind() == SyntaxKind::TupleExpression),
                ) || children.iter().any(|c| is_token(c, "var")) =>
            {
                names = extract_foreach_var_tokens(node);
            }
            SyntaxKind::CatchClause => names.extend(extract_catch_var_token(node)),
            SyntaxKind::Argument => names.extend(extract_inline_out_var_token(node)),
            SyntaxKind::TupleExpression => collect_deconstruction_var_tokens(node, &mut names),
            SyntaxKind::BinaryExpression if children.get(1).is_some_and(|c| is_token(c, "is")) => {
                names = extract_pattern_declared_tokens(&children[2..]);
            }
            SyntaxKind::SwitchLabel if children.first().is_some_and(|c| is_token(c, "case")) => {
                let end = position("when").unwrap_or(children.len() - 1);
                names = extract_pattern_declared_tokens(&children[1..end.max(1)]);
            }
            SyntaxKind::SwitchExpressionArm => {
                let end = position("when").or_else(|| position("=>")).unwrap_or(children.len());
                names = extract_pattern_declared_tokens(&children[..end]);
            }
            _ => {}
        }
        let modifiers: &[SymbolModifier] = if constant { &[SymbolModifier::Const] } else { &[] };
        for name in names {
            self.check_symbol(SymbolKind::Local, SymbolAccessibility::Local, modifiers, name, None);
        }
    }

    fn check_local_function(&mut self, node: &'a SyntaxNode) -> Option<RenameCandidate<'a>> {
        let header = member_header(node);
        let Some(MemberName::Simple(name)) = header.name else {
            return None;
        };
        let mut modifiers = Vec::new();
        if header.has("static") {
            modifiers.push(SymbolModifier::Static);
        }
        if header.has("async") {
            modifiers.push(SymbolModifier::Async);
        }
        if header.has("extern") {
            return None;
        }
        let candidate = |kind, scope_node, named_arg_check_node| RenameCandidate {
            kind,
            scope_node,
            enclosing_type_range: self.types.last().map(|t| t.node.range()),
            enclosing_type_name: self.types.last().and_then(|t| t.name),
            named_arg_check_node,
            outer_scopes: self.current_outer_scopes(),
        };
        let block = self.block_stack.last().copied().filter(|_| self.collect_renames);
        let rename = block.map(|block| candidate(RenameKind::LocalFunction, block, None));
        let parameters =
            (self.collect_renames && has_callable_body(node)).then(|| candidate(RenameKind::Parameter, node, block));
        self.check_symbol(SymbolKind::LocalFunction, SymbolAccessibility::Local, &modifiers, name, rename.as_ref());
        parameters
    }

    /// The innermost type when `--fix-naming` can rename its private members.
    fn renamable_type(&self) -> Option<&TypeContext<'a>> {
        self.types.last().filter(|t| {
            self.collect_renames && !t.is_partial && t.node.kind() != SyntaxKind::InterfaceDeclaration
        })
    }

    fn member_rename(
        &self,
        kind: SymbolKind,
        accessibility: SymbolAccessibility,
        modifiers: &[SymbolModifier],
        header: &MemberHeader<'_>,
        name: &SyntaxToken,
    ) -> Option<RenameCandidate<'a>> {
        let ty = self.renamable_type()?;
        if accessibility != SymbolAccessibility::Private
            || kind == SymbolKind::Event
            || ["virtual", "override", "abstract", "partial", "extern"].iter().any(|m| header.has(m))
            || header.has("static") && name.text == "Main"
        {
            return None;
        }
        Some(RenameCandidate {
            kind: RenameKind::PrivateMember { is_static: modifiers.contains(&SymbolModifier::Static) },
            scope_node: ty.node,
            enclosing_type_range: Some(ty.node.range()),
            enclosing_type_name: ty.name,
            named_arg_check_node: None,
            outer_scopes: Vec::new(),
        })
    }

    /// The parameters of private methods and constructors can be renamed.
    fn member_parameter_rename(
        &self,
        node: &'a SyntaxNode,
        accessibility: SymbolAccessibility,
        header: &MemberHeader<'_>,
    ) -> Option<RenameCandidate<'a>> {
        let ty = self.renamable_type()?;
        let excluded: &[&str] = match node.kind() {
            SyntaxKind::MethodDeclaration if matches!(header.name, Some(MemberName::Simple(_))) => {
                &["virtual", "override", "abstract", "partial", "extern"]
            }
            SyntaxKind::ConstructorDeclaration => &["extern", "static"],
            _ => return None,
        };
        if accessibility != SymbolAccessibility::Private
            || !has_callable_body(node)
            || excluded.iter().any(|m| header.has(m))
        {
            return None;
        }
        Some(RenameCandidate {
            kind: RenameKind::Parameter,
            scope_node: node,
            enclosing_type_range: Some(ty.node.range()),
            enclosing_type_name: ty.name,
            named_arg_check_node: Some(ty.node),
            outer_scopes: Vec::new(),
        })
    }

    fn lambda_param_owner(&self, node: &'a SyntaxNode) -> Option<RenameCandidate<'a>> {
        self.collect_renames.then(|| RenameCandidate {
            kind: RenameKind::Parameter,
            scope_node: node,
            enclosing_type_range: self.types.last().map(|t| t.node.range()),
            enclosing_type_name: self.types.last().and_then(|t| t.name),
            named_arg_check_node: None,
            outer_scopes: self.current_outer_scopes(),
        })
    }

    /// Reports the symbol `token` names if the first rule that applies to it rejects its name.
    fn check_symbol(
        &mut self,
        kind: SymbolKind,
        accessibility: SymbolAccessibility,
        modifiers: &[SymbolModifier],
        token: &'a SyntaxToken,
        rename_candidate: Option<&RenameCandidate<'a>>,
    ) {
        self.check_name(kind, accessibility, modifiers, &symbol_name(token), token, rename_candidate);
    }

    /// Top-level statements declare an internal class `Program`, located at the first one.
    fn check_implicit_program(&mut self, root: &'a SyntaxNode) {
        const PROGRAM: &str = "Program";
        let statement = root.child_nodes().find(|n| {
            !matches!(
                n.kind(),
                SyntaxKind::UsingDirective
                    | SyntaxKind::ExternAliasDirective
                    | SyntaxKind::AttributeList
                    | SyntaxKind::NamespaceDeclaration
                    | SyntaxKind::FileScopedNamespaceDeclaration
                    | SyntaxKind::DelegateDeclaration
                    | SyntaxKind::UnionDeclaration
                    | SyntaxKind::ExtensionDeclaration
                    | SyntaxKind::IncompleteMember
                    | SyntaxKind::Error
            ) && type_header(n).is_none()
        });
        let Some(token) = statement.and_then(SyntaxNode::first_token) else {
            return;
        };
        let rejected = self.rules.iter().any(|r| r.style.failure_reason(PROGRAM).is_some());
        // A `partial class Program` is reported where it is declared.
        if rejected && !self.project().0.declares_type(PROGRAM) {
            self.check_name(SymbolKind::Class, SymbolAccessibility::Internal, &[], PROGRAM, token, None);
        }
    }

    fn check_name(
        &mut self,
        kind: SymbolKind,
        accessibility: SymbolAccessibility,
        modifiers: &[SymbolModifier],
        name: &str,
        token: &'a SyntaxToken,
        rename_candidate: Option<&RenameCandidate<'a>>,
    ) {
        if is_special_discard_name(name) {
            return;
        }
        let Some(rule) = self.rules.iter().find(|r| r.symbols.matches_symbol(kind, accessibility, modifiers)) else {
            return;
        };
        if rule.severity == Severity::None {
            return;
        }
        let severity = match self.configured_severity.unwrap_or(rule.severity) {
            Severity::Error => LintSeverity::Error,
            Severity::Warning => LintSeverity::Warning,
            Severity::Suggestion => LintSeverity::Info,
            Severity::Silent | Severity::None => return,
        };
        let Some(reason) = rule.style.failure_reason(name) else {
            return;
        };
        let start = token.range.start;
        let (line, byte_column) = self.line_index.line_col_one_based(start);
        if self.suppressions.is_suppressed(NAMING_RULE_ID, NAMING_RULE_NAME, start, line)
            || self.is_suppressed_by_attribute()
        {
            return;
        }
        let line_start = start + 1 - byte_column;
        let before = self.source[line_start..start].trim_start_matches('\u{feff}');
        let column = before.encode_utf16().count() + 1;

        let diag_idx = self.diagnostics.len();
        self.diagnostics.push(LintDiagnostic {
            rule_id: NAMING_RULE_ID,
            severity,
            message: format!("Naming rule violation: {reason}"),
            range: token.range,
            line,
            column,
            fix: None,
        });

        let suggestion = rule.style.suggest(&token.text);
        if let Some(cand) = rename_candidate
            && suggestion != token.text
            && !token.text.starts_with('@')
            && is_valid_csharp_identifier(&suggestion)
            && !SyntaxKind::is_reserved_keyword(&suggestion)
            && rule.style.failure_reason(&suggestion).is_none()
        {
            self.pending_renames.push(PendingRename {
                diag_idx,
                kind: cand.kind,
                old_name: token.text.clone(),
                new_name: suggestion,
                decl_range: token.range,
                scope_node: cand.scope_node,
                enclosing_type_range: cand.enclosing_type_range,
                enclosing_type_name: cand.enclosing_type_name,
                named_arg_check_node: cand.named_arg_check_node,
                outer_scopes: cand.outer_scopes.clone(),
            });
        }
    }

    /// A `[SuppressMessage]` on a declaration around the symbol, on another part of an
    /// enclosing type, or on the assembly.
    fn is_suppressed_by_attribute(&self) -> bool {
        if self.suppressed > 0 {
            return true;
        }
        let project = &self.project().0;
        let types = self.types.iter().rev();
        if types.clone().any(|t| t.is_partial && project.is_type_suppressed(&t.key)) {
            return true;
        }
        if let (Some(ty), Some(member)) = (self.types.last(), self.members.last())
            && project.is_member_suppressed(&ty.key, member)
        {
            return true;
        }
        let mut symbols: Vec<SymbolId> = self.members.iter().rev().cloned().collect();
        symbols.extend(types.map(|t| SymbolId { name: t.key.clone(), parameters: None }));
        project.is_globally_suppressed(&symbols, &self.namespace)
    }
}

/// The modifiers Roslyn's symbol has, as far as naming rules ask for them.
fn member_modifiers(
    node: &SyntaxNode,
    kind: SymbolKind,
    header: &MemberHeader<'_>,
    container: ContainerKind,
) -> Vec<SymbolModifier> {
    let mut modifiers = Vec::new();
    if header.has("static") || header.has("const") {
        modifiers.push(SymbolModifier::Static);
    }
    if header.has("const") {
        modifiers.push(SymbolModifier::Const);
    }
    if kind == SymbolKind::Field && header.is_readonly() {
        modifiers.push(SymbolModifier::ReadOnly);
    }
    if kind == SymbolKind::Method && header.has("async") {
        modifiers.push(SymbolModifier::Async);
    }
    let without_body = container == ContainerKind::Interface
        && kind != SymbolKind::Field
        && !header.has("static")
        && !has_implementation(node);
    if header.has("abstract") || without_body {
        modifiers.push(SymbolModifier::Abstract);
    }
    modifiers
}

/// `static void|int|Task|Task<T> Main`.
fn is_entry_point(header: &MemberHeader<'_>, name: &SyntaxToken) -> bool {
    let returns = match header.ty {
        Some(SyntaxElement::Token(t)) => t.text.as_str(),
        Some(SyntaxElement::Node(n)) if n.kind() == SyntaxKind::QualifiedName || n.kind() == SyntaxKind::GenericName => n
            .descendants()
            .filter(|d| d.kind() == SyntaxKind::GenericName)
            .find_map(|g| g.child_tokens().next())
            .or_else(|| n.last_token())
            .map_or("", |t| t.text.as_str()),
        _ => "",
    };
    symbol_name(name) == "Main" && header.has("static") && matches!(returns, "void" | "int" | "Task")
}

/// `_`, `__`, `_1`: Roslyn reads them as discards wherever they appear.
fn is_special_discard_name(name: &str) -> bool {
    name.strip_prefix('_')
        .is_some_and(|rest| rest.bytes().all(|b| b == b'_') || rest.parse::<u32>().is_ok())
}

fn has_callable_body(node: &SyntaxNode) -> bool {
    node.child_nodes().any(|c| {
        matches!(
            c.kind(),
            SyntaxKind::Block | SyntaxKind::ArrowExpressionClause
        )
    })
}

fn is_valid_csharp_identifier(ident: &str) -> bool {
    let mut chars = ident.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if ident == "_" {
        return false;
    }
    (first.is_alphabetic() || first == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_')
}

fn is_discard_identifier(ident: &str) -> bool {
    let bare = ident.strip_prefix('@').unwrap_or(ident);
    bare == "_"
}

// =============================================================================
// Safe Intra-File Auto-Rename Engine for IDE1006
// =============================================================================

fn resolve_rename_plans(
    pending: &[PendingRename<'_>],
    syntax_errors: &[SyntaxError],
) -> Vec<RenamePlan> {
    let mut plans = Vec::new();
    // Claimed member target names per enclosing type range.
    let mut claimed_member_names: HashMap<TextRange, HashSet<String>> = HashMap::new();
    // Claimed local/param target names per scope node range.
    let mut claimed_local_names: HashMap<TextRange, HashSet<String>> = HashMap::new();
    // Claimed local/param target names per enclosing type range (so a subsequent member rename
    // inside the same type cannot collide with an already-claimed param/local rename).
    let mut claimed_locals_in_type: HashMap<TextRange, HashSet<String>> = HashMap::new();

    for req in pending {
        if let Some(plan) = try_build_rename_plan(
            req,
            syntax_errors,
            &claimed_member_names,
            &claimed_local_names,
            &claimed_locals_in_type,
        ) {
            match req.kind {
                RenameKind::PrivateMember { .. } => {
                    claimed_member_names
                        .entry(req.scope_node.range())
                        .or_default()
                        .insert(req.new_name.clone());
                }
                RenameKind::LocalFunction | RenameKind::Parameter => {
                    claimed_local_names
                        .entry(req.scope_node.range())
                        .or_default()
                        .insert(req.new_name.clone());
                    if let Some(type_range) = req.enclosing_type_range {
                        claimed_locals_in_type
                            .entry(type_range)
                            .or_default()
                            .insert(req.new_name.clone());
                    }
                }
            }
            plans.push(plan);
        }
    }

    plans
}

fn try_build_rename_plan(
    req: &PendingRename<'_>,
    syntax_errors: &[SyntaxError],
    claimed_member_names: &HashMap<TextRange, HashSet<String>>,
    claimed_local_names: &HashMap<TextRange, HashSet<String>>,
    claimed_locals_in_type: &HashMap<TextRange, HashSet<String>>,
) -> Option<RenamePlan> {
    // 1. Re-validate identifier invariants.
    if req.old_name.starts_with('@')
        || req.new_name == req.old_name
        || !is_valid_csharp_identifier(&req.new_name)
        || SyntaxKind::is_reserved_keyword(&req.new_name)
    {
        return None;
    }

    // 2. Fail-safe: abort if there are syntax errors inside the target scope (or check container).
    if scope_has_syntax_errors(req.scope_node, syntax_errors) {
        return None;
    }
    if let Some(check_node) = req.named_arg_check_node
        && scope_has_syntax_errors(check_node, syntax_errors)
    {
        return None;
    }

    // 3. Kind-specific uniqueness, collision, and ambiguity checks.
    match req.kind {
        RenameKind::PrivateMember { is_static } => {
            let type_node = req.scope_node;
            let type_range = type_node.range();

            // Must be uniquely declared among direct members of the enclosing type
            // (skips overloaded methods or duplicate declarations).
            if count_direct_member_declarations(type_node, &req.old_name) != 1 {
                return None;
            }

            // Fail-safe: if static and a nested type mentions `old_name`, skip.
            if is_static && nested_types_mention_ident(type_node, &req.old_name) {
                return None;
            }

            // Collision with pending renames in the same type.
            if claimed_member_names
                .get(&type_range)
                .is_some_and(|s| s.contains(&req.new_name))
                || claimed_locals_in_type
                    .get(&type_range)
                    .is_some_and(|s| s.contains(&req.new_name))
            {
                return None;
            }

            // Collision with any declared symbol in the enclosing type.
            let mut declared = HashSet::new();
            collect_declared_names(type_node, true, &mut declared);
            if declared.contains(&req.new_name) {
                return None;
            }

            // Collision with any free/unqualified/`this.`/`base.` reference to `new_name` in the type
            // (e.g. inherited base member or static import that would be shadowed).
            if scope_references_new_name(
                type_node,
                req.kind,
                &req.new_name,
                req.decl_range,
                req.enclosing_type_name,
            ) {
                return None;
            }
        }
        RenameKind::Parameter => {
            // Fail-safe: if any call in the enclosing type/block uses a named argument `old_name:`,
            // skip renaming this parameter so we never break named-argument call sites.
            if let Some(check_node) = req.named_arg_check_node
                && contains_named_argument(check_node, &req.old_name)
            {
                return None;
            }

            // Collision with pending renames in same scope, outer scopes, or enclosing type members.
            if claimed_local_names
                .get(&req.scope_node.range())
                .is_some_and(|s| s.contains(&req.new_name))
            {
                return None;
            }
            if req.outer_scopes.iter().any(|outer| {
                claimed_local_names
                    .get(&outer.range())
                    .is_some_and(|s| s.contains(&req.new_name))
            }) {
                return None;
            }
            if let Some(type_range) = req.enclosing_type_range
                && claimed_member_names
                    .get(&type_range)
                    .is_some_and(|s| s.contains(&req.new_name))
            {
                return None;
            }

            // Collision with any declared name in this callable or its enclosing local scopes.
            let mut declared = HashSet::new();
            collect_declared_names(req.scope_node, false, &mut declared);
            for outer in &req.outer_scopes {
                collect_direct_scope_names(outer, &mut declared);
            }
            if declared.contains(&req.new_name) {
                return None;
            }

            // Collision with any unqualified reference to `new_name` inside the callable body
            // (renaming the parameter would shadow an outer member/variable/type).
            if scope_references_new_name(
                req.scope_node,
                req.kind,
                &req.new_name,
                req.decl_range,
                req.enclosing_type_name,
            ) {
                return None;
            }
        }
        RenameKind::LocalFunction => {
            if count_direct_local_functions(req.scope_node, &req.old_name) != 1 {
                return None;
            }

            if claimed_local_names
                .get(&req.scope_node.range())
                .is_some_and(|s| s.contains(&req.new_name))
            {
                return None;
            }
            if req.outer_scopes.iter().any(|outer| {
                claimed_local_names
                    .get(&outer.range())
                    .is_some_and(|s| s.contains(&req.new_name))
            }) {
                return None;
            }
            if let Some(type_range) = req.enclosing_type_range
                && claimed_member_names
                    .get(&type_range)
                    .is_some_and(|s| s.contains(&req.new_name))
            {
                return None;
            }

            let mut declared = HashSet::new();
            collect_declared_names(req.scope_node, false, &mut declared);
            for outer in &req.outer_scopes {
                collect_direct_scope_names(outer, &mut declared);
            }
            if declared.contains(&req.new_name) {
                return None;
            }

            if scope_references_new_name(
                req.scope_node,
                req.kind,
                &req.new_name,
                req.decl_range,
                req.enclosing_type_name,
            ) {
                return None;
            }
        }
    }

    // 4. Collect all unshadowed references within the scope.
    let mut collector = ReferenceCollector::new_collect(
        &req.old_name,
        req.kind,
        req.decl_range,
        req.enclosing_type_name,
    );
    collector.run(req.scope_node);
    if collector.ambiguous {
        return None;
    }

    let mut edits = collector.matches;
    edits.push(req.decl_range);
    edits.sort_by_key(|r| (r.start, r.end));
    edits.dedup();

    Some(RenamePlan {
        diag_idx: req.diag_idx,
        description: format!("Rename '{}' to '{}'", req.old_name, req.new_name),
        decl_range: req.decl_range,
        new_name: req.new_name.clone(),
        edits,
    })
}

fn scope_has_syntax_errors(scope_node: &SyntaxNode, syntax_errors: &[SyntaxError]) -> bool {
    let range = scope_node.range();
    if syntax_errors
        .iter()
        .any(|err| err.range.start >= range.start && err.range.start <= range.end)
    {
        return true;
    }
    if scope_node
        .descendants()
        .any(|n| n.kind() == SyntaxKind::Error)
    {
        return true;
    }
    scope_node
        .tokens()
        .any(|t| t.kind == SyntaxKind::Unknown)
}

fn count_direct_member_declarations(type_node: &SyntaxNode, name: &str) -> usize {
    let mut count = 0usize;
    for child in type_node.child_nodes() {
        match child.kind() {
            SyntaxKind::FieldDeclaration => {
                for tok in extract_field_declarator_tokens(child) {
                    if tok.text == name {
                        count += 1;
                    }
                }
            }
            SyntaxKind::MethodDeclaration | SyntaxKind::PropertyDeclaration => {
                if let Some(tok) = extract_member_name_token(child)
                    && tok.text == name
                {
                    count += 1;
                }
            }
            SyntaxKind::EventDeclaration => {
                for tok in extract_event_name_tokens(child) {
                    if tok.text == name {
                        count += 1;
                    }
                }
            }
            k if k.is_type_declaration() => {
                if let Some(tok) = extract_type_name_token(child)
                    && tok.text == name
                {
                    count += 1;
                }
            }
            _ => {}
        }
    }
    count
}

fn count_direct_local_functions(block_node: &SyntaxNode, name: &str) -> usize {
    let mut count = 0usize;
    for child in block_node.child_nodes() {
        if child.kind() == SyntaxKind::LocalFunctionStatement
            && let Some(tok) = extract_local_function_name_token(child)
            && tok.text == name
        {
            count += 1;
        }
    }
    count
}

fn nested_types_mention_ident(type_node: &SyntaxNode, ident: &str) -> bool {
    for child in type_node.child_nodes() {
        if child.kind().is_type_declaration()
            && child
                .tokens()
                .any(|t| is_ident_like(t) && t.text == ident)
        {
            return true;
        }
    }
    false
}

fn contains_named_argument(node: &SyntaxNode, param_name: &str) -> bool {
    for desc in node.descendants() {
        if desc.kind() == SyntaxKind::Argument {
            let children = desc.children();
            if let Some(SyntaxElement::Token(label)) = children.first()
                && let Some(SyntaxElement::Token(colon)) = children.get(1)
                && is_ident_like(label)
                && colon.kind == SyntaxKind::Colon
                && label.text == param_name
            {
                return true;
            }
        }
    }
    false
}

fn scope_references_new_name(
    scope_node: &SyntaxNode,
    kind: RenameKind,
    new_name: &str,
    target_decl_range: TextRange,
    enclosing_type_name: Option<&str>,
) -> bool {
    let mut collector =
        ReferenceCollector::new_collision_check(new_name, kind, target_decl_range, enclosing_type_name);
    collector.run(scope_node);
    !collector.matches.is_empty()
}

// =============================================================================
// CST Symbol & Declared-Name Extractors
// =============================================================================

fn extract_type_name_token(node: &SyntaxNode) -> Option<&SyntaxToken> {
    let children = node.children();
    let mut idx = skip_attribute_lists(children, 0);
    match node.kind() {
        SyntaxKind::ClassDeclaration
        | SyntaxKind::StructDeclaration
        | SyntaxKind::InterfaceDeclaration
        | SyntaxKind::EnumDeclaration => {
            let kw = match node.kind() {
                SyntaxKind::ClassDeclaration => "class",
                SyntaxKind::StructDeclaration => "struct",
                SyntaxKind::InterfaceDeclaration => "interface",
                SyntaxKind::EnumDeclaration => "enum",
                _ => return None,
            };
            while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
                idx += 1;
                if tok.is_keyword(kw) {
                    return children
                        .get(idx)
                        .and_then(SyntaxElement::as_token)
                        .filter(|t| is_ident_like(t));
                }
            }
            None
        }
        SyntaxKind::RecordDeclaration => {
            while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
                idx += 1;
                if tok.is_keyword("record") {
                    if let Some(SyntaxElement::Token(next)) = children.get(idx)
                        && (next.is_keyword("class") || next.is_keyword("struct"))
                    {
                        idx += 1;
                    }
                    return children
                        .get(idx)
                        .and_then(SyntaxElement::as_token)
                        .filter(|t| is_ident_like(t));
                }
            }
            None
        }
        SyntaxKind::DelegateDeclaration => {
            while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
                idx += 1;
                if tok.is_keyword("delegate") {
                    if let Some(SyntaxElement::Token(next)) = children.get(idx)
                        && next.is_keyword("ref")
                    {
                        idx += 1;
                        if let Some(SyntaxElement::Token(ro)) = children.get(idx)
                            && ro.is_keyword("readonly")
                        {
                            idx += 1;
                        }
                    }
                    // Skip return type
                    idx += 1;
                    return children
                        .get(idx)
                        .and_then(SyntaxElement::as_token)
                        .filter(|t| is_ident_like(t));
                }
            }
            None
        }
        _ => None,
    }
}

fn extract_member_name_token(node: &SyntaxNode) -> Option<&SyntaxToken> {
    let children = node.children();
    let mut idx = skip_attribute_lists(children, 0);
    while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
        if is_member_modifier(tok) {
            idx += 1;
        } else {
            break;
        }
    }
    // Skip single member type element.
    idx += 1;
    children
        .get(idx)
        .and_then(SyntaxElement::as_token)
        .filter(|t| is_ident_like(t))
}

fn extract_field_declarator_tokens(node: &SyntaxNode) -> Vec<&SyntaxToken> {
    let mut names = Vec::new();
    let children = node.children();
    let mut idx = skip_attribute_lists(children, 0);
    while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
        if is_member_modifier(tok) {
            idx += 1;
        } else {
            break;
        }
    }
    // Skip single field type element.
    if idx >= children.len() {
        return names;
    }
    idx += 1;

    if let Some(SyntaxElement::Token(name_tok)) = children.get(idx)
        && is_ident_like(name_tok)
    {
        names.push(name_tok);
        idx += 1;
    }
    while idx < children.len() {
        if let SyntaxElement::Token(tok) = &children[idx]
            && tok.kind == SyntaxKind::Comma
            && let Some(SyntaxElement::Token(name_tok)) = children.get(idx + 1)
            && is_ident_like(name_tok)
        {
            names.push(name_tok);
            idx += 2;
            continue;
        }
        idx += 1;
    }
    names
}

fn extract_event_name_tokens(node: &SyntaxNode) -> Vec<&SyntaxToken> {
    let mut names = Vec::new();
    let children = node.children();
    let mut idx = skip_attribute_lists(children, 0);
    let mut found_kw = false;
    while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
        idx += 1;
        if tok.is_keyword("event") {
            found_kw = true;
            break;
        }
    }
    if !found_kw || idx >= children.len() {
        return names;
    }
    // Skip event delegate type.
    idx += 1;
    if let Some(SyntaxElement::Token(name_tok)) = children.get(idx)
        && is_ident_like(name_tok)
    {
        names.push(name_tok);
        idx += 1;
    }
    while idx < children.len() {
        if let SyntaxElement::Token(tok) = &children[idx]
            && tok.kind == SyntaxKind::Comma
            && let Some(SyntaxElement::Token(name_tok)) = children.get(idx + 1)
            && is_ident_like(name_tok)
        {
            names.push(name_tok);
            idx += 2;
            continue;
        }
        idx += 1;
    }
    names
}

fn extract_local_function_name_token(node: &SyntaxNode) -> Option<&SyntaxToken> {
    let children = node.children();
    let mut idx = skip_attribute_lists(children, 0);
    while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
        if is_member_modifier(tok) {
            idx += 1;
        } else {
            break;
        }
    }
    // Skip return type.
    idx += 1;
    children
        .get(idx)
        .and_then(SyntaxElement::as_token)
        .filter(|t| is_ident_like(t))
}

fn extract_lambda_param_tokens(lambda: &SyntaxNode) -> Vec<&SyntaxToken> {
    let mut out = Vec::new();
    let children = lambda.children();
    if let Some(arrow_idx) = children
        .iter()
        .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::Operator && t.text == "=>"))
    {
        for el in &children[..arrow_idx] {
            if let SyntaxElement::Node(n) = el
                && n.kind() == SyntaxKind::ParameterList
            {
                for param in n.children_by_kind(SyntaxKind::Parameter) {
                    if let Some(tok) = extract_parameter_name(param) {
                        out.push(tok);
                    }
                }
                return out;
            }
        }
        if arrow_idx > 0
            && let SyntaxElement::Token(tok) = &children[arrow_idx - 1]
            && is_ident_like(tok)
        {
            out.push(tok);
        }
    } else if let Some(param_list) = lambda.first_child_by_kind(SyntaxKind::ParameterList) {
        for param in param_list.children_by_kind(SyntaxKind::Parameter) {
            if let Some(tok) = extract_parameter_name(param) {
                out.push(tok);
            }
        }
    }
    out
}

fn extract_catch_var_token(catch_node: &SyntaxNode) -> Option<&SyntaxToken> {
    let children = catch_node.children();
    let open_idx = children
        .iter()
        .position(|c| matches!(c, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen))?;
    let close_idx = children[open_idx + 1..]
        .iter()
        .position(|c| matches!(c, SyntaxElement::Token(t) if t.kind == SyntaxKind::CloseParen))
        .map(|rel| open_idx + 1 + rel)?;
    let inside = &children[open_idx + 1..close_idx];
    if inside.len() >= 2
        && let SyntaxElement::Token(tok) = &inside[inside.len() - 1]
        && is_ident_like(tok)
    {
        return Some(tok);
    }
    None
}

fn extract_inline_out_var_token(arg: &SyntaxNode) -> Option<&SyntaxToken> {
    let children = arg.children();
    let mut idx = 0usize;
    if let Some(SyntaxElement::Token(label)) = children.get(idx)
        && let Some(SyntaxElement::Token(colon)) = children.get(idx + 1)
        && is_ident_like(label)
        && colon.kind == SyntaxKind::Colon
    {
        idx += 2;
    }
    let SyntaxElement::Token(mod_tok) = children.get(idx)? else {
        return None;
    };
    if !mod_tok.is_keyword("out") {
        return None;
    }
    idx += 1;
    if let Some(SyntaxElement::Token(ro)) = children.get(idx)
        && ro.is_keyword("readonly")
    {
        idx += 1;
    }
    let remaining = &children[idx..];
    if remaining.len() == 2
        && let SyntaxElement::Token(var_tok) = &remaining[1]
        && is_ident_like(var_tok)
    {
        return Some(var_tok);
    }
    None
}

fn is_local_decl_modifier(tok: &SyntaxToken) -> bool {
    tok.kind.is_keyword() && matches!(tok.text.as_str(), "const" | "ref" | "readonly" | "scoped")
}

fn looks_like_local_decl_slice(elements: &[SyntaxElement]) -> bool {
    let mut idx = 0usize;
    let mut had_mod = false;
    while let Some(SyntaxElement::Token(tok)) = elements.get(idx) {
        if is_local_decl_modifier(tok) {
            had_mod = true;
            idx += 1;
        } else {
            break;
        }
    }
    if had_mod {
        return true;
    }
    if elements.len() < idx + 2 {
        return false;
    }
    let type_ok = match &elements[idx] {
        SyntaxElement::Token(t) => is_ident_like(t) || t.kind == SyntaxKind::Keyword,
        SyntaxElement::Node(n) => matches!(
            n.kind(),
            SyntaxKind::NullableType
                | SyntaxKind::ArrayType
                | SyntaxKind::GenericName
                | SyntaxKind::QualifiedName
                | SyntaxKind::TupleType
                | SyntaxKind::TokenTree
        ),
    };
    if !type_ok {
        return false;
    }
    let Some(SyntaxElement::Token(name_tok)) = elements.get(idx + 1) else {
        return false;
    };
    if !is_ident_like(name_tok) {
        return false;
    }
    match elements.get(idx + 2) {
        None => true,
        Some(SyntaxElement::Token(t)) => {
            (t.kind == SyntaxKind::Operator && t.text == "=")
                || t.kind == SyntaxKind::Comma
                || t.kind == SyntaxKind::Semicolon
        }
        Some(SyntaxElement::Node(_)) => false,
    }
}

/// Parses a `parse_local_declaration_body` slice into `(declared_name_tokens, initializer_elements)`.
fn parse_local_decl_slice(
    elements: &[SyntaxElement],
) -> (Vec<&SyntaxToken>, Vec<&SyntaxElement>) {
    let mut names = Vec::new();
    let mut inits = Vec::new();
    let mut idx = 0usize;
    while let Some(SyntaxElement::Token(tok)) = elements.get(idx) {
        if is_local_decl_modifier(tok) {
            idx += 1;
        } else {
            break;
        }
    }
    // Skip single type element.
    if idx >= elements.len() {
        return (names, inits);
    }
    idx += 1;

    while idx < elements.len() {
        let Some(SyntaxElement::Token(name_tok)) = elements.get(idx) else {
            break;
        };
        if !is_ident_like(name_tok) {
            break;
        }
        names.push(name_tok);
        idx += 1;

        if let Some(SyntaxElement::Token(eq_tok)) = elements.get(idx)
            && eq_tok.kind == SyntaxKind::Operator
            && eq_tok.text == "="
        {
            idx += 1;
            if let Some(init_el) = elements.get(idx) {
                inits.push(init_el);
                idx += 1;
            }
        }
        if let Some(SyntaxElement::Token(comma)) = elements.get(idx)
            && comma.kind == SyntaxKind::Comma
        {
            idx += 1;
        } else {
            break;
        }
    }

    (names, inits)
}

fn extract_foreach_var_tokens(foreach_node: &SyntaxNode) -> Vec<&SyntaxToken> {
    let mut out = Vec::new();
    let children = foreach_node.children();
    let Some(open_idx) = children
        .iter()
        .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen))
    else {
        return out;
    };
    let Some(in_idx) = children[open_idx + 1..]
        .iter()
        .position(|el| matches!(el, SyntaxElement::Token(t) if t.is_keyword("in")))
        .map(|rel| open_idx + 1 + rel)
    else {
        return out;
    };
    let header = &children[open_idx + 1..in_idx];
    let mut idx = 0usize;
    while let Some(SyntaxElement::Token(tok)) = header.get(idx) {
        if tok.is_keyword("ref") || tok.is_keyword("readonly") {
            idx += 1;
        } else {
            break;
        }
    }
    let rest = &header[idx..];
    if rest.len() >= 2
        && let SyntaxElement::Token(first) = &rest[0]
        && first.is_keyword("var")
        && let SyntaxElement::Node(tuple) = &rest[1]
    {
        collect_var_tuple_names(tuple, &mut out);
        return out;
    }
    if let Some(SyntaxElement::Token(var_tok)) = rest.last()
        && is_ident_like(var_tok)
        && rest.len() >= 2
    {
        out.push(var_tok);
    } else if let Some(SyntaxElement::Node(tuple_ty)) = rest.first()
        && tuple_ty.kind() == SyntaxKind::TupleType
    {
        collect_tuple_type_element_names(tuple_ty, &mut out);
    } else if let Some(SyntaxElement::Node(tuple)) = rest.first()
        && tuple.kind() == SyntaxKind::TupleExpression
    {
        collect_nested_deconstruction_tokens(tuple, &mut out);
    }
    out
}

/// The names in `(int a, var (b, c))`, whose nodes nest like the parentheses.
fn collect_nested_deconstruction_tokens<'a>(node: &'a SyntaxNode, out: &mut Vec<&'a SyntaxToken>) {
    collect_deconstruction_var_tokens(node, out);
    for child in node.child_nodes() {
        collect_nested_deconstruction_tokens(child, out);
    }
}

fn collect_var_tuple_names<'a>(node: &'a SyntaxNode, out: &mut Vec<&'a SyntaxToken>) {
    for child in node.children() {
        match child {
            SyntaxElement::Token(tok) if is_ident_like(tok) && !is_discard_identifier(&tok.text) => {
                out.push(tok);
            }
            SyntaxElement::Node(n)
                if matches!(
                    n.kind(),
                    SyntaxKind::TupleExpression | SyntaxKind::ParenthesizedExpression
                ) =>
            {
                collect_var_tuple_names(n, out);
            }
            _ => {}
        }
    }
}

fn collect_tuple_type_element_names<'a>(tuple_ty: &'a SyntaxNode, out: &mut Vec<&'a SyntaxToken>) {
    let children = tuple_ty.children();
    for (idx, child) in children.iter().enumerate() {
        // `(int a, (int b, var c))`: a nested deconstruction, unless a name follows its type.
        if let SyntaxElement::Node(nested) = child
            && nested.kind() == SyntaxKind::TupleType
            && !matches!(children.get(idx + 1), Some(SyntaxElement::Token(next)) if is_ident_like(next))
        {
            collect_tuple_type_element_names(nested, out);
        }
        if let SyntaxElement::Token(tok) = child
            && is_ident_like(tok)
            && !is_discard_identifier(&tok.text)
            && matches!(
                children.get(idx + 1),
                Some(SyntaxElement::Token(next))
                    if matches!(next.kind, SyntaxKind::Comma | SyntaxKind::CloseParen)
            )
            && idx > 0
            && !matches!(
                children.get(idx - 1),
                Some(SyntaxElement::Token(prev))
                    if matches!(prev.kind, SyntaxKind::OpenParen | SyntaxKind::Comma)
            )
        {
            out.push(tok);
        }
    }
}

fn collect_deconstruction_var_tokens<'a>(tuple_node: &'a SyntaxNode, out: &mut Vec<&'a SyntaxToken>) {
    let children = tuple_node.children();
    if let Some(SyntaxElement::Token(first)) = children.first()
        && first.is_keyword("var")
        && let Some(SyntaxElement::Node(inner)) = children.get(1)
    {
        collect_var_tuple_names(inner, out);
        return;
    }
    // Typed tuple deconstruction: `(int a, var b) = ...`
    let mut i = 0usize;
    while i < children.len() {
        match &children[i] {
            SyntaxElement::Token(t)
                if matches!(
                    t.kind,
                    SyntaxKind::OpenParen | SyntaxKind::CloseParen | SyntaxKind::Comma
                ) =>
            {
                i += 1;
            }
            _ => {
                if let Some(SyntaxElement::Token(name_tok)) = children.get(i + 1)
                    && is_ident_like(name_tok)
                    && !is_discard_identifier(&name_tok.text)
                    && matches!(
                        children.get(i + 2),
                        Some(SyntaxElement::Token(sep))
                            if matches!(sep.kind, SyntaxKind::Comma | SyntaxKind::CloseParen)
                    )
                {
                    out.push(name_tok);
                    i += 2;
                } else {
                    i += 1;
                }
            }
        }
    }
}

fn extract_pattern_declared_tokens(elements: &[SyntaxElement]) -> Vec<&SyntaxToken> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut in_var_paren_depth = 0usize;
    while i < elements.len() {
        match &elements[i] {
            SyntaxElement::Token(tok) if tok.is_keyword("var") => {
                if let Some(SyntaxElement::Token(next)) = elements.get(i + 1) {
                    if next.kind == SyntaxKind::OpenParen {
                        in_var_paren_depth += 1;
                        i += 2;
                        continue;
                    }
                    if is_ident_like(next) && !is_discard_identifier(&next.text) {
                        out.push(next);
                        i += 2;
                        continue;
                    }
                }
            }
            SyntaxElement::Token(tok) if in_var_paren_depth > 0 => {
                if tok.kind == SyntaxKind::OpenParen {
                    in_var_paren_depth += 1;
                } else if tok.kind == SyntaxKind::CloseParen {
                    in_var_paren_depth -= 1;
                } else if is_ident_like(tok)
                    && !is_discard_identifier(&tok.text)
                    && !matches!(
                        elements.get(i + 1),
                        Some(SyntaxElement::Token(n)) if n.kind == SyntaxKind::Colon
                    )
                {
                    out.push(tok);
                }
            }
            SyntaxElement::Token(tok)
                if matches!(
                    tok.kind,
                    SyntaxKind::CloseBracket | SyntaxKind::CloseBrace | SyntaxKind::CloseParen
                ) =>
            {
                if let Some(SyntaxElement::Token(next)) = elements.get(i + 1)
                    && is_pattern_designation_token(next, elements.get(i + 2))
                {
                    out.push(next);
                    i += 2;
                    continue;
                }
            }
            el if is_pattern_type_element(el) => {
                if let Some(SyntaxElement::Token(next)) = elements.get(i + 1)
                    && is_pattern_designation_token(next, elements.get(i + 2))
                {
                    out.push(next);
                    i += 2;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

fn is_pattern_type_element(el: &SyntaxElement) -> bool {
    match el {
        SyntaxElement::Node(n) => matches!(
            n.kind(),
            SyntaxKind::NullableType
                | SyntaxKind::ArrayType
                | SyntaxKind::GenericName
                | SyntaxKind::QualifiedName
                | SyntaxKind::TupleType
        ),
        SyntaxElement::Token(tok) => {
            (tok.kind.is_keyword()
                && matches!(
                    tok.text.as_str(),
                    "bool"
                        | "byte"
                        | "sbyte"
                        | "short"
                        | "ushort"
                        | "int"
                        | "uint"
                        | "long"
                        | "ulong"
                        | "float"
                        | "double"
                        | "decimal"
                        | "char"
                        | "string"
                        | "object"
                        | "nint"
                        | "nuint"
                        | "dynamic"
                ))
                || (is_ident_like(tok)
                    && !matches!(tok.text.as_str(), "and" | "or" | "not" | "when" | "var" | "_"))
        }
    }
}

fn is_pattern_designation_token(tok: &SyntaxToken, next: Option<&SyntaxElement>) -> bool {
    if !is_ident_like(tok)
        || is_discard_identifier(&tok.text)
        || matches!(tok.text.as_str(), "and" | "or" | "not" | "when")
    {
        return false;
    }
    !matches!(
        next,
        Some(SyntaxElement::Token(n)) if matches!(n.kind, SyntaxKind::Colon | SyntaxKind::Dot)
    )
}

fn extract_query_clause_var_tokens(clause: &SyntaxNode) -> Vec<&SyntaxToken> {
    let mut out = Vec::new();
    let children = clause.children();
    let Some(SyntaxElement::Token(first)) = children.first() else {
        return out;
    };
    match first.text.as_str() {
        "from" => {
            if let Some(in_idx) = children
                .iter()
                .position(|el| matches!(el, SyntaxElement::Token(t) if t.is_keyword("in")))
                && in_idx >= 2
                && let SyntaxElement::Token(var_tok) = &children[in_idx - 1]
                && is_ident_like(var_tok)
            {
                out.push(var_tok);
            }
        }
        "let" => {
            if let Some(SyntaxElement::Token(var_tok)) = children.get(1)
                && is_ident_like(var_tok)
            {
                out.push(var_tok);
            }
        }
        "join" => {
            if let Some(in_idx) = children
                .iter()
                .position(|el| matches!(el, SyntaxElement::Token(t) if t.is_keyword("in")))
                && in_idx >= 2
                && let SyntaxElement::Token(var_tok) = &children[in_idx - 1]
                && is_ident_like(var_tok)
            {
                out.push(var_tok);
            }
            if let Some(into_idx) = children
                .iter()
                .position(|el| matches!(el, SyntaxElement::Token(t) if t.is_keyword("into")))
                && let Some(SyntaxElement::Token(g_tok)) = children.get(into_idx + 1)
                && is_ident_like(g_tok)
            {
                out.push(g_tok);
            }
        }
        "into" => {
            if let Some(SyntaxElement::Token(g_tok)) = children.get(1)
                && is_ident_like(g_tok)
            {
                out.push(g_tok);
            }
        }
        _ => {}
    }
    out
}

/// Collects all declared identifier names within `node`.
/// When `stop_at_nested_types` is `true`, records nested type names but does not descend into them.
fn collect_declared_names(node: &SyntaxNode, stop_at_nested_types: bool, out: &mut HashSet<String>) {
    collect_declared_names_inner(node, stop_at_nested_types, true, out);
}

fn collect_declared_names_inner(
    node: &SyntaxNode,
    stop_at_nested_types: bool,
    is_root: bool,
    out: &mut HashSet<String>,
) {
    let kind = node.kind();
    if !is_root && stop_at_nested_types && kind.is_type_declaration() {
        if let Some(tok) = extract_type_name_token(node) {
            out.insert(tok.text.clone());
        }
        return;
    }

    match kind {
        SyntaxKind::ClassDeclaration
        | SyntaxKind::StructDeclaration
        | SyntaxKind::RecordDeclaration
        | SyntaxKind::InterfaceDeclaration
        | SyntaxKind::EnumDeclaration
        | SyntaxKind::DelegateDeclaration => {
            if let Some(tok) = extract_type_name_token(node) {
                out.insert(tok.text.clone());
            }
            if let Some(tp_list) = node.first_child_by_kind(SyntaxKind::TypeParameterList) {
                for tok in extract_type_parameter_tokens(tp_list) {
                    out.insert(tok.text.clone());
                }
            }
        }
        SyntaxKind::FieldDeclaration => {
            for tok in extract_field_declarator_tokens(node) {
                out.insert(tok.text.clone());
            }
        }
        SyntaxKind::MethodDeclaration | SyntaxKind::PropertyDeclaration => {
            if let Some(tok) = extract_member_name_token(node) {
                out.insert(tok.text.clone());
            }
            if let Some(tp_list) = node.first_child_by_kind(SyntaxKind::TypeParameterList) {
                for tok in extract_type_parameter_tokens(tp_list) {
                    out.insert(tok.text.clone());
                }
            }
        }
        SyntaxKind::EventDeclaration => {
            for tok in extract_event_name_tokens(node) {
                out.insert(tok.text.clone());
            }
        }
        SyntaxKind::EnumMemberDeclaration => {
            let children = node.children();
            let idx = skip_attribute_lists(children, 0);
            if let Some(SyntaxElement::Token(tok)) = children.get(idx)
                && is_ident_like(tok)
            {
                out.insert(tok.text.clone());
            }
        }
        SyntaxKind::LocalFunctionStatement => {
            if let Some(tok) = extract_local_function_name_token(node) {
                out.insert(tok.text.clone());
            }
            if let Some(tp_list) = node.first_child_by_kind(SyntaxKind::TypeParameterList) {
                for tok in extract_type_parameter_tokens(tp_list) {
                    out.insert(tok.text.clone());
                }
            }
        }
        SyntaxKind::Parameter => {
            if let Some(tok) = extract_parameter_name(node) {
                out.insert(tok.text.clone());
            }
        }
        SyntaxKind::LambdaExpression => {
            for tok in extract_lambda_param_tokens(node) {
                out.insert(tok.text.clone());
            }
        }
        SyntaxKind::AccessorDeclaration if accessor_has_implicit_value(node) => {
            out.insert("value".to_string());
        }
        SyntaxKind::LocalDeclarationStatement => {
            let (names, _) = parse_local_decl_slice(node.children());
            for tok in names {
                out.insert(tok.text.clone());
            }
        }
        SyntaxKind::UsingStatement => {
            let children = node.children();
            if let Some(open_idx) = children
                .iter()
                .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen))
                && let Some(close_idx) = children[open_idx + 1..]
                    .iter()
                    .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::CloseParen))
                    .map(|rel| open_idx + 1 + rel)
            {
                let inner = &children[open_idx + 1..close_idx];
                if looks_like_local_decl_slice(inner) {
                    let (names, _) = parse_local_decl_slice(inner);
                    for tok in names {
                        out.insert(tok.text.clone());
                    }
                }
            } else {
                // `using var x = ...;`
                let mut start = 0usize;
                while let Some(SyntaxElement::Token(tok)) = children.get(start) {
                    if tok.is_keyword("await") || tok.is_keyword("using") {
                        start += 1;
                    } else {
                        break;
                    }
                }
                let (names, _) = parse_local_decl_slice(&children[start..]);
                for tok in names {
                    out.insert(tok.text.clone());
                }
            }
        }
        SyntaxKind::ForStatement => {
            let children = node.children();
            if let Some(open_idx) = children
                .iter()
                .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen))
                && let Some(semi_idx) = children[open_idx + 1..]
                    .iter()
                    .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::Semicolon))
                    .map(|rel| open_idx + 1 + rel)
            {
                let init_slice = &children[open_idx + 1..semi_idx];
                if looks_like_local_decl_slice(init_slice) {
                    let (names, _) = parse_local_decl_slice(init_slice);
                    for tok in names {
                        out.insert(tok.text.clone());
                    }
                }
            }
        }
        SyntaxKind::FixedStatement => {
            let children = node.children();
            if let Some(open_idx) = children
                .iter()
                .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen))
                && let Some(close_idx) = children[open_idx + 1..]
                    .iter()
                    .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::CloseParen))
                    .map(|rel| open_idx + 1 + rel)
            {
                let (names, _) = parse_local_decl_slice(&children[open_idx + 1..close_idx]);
                for tok in names {
                    out.insert(tok.text.clone());
                }
            }
        }
        SyntaxKind::ForEachStatement => {
            for tok in extract_foreach_var_tokens(node) {
                out.insert(tok.text.clone());
            }
        }
        SyntaxKind::CatchClause => {
            if let Some(tok) = extract_catch_var_token(node) {
                out.insert(tok.text.clone());
            }
        }
        SyntaxKind::Argument => {
            if let Some(tok) = extract_inline_out_var_token(node) {
                out.insert(tok.text.clone());
            }
        }
        SyntaxKind::TupleExpression => {
            let mut vars = Vec::new();
            collect_deconstruction_var_tokens(node, &mut vars);
            for tok in vars {
                out.insert(tok.text.clone());
            }
        }
        SyntaxKind::BinaryExpression => {
            let children = node.children();
            if let Some(SyntaxElement::Token(op)) = children.get(1)
                && op.is_keyword("is")
            {
                for tok in extract_pattern_declared_tokens(&children[2..]) {
                    out.insert(tok.text.clone());
                }
            }
        }
        SyntaxKind::SwitchLabel => {
            let children = node.children();
            if let Some(SyntaxElement::Token(first)) = children.first()
                && first.is_keyword("case")
            {
                let pat_end = children[1..]
                    .iter()
                    .position(|el| {
                        matches!(
                            el,
                            SyntaxElement::Token(t) if t.is_keyword("when") || t.kind == SyntaxKind::Colon
                        )
                    })
                    .map_or(children.len(), |rel| 1 + rel);
                for tok in extract_pattern_declared_tokens(&children[1..pat_end]) {
                    out.insert(tok.text.clone());
                }
            }
        }
        SyntaxKind::SwitchExpressionArm => {
            let children = node.children();
            let pat_end = children
                .iter()
                .position(|el| {
                    matches!(
                        el,
                        SyntaxElement::Token(t)
                            if t.is_keyword("when") || (t.kind == SyntaxKind::Operator && t.text == "=>")
                    )
                })
                .unwrap_or(children.len());
            for tok in extract_pattern_declared_tokens(&children[..pat_end]) {
                out.insert(tok.text.clone());
            }
        }
        SyntaxKind::QueryClause => {
            for tok in extract_query_clause_var_tokens(node) {
                out.insert(tok.text.clone());
            }
        }
        _ => {}
    }

    for child in node.child_nodes() {
        collect_declared_names_inner(child, stop_at_nested_types, false, out);
    }
}

/// Collects ONLY the direct parameters/locals of an ancestor scope node (for CS0136 checks).
fn collect_direct_scope_names(node: &SyntaxNode, out: &mut HashSet<String>) {
    match node.kind() {
        SyntaxKind::MethodDeclaration
        | SyntaxKind::ConstructorDeclaration
        | SyntaxKind::LocalFunctionStatement
        | SyntaxKind::IndexerDeclaration
        | SyntaxKind::OperatorDeclaration => {
            if let Some(tp_list) = node.first_child_by_kind(SyntaxKind::TypeParameterList) {
                for tok in extract_type_parameter_tokens(tp_list) {
                    out.insert(tok.text.clone());
                }
            }
            for list_kind in [SyntaxKind::ParameterList, SyntaxKind::BracketedParameterList] {
                if let Some(param_list) = node.first_child_by_kind(list_kind) {
                    for param in param_list.children_by_kind(SyntaxKind::Parameter) {
                        if let Some(tok) = extract_parameter_name(param) {
                            out.insert(tok.text.clone());
                        }
                    }
                }
            }
        }
        SyntaxKind::LambdaExpression => {
            for tok in extract_lambda_param_tokens(node) {
                out.insert(tok.text.clone());
            }
        }
        SyntaxKind::AccessorDeclaration if accessor_has_implicit_value(node) => {
            out.insert("value".to_string());
        }
        SyntaxKind::Block | SyntaxKind::SwitchSection | SyntaxKind::CompilationUnit => {
            let mut tokens = Vec::new();
            collect_block_level_declarations(node, &mut tokens);
            for tok in tokens {
                out.insert(tok.text.clone());
            }
        }
        _ => {}
    }
}

fn accessor_has_implicit_value(accessor: &SyntaxNode) -> bool {
    accessor.child_tokens().any(|t| {
        t.is_keyword("set")
            || t.is_keyword("init")
            || t.is_keyword("add")
            || t.is_keyword("remove")
    })
}

/// Collects direct block-scoped declaration name tokens inside a `Block`, `SwitchSection`,
/// or `CompilationUnit`, without descending into nested blocks, lambdas, or local function bodies.
fn collect_block_level_declarations<'a>(block: &'a SyntaxNode, out: &mut Vec<&'a SyntaxToken>) {
    for child in block.child_nodes() {
        match child.kind() {
            SyntaxKind::LocalDeclarationStatement => {
                let (names, inits) = parse_local_decl_slice(child.children());
                out.extend(names);
                for init in inits {
                    if let SyntaxElement::Node(n) = init {
                        collect_expr_level_bindings(n, out);
                    }
                }
            }
            SyntaxKind::UsingStatement => {
                let children = child.children();
                let has_paren = children
                    .iter()
                    .any(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen));
                if !has_paren {
                    let mut start = 0usize;
                    while let Some(SyntaxElement::Token(tok)) = children.get(start) {
                        if tok.is_keyword("await") || tok.is_keyword("using") {
                            start += 1;
                        } else {
                            break;
                        }
                    }
                    let (names, inits) = parse_local_decl_slice(&children[start..]);
                    out.extend(names);
                    for init in inits {
                        if let SyntaxElement::Node(n) = init {
                            collect_expr_level_bindings(n, out);
                        }
                    }
                }
            }
            SyntaxKind::LocalFunctionStatement => {
                if let Some(tok) = extract_local_function_name_token(child) {
                    out.push(tok);
                }
            }
            SyntaxKind::SwitchLabel => {
                let children = child.children();
                if let Some(SyntaxElement::Token(first)) = children.first()
                    && first.is_keyword("case")
                {
                    let pat_end = children[1..]
                        .iter()
                        .position(|el| {
                            matches!(
                                el,
                                SyntaxElement::Token(t)
                                    if t.is_keyword("when") || t.kind == SyntaxKind::Colon
                            )
                        })
                        .map_or(children.len(), |rel| 1 + rel);
                    out.extend(extract_pattern_declared_tokens(&children[1..pat_end]));
                }
            }
            SyntaxKind::ExpressionStatement
            | SyntaxKind::ReturnStatement
            | SyntaxKind::ThrowStatement
            | SyntaxKind::YieldStatement => {
                collect_expr_level_bindings(child, out);
            }
            SyntaxKind::IfStatement => {
                // `if (obj is string x)` introduces `x` into the enclosing block in C#.
                let children = child.children();
                if let Some(open_idx) = children
                    .iter()
                    .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen))
                    && let Some(close_idx) = children[open_idx + 1..]
                        .iter()
                        .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::CloseParen))
                        .map(|rel| open_idx + 1 + rel)
                {
                    for el in &children[open_idx + 1..close_idx] {
                        if let SyntaxElement::Node(n) = el {
                            collect_expr_level_bindings(n, out);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Collects out-vars, pattern vars, and tuple deconstruction vars introduced inside an expression,
/// without descending into lambdas, local functions, blocks, or switch arms.
fn collect_expr_level_bindings<'a>(node: &'a SyntaxNode, out: &mut Vec<&'a SyntaxToken>) {
    match node.kind() {
        SyntaxKind::LambdaExpression
        | SyntaxKind::LocalFunctionStatement
        | SyntaxKind::Block
        | SyntaxKind::SwitchExpressionArm
        | SyntaxKind::QueryExpression => return,
        SyntaxKind::Argument => {
            if let Some(tok) = extract_inline_out_var_token(node) {
                out.push(tok);
            }
        }
        SyntaxKind::TupleExpression => {
            collect_deconstruction_var_tokens(node, out);
        }
        SyntaxKind::BinaryExpression => {
            let children = node.children();
            if let Some(SyntaxElement::Token(op)) = children.get(1)
                && op.is_keyword("is")
            {
                out.extend(extract_pattern_declared_tokens(&children[2..]));
            }
        }
        _ => {}
    }
    for child in node.child_nodes() {
        collect_expr_level_bindings(child, out);
    }
}

// =============================================================================
// Shadowing-Aware Reference & Collision Collector
// =============================================================================

struct ReferenceCollector<'a> {
    target_name: &'a str,
    kind: RenameKind,
    target_decl_range: TextRange,
    enclosing_type_name: Option<&'a str>,
    collision_mode: bool,
    base_offset: usize,
    max_local_len: usize,
    hole_depth: usize,
    shadow_stack: Vec<String>,
    matches: Vec<TextRange>,
    ambiguous: bool,
}

impl<'a> ReferenceCollector<'a> {
    fn new_collect(
        old_name: &'a str,
        kind: RenameKind,
        target_decl_range: TextRange,
        enclosing_type_name: Option<&'a str>,
    ) -> Self {
        Self {
            target_name: old_name,
            kind,
            target_decl_range,
            enclosing_type_name,
            collision_mode: false,
            base_offset: 0,
            max_local_len: usize::MAX,
            hole_depth: 0,
            shadow_stack: Vec::new(),
            matches: Vec::new(),
            ambiguous: false,
        }
    }

    fn new_collision_check(
        new_name: &'a str,
        kind: RenameKind,
        target_decl_range: TextRange,
        enclosing_type_name: Option<&'a str>,
    ) -> Self {
        Self {
            target_name: new_name,
            kind,
            target_decl_range,
            enclosing_type_name,
            collision_mode: true,
            base_offset: 0,
            max_local_len: usize::MAX,
            hole_depth: 0,
            shadow_stack: Vec::new(),
            matches: Vec::new(),
            ambiguous: false,
        }
    }

    fn is_shadowed(&self, name: &str) -> bool {
        self.shadow_stack.iter().any(|s| s == name)
    }

    fn push_shadow_tokens(&mut self, tokens: &[&SyntaxToken]) -> usize {
        let mark = self.shadow_stack.len();
        for tok in tokens {
            if tok.range != self.target_decl_range && !is_discard_identifier(&tok.text) {
                self.shadow_stack.push(tok.text.clone());
            }
        }
        mark
    }

    fn push_shadow_name(&mut self, name: &str) -> usize {
        let mark = self.shadow_stack.len();
        self.shadow_stack.push(name.to_string());
        mark
    }

    fn pop_shadow(&mut self, mark: usize) {
        self.shadow_stack.truncate(mark);
    }

    fn record_match(&mut self, range: TextRange) {
        if range.end > self.max_local_len {
            return;
        }
        let abs_range = TextRange::new(
            self.base_offset + range.start,
            self.base_offset + range.end,
        );
        self.matches.push(abs_range);
    }

    fn run(&mut self, scope_node: &SyntaxNode) {
        match self.kind {
            RenameKind::PrivateMember { .. } => {
                self.visit_type_root(scope_node);
            }
            RenameKind::LocalFunction => {
                self.visit_block_like(scope_node, false);
            }
            RenameKind::Parameter => {
                self.visit_parameter_owner_body(scope_node);
            }
        }
    }

    fn visit_type_root(&mut self, type_node: &SyntaxNode) {
        // Type parameters and primary constructor parameters shadow member names across the type.
        let mut shadow_toks = Vec::new();
        if let Some(tp_list) = type_node.first_child_by_kind(SyntaxKind::TypeParameterList) {
            shadow_toks.extend(extract_type_parameter_tokens(tp_list));
        }
        if let Some(param_list) = type_node.first_child_by_kind(SyntaxKind::ParameterList) {
            for param in param_list.children_by_kind(SyntaxKind::Parameter) {
                if let Some(tok) = extract_parameter_name(param) {
                    shadow_toks.push(tok);
                }
            }
        }
        let mark = self.push_shadow_tokens(&shadow_toks);

        for child in type_node.child_nodes() {
            match child.kind() {
                k if k.is_type_declaration() => {
                    // Do not descend into nested types (`this.` and unqualified names have
                    // different meaning inside nested types).
                }
                SyntaxKind::AttributeList => self.visit_attribute_list(child),
                SyntaxKind::BaseList => {
                    // Primary constructor base calls `: Base(args)` can contain expressions.
                    for arg_list in child.children_by_kind(SyntaxKind::ArgumentList) {
                        self.visit_node(arg_list, false, None);
                    }
                }
                SyntaxKind::TypeParameterList
                | SyntaxKind::TypeParameterConstraintClause
                | SyntaxKind::ParameterList
                | SyntaxKind::ExtensionDeclaration => {}
                _ => self.visit_node(child, false, None),
            }
        }

        self.pop_shadow(mark);
    }

    fn visit_parameter_owner_body(&mut self, owner: &SyntaxNode) {
        match owner.kind() {
            SyntaxKind::MethodDeclaration | SyntaxKind::LocalFunctionStatement => {
                let mut shadow_toks = Vec::new();
                if let Some(tp_list) = owner.first_child_by_kind(SyntaxKind::TypeParameterList) {
                    shadow_toks.extend(extract_type_parameter_tokens(tp_list));
                }
                if let Some(param_list) = owner.first_child_by_kind(SyntaxKind::ParameterList) {
                    for param in param_list.children_by_kind(SyntaxKind::Parameter) {
                        if let Some(tok) = extract_parameter_name(param) {
                            shadow_toks.push(tok);
                        }
                    }
                }
                let mark = self.push_shadow_tokens(&shadow_toks);
                for child in owner.child_nodes() {
                    if matches!(
                        child.kind(),
                        SyntaxKind::Block | SyntaxKind::ArrowExpressionClause
                    ) {
                        self.visit_node(child, false, None);
                    }
                }
                self.pop_shadow(mark);
            }
            SyntaxKind::ConstructorDeclaration => {
                let mut shadow_toks = Vec::new();
                if let Some(param_list) = owner.first_child_by_kind(SyntaxKind::ParameterList) {
                    for param in param_list.children_by_kind(SyntaxKind::Parameter) {
                        if let Some(tok) = extract_parameter_name(param) {
                            shadow_toks.push(tok);
                        }
                    }
                }
                let mark = self.push_shadow_tokens(&shadow_toks);
                for child in owner.child_nodes() {
                    if matches!(
                        child.kind(),
                        SyntaxKind::ConstructorInitializer
                            | SyntaxKind::Block
                            | SyntaxKind::ArrowExpressionClause
                    ) {
                        self.visit_node(child, false, None);
                    }
                }
                self.pop_shadow(mark);
            }
            SyntaxKind::LambdaExpression => {
                let param_toks = extract_lambda_param_tokens(owner);
                let mark = self.push_shadow_tokens(&param_toks);
                let children = owner.children();
                if let Some(arrow_idx) = children.iter().position(|el| {
                    matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::Operator && t.text == "=>")
                }) {
                    for el in &children[arrow_idx + 1..] {
                        self.visit_element(el, false, None);
                    }
                } else if let Some(block) = owner.first_child_by_kind(SyntaxKind::Block) {
                    self.visit_node(block, false, None);
                }
                self.pop_shadow(mark);
            }
            _ => {}
        }
    }

    fn visit_element(
        &mut self,
        el: &SyntaxElement,
        in_nameof: bool,
        init_parent: Option<InitializerParent<'_>>,
    ) {
        if self.ambiguous {
            return;
        }
        match el {
            SyntaxElement::Node(node) => self.visit_node(node, in_nameof, init_parent),
            SyntaxElement::Token(tok) => self.visit_expr_token(tok, in_nameof),
        }
    }

    fn visit_expr_token(&mut self, tok: &SyntaxToken, in_nameof: bool) {
        if self.ambiguous {
            return;
        }
        if tok.kind == SyntaxKind::StringLiteral && self.hole_depth < 16 {
            self.visit_interpolated_string_token(&tok.text, tok.range.start, in_nameof);
            return;
        }
        if is_ident_like(tok) && tok.text == self.target_name && !self.is_shadowed(self.target_name)
        {
            self.record_match(tok.range);
        }
    }

    fn visit_interpolated_string_token(
        &mut self,
        literal: &str,
        token_local_start: usize,
        in_nameof: bool,
    ) {
        let holes = extract_interpolation_holes(literal);
        if holes.is_empty() {
            return;
        }

        let prev_base = self.base_offset;
        let prev_max = self.max_local_len;
        self.hole_depth += 1;

        for (rel_start, rel_end) in holes {
            let expr_src = &literal[rel_start..rel_end];
            if expr_src.trim().is_empty() {
                continue;
            }
            let snippet = format!("{expr_src};");
            let parsed = parse(&snippet);
            if !parsed.ok() {
                if !self.collision_mode && expr_src.contains(self.target_name) {
                    self.ambiguous = true;
                    break;
                }
                continue;
            }
            self.base_offset = prev_base + token_local_start + rel_start;
            self.max_local_len = expr_src.len();
            if let Some(expr_stmt) = parsed
                .syntax()
                .first_child_by_kind(SyntaxKind::ExpressionStatement)
            {
                for child in expr_stmt.children() {
                    if !matches!(child, SyntaxElement::Token(t) if t.kind == SyntaxKind::Semicolon)
                    {
                        self.visit_element(child, in_nameof, None);
                    }
                }
            }
            if self.ambiguous {
                break;
            }
        }

        self.hole_depth -= 1;
        self.base_offset = prev_base;
        self.max_local_len = prev_max;
    }

    fn visit_attribute_list(&mut self, attr_list: &SyntaxNode) {
        for attr in attr_list.children_by_kind(SyntaxKind::Attribute) {
            // Skip attribute name (children[0]); visit ArgumentList with object-init semantics
            // so `[Attr(Prop = val)]` does not treat `Prop` as a reference.
            if let Some(arg_list) = attr.first_child_by_kind(SyntaxKind::ArgumentList) {
                for arg in arg_list.children_by_kind(SyntaxKind::Argument) {
                    self.visit_attribute_argument(arg);
                }
            }
        }
    }

    fn visit_attribute_argument(&mut self, arg: &SyntaxNode) {
        let children = arg.children();
        let mut idx = 0usize;
        if let Some(SyntaxElement::Token(label)) = children.get(idx)
            && let Some(SyntaxElement::Token(colon)) = children.get(idx + 1)
            && is_ident_like(label)
            && colon.kind == SyntaxKind::Colon
        {
            idx += 2;
        }
        for el in &children[idx..] {
            if let SyntaxElement::Node(assign) = el
                && assign.kind() == SyntaxKind::AssignmentExpression
                && assign.children().len() == 3
                && matches!(&assign.children()[1], SyntaxElement::Token(op) if op.text == "=")
                && matches!(&assign.children()[0], SyntaxElement::Token(lhs) if is_ident_like(lhs))
            {
                self.visit_element(&assign.children()[2], false, None);
            } else {
                self.visit_element(el, false, None);
            }
        }
    }

    fn visit_block_like(&mut self, block: &SyntaxNode, in_nameof: bool) {
        let mut local_decls = Vec::new();
        collect_block_level_declarations(block, &mut local_decls);
        let mark = self.push_shadow_tokens(&local_decls);
        for child in block.child_nodes() {
            self.visit_node(child, in_nameof, None);
            if self.ambiguous {
                break;
            }
        }
        self.pop_shadow(mark);
    }

    fn visit_node(
        &mut self,
        node: &SyntaxNode,
        in_nameof: bool,
        init_parent: Option<InitializerParent<'_>>,
    ) {
        if self.ambiguous {
            return;
        }
        let kind = node.kind();

        match kind {
            // Never descend into nested types, usings, type-only nodes, or qualified names.
            k if k.is_type_declaration() => return,
            SyntaxKind::UsingDirective
            | SyntaxKind::TypeParameterList
            | SyntaxKind::TypeParameterConstraintClause
            | SyntaxKind::TypeArgumentList
            | SyntaxKind::TypeOfExpression
            | SyntaxKind::DefaultExpression
            | SyntaxKind::QualifiedName
            | SyntaxKind::ArrayType
            | SyntaxKind::NullableType
            | SyntaxKind::TupleType
            | SyntaxKind::ExtensionDeclaration => return,

            SyntaxKind::AttributeList => {
                self.visit_attribute_list(node);
                return;
            }
            SyntaxKind::Block | SyntaxKind::SwitchSection => {
                self.visit_block_like(node, in_nameof);
                return;
            }
            SyntaxKind::FieldDeclaration => {
                self.visit_field_declaration(node);
                return;
            }
            SyntaxKind::PropertyDeclaration => {
                self.visit_property_declaration(node);
                return;
            }
            SyntaxKind::EventDeclaration => {
                self.visit_event_declaration(node);
                return;
            }
            SyntaxKind::MethodDeclaration => {
                self.visit_method_or_local_fn(node);
                return;
            }
            SyntaxKind::LocalFunctionStatement => {
                self.visit_method_or_local_fn(node);
                return;
            }
            SyntaxKind::ConstructorDeclaration => {
                self.visit_constructor_declaration(node);
                return;
            }
            SyntaxKind::DestructorDeclaration => {
                for child in node.child_nodes() {
                    if matches!(
                        child.kind(),
                        SyntaxKind::AttributeList
                            | SyntaxKind::Block
                            | SyntaxKind::ArrowExpressionClause
                    ) {
                        self.visit_node(child, false, None);
                    }
                }
                return;
            }
            SyntaxKind::IndexerDeclaration | SyntaxKind::OperatorDeclaration => {
                self.visit_indexer_or_operator(node);
                return;
            }
            SyntaxKind::AccessorDeclaration => {
                let mark = if accessor_has_implicit_value(node) {
                    Some(self.push_shadow_name("value"))
                } else {
                    None
                };
                for child in node.child_nodes() {
                    self.visit_node(child, false, None);
                }
                if let Some(m) = mark {
                    self.pop_shadow(m);
                }
                return;
            }
            SyntaxKind::LambdaExpression => {
                let param_toks = extract_lambda_param_tokens(node);
                let mark = self.push_shadow_tokens(&param_toks);
                let children = node.children();
                if let Some(arrow_idx) = children.iter().position(|el| {
                    matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::Operator && t.text == "=>")
                }) {
                    for el in &children[arrow_idx + 1..] {
                        self.visit_element(el, in_nameof, None);
                    }
                } else if let Some(block) = node.first_child_by_kind(SyntaxKind::Block) {
                    self.visit_node(block, in_nameof, None);
                }
                self.pop_shadow(mark);
                return;
            }
            SyntaxKind::LocalDeclarationStatement => {
                let (_, inits) = parse_local_decl_slice(node.children());
                for init in inits {
                    self.visit_element(init, false, None);
                }
                return;
            }
            SyntaxKind::UsingStatement => {
                self.visit_using_statement(node);
                return;
            }
            SyntaxKind::ForStatement => {
                self.visit_for_statement(node);
                return;
            }
            SyntaxKind::ForEachStatement => {
                self.visit_foreach_statement(node);
                return;
            }
            SyntaxKind::FixedStatement => {
                self.visit_fixed_statement(node);
                return;
            }
            SyntaxKind::CatchClause => {
                let catch_var = extract_catch_var_token(node);
                let mark = if let Some(tok) = catch_var {
                    self.push_shadow_tokens(&[tok])
                } else {
                    self.shadow_stack.len()
                };
                // Skip `catch (Type var)` header; visit `when (cond)` and `Block`.
                let children = node.children();
                let mut idx = 0usize;
                if let Some(close_idx) = children
                    .iter()
                    .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::CloseParen))
                {
                    idx = close_idx + 1;
                }
                for el in &children[idx..] {
                    self.visit_element(el, false, None);
                }
                self.pop_shadow(mark);
                return;
            }
            SyntaxKind::LabeledStatement => {
                // `[Token(label), Token(":"), stmt]` -> skip label.
                for child in node.child_nodes() {
                    self.visit_node(child, false, None);
                }
                return;
            }
            SyntaxKind::GotoStatement => {
                // `goto case <expr>;` visits `<expr>`; `goto label;` / `goto default;` skips target.
                let children = node.children();
                if let Some(SyntaxElement::Token(t)) = children.get(1)
                    && t.is_keyword("case")
                {
                    for el in &children[2..] {
                        if !matches!(el, SyntaxElement::Token(s) if s.kind == SyntaxKind::Semicolon)
                        {
                            self.visit_element(el, false, None);
                        }
                    }
                }
                return;
            }
            SyntaxKind::MemberAccessExpression => {
                self.visit_member_access(node, in_nameof);
                return;
            }
            SyntaxKind::NameOfExpression => {
                let children = node.children();
                if let Some(open_idx) = children
                    .iter()
                    .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen))
                    && let Some(close_idx) = children[open_idx + 1..]
                        .iter()
                        .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::CloseParen))
                        .map(|rel| open_idx + 1 + rel)
                {
                    for el in &children[open_idx + 1..close_idx] {
                        self.visit_element(el, true, None);
                    }
                }
                return;
            }
            SyntaxKind::GenericName => {
                // In expression position (e.g. `helper<int>(1)`), only `children[0]` is a symbol ref.
                if let Some(first) = node.children().first() {
                    self.visit_element(first, in_nameof, None);
                }
                return;
            }
            SyntaxKind::Argument => {
                self.visit_argument(node, in_nameof);
                return;
            }
            SyntaxKind::CastExpression => {
                // `["(", type_el, ")", operand]` -> only visit operand.
                if let Some(operand) = node.children().get(3) {
                    self.visit_element(operand, in_nameof, None);
                }
                return;
            }
            SyntaxKind::ObjectCreationExpression => {
                self.visit_object_creation(node, in_nameof);
                return;
            }
            SyntaxKind::AnonymousObjectCreationExpression => {
                if let Some(init) = node.first_child_by_kind(SyntaxKind::InitializerExpression) {
                    self.visit_node(init, in_nameof, Some(InitializerParent::AnonymousObject));
                }
                return;
            }
            SyntaxKind::WithExpression => {
                let children = node.children();
                if let Some(lhs) = children.first() {
                    self.visit_element(lhs, in_nameof, None);
                }
                if let Some(init) = node.first_child_by_kind(SyntaxKind::InitializerExpression) {
                    self.visit_node(init, in_nameof, Some(InitializerParent::WithExpression));
                }
                return;
            }
            SyntaxKind::ArrayCreationExpression => {
                // Skip `new` and array type; visit `BracketedArgumentList`s and `InitializerExpression`.
                for child in node.child_nodes() {
                    if matches!(
                        child.kind(),
                        SyntaxKind::BracketedArgumentList | SyntaxKind::InitializerExpression
                    ) {
                        self.visit_node(child, in_nameof, None);
                    }
                }
                return;
            }
            SyntaxKind::InitializerExpression => {
                self.visit_initializer_expression(node, in_nameof, init_parent);
                return;
            }
            SyntaxKind::TupleExpression => {
                self.visit_tuple_expression(node, in_nameof);
                return;
            }
            SyntaxKind::BinaryExpression => {
                let children = node.children();
                if let Some(SyntaxElement::Token(op)) = children.get(1) {
                    if op.is_keyword("as") {
                        // `expr as Type` -> visit only LHS.
                        self.visit_element(&children[0], in_nameof, None);
                        return;
                    }
                    if op.is_keyword("is") {
                        self.visit_element(&children[0], in_nameof, None);
                        self.check_pattern_ambiguity(&children[2..]);
                        return;
                    }
                }
            }
            SyntaxKind::SwitchLabel => {
                let children = node.children();
                if let Some(SyntaxElement::Token(first)) = children.first()
                    && first.is_keyword("case")
                {
                    let when_idx = children[1..]
                        .iter()
                        .position(|el| matches!(el, SyntaxElement::Token(t) if t.is_keyword("when")))
                        .map(|rel| 1 + rel);
                    let colon_idx = children[1..]
                        .iter()
                        .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::Colon))
                        .map_or(children.len(), |rel| 1 + rel);
                    let pat_end = when_idx.unwrap_or(colon_idx);
                    self.check_pattern_ambiguity(&children[1..pat_end]);
                    if let Some(wi) = when_idx {
                        let pat_vars = extract_pattern_declared_tokens(&children[1..pat_end]);
                        let mark = self.push_shadow_tokens(&pat_vars);
                        for el in &children[wi + 1..colon_idx] {
                            self.visit_element(el, false, None);
                        }
                        self.pop_shadow(mark);
                    }
                }
                return;
            }
            SyntaxKind::SwitchExpressionArm => {
                let children = node.children();
                let when_idx = children
                    .iter()
                    .position(|el| matches!(el, SyntaxElement::Token(t) if t.is_keyword("when")));
                let arrow_idx = children.iter().position(|el| {
                    matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::Operator && t.text == "=>")
                });
                let pat_end = when_idx.or(arrow_idx).unwrap_or(children.len());
                self.check_pattern_ambiguity(&children[..pat_end]);
                let pat_vars = extract_pattern_declared_tokens(&children[..pat_end]);
                let mark = self.push_shadow_tokens(&pat_vars);
                if let Some(wi) = when_idx {
                    let guard_end = arrow_idx.unwrap_or(children.len());
                    for el in &children[wi + 1..guard_end] {
                        self.visit_element(el, false, None);
                    }
                }
                if let Some(ai) = arrow_idx {
                    for el in &children[ai + 1..] {
                        self.visit_element(el, false, None);
                    }
                }
                self.pop_shadow(mark);
                return;
            }
            SyntaxKind::QueryExpression => {
                self.visit_query_expression(node);
                return;
            }
            SyntaxKind::ConstructorInitializer => {
                if let Some(arg_list) = node.first_child_by_kind(SyntaxKind::ArgumentList) {
                    self.visit_node(arg_list, false, None);
                }
                return;
            }
            SyntaxKind::ArrowExpressionClause => {
                for el in node.children().iter().skip(1) {
                    self.visit_element(el, in_nameof, None);
                }
                return;
            }
            _ => {}
        }

        // Default: visit all child elements (nodes and tokens).
        for child in node.children() {
            self.visit_element(child, in_nameof, None);
            if self.ambiguous {
                break;
            }
        }
    }

    fn visit_field_declaration(&mut self, node: &SyntaxNode) {
        let children = node.children();
        let mut idx = 0usize;
        while let Some(SyntaxElement::Node(n)) = children.get(idx) {
            if n.kind() == SyntaxKind::AttributeList {
                self.visit_attribute_list(n);
                idx += 1;
            } else {
                break;
            }
        }
        while let Some(SyntaxElement::Token(tok)) = children.get(idx) {
            if is_member_modifier(tok) {
                idx += 1;
            } else {
                break;
            }
        }
        // Skip field type element.
        if idx >= children.len() {
            return;
        }
        idx += 1;

        // Walk declarators: `name [size]? (= init)? (, name [size]? (= init)?)* ;`
        while idx < children.len() {
            if let SyntaxElement::Token(tok) = &children[idx] {
                if tok.kind == SyntaxKind::Semicolon {
                    break;
                }
                if is_ident_like(tok) {
                    idx += 1;
                    if let Some(SyntaxElement::Node(n)) = children.get(idx)
                        && n.kind() == SyntaxKind::BracketedArgumentList
                    {
                        self.visit_node(n, false, None);
                        idx += 1;
                    }
                    if let Some(SyntaxElement::Token(eq)) = children.get(idx)
                        && eq.kind == SyntaxKind::Operator
                        && eq.text == "="
                    {
                        idx += 1;
                        if let Some(init_el) = children.get(idx) {
                            self.visit_element(init_el, false, None);
                            idx += 1;
                        }
                    }
                    continue;
                }
            }
            idx += 1;
        }
    }

    fn visit_property_declaration(&mut self, node: &SyntaxNode) {
        let children = node.children();
        for (idx, child) in children.iter().enumerate() {
            match child {
                SyntaxElement::Node(n)
                    if matches!(
                        n.kind(),
                        SyntaxKind::AttributeList
                            | SyntaxKind::AccessorList
                            | SyntaxKind::ArrowExpressionClause
                    ) =>
                {
                    self.visit_node(n, false, None);
                }
                SyntaxElement::Token(tok)
                    if tok.kind == SyntaxKind::Operator && tok.text == "=" =>
                {
                    if let Some(init_el) = children.get(idx + 1) {
                        self.visit_element(init_el, false, None);
                    }
                }
                _ => {}
            }
        }
    }

    fn visit_event_declaration(&mut self, node: &SyntaxNode) {
        let children = node.children();
        for (idx, child) in children.iter().enumerate() {
            match child {
                SyntaxElement::Node(n)
                    if matches!(n.kind(), SyntaxKind::AttributeList | SyntaxKind::AccessorList) =>
                {
                    self.visit_node(n, false, None);
                }
                SyntaxElement::Token(tok)
                    if tok.kind == SyntaxKind::Operator && tok.text == "=" =>
                {
                    if let Some(init_el) = children.get(idx + 1) {
                        self.visit_element(init_el, false, None);
                    }
                }
                _ => {}
            }
        }
    }

    fn visit_method_or_local_fn(&mut self, node: &SyntaxNode) {
        for attr in node.children_by_kind(SyntaxKind::AttributeList) {
            self.visit_attribute_list(attr);
        }

        // Visit parameter default values BEFORE pushing parameter names onto shadow stack.
        let mut shadow_toks = Vec::new();
        if let Some(tp_list) = node.first_child_by_kind(SyntaxKind::TypeParameterList) {
            shadow_toks.extend(extract_type_parameter_tokens(tp_list));
        }
        if let Some(param_list) = node.first_child_by_kind(SyntaxKind::ParameterList) {
            for param in param_list.children_by_kind(SyntaxKind::Parameter) {
                self.visit_parameter_default_and_attrs(param);
                if let Some(tok) = extract_parameter_name(param) {
                    shadow_toks.push(tok);
                }
            }
        }

        let mark = self.push_shadow_tokens(&shadow_toks);
        for child in node.child_nodes() {
            if matches!(
                child.kind(),
                SyntaxKind::Block | SyntaxKind::ArrowExpressionClause
            ) {
                self.visit_node(child, false, None);
            }
        }
        self.pop_shadow(mark);
    }

    fn visit_constructor_declaration(&mut self, node: &SyntaxNode) {
        for attr in node.children_by_kind(SyntaxKind::AttributeList) {
            self.visit_attribute_list(attr);
        }

        let mut shadow_toks = Vec::new();
        if let Some(param_list) = node.first_child_by_kind(SyntaxKind::ParameterList) {
            for param in param_list.children_by_kind(SyntaxKind::Parameter) {
                self.visit_parameter_default_and_attrs(param);
                if let Some(tok) = extract_parameter_name(param) {
                    shadow_toks.push(tok);
                }
            }
        }

        let mark = self.push_shadow_tokens(&shadow_toks);
        for child in node.child_nodes() {
            if matches!(
                child.kind(),
                SyntaxKind::ConstructorInitializer
                    | SyntaxKind::Block
                    | SyntaxKind::ArrowExpressionClause
            ) {
                self.visit_node(child, false, None);
            }
        }
        self.pop_shadow(mark);
    }

    fn visit_indexer_or_operator(&mut self, node: &SyntaxNode) {
        for attr in node.children_by_kind(SyntaxKind::AttributeList) {
            self.visit_attribute_list(attr);
        }

        let mut shadow_toks = Vec::new();
        for list_kind in [SyntaxKind::ParameterList, SyntaxKind::BracketedParameterList] {
            if let Some(param_list) = node.first_child_by_kind(list_kind) {
                for param in param_list.children_by_kind(SyntaxKind::Parameter) {
                    self.visit_parameter_default_and_attrs(param);
                    if let Some(tok) = extract_parameter_name(param) {
                        shadow_toks.push(tok);
                    }
                }
            }
        }

        let mark = self.push_shadow_tokens(&shadow_toks);
        for child in node.child_nodes() {
            if matches!(
                child.kind(),
                SyntaxKind::AccessorList
                    | SyntaxKind::Block
                    | SyntaxKind::ArrowExpressionClause
            ) {
                self.visit_node(child, false, None);
            }
        }
        self.pop_shadow(mark);
    }

    fn visit_parameter_default_and_attrs(&mut self, param: &SyntaxNode) {
        for attr in param.children_by_kind(SyntaxKind::AttributeList) {
            self.visit_attribute_list(attr);
        }
        let children = param.children();
        if let Some(eq_idx) = children
            .iter()
            .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::Operator && t.text == "="))
            && let Some(default_el) = children.get(eq_idx + 1)
        {
            self.visit_element(default_el, false, None);
        }
    }

    fn visit_using_statement(&mut self, node: &SyntaxNode) {
        let children = node.children();
        if let Some(open_idx) = children
            .iter()
            .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen))
            && let Some(close_idx) = children[open_idx + 1..]
                .iter()
                .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::CloseParen))
                .map(|rel| open_idx + 1 + rel)
        {
            let inner = &children[open_idx + 1..close_idx];
            let mark = if looks_like_local_decl_slice(inner) {
                let (names, inits) = parse_local_decl_slice(inner);
                for init in inits {
                    self.visit_element(init, false, None);
                }
                self.push_shadow_tokens(&names)
            } else {
                for el in inner {
                    self.visit_element(el, false, None);
                }
                self.shadow_stack.len()
            };
            for el in &children[close_idx + 1..] {
                self.visit_element(el, false, None);
            }
            self.pop_shadow(mark);
        } else {
            // `using var x = expr;`
            let mut start = 0usize;
            while let Some(SyntaxElement::Token(tok)) = children.get(start) {
                if tok.is_keyword("await") || tok.is_keyword("using") {
                    start += 1;
                } else {
                    break;
                }
            }
            let (_, inits) = parse_local_decl_slice(&children[start..]);
            for init in inits {
                self.visit_element(init, false, None);
            }
        }
    }

    fn visit_for_statement(&mut self, node: &SyntaxNode) {
        let children = node.children();
        let Some(open_idx) = children
            .iter()
            .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen))
        else {
            return;
        };
        let Some(first_semi) = children[open_idx + 1..]
            .iter()
            .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::Semicolon))
            .map(|rel| open_idx + 1 + rel)
        else {
            return;
        };
        let init_slice = &children[open_idx + 1..first_semi];
        let mark = if looks_like_local_decl_slice(init_slice) {
            let (names, inits) = parse_local_decl_slice(init_slice);
            for init in inits {
                self.visit_element(init, false, None);
            }
            self.push_shadow_tokens(&names)
        } else {
            for el in init_slice {
                self.visit_element(el, false, None);
            }
            self.shadow_stack.len()
        };
        for el in &children[first_semi + 1..] {
            self.visit_element(el, false, None);
        }
        self.pop_shadow(mark);
    }

    fn visit_foreach_statement(&mut self, node: &SyntaxNode) {
        let children = node.children();
        let Some(in_idx) = children
            .iter()
            .position(|el| matches!(el, SyntaxElement::Token(t) if t.is_keyword("in")))
        else {
            return;
        };
        let Some(close_idx) = children[in_idx + 1..]
            .iter()
            .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::CloseParen))
            .map(|rel| in_idx + 1 + rel)
        else {
            return;
        };
        // Visit collection expression BEFORE pushing loop variables.
        for el in &children[in_idx + 1..close_idx] {
            self.visit_element(el, false, None);
        }
        let loop_vars = extract_foreach_var_tokens(node);
        let mark = self.push_shadow_tokens(&loop_vars);
        for el in &children[close_idx + 1..] {
            self.visit_element(el, false, None);
        }
        self.pop_shadow(mark);
    }

    fn visit_fixed_statement(&mut self, node: &SyntaxNode) {
        let children = node.children();
        let Some(open_idx) = children
            .iter()
            .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen))
        else {
            return;
        };
        let Some(close_idx) = children[open_idx + 1..]
            .iter()
            .position(|el| matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::CloseParen))
            .map(|rel| open_idx + 1 + rel)
        else {
            return;
        };
        let (names, inits) = parse_local_decl_slice(&children[open_idx + 1..close_idx]);
        for init in inits {
            self.visit_element(init, false, None);
        }
        let mark = self.push_shadow_tokens(&names);
        for el in &children[close_idx + 1..] {
            self.visit_element(el, false, None);
        }
        self.pop_shadow(mark);
    }

    fn visit_member_access(&mut self, node: &SyntaxNode, in_nameof: bool) {
        let children = node.children();
        if children.len() < 3 {
            return;
        }
        let receiver = &children[0];
        let member_el = &children[children.len() - 1];

        // Always visit receiver (e.g. `count.ToString()` visits `count`).
        self.visit_element(receiver, in_nameof, None);

        let member_tok = match member_el {
            SyntaxElement::Token(tok) if is_ident_like(tok) => Some(tok),
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::GenericName => n
                .children()
                .first()
                .and_then(SyntaxElement::as_token)
                .filter(|t| is_ident_like(t)),
            _ => None,
        };

        let Some(tok) = member_tok else {
            return;
        };
        if tok.text != self.target_name {
            return;
        }

        if let RenameKind::PrivateMember { is_static } = self.kind {
            let receiver_is_this =
                matches!(receiver, SyntaxElement::Token(t) if t.is_keyword("this"));
            let receiver_is_base =
                matches!(receiver, SyntaxElement::Token(t) if t.is_keyword("base"));
            let receiver_is_enclosing_type = matches!(
                receiver,
                SyntaxElement::Token(t)
                    if is_ident_like(t)
                        && Some(t.text.as_str()) == self.enclosing_type_name
                        && !self.is_shadowed(t.text.as_str())
            );

            if receiver_is_this {
                self.record_match(tok.range);
            } else if self.collision_mode && receiver_is_base {
                // Introducing a member with the same name as a referenced `base.X` is a collision.
                self.record_match(tok.range);
            } else if (is_static || in_nameof) && receiver_is_enclosing_type {
                self.record_match(tok.range);
            }
        }
    }

    fn visit_argument(&mut self, node: &SyntaxNode, in_nameof: bool) {
        let children = node.children();
        let mut idx = 0usize;
        // Skip named argument label: `name: expr`
        if let Some(SyntaxElement::Token(label)) = children.get(idx)
            && let Some(SyntaxElement::Token(colon)) = children.get(idx + 1)
            && is_ident_like(label)
            && colon.kind == SyntaxKind::Colon
        {
            idx += 2;
        }
        // Skip argument modifiers (`ref`, `out`, `in`, `readonly`).
        let mut is_out = false;
        if let Some(SyntaxElement::Token(mod_tok)) = children.get(idx)
            && (mod_tok.is_keyword("ref") || mod_tok.is_keyword("out") || mod_tok.is_keyword("in"))
        {
            is_out = mod_tok.is_keyword("out");
            idx += 1;
            if let Some(SyntaxElement::Token(ro)) = children.get(idx)
                && ro.is_keyword("readonly")
            {
                idx += 1;
            }
        }
        let remaining = &children[idx..];
        // Inline out variable declaration (`out int x` / `out var x`): declaration, not a ref.
        if is_out
            && remaining.len() == 2
            && matches!(&remaining[1], SyntaxElement::Token(t) if is_ident_like(t))
        {
            return;
        }
        for el in remaining {
            self.visit_element(el, in_nameof, None);
        }
    }

    fn visit_object_creation(&mut self, node: &SyntaxNode, in_nameof: bool) {
        let children = node.children();
        let created_type_name = children.get(1).and_then(|el| match el {
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::ArgumentList => None,
            other => simple_type_name(other),
        });
        for child in node.child_nodes() {
            match child.kind() {
                SyntaxKind::ArgumentList => self.visit_node(child, in_nameof, None),
                SyntaxKind::InitializerExpression => {
                    self.visit_node(
                        child,
                        in_nameof,
                        Some(InitializerParent::ObjectCreation(created_type_name)),
                    );
                }
                _ => {}
            }
        }
    }

    fn visit_initializer_expression(
        &mut self,
        node: &SyntaxNode,
        in_nameof: bool,
        init_parent: Option<InitializerParent<'_>>,
    ) {
        for child in node.children() {
            match child {
                SyntaxElement::Node(assign)
                    if assign.kind() == SyntaxKind::AssignmentExpression
                        && assign.children().len() == 3
                        && matches!(&assign.children()[1], SyntaxElement::Token(op) if op.text == "=")
                        && matches!(&assign.children()[0], SyntaxElement::Token(lhs) if is_ident_like(lhs)) =>
                {
                    let SyntaxElement::Token(lhs) = &assign.children()[0] else {
                        unreachable!();
                    };
                    // Creating an instance of the enclosing type with `{ privateProp = ... }` is ambiguous.
                    if !self.collision_mode
                        && lhs.text == self.target_name
                        && matches!(self.kind, RenameKind::PrivateMember { .. })
                        && let Some(InitializerParent::ObjectCreation(created_ty)) = init_parent
                        && (created_ty.is_none() || created_ty == self.enclosing_type_name)
                    {
                        self.ambiguous = true;
                        return;
                    }
                    // Visit RHS (passing nested object-initializer context if RHS is `{ ... }`).
                    self.visit_element(
                        &assign.children()[2],
                        in_nameof,
                        Some(InitializerParent::NestedObject),
                    );
                }
                SyntaxElement::Token(tok)
                    if !self.collision_mode
                        && matches!(init_parent, Some(InitializerParent::AnonymousObject))
                        && is_ident_like(tok)
                        && tok.text == self.target_name
                        && !self.is_shadowed(self.target_name) =>
                {
                    // `new { count }` projects the identifier name as the anonymous property name.
                    self.ambiguous = true;
                    return;
                }
                _ => {
                    self.visit_element(child, in_nameof, None);
                }
            }
        }
    }

    fn visit_tuple_expression(&mut self, node: &SyntaxNode, in_nameof: bool) {
        let children = node.children();
        // `var (a, b)` is a pure declaration; no references inside.
        if let Some(SyntaxElement::Token(first)) = children.first()
            && first.is_keyword("var")
        {
            return;
        }
        let mut i = 0usize;
        while i < children.len() {
            match &children[i] {
                SyntaxElement::Token(t)
                    if matches!(
                        t.kind,
                        SyntaxKind::OpenParen | SyntaxKind::CloseParen | SyntaxKind::Comma
                    ) =>
                {
                    i += 1;
                }
                // Named tuple element `name: expr` -> skip label, visit expr.
                SyntaxElement::Token(label)
                    if is_ident_like(label)
                        && matches!(
                            children.get(i + 1),
                            Some(SyntaxElement::Token(c)) if c.kind == SyntaxKind::Colon
                        ) =>
                {
                    i += 2;
                    if let Some(val) = children.get(i) {
                        self.visit_element(val, in_nameof, None);
                        i += 1;
                    }
                }
                // Typed deconstruction element `(int a, var b)` -> skip declaration.
                _ if matches!(
                    children.get(i + 1),
                    Some(SyntaxElement::Token(name)) if is_ident_like(name)
                ) && matches!(
                    children.get(i + 2),
                    Some(SyntaxElement::Token(sep))
                        if matches!(sep.kind, SyntaxKind::Comma | SyntaxKind::CloseParen)
                ) =>
                {
                    i += 2;
                }
                el => {
                    self.visit_element(el, in_nameof, None);
                    i += 1;
                }
            }
        }
    }

    fn visit_query_expression(&mut self, query: &SyntaxNode) {
        let outer_mark = self.shadow_stack.len();
        for clause in query.children_by_kind(SyntaxKind::QueryClause) {
            let children = clause.children();
            let Some(SyntaxElement::Token(first)) = children.first() else {
                continue;
            };
            match first.text.as_str() {
                "from" => {
                    if let Some(in_idx) = children
                        .iter()
                        .position(|el| matches!(el, SyntaxElement::Token(t) if t.is_keyword("in")))
                    {
                        for el in &children[in_idx + 1..] {
                            self.visit_element(el, false, None);
                        }
                        if in_idx >= 2
                            && let SyntaxElement::Token(var_tok) = &children[in_idx - 1]
                            && is_ident_like(var_tok)
                        {
                            self.push_shadow_tokens(&[var_tok]);
                        }
                    }
                }
                "let" => {
                    if let Some(eq_idx) = children.iter().position(|el| {
                        matches!(el, SyntaxElement::Token(t) if t.kind == SyntaxKind::Operator && t.text == "=")
                    }) {
                        for el in &children[eq_idx + 1..] {
                            self.visit_element(el, false, None);
                        }
                    }
                    if let Some(SyntaxElement::Token(var_tok)) = children.get(1)
                        && is_ident_like(var_tok)
                    {
                        self.push_shadow_tokens(&[var_tok]);
                    }
                }
                "join" => {
                    let in_idx = children
                        .iter()
                        .position(|el| matches!(el, SyntaxElement::Token(t) if t.is_keyword("in")));
                    let on_idx = children
                        .iter()
                        .position(|el| matches!(el, SyntaxElement::Token(t) if t.is_keyword("on")));
                    let eq_idx = children
                        .iter()
                        .position(|el| matches!(el, SyntaxElement::Token(t) if t.is_keyword("equals")));
                    let into_idx = children
                        .iter()
                        .position(|el| matches!(el, SyntaxElement::Token(t) if t.is_keyword("into")));

                    let join_var = in_idx.and_then(|ii| {
                        if ii >= 2 {
                            children[ii - 1].as_token().filter(|t| is_ident_like(t))
                        } else {
                            None
                        }
                    });
                    if let (Some(ii), Some(oi)) = (in_idx, on_idx) {
                        for el in &children[ii + 1..oi] {
                            self.visit_element(el, false, None);
                        }
                    }
                    if let (Some(oi), Some(ei)) = (on_idx, eq_idx) {
                        for el in &children[oi + 1..ei] {
                            self.visit_element(el, false, None);
                        }
                    }
                    let join_mark = self.shadow_stack.len();
                    if let Some(jv) = join_var {
                        self.push_shadow_tokens(&[jv]);
                    }
                    if let Some(ei) = eq_idx {
                        let rhs_end = into_idx.unwrap_or(children.len());
                        for el in &children[ei + 1..rhs_end] {
                            self.visit_element(el, false, None);
                        }
                    }
                    if let Some(intoi) = into_idx {
                        self.pop_shadow(join_mark);
                        if let Some(SyntaxElement::Token(g_tok)) = children.get(intoi + 1)
                            && is_ident_like(g_tok)
                        {
                            self.push_shadow_tokens(&[g_tok]);
                        }
                    }
                }
                "into" => {
                    self.pop_shadow(outer_mark);
                    if let Some(SyntaxElement::Token(g_tok)) = children.get(1)
                        && is_ident_like(g_tok)
                    {
                        self.push_shadow_tokens(&[g_tok]);
                    }
                }
                _ => {
                    // `where`, `orderby`, `select`, `group ... by ...`
                    for el in children.iter().skip(1) {
                        if let SyntaxElement::Token(t) = el
                            && (t.is_keyword("by")
                                || t.is_keyword("ascending")
                                || t.is_keyword("descending"))
                        {
                            continue;
                        }
                        self.visit_element(el, false, None);
                    }
                }
            }
        }
        self.pop_shadow(outer_mark);
    }

    fn check_pattern_ambiguity(&mut self, elements: &[SyntaxElement]) {
        if self.collision_mode || self.ambiguous {
            return;
        }
        let declared_ranges: HashSet<TextRange> = extract_pattern_declared_tokens(elements)
            .into_iter()
            .map(|t| t.range)
            .collect();

        for (idx, el) in elements.iter().enumerate() {
            match el {
                SyntaxElement::Token(tok) if is_ident_like(tok) && tok.text == self.target_name => {
                    if declared_ranges.contains(&tok.range) {
                        continue;
                    }
                    let is_prop_pattern_member = matches!(
                        elements.get(idx + 1),
                        Some(SyntaxElement::Token(next)) if next.kind == SyntaxKind::Colon
                    );
                    if is_prop_pattern_member {
                        if matches!(self.kind, RenameKind::PrivateMember { .. }) {
                            self.ambiguous = true;
                            return;
                        }
                    } else if !self.is_shadowed(self.target_name) {
                        // Constant pattern or ambiguous identifier in pattern (e.g. `is MyConst`).
                        self.ambiguous = true;
                        return;
                    }
                }
                SyntaxElement::Node(n)
                    if !matches!(
                        n.kind(),
                        SyntaxKind::NullableType
                            | SyntaxKind::ArrayType
                            | SyntaxKind::GenericName
                            | SyntaxKind::QualifiedName
                            | SyntaxKind::TupleType
                    ) && n.tokens().any(|t| {
                        is_ident_like(t)
                            && t.text == self.target_name
                            && !declared_ranges.contains(&t.range)
                    }) =>
                {
                    self.ambiguous = true;
                    return;
                }
                _ => {}
            }
        }
    }
}

#[derive(Clone, Copy)]
enum InitializerParent<'a> {
    ObjectCreation(Option<&'a str>),
    AnonymousObject,
    WithExpression,
    NestedObject,
}

fn simple_type_name(el: &SyntaxElement) -> Option<&str> {
    match el {
        SyntaxElement::Token(tok) if is_ident_like(tok) => Some(tok.text.as_str()),
        SyntaxElement::Node(node) => match node.kind() {
            SyntaxKind::NullableType | SyntaxKind::GenericName => {
                node.children().first().and_then(simple_type_name)
            }
            SyntaxKind::QualifiedName => node.children().last().and_then(simple_type_name),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::Path;

    use csfmt_config::{FormatOptions, MemoryConfigFs, resolve_options};

    use crate::{
        LintConfig, LintDiagnostic, LintSeverity, lint_and_fix_with_options, lint_naming,
        lint_str_with_options,
    };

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
        let diags = lint_naming(src, &opts, None);
        assert_eq!(diags.len(), 3, "diagnostics: {diags:?}");

        assert_eq!(diags[0].rule_id, "IDE1006");
        assert_eq!(diags[0].severity, LintSeverity::Error);
        assert_eq!((diags[0].line, diags[0].column), (2, 18));
        assert_eq!(&src[diags[0].range.start..diags[0].range.end], "Policy");
        assert_eq!(
            diags[0].message,
            "Naming rule violation: Missing prefix: 'I'"
        );
        assert!(diags[0].fix.is_none());

        assert_eq!((diags[1].line, diags[1].column), (3, 11));
        assert_eq!(
            diags[1].message,
            "Naming rule violation: These words must begin with upper case characters: nternalService"
        );

        assert_eq!((diags[2].line, diags[2].column), (5, 15));
        assert_eq!(
            diags[2].message,
            "Naming rule violation: Missing prefix: 'I'"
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
        let diags = lint_naming(src, &opts, None);
        assert_eq!(diags.len(), 4, "diagnostics: {diags:?}");

        assert_eq!(&src[diags[0].range.start..diags[0].range.end], "BadArray");
        assert_eq!((diags[0].line, diags[0].column), (4, 19));
        assert_eq!(
            diags[0].message,
            "Naming rule violation: Missing prefix: '_'"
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
            "Naming rule violation: Missing prefix: '_'"
        );

        assert_eq!(&src[diags[3].range.start..diags[3].range.end], "BadThird");
        assert_eq!((diags[3].line, diags[3].column), (6, 45));
        assert_eq!(
            diags[3].message,
            "Naming rule violation: Missing prefix: '_'"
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
        let diags = lint_naming(src, &opts, None);
        assert_eq!(diags.len(), 5, "diagnostics: {diags:?}");

        assert_eq!(
            diags[0].message,
            "Naming rule violation: Prefix '_' is not expected"
        );
        assert_eq!((diags[0].line, diags[0].column), (3, 24));

        assert_eq!(
            diags[1].message,
            "Naming rule violation: These words must begin with upper case characters: badInternalStatic"
        );
        assert_eq!((diags[1].line, diags[1].column), (4, 28));

        assert_eq!(
            diags[2].message,
            "Naming rule violation: These words must begin with upper case characters: badPrivateProtected"
        );
        assert_eq!((diags[2].line, diags[2].column), (5, 34));

        assert_eq!(
            diags[3].message,
            "Naming rule violation: These words must begin with upper case characters: badReversedMods"
        );
        assert_eq!((diags[3].line, diags[3].column), (6, 34));

        assert_eq!(
            diags[4].message,
            "Naming rule violation: Missing prefix: '_'"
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
        let diags = lint_naming(src, &opts, None);
        assert_eq!(diags.len(), 2, "diagnostics: {diags:?}");

        assert_eq!(diags[0].severity, LintSeverity::Info);
        assert_eq!((diags[0].line, diags[0].column), (3, 28));
        assert_eq!(
            diags[0].message,
            "Naming rule violation: Missing suffix: 'Async'"
        );

        assert_eq!(diags[1].severity, LintSeverity::Info);
        assert_eq!((diags[1].line, diags[1].column), (7, 20));
        assert_eq!(
            diags[1].message,
            "Naming rule violation: Missing suffix: 'Async'"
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
        let diags = lint_naming(src, &upper_opts, None);
        assert_eq!(diags.len(), 2, "diagnostics: {diags:?}");

        assert_eq!(diags[0].severity, LintSeverity::Error);
        assert_eq!(
            diags[0].message,
            "Naming rule violation: These words cannot contain lower case characters: maxRetries"
        );

        assert_eq!(diags[1].severity, LintSeverity::Warning);
        assert_eq!(
            diags[1].message,
            "Naming rule violation: Missing prefix: 's_'"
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
        let diags2 = lint_naming(src2, &pascal_opts, None);
        assert_eq!(diags2.len(), 1);
        assert_eq!(
            diags2[0].message,
            "Naming rule violation: These words must begin with upper case characters: bad_const"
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
dotnet_naming_symbols.params.applicable_accessibilities = *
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
        let diags = lint_naming(src, &opts, None);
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
        assert_eq!(
            diags[1].message,
            "Naming rule violation: These words must begin with upper case characters: badProp"
        );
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
        let diags = lint_naming(src, &opts, None);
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
    internal event Action GoodEvent, badSecondEvent;
}
"#;
        let diags = lint_naming(src, &opts, None);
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

# General rule with silent: hidden, never reported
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
        assert!(lint_naming(src, &opts, None).is_empty());

        // `dotnet_diagnostic.IDE1006.severity` replaces the severity of the rules but `none`.
        let mut opts = opts;
        opts.apply_property("dotnet_diagnostic.IDE1006.severity", "suggestion");
        let diags = lint_naming(src, &opts, None);
        assert_eq!(diags.len(), 1, "diagnostics: {diags:?}");
        assert_eq!(diags[0].severity, LintSeverity::Info);
        assert_eq!(
            &src[diags[0].range.start..diags[0].range.end],
            "bad_instance"
        );

        // Global IDE1006 disablement via dotnet_diagnostic.IDE1006.severity = none
        let mut disabled_opts = opts;
        disabled_opts.apply_property("dotnet_diagnostic.IDE1006.severity", "none");
        assert!(lint_naming(src, &disabled_opts, None).is_empty());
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
        let diags = lint_naming(src, &opts, None);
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
        assert!(lint_naming(auto_gen, &opts, None).is_empty());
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
        // Without naming rules Roslyn's default ones apply, as suggestions (dotnet format,
        // SDK 10.0.401, `--severity info`).
        let found: Vec<(String, LintSeverity)> = lint_naming("interface Foo { } class bad { int f; void m() { } }", &default_opts, None)
            .into_iter()
            .map(|d| (d.message, d.severity))
            .collect();
        assert_eq!(
            found,
            [
                ("Naming rule violation: Missing prefix: 'I'".to_string(), LintSeverity::Info),
                ("Naming rule violation: These words must begin with upper case characters: bad".to_string(), LintSeverity::Info),
                ("Naming rule violation: These words must begin with upper case characters: m".to_string(), LintSeverity::Info),
            ]
        );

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
            let _ = lint_naming(input, &opts, None);
        }
    }

    // =========================================================================
    // 13. IDE1006 Auto-Rename: Private fields (count -> _count)
    // =========================================================================

    fn standard_rename_options() -> FormatOptions {
        options_from_editorconfig(
            r#"
root = true
[*.cs]
dotnet_naming_rule.private_fields.severity = warning
dotnet_naming_rule.private_fields.symbols = priv_fields
dotnet_naming_rule.private_fields.style = underscore_camel
dotnet_naming_symbols.priv_fields.applicable_kinds = field
dotnet_naming_symbols.priv_fields.applicable_accessibilities = private
dotnet_naming_style.underscore_camel.required_prefix = _
dotnet_naming_style.underscore_camel.capitalization = camel_case

dotnet_naming_rule.private_methods_and_props.severity = warning
dotnet_naming_rule.private_methods_and_props.symbols = priv_mp
dotnet_naming_rule.private_methods_and_props.style = pascal
dotnet_naming_symbols.priv_mp.applicable_kinds = method, property, local_function
dotnet_naming_symbols.priv_mp.applicable_accessibilities = private, local
dotnet_naming_style.pascal.capitalization = pascal_case

dotnet_naming_rule.parameters_camel.severity = warning
dotnet_naming_rule.parameters_camel.symbols = params
dotnet_naming_rule.parameters_camel.style = camel
dotnet_naming_symbols.params.applicable_kinds = parameter
dotnet_naming_symbols.params.applicable_accessibilities = *
dotnet_naming_style.camel.capitalization = camel_case
"#,
        )
    }

    #[test]
    fn autofix_private_field_renames_decl_reads_writes_this_nameof_interpolation_and_leaves_others_intact()
    {
        let opts = standard_rename_options();
        let src = r#"public class Counter {
    private int count;

    public void Update(Counter other) {
        count++;
        count = count + 1;
        this.count += 2;
        var a = other.count;
        var b = this.other.count;
        var s = "count"; // count in comment
        var n1 = nameof(count);
        var n2 = nameof(this.count);
        var n3 = nameof(other.count);
        var interp = $"count = {count}, other = {other.count}";
        Foo(count: count);
        var dto = new Dto { count = count };
    }
}
"#;
        let res = lint_and_fix_with_options(src, &LintConfig::default(), &opts, true);
        assert_eq!(res.applied_fixes, 1, "diagnostics: {:?}", res.diagnostics);
        assert_eq!(res.diagnostics.len(), 1);
        assert_eq!(res.diagnostics[0].rule_id, "IDE1006");
        assert!(res.diagnostics[0].fix.is_some());

        let fixed = res.fixed_source.expect("expected fixed source");
        let expected = r#"public class Counter {
    private int _count;

    public void Update(Counter other) {
        _count++;
        _count = _count + 1;
        this._count += 2;
        var a = other.count;
        var b = this.other.count;
        var s = "count"; // count in comment
        var n1 = nameof(_count);
        var n2 = nameof(this._count);
        var n3 = nameof(other.count);
        var interp = $"count = {_count}, other = {other.count}";
        Foo(count: _count);
        var dto = new Dto { count = _count };
    }
}
"#;
        assert_eq!(fixed, expected);

        // Idempotency: zero IDE1006 diagnostics and zero fixes on re-run.
        let rerun = lint_and_fix_with_options(&fixed, &LintConfig::default(), &opts, true);
        assert!(
            rerun.diagnostics.is_empty(),
            "unexpected leftover diagnostics: {:?}",
            rerun.diagnostics
        );
        assert_eq!(rerun.applied_fixes, 0);
        assert!(rerun.fixed_source.is_none());
    }

    // =========================================================================
    // 14. IDE1006 Auto-Rename: Shadowing (parameter, inner block local, foreach)
    // =========================================================================

    #[test]
    fn autofix_private_field_respects_parameter_local_and_loop_shadowing() {
        let opts = standard_rename_options();
        let src = r#"public class Person {
    private string name;

    public Person(string name) {
        this.name = name;
        var n = nameof(name);
        var f = nameof(this.name);
    }

    public string Format(string[] items) {
        var before = name;
        {
            string name = "shadow";
            Console.WriteLine(name);
            Console.WriteLine(this.name);
        }
        foreach (var name in items) {
            Console.WriteLine($"{name} vs {this.name}");
        }
        return name;
    }
}
"#;
        let res = lint_and_fix_with_options(src, &LintConfig::default(), &opts, true);
        assert_eq!(res.applied_fixes, 1);
        let fixed = res.fixed_source.expect("expected fixed source");
        let expected = r#"public class Person {
    private string _name;

    public Person(string name) {
        this._name = name;
        var n = nameof(name);
        var f = nameof(this._name);
    }

    public string Format(string[] items) {
        var before = _name;
        {
            string name = "shadow";
            Console.WriteLine(name);
            Console.WriteLine(this._name);
        }
        foreach (var name in items) {
            Console.WriteLine($"{name} vs {this._name}");
        }
        return _name;
    }
}
"#;
        assert_eq!(fixed, expected);

        let rerun = lint_and_fix_with_options(&fixed, &LintConfig::default(), &opts, true);
        assert!(rerun.diagnostics.is_empty(), "leftover: {:?}", rerun.diagnostics);
        assert_eq!(rerun.applied_fixes, 0);
    }

    // =========================================================================
    // 15. IDE1006 Auto-Rename: Private methods, private properties, local functions
    // =========================================================================

    #[test]
    fn autofix_private_method_property_and_local_function() {
        let opts = standard_rename_options();
        let src = r#"public class Worker {
    private int myProp { get; set; }

    private int helper(int x) => x + myProp;

    private T parse<T>(string raw) => default;

    public int Run(Worker other) {
        var a = helper(1);
        var b = this.helper(2);
        var c = other.helper(3);
        var p = parse<int>("4");
        var q = this.parse<string>("5");
        Func<int, int> del = helper;
        this.myProp = a + b + c + p + q.Length + del(6);

        var r = localStep(this.myProp);
        int localStep(int n) {
            if (n <= 0) return 0;
            return localStep(n - 1);
        }
        return r;
    }
}
"#;
        let res = lint_and_fix_with_options(src, &LintConfig::default(), &opts, true);
        assert_eq!(res.applied_fixes, 4, "diagnostics: {:?}", res.diagnostics);
        let fixed = res.fixed_source.expect("expected fixed source");
        let expected = r#"public class Worker {
    private int MyProp { get; set; }

    private int Helper(int x) => x + MyProp;

    private T Parse<T>(string raw) => default;

    public int Run(Worker other) {
        var a = Helper(1);
        var b = this.Helper(2);
        var c = other.helper(3);
        var p = Parse<int>("4");
        var q = this.Parse<string>("5");
        Func<int, int> del = Helper;
        this.MyProp = a + b + c + p + q.Length + del(6);

        var r = LocalStep(this.MyProp);
        int LocalStep(int n) {
            if (n <= 0) return 0;
            return LocalStep(n - 1);
        }
        return r;
    }
}
"#;
        assert_eq!(fixed, expected);

        let rerun = lint_and_fix_with_options(&fixed, &LintConfig::default(), &opts, true);
        assert!(rerun.diagnostics.is_empty(), "leftover: {:?}", rerun.diagnostics);
        assert_eq!(rerun.applied_fixes, 0);
    }

    // =========================================================================
    // 16. IDE1006 Auto-Rename: Parameters (eligible private/local vs excluded external)
    // =========================================================================

    #[test]
    fn autofix_parameters_only_in_private_non_virtual_and_local_scopes() {
        let opts = standard_rename_options();
        let src = r#"public interface IRunner {
    void Run(int BadIfaceParam);
}

public class Base(int BadPrimaryParam) {
    public virtual void VirtualMethod(int BadVirtualParam) {
        Console.WriteLine(BadVirtualParam);
    }
}

public class Service : Base {
    public Service(int BadPublicCtorParam) : base(BadPublicCtorParam) {}

    private Service(string BadPrivateCtorParam) : this(BadPrivateCtorParam.Length) {
        Console.WriteLine(BadPrivateCtorParam);
    }

    public override void VirtualMethod(int BadOverrideParam) {
        Console.WriteLine(BadOverrideParam);
    }

    public void PublicMethod(int BadPublicParam) {
        Console.WriteLine(BadPublicParam);
    }

    internal void InternalMethod(int BadInternalParam) {
        Console.WriteLine(BadInternalParam);
    }

    private void PrivateMethod(int BadParam) {
        var doubled = BadParam * 2;
        int LocalAdd(int BadLocalParam) => BadLocalParam + BadParam;
        Func<int, int> fn = (int BadLambdaParam) => BadLambdaParam + doubled;
        Console.WriteLine(LocalAdd(fn(BadParam)));
    }

    void ImplicitPrivate(int BadImplicitParam) {
        Console.WriteLine(BadImplicitParam);
    }
}
"#;
        let res = lint_and_fix_with_options(src, &LintConfig::default(), &opts, true);
        // Eligible: BadPrivateCtorParam, BadParam, BadLocalParam, BadLambdaParam, BadImplicitParam (5)
        // Excluded: BadIfaceParam, BadPrimaryParam, BadVirtualParam, BadPublicCtorParam,
        //           BadOverrideParam, BadPublicParam, BadInternalParam (7)
        assert_eq!(res.applied_fixes, 5, "diagnostics: {:?}", res.diagnostics);

        let fixed = res.fixed_source.expect("expected fixed source");
        // Eligible parameters were renamed across declaration + body/initializer:
        assert!(
            fixed.contains(
                "private Service(string badPrivateCtorParam) : this(badPrivateCtorParam.Length)"
            ),
            "fixed:\n{fixed}"
        );
        assert!(
            fixed.contains("Console.WriteLine(badPrivateCtorParam);"),
            "fixed:\n{fixed}"
        );
        assert!(
            fixed.contains("private void PrivateMethod(int badParam)"),
            "fixed:\n{fixed}"
        );
        assert!(
            fixed.contains("int LocalAdd(int badLocalParam) => badLocalParam + badParam;"),
            "fixed:\n{fixed}"
        );
        assert!(
            fixed.contains("Func<int, int> fn = (int badLambdaParam) => badLambdaParam + doubled;"),
            "fixed:\n{fixed}"
        );
        assert!(
            fixed.contains("void ImplicitPrivate(int badImplicitParam)"),
            "fixed:\n{fixed}"
        );

        // External-facing parameters MUST remain untouched:
        assert!(fixed.contains("void Run(int BadIfaceParam);"));
        assert!(fixed.contains("public class Base(int BadPrimaryParam)"));
        assert!(fixed.contains("public virtual void VirtualMethod(int BadVirtualParam)"));
        assert!(fixed.contains("public Service(int BadPublicCtorParam)"));
        assert!(fixed.contains("public override void VirtualMethod(int BadOverrideParam)"));
        assert!(fixed.contains("public void PublicMethod(int BadPublicParam)"));
        assert!(fixed.contains("internal void InternalMethod(int BadInternalParam)"));

        // Re-running must apply 0 fixes (only the 7 non-eligible external diagnostics remain).
        let rerun = lint_and_fix_with_options(&fixed, &LintConfig::default(), &opts, true);
        assert_eq!(rerun.applied_fixes, 0);
        assert!(rerun.fixed_source.is_none());
        assert_eq!(rerun.diagnostics.len(), 7);
    }

    #[test]
    fn autofix_skips_private_method_parameter_when_called_with_named_argument() {
        let opts = standard_rename_options();
        let src = r#"public class Caller {
    private void Compute(int BadParam) {
        Console.WriteLine(BadParam);
    }

    public void Run() {
        Compute(BadParam: 42);
    }
}
"#;
        let res = lint_and_fix_with_options(src, &LintConfig::default(), &opts, true);
        assert_eq!(res.diagnostics.len(), 1);
        assert_eq!(res.applied_fixes, 0);
        assert!(res.fixed_source.is_none());
    }

    // =========================================================================
    // 17. IDE1006 Auto-Rename: Partial types must NEVER auto-rename members
    // =========================================================================

    #[test]
    fn autofix_skips_private_members_and_method_params_in_partial_types() {
        let opts = standard_rename_options();
        let src = r#"public partial class PartialWidget {
    private int count;
    private int myProp { get; set; }
    private void helper(int BadParam) {
        count += BadParam + myProp;
    }
}

public partial struct PartialPoint {
    private int x;
}

public partial record PartialRecord {
    private int id;
}
"#;
        let res = lint_and_fix_with_options(src, &LintConfig::default(), &opts, true);
        assert_eq!(res.diagnostics.len(), 6, "diagnostics: {:?}", res.diagnostics);
        assert_eq!(res.applied_fixes, 0);
        assert!(res.fixed_source.is_none());
        assert!(res.diagnostics.iter().all(|d| d.fix.is_none()));
    }

    // =========================================================================
    // 18. IDE1006 Auto-Rename: Collisions, reserved keywords, overloads, syntax errors
    // =========================================================================

    #[test]
    fn autofix_skips_collisions_pending_conflicts_reserved_keywords_and_base_shadowing() {
        let opts = options_from_editorconfig(
            r#"
root = true
[*.cs]
dotnet_naming_rule.private_fields.severity = warning
dotnet_naming_rule.private_fields.symbols = priv_fields
dotnet_naming_rule.private_fields.style = underscore_camel
dotnet_naming_symbols.priv_fields.applicable_kinds = field
dotnet_naming_symbols.priv_fields.applicable_accessibilities = private
dotnet_naming_style.underscore_camel.required_prefix = _
dotnet_naming_style.underscore_camel.capitalization = camel_case

dotnet_naming_rule.params_camel.severity = warning
dotnet_naming_rule.params_camel.symbols = params
dotnet_naming_rule.params_camel.style = camel
dotnet_naming_symbols.params.applicable_kinds = parameter
dotnet_naming_symbols.params.applicable_accessibilities = *
dotnet_naming_style.camel.capitalization = camel_case
"#,
        );

        // 1. Direct collision: `_x` already exists in the same class.
        let src_direct = r#"class DirectCollision {
    private int _x;
    private int x;
    public int Sum() => _x + x;
}
"#;
        let res1 = lint_and_fix_with_options(src_direct, &LintConfig::default(), &opts, true);
        assert_eq!(res1.diagnostics.len(), 1);
        assert_eq!(res1.applied_fixes, 0);
        assert!(res1.fixed_source.is_none());

        // 2. Pending rename collision: `Foo` and `foo` both want `_foo` -> only first renames.
        let src_pending = r#"class PendingCollision {
    private int Foo;
    private int foo;
    public int Sum() => Foo + foo;
}
"#;
        let res2 = lint_and_fix_with_options(src_pending, &LintConfig::default(), &opts, true);
        assert_eq!(res2.diagnostics.len(), 2);
        assert_eq!(res2.applied_fixes, 1);
        let fixed2 = res2.fixed_source.unwrap();
        assert!(fixed2.contains("private int _foo;"), "fixed2:\n{fixed2}");
        assert!(fixed2.contains("private int foo;"), "fixed2:\n{fixed2}");
        assert!(fixed2.contains("public int Sum() => _foo + foo;"), "fixed2:\n{fixed2}");

        // 3. Reserved keyword target: `_class` -> `class` (reserved keyword -> must skip).
        let src_keyword = r#"class KeywordTarget {
    private void Run(int _class) {
        Console.WriteLine(_class);
    }
}
"#;
        let res3 = lint_and_fix_with_options(src_keyword, &LintConfig::default(), &opts, true);
        assert_eq!(res3.diagnostics.len(), 1);
        assert_eq!(res3.applied_fixes, 0);
        assert!(res3.fixed_source.is_none());

        // 4. Inherited / free identifier shadowing: `_count` is referenced unqualified from base.
        let src_base = r#"class Derived : Base {
    private int count;
    public int Total() => count + _count;
}
"#;
        let res4 = lint_and_fix_with_options(src_base, &LintConfig::default(), &opts, true);
        assert_eq!(res4.diagnostics.len(), 1);
        assert_eq!(res4.applied_fixes, 0);
        assert!(res4.fixed_source.is_none());

        // 5. Parameter rename would shadow an unqualified field reference in method body.
        let src_param_shadow = r#"class ParamShadow {
    public readonly int value;
    private int Add(int Value) => value + Value;
}
"#;
        let res5 = lint_and_fix_with_options(src_param_shadow, &LintConfig::default(), &opts, true);
        assert_eq!(res5.diagnostics.len(), 1);
        assert_eq!(res5.diagnostics[0].rule_id, "IDE1006");
        assert_eq!(res5.applied_fixes, 0);
        assert!(res5.fixed_source.is_none());
    }

    #[test]
    fn autofix_handles_multi_declarator_fields_out_args_and_static_type_qualification() {
        let opts = standard_rename_options();
        let src = r#"public class Calc {
    private int a = 1, b = a + 2;
    private static int total = 0;

    public bool TryCompute(string s) {
        if (!int.TryParse(s, out a)) {
            if (int.TryParse(s, out int b)) {
                return b > this.b;
            }
            return false;
        }
        Calc.total += a + b;
        return nameof(Calc.total).Length > 0;
    }
}
"#;
        let res = lint_and_fix_with_options(src, &LintConfig::default(), &opts, true);
        assert_eq!(res.applied_fixes, 3, "diagnostics: {:?}", res.diagnostics);
        let fixed = res.fixed_source.expect("expected fixed source");
        let expected = r#"public class Calc {
    private int _a = 1, _b = _a + 2;
    private static int _total = 0;

    public bool TryCompute(string s) {
        if (!int.TryParse(s, out _a)) {
            if (int.TryParse(s, out int b)) {
                return b > this._b;
            }
            return false;
        }
        Calc._total += _a + _b;
        return nameof(Calc._total).Length > 0;
    }
}
"#;
        assert_eq!(fixed, expected);

        let rerun = lint_and_fix_with_options(&fixed, &LintConfig::default(), &opts, true);
        assert!(rerun.diagnostics.is_empty(), "leftover: {:?}", rerun.diagnostics);
        assert_eq!(rerun.applied_fixes, 0);
    }

    #[test]
    fn autofix_skips_overloaded_methods_anonymous_projection_and_syntax_errors() {
        let opts = standard_rename_options();

        // Overloaded private methods with the same name -> skip both safely.
        let overloaded = r#"class Overloaded {
    private void helper() {}
    private void helper(int x) {}
    public void Run() {
        helper();
        helper(1);
    }
}
"#;
        let res1 = lint_and_fix_with_options(overloaded, &LintConfig::default(), &opts, true);
        assert_eq!(res1.diagnostics.len(), 2);
        assert_eq!(res1.applied_fixes, 0);
        assert!(res1.fixed_source.is_none());

        // Anonymous object projection `new { count }` changes property name -> skip safely.
        let anon_proj = r#"class AnonProj {
    private int count;
    public object Wrap() => new { count };
}
"#;
        let res2 = lint_and_fix_with_options(anon_proj, &LintConfig::default(), &opts, true);
        assert_eq!(res2.diagnostics.len(), 1);
        assert_eq!(res2.applied_fixes, 0);
        assert!(res2.fixed_source.is_none());

        // Syntax error inside the class -> fail-safe skip.
        let broken = r#"class Broken {
    private int count;
    public void Run() {
        count = ;
    }
}
"#;
        let res3 = lint_and_fix_with_options(broken, &LintConfig::default(), &opts, true);
        assert_eq!(res3.applied_fixes, 0);
        assert!(res3.fixed_source.is_none());
    }

    // =========================================================================
    // 19. lint_and_fix_with_options: fix_naming=false vs true + combined CSL + IDE1006
    // =========================================================================

    #[test]
    fn lint_and_fix_with_options_respects_fix_naming_flag_and_combines_with_csl_fixes() {
        let opts = standard_rename_options();
        let src = r#"using System;
using System;

public class Report {
    private int count;

    public string Render() {
        var now = DateTime.Now;
        return $"{count.ToString()} at {now}";
    }
}
"#;
        // fix_naming = false: applies CSL009, CSL013 ONLY; still reports IDE1006 and CSL006
        // (whose fix changes behavior and is never auto-applied).
        let no_naming = lint_and_fix_with_options(src, &LintConfig::default(), &opts, false);
        assert_eq!(no_naming.applied_fixes, 2);
        let ids: Vec<&str> = no_naming.diagnostics.iter().map(|d| d.rule_id).collect();
        assert_eq!(ids, vec!["CSL009", "IDE1006", "CSL006", "CSL013"]);
        let fixed_no_naming = no_naming.fixed_source.unwrap();
        assert!(fixed_no_naming.contains("private int count;"));
        assert!(fixed_no_naming.contains("DateTime.Now"));
        assert!(fixed_no_naming.contains("return $\"{count} at {now}\";"));

        // fix_naming = true: applies CSL009, CSL013 AND IDE1006 in one pass!
        let with_naming = lint_and_fix_with_options(src, &LintConfig::default(), &opts, true);
        assert_eq!(with_naming.applied_fixes, 3);
        let fixed_with_naming = with_naming.fixed_source.unwrap();
        let expected = r#"using System;

public class Report {
    private int _count;

    public string Render() {
        var now = DateTime.Now;
        return $"{_count} at {now}";
    }
}
"#;
        assert_eq!(fixed_with_naming, expected);

        // Complete idempotency across all rules (CSL + IDE1006).
        let rerun =
            lint_and_fix_with_options(&fixed_with_naming, &LintConfig::default(), &opts, true);
        let leftover: Vec<&str> = rerun.diagnostics.iter().map(|d| d.rule_id).collect();
        assert_eq!(leftover, vec!["CSL006"]);
        assert_eq!(rerun.applied_fixes, 0);
        assert!(rerun.fixed_source.is_none());
    }
}
