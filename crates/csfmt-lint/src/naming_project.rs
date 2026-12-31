//! What IDE1006 needs to know about the rest of the compilation: the parts of partial types,
//! the interfaces a type implements, the assembly's `[SuppressMessage]` attributes and which
//! file declares a symbol first.
//!
//! There is no semantic model here. Types resolve by name through the enclosing types,
//! namespaces and `using` directives; where that is not enough, the answer is the one that
//! does not report a violation.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use csfmt_config::{SymbolAccessibility, SymbolKind};
use csfmt_syntax::{SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken, parse_with_symbols};

use crate::declarations::{
    MemberName, extract_type_parameter_tokens, has_implementation, is_ident_like, member_header, parameter_parts,
    stated_accessibility, symbol_name, type_header,
};
use crate::naming::NAMING_RULE_ID;

/// Access to the project of a file while its names are checked. Both questions are only asked
/// about files with a name that breaks a rule.
pub trait NamingWorkspace {
    /// The project build that compiles the file, `None` when it is not known.
    fn project(&self) -> Option<Arc<NamingProject>>;

    /// `true` unless the interface called `interface`, outside the project's own files (in its
    /// assemblies and referenced projects), is known not to have `member`, or there is none
    /// of that name. Without `interface` the question is about all of them.
    fn may_have_external_member(&self, interface: Option<&InterfaceName>, member: &InterfaceMember) -> bool;
}

/// The simple name and generic arity of an interface.
pub type InterfaceName = (String, usize);

/// The name of a member and, for a method, how many parameters it has.
pub type InterfaceMember = (String, Option<usize>);

/// The declarations of one source file that matter to IDE1006 in other files.
#[derive(Debug, Default)]
pub struct NamingFacts {
    scopes: Vec<Scope>,
    types: Vec<TypePart>,
    /// Full names, with every enclosing namespace.
    namespaces: Vec<String>,
    suppressions: Vec<GlobalSuppression>,
}

/// A compilation unit or namespace declaration.
#[derive(Debug, Default)]
struct Scope {
    parent: Option<usize>,
    namespace: String,
    usings: Vec<Using>,
}

#[derive(Debug, Clone)]
struct Using {
    global: bool,
    alias: Option<String>,
    target: Ty,
}

/// One declaration of a type.
#[derive(Debug)]
struct TypePart {
    /// The position of its file in the project.
    file: usize,
    /// Namespace, enclosing types and name, with the arity of generic types: ``N.Outer`1.Inner``.
    key: String,
    enclosing: Option<String>,
    kind: SymbolKind,
    accessibility: Option<SymbolAccessibility>,
    is_abstract: bool,
    is_static: bool,
    is_record: bool,
    is_partial: bool,
    type_parameters: Vec<String>,
    /// Type parameters of the enclosing types.
    outer_type_parameters: Vec<String>,
    bases: Vec<Ty>,
    /// The first base has constructor arguments, so it is a class.
    first_base_is_class: bool,
    scope: usize,
    members: Vec<Member>,
    suppressed: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Member {
    kind: SymbolKind,
    pub(crate) name: String,
    /// The last name of the interface in `I.M`.
    explicit_interface: Option<String>,
    accessibility: Option<SymbolAccessibility>,
    is_static: bool,
    is_sealed: bool,
    is_partial: bool,
    has_implementation: bool,
    suppressed: bool,
    type_parameters: Vec<String>,
    parameters: Vec<(&'static str, Ty)>,
}

/// An `[assembly: SuppressMessage(...)]` for IDE1006.
#[derive(Debug)]
struct GlobalSuppression {
    scope: Option<String>,
    target: Option<String>,
}

/// A type as written, for comparisons that only fail when two types cannot be the same.
#[derive(Debug, Clone, PartialEq)]
enum Ty {
    Unknown,
    /// Name segments, each with its type arguments.
    Named(Vec<(String, Vec<Ty>)>),
    Tuple(Vec<Ty>),
    Array(Box<Ty>, usize),
    Pointer(Box<Ty>),
    Nullable(Box<Ty>),
}

/// The merged declaration of a type: what Roslyn's symbol says.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct MergedType {
    pub(crate) accessibility: Option<SymbolAccessibility>,
    pub(crate) is_abstract: bool,
    pub(crate) is_static: bool,
}

/// A symbol as the target of a suppression: its documentation id without the prefix, and the
/// number of parameters of a method.
#[derive(Debug, Clone)]
pub(crate) struct SymbolId {
    pub(crate) name: String,
    pub(crate) parameters: Option<usize>,
}

impl NamingFacts {
    /// Reads `source` as the compiler does with these preprocessor `symbols`.
    pub fn new(source: &str, symbols: Option<&[String]>) -> Self {
        Self::from_syntax(parse_with_symbols(source, symbols).syntax())
    }

    pub(crate) fn from_syntax(root: &SyntaxNode) -> Self {
        let mut facts = Self::default();
        facts.scopes.push(Scope::default());
        facts.collect(root, 0, None, &[]);
        facts
    }

    /// The interfaces of this file, with their members and the types in their base list.
    pub fn interfaces(&self) -> impl Iterator<Item = (InterfaceName, Vec<InterfaceMember>, Vec<InterfaceName>)> {
        self.types.iter().filter(|t| t.kind == SymbolKind::Interface).map(|part| {
            let name = (last_name(&part.key).to_string(), part.type_parameters.len());
            let members = part.members.iter().map(Member::id).collect();
            (name, members, part.bases.iter().filter_map(Ty::simple_name).collect())
        })
    }

    fn collect(&mut self, node: &SyntaxNode, scope: usize, enclosing: Option<&str>, outer: &[String]) {
        for child in node.child_nodes() {
            match child.kind() {
                SyntaxKind::UsingDirective => {
                    if let Some(using) = parse_using(child) {
                        self.scopes[scope].usings.push(using);
                    }
                }
                SyntaxKind::AttributeList if enclosing.is_none() => {
                    self.suppressions.extend(global_suppressions(child));
                }
                SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration => {
                    let mut namespace = self.scopes[scope].namespace.clone();
                    for token in namespace_name_tokens(child) {
                        namespace = join(&namespace, &symbol_name(token));
                        self.namespaces.push(namespace.clone());
                    }
                    self.scopes.push(Scope { parent: Some(scope), namespace, usings: Vec::new() });
                    self.collect(child, self.scopes.len() - 1, None, &[]);
                }
                _ => {
                    if let Some(header) = type_header(child) {
                        let parameters = type_parameters(child);
                        let prefix = enclosing.unwrap_or(&self.scopes[scope].namespace);
                        let key = join(prefix, &with_arity(&symbol_name(header.name), parameters.len()));
                        let has = |m: &str| header.modifiers.iter().any(|t| t.text == m);
                        let (bases, first_base_is_class) = base_types(child);
                        let is_record = child.kind() == SyntaxKind::RecordDeclaration;
                        let part = TypePart {
                            file: 0,
                            key: key.clone(),
                            enclosing: enclosing.map(str::to_string),
                            kind: header.kind,
                            accessibility: stated_accessibility(&header.modifiers),
                            is_abstract: has("abstract"),
                            is_static: has("static"),
                            is_record,
                            is_partial: has("partial"),
                            type_parameters: parameters.clone(),
                            outer_type_parameters: outer.to_vec(),
                            bases,
                            first_base_is_class,
                            scope,
                            members: members(child, is_record),
                            suppressed: suppresses(child),
                        };
                        self.types.push(part);
                        let mut inner = outer.to_vec();
                        inner.extend(parameters);
                        self.collect(child, scope, Some(&key), &inner);
                    }
                }
            }
        }
    }
}

/// The source files of one project build, in compile order.
#[derive(Debug, Default)]
pub struct NamingProject {
    files: HashMap<PathBuf, usize>,
    facts: Vec<NamingFacts>,
    /// The parts of every type: file and index in its `types`, in compile order.
    types: HashMap<String, Vec<(usize, usize)>>,
    /// The file that declares a namespace first.
    namespaces: HashMap<String, usize>,
    aliases: HashSet<String>,
    interface_members: HashSet<InterfaceMember>,
    /// The partial types with a part that is not C# (`Foo.razor.cs`, `Foo.xaml.cs`), or that may have
    /// one in a file that is not known.
    open_types: HashSet<String>,
}

impl NamingProject {
    /// `files` are all the files of the build, in compile order.
    pub fn new(files: impl IntoIterator<Item = (PathBuf, NamingFacts)>) -> Self {
        let mut project = Self::default();
        for (path, facts) in files {
            let file = project.facts.len();
            let markup = path.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
                let name = name.to_ascii_lowercase();
                [".razor.cs", ".cshtml.cs", ".xaml.cs", ".axaml.cs"].iter().any(|end| name.ends_with(end))
            });
            project.files.insert(path, file);
            project.add(facts, markup);
        }
        project
    }

    /// A file whose project is not known.
    pub(crate) fn single_file(root: &SyntaxNode) -> Self {
        let mut project = Self::default();
        project.add(NamingFacts::from_syntax(root), true);
        project
    }

    fn add(&mut self, mut facts: NamingFacts, open: bool) {
        let file = self.facts.len();
        for (index, part) in facts.types.iter_mut().enumerate() {
            part.file = file;
            self.types.entry(part.key.clone()).or_default().push((file, index));
            if open && part.is_partial {
                self.open_types.insert(part.key.clone());
            }
        }
        for namespace in &facts.namespaces {
            self.namespaces.entry(namespace.clone()).or_insert(file);
        }
        self.aliases.extend(facts.scopes.iter().flat_map(|s| &s.usings).filter_map(|u| u.alias.clone()));
        self.interface_members.extend(facts.interfaces().flat_map(|(_, members, _)| members));
        self.facts.push(facts);
    }

    /// The position of a file in the build.
    pub(crate) fn file(&self, path: &Path) -> Option<usize> {
        self.files.get(path).copied()
    }

    fn parts(&self, key: &str) -> impl Iterator<Item = &TypePart> {
        self.types.get(key).into_iter().flatten().map(|&(file, index)| &self.facts[file].types[index])
    }

    /// Roslyn reports a symbol with several declarations at the first one, and not at all
    /// when that is in generated code.
    pub(crate) fn declares_type_first(&self, key: &str, file: usize) -> bool {
        self.types.get(key).and_then(|parts| parts.first()).is_none_or(|&(first, _)| first == file)
    }

    pub(crate) fn declares_type(&self, key: &str) -> bool {
        self.types.contains_key(key)
    }

    pub(crate) fn declares_namespace_first(&self, namespace: &str, file: usize) -> bool {
        self.namespaces.get(namespace).is_none_or(|&first| first == file)
    }

    pub(crate) fn merged_type(&self, key: &str) -> MergedType {
        self.parts(key).fold(MergedType::default(), |merged, part| MergedType {
            accessibility: merged.accessibility.or(part.accessibility),
            is_abstract: merged.is_abstract || part.is_abstract,
            is_static: merged.is_static || part.is_static,
        })
    }

    pub(crate) fn is_type_suppressed(&self, key: &str) -> bool {
        self.parts(key).any(|part| part.suppressed)
    }

    /// Another part of the partial member `symbol` of `key` has the attribute.
    pub(crate) fn is_member_suppressed(&self, key: &str, symbol: &SymbolId) -> bool {
        self.parts(key).flat_map(|p| &p.members).any(|member| {
            member.suppressed
                && member.is_partial
                && symbol.name == member_id(key, &member.name, member.type_parameters.len())
                && symbol.parameters.is_none_or(|count| count == member.parameters.len())
        })
    }

    /// An `[assembly: SuppressMessage]` covers a diagnostic on the first of `symbols` (then
    /// come the symbols that contain it) in `namespace`; without symbols, on the namespace.
    pub(crate) fn is_globally_suppressed(&self, symbols: &[SymbolId], namespace: &str) -> bool {
        self.facts.iter().flat_map(|f| &f.suppressions).any(|suppression| {
            let scope = suppression.scope.as_deref();
            let Some(target) = &suppression.target else {
                return matches!(scope, None | Some("module"));
            };
            let (name, parameters) = parse_target(target);
            match scope {
                Some("namespace") => symbols.is_empty() && name == namespace,
                Some("namespaceanddescendants") => {
                    namespace == name || namespace.strip_prefix(&name).is_some_and(|rest| rest.starts_with('.'))
                }
                Some("type" | "member") => symbols.iter().any(|s| {
                    s.name == name && (parameters.is_none() || s.parameters.is_none() || parameters == s.parameters)
                }),
                _ => false,
            }
        })
    }

    /// A partial member whose implementation the language requires but no file has: a source
    /// generator writes it, and Roslyn does not report the declaration.
    pub(crate) fn is_implemented_by_generator(&self, key: &str, member: &Member, returns_void: bool) -> bool {
        let required = member.kind != SymbolKind::Method
            || member.accessibility.is_some()
            || !returns_void
            || member.parameters.iter().any(|(by_ref, _)| *by_ref == "out");
        member.is_partial
            && !member.has_implementation
            && required
            && !self.parts(key).flat_map(|p| &p.members).any(|other| {
                other.has_implementation
                    && other.is_partial
                    && other.kind == member.kind
                    && other.name == member.name
                    && other.parameters.len() == member.parameters.len()
            })
    }

    /// The property of a positional record parameter exists: neither the record declares a
    /// member of that name nor does it inherit one.
    pub(crate) fn synthesizes_property(&self, key: &str, name: &str) -> bool {
        let declares = |key: &str, positional: bool| {
            self.parts(key).flat_map(|p| &p.members).any(|m| {
                m.name == name
                    && m.explicit_interface.is_none()
                    && m.kind != SymbolKind::Method
                    && (positional || m.kind != SymbolKind::Parameter)
            })
        };
        if declares(key, false) {
            return false;
        }
        let mut current = key.to_string();
        let mut seen = HashSet::new();
        while seen.insert(current.clone()) {
            let mut base = None;
            for part in self.parts(&current) {
                let Some(first) = part.bases.first() else {
                    continue;
                };
                match self.resolve(first, part) {
                    Some((key, _)) if self.is_interface(&key) => {}
                    Some((key, _)) => base = Some(key),
                    // An unknown base class may have it.
                    None if part.first_base_is_class => return false,
                    None => {}
                }
            }
            let Some(base) = base else {
                break;
            };
            if declares(&base, true) {
                return false;
            }
            current = base;
        }
        true
    }

    /// Roslyn's `IsInterfaceImplementation`: `member` (public, not static) of the type `key`
    /// implicitly implements a member of an interface the type itself declares, directly or
    /// through another interface. What only a base class declares does not count: the base
    /// class implements it.
    pub(crate) fn implements_interface(
        &self,
        key: &str,
        member: &Member,
        may_be_external: impl Fn(Option<&InterfaceName>, &InterfaceMember) -> bool,
    ) -> bool {
        let is_record = self.parts(key).any(|p| p.is_record);
        if is_record && member.name == "Equals" && member.parameters.len() == 1 {
            return true; // IEquatable<R>
        }
        // The names of the bases that are not in the project; `None`: any interface.
        let mut unknown: Vec<Option<InterfaceName>> = Vec::new();
        if self.open_types.contains(key) {
            unknown.push(None);
        }
        let mut interfaces: Vec<(String, HashMap<String, Ty>)> = Vec::new();
        let mut pending: Vec<(String, HashMap<String, Ty>)> = vec![(key.to_string(), HashMap::new())];
        while let Some((current, substitution)) = pending.pop() {
            for part in self.parts(&current) {
                for (i, base) in part.bases.iter().enumerate() {
                    let Some((resolved, arguments)) = self.resolve(base, part) else {
                        if i > 0 || !part.first_base_is_class {
                            unknown.push(base.simple_name().filter(|(name, _)| !self.aliases.contains(name)));
                        }
                        continue;
                    };
                    if !self.is_interface(&resolved) {
                        continue;
                    }
                    let Some(declaration) = self.parts(&resolved).next() else {
                        continue;
                    };
                    let mut map: HashMap<String, Ty> =
                        declaration.outer_type_parameters.iter().map(|p| (p.clone(), Ty::Unknown)).collect();
                    for (parameter, argument) in declaration.type_parameters.iter().zip(&arguments) {
                        map.insert(parameter.clone(), argument.substitute(&substitution));
                    }
                    let next = (resolved, map);
                    if !interfaces.contains(&next) && interfaces.len() < 1000 {
                        interfaces.push(next.clone());
                        pending.push(next);
                    }
                }
            }
        }
        for (interface, substitution) in &interfaces {
            let interface_name = last_name(interface);
            for candidate in self.parts(interface).flat_map(|p| &p.members) {
                let implementable = !candidate.is_static
                    && !candidate.is_sealed
                    && candidate.explicit_interface.is_none()
                    && candidate.accessibility != Some(SymbolAccessibility::Private);
                if implementable
                    && candidate.name == member.name
                    && self.may_match(candidate, substitution, member)
                    && !self.parts(key).flat_map(|p| &p.members).any(|other| {
                        other.explicit_interface.as_deref() == Some(interface_name)
                            && other.name == member.name
                            && other.kind == member.kind
                            && self.may_match(candidate, substitution, other)
                    })
                {
                    return true;
                }
            }
        }
        let id = member.id();
        unknown.iter().any(|interface| {
            // Not resolved, but the project has an interface of that name.
            self.may_have_member(interface.as_ref(), &id) || may_be_external(interface.as_ref(), &id)
        })
    }

    fn may_have_member(&self, interface: Option<&InterfaceName>, member: &InterfaceMember) -> bool {
        self.interface_members.contains(member)
            && interface.is_none_or(|(name, arity)| {
                self.types.iter().any(|(key, _)| {
                    last_name(key) == name && self.is_interface(key) && key.ends_with(&with_arity(name, *arity))
                })
            })
    }

    /// The signatures can be the same.
    fn may_match(&self, interface: &Member, substitution: &HashMap<String, Ty>, member: &Member) -> bool {
        let positional = |m: &Member| -> HashMap<String, Ty> {
            m.type_parameters
                .iter()
                .enumerate()
                .map(|(i, p)| (p.clone(), Ty::Named(vec![(format!("!!{i}"), Vec::new())])))
                .collect()
        };
        let mut interface_types = substitution.clone();
        interface_types.extend(positional(interface));
        let member_types = positional(member);
        let kind = |m: &Member| if m.kind == SymbolKind::Parameter { SymbolKind::Property } else { m.kind };
        kind(interface) == kind(member)
            && interface.type_parameters.len() == member.type_parameters.len()
            && interface.parameters.len() == member.parameters.len()
            && interface.parameters.iter().zip(&member.parameters).all(|((ref_a, a), (ref_b, b))| {
                ref_a == ref_b && self.may_be_same(&a.substitute(&interface_types), &b.substitute(&member_types))
            })
    }

    fn may_be_same(&self, a: &Ty, b: &Ty) -> bool {
        match (a, b) {
            (Ty::Unknown, _) | (_, Ty::Unknown) => true,
            (Ty::Nullable(a), Ty::Nullable(b)) | (Ty::Pointer(a), Ty::Pointer(b)) => self.may_be_same(a, b),
            (Ty::Nullable(inner), Ty::Named(name)) | (Ty::Named(name), Ty::Nullable(inner))
                if let Some((last, arguments)) = name.last()
                    && last == "Nullable"
                    && let [argument] = arguments.as_slice() =>
            {
                self.may_be_same(inner, argument)
            }
            // `string?` is `string`; `int?` is not `int`.
            (Ty::Nullable(inner), other) | (other, Ty::Nullable(inner)) => {
                !inner.is_predefined_value_type() && self.may_be_same(inner, other)
            }
            (Ty::Array(a, rank_a), Ty::Array(b, rank_b)) => rank_a == rank_b && self.may_be_same(a, b),
            (Ty::Tuple(a), Ty::Tuple(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| self.may_be_same(a, b))
            }
            (Ty::Named(a), Ty::Named(b)) => {
                let (Some((name_a, args_a)), Some((name_b, args_b))) = (a.last(), b.last()) else {
                    return true;
                };
                if self.aliases.contains(name_a) || self.aliases.contains(name_b) {
                    return true;
                }
                predefined(name_a) == predefined(name_b)
                    && args_a.len() == args_b.len()
                    && args_a.iter().zip(args_b).all(|(a, b)| self.may_be_same(a, b))
            }
            // An alias or `ValueTuple` can stand for a type of another form.
            (Ty::Named(name), Ty::Tuple(_) | Ty::Array(..) | Ty::Pointer(_))
            | (Ty::Tuple(_) | Ty::Array(..) | Ty::Pointer(_), Ty::Named(name)) => {
                name.last().is_some_and(|(n, _)| n == "ValueTuple" || self.aliases.contains(n))
            }
            _ => false,
        }
    }

    fn is_interface(&self, key: &str) -> bool {
        self.parts(key).any(|p| p.kind == SymbolKind::Interface)
    }

    /// The source type `ty` names in the base list of `part`, with its type arguments.
    fn resolve(&self, ty: &Ty, part: &TypePart) -> Option<(String, Vec<Ty>)> {
        let Ty::Named(path) = ty else {
            return None;
        };
        let arguments = path.last()?.1.clone();
        let relative = path_key(path);
        if let Some(global) = relative.strip_prefix("global::") {
            return self.types.contains_key(global).then(|| (global.to_string(), arguments));
        }
        let find = |prefix: &str| {
            let candidate = join(prefix, &relative);
            self.types.contains_key(&candidate).then(|| (candidate, arguments.clone()))
        };
        let mut enclosing = part.enclosing.clone();
        while let Some(outer) = enclosing {
            if let Some(found) = find(&outer) {
                return Some(found);
            }
            enclosing = self.parts(&outer).next().and_then(|p| p.enclosing.clone());
        }
        let mut scope = Some(part.scope);
        while let Some(index) = scope {
            let current = &self.facts[part.file].scopes[index];
            let parent_namespace = current.parent.map(|p| self.facts[part.file].scopes[p].namespace.as_str());
            let mut namespace = current.namespace.as_str();
            let mut innermost = true;
            loop {
                if let Some(found) = find(namespace) {
                    return Some(found);
                }
                if innermost {
                    innermost = false;
                    let global = self.facts.iter().flat_map(|f| f.scopes.first()).flat_map(|s| &s.usings);
                    let usings: Vec<&Using> = current
                        .usings
                        .iter()
                        .chain(global.filter(|u| u.global && current.parent.is_none()))
                        .collect();
                    for using in usings {
                        let Ty::Named(target) = &using.target else {
                            continue;
                        };
                        let target_key = path_key(target);
                        let target_key = target_key.strip_prefix("global::").unwrap_or(&target_key);
                        if let Some(alias) = &using.alias {
                            if path[0].0 == *alias && path[0].1.is_empty() {
                                let rest = &path[1..];
                                let full = rest.iter().fold(target_key.to_string(), |key, (name, args)| {
                                    join(&key, &with_arity(name, args.len()))
                                });
                                let arguments =
                                    rest.last().map_or_else(|| target.last().map(|t| t.1.clone()), |r| Some(r.1.clone()))?;
                                return prefixes(&current.namespace)
                                    .map(|prefix| join(prefix, &full))
                                    .find(|k| self.types.contains_key(k))
                                    .map(|k| (k, arguments));
                            }
                            continue;
                        }
                        // The target of a `using` in a namespace can be relative to it.
                        if let Some(found) =
                            prefixes(&current.namespace).find_map(|prefix| find(&join(prefix, target_key)))
                        {
                            return Some(found);
                        }
                    }
                }
                let Some((outer, _)) = namespace.rsplit_once('.') else {
                    break;
                };
                if parent_namespace.is_some_and(|p| p.len() >= outer.len()) {
                    break;
                }
                namespace = outer;
            }
            scope = current.parent;
        }
        None
    }
}

/// `A.B`, `A` and the global namespace.
fn prefixes(namespace: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(namespace), |n| {
        (!n.is_empty()).then(|| n.rsplit_once('.').map_or("", |(outer, _)| outer))
    })
}

impl Ty {
    fn parse(tokens: &[&SyntaxToken]) -> Self {
        let mut position = 0;
        let ty = Self::parse_at(tokens, &mut position);
        if position == tokens.len() { ty } else { Self::Unknown }
    }

    fn parse_at(tokens: &[&SyntaxToken], position: &mut usize) -> Self {
        let text = |i: usize| tokens.get(i).map(|t| t.text.as_str());
        let mut ty = if text(*position) == Some("(") {
            let mut items = Vec::new();
            loop {
                *position += 1;
                items.push(Self::parse_at(tokens, position));
                if tokens.get(*position).is_some_and(|t| is_ident_like(t)) {
                    *position += 1;
                }
                match text(*position) {
                    Some(",") => {}
                    Some(")") => {
                        *position += 1;
                        break Self::Tuple(items);
                    }
                    _ => return Self::Unknown,
                }
            }
        } else {
            let mut path = Vec::new();
            loop {
                let Some(token) = tokens.get(*position) else {
                    return Self::Unknown;
                };
                if !is_ident_like(token) && !token.kind.is_keyword() || token.text == "delegate" {
                    return Self::Unknown;
                }
                let mut name = symbol_name(token);
                *position += 1;
                if text(*position) == Some("::") {
                    *position += 1;
                    if name != "global" {
                        return Self::Unknown;
                    }
                    let Some(token) = tokens.get(*position) else {
                        return Self::Unknown;
                    };
                    name = format!("global::{}", symbol_name(token));
                    *position += 1;
                }
                let mut arguments = Vec::new();
                if text(*position) == Some("<") {
                    loop {
                        *position += 1;
                        arguments.push(Self::parse_at(tokens, position));
                        match text(*position) {
                            Some(",") => {}
                            Some(">") => {
                                *position += 1;
                                break;
                            }
                            _ => return Self::Unknown,
                        }
                    }
                }
                path.push((name, arguments));
                if text(*position) != Some(".") {
                    break Self::Named(path);
                }
                *position += 1;
            }
        };
        loop {
            match text(*position) {
                Some("?") => ty = Self::Nullable(Box::new(ty)),
                Some("*") => ty = Self::Pointer(Box::new(ty)),
                Some("[") => {
                    let mut rank = 1;
                    *position += 1;
                    while text(*position) == Some(",") {
                        rank += 1;
                        *position += 1;
                    }
                    if text(*position) != Some("]") {
                        return Self::Unknown;
                    }
                    ty = Self::Array(Box::new(ty), rank);
                }
                _ => return ty,
            }
            *position += 1;
        }
    }

    fn simple_name(&self) -> Option<InterfaceName> {
        match self {
            Self::Named(path) => path
                .last()
                .map(|(name, arguments)| (name.trim_start_matches("global::").to_string(), arguments.len())),
            _ => None,
        }
    }

    fn of(element: &SyntaxElement) -> Self {
        match element {
            SyntaxElement::Token(t) => Self::parse(&[t]),
            SyntaxElement::Node(n) => Self::parse(&n.tokens().collect::<Vec<_>>()),
        }
    }

    fn substitute(&self, map: &HashMap<String, Self>) -> Self {
        let all = |items: &[Self]| items.iter().map(|t| t.substitute(map)).collect();
        match self {
            Self::Unknown => Self::Unknown,
            Self::Named(path) => match path.as_slice() {
                [(name, arguments)] if arguments.is_empty() && map.contains_key(name) => map[name].clone(),
                _ => Self::Named(path.iter().map(|(name, arguments)| (name.clone(), all(arguments))).collect()),
            },
            Self::Tuple(items) => Self::Tuple(all(items)),
            Self::Array(item, rank) => Self::Array(Box::new(item.substitute(map)), *rank),
            Self::Pointer(item) => Self::Pointer(Box::new(item.substitute(map))),
            Self::Nullable(item) => Self::Nullable(Box::new(item.substitute(map))),
        }
    }

    fn is_predefined_value_type(&self) -> bool {
        matches!(self, Self::Named(path) if path.last().is_some_and(|(name, _)| {
            let name = predefined(name);
            !matches!(name, "string" | "object")
                && matches!(name, "bool" | "byte" | "sbyte" | "char" | "short" | "ushort" | "int" | "uint" | "long"
                    | "ulong" | "nint" | "nuint" | "float" | "double" | "decimal")
        }))
    }
}

/// The keyword for a type of `System`, `name` for any other.
fn predefined(name: &str) -> &str {
    match name.strip_prefix("global::").unwrap_or(name) {
        "Boolean" => "bool",
        "Byte" => "byte",
        "SByte" => "sbyte",
        "Char" => "char",
        "Int16" => "short",
        "UInt16" => "ushort",
        "Int32" => "int",
        "UInt32" => "uint",
        "Int64" => "long",
        "UInt64" => "ulong",
        "IntPtr" => "nint",
        "UIntPtr" => "nuint",
        "Single" => "float",
        "Double" => "double",
        "Decimal" => "decimal",
        "String" => "string",
        "Object" | "dynamic" => "object",
        other => other,
    }
}

pub(crate) fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() { name.to_string() } else { format!("{prefix}.{name}") }
}

/// The documentation id of a member, without its parameters.
pub(crate) fn member_id(key: &str, name: &str, arity: usize) -> String {
    let name = join(key, name);
    if arity == 0 { name } else { format!("{name}``{arity}") }
}

pub(crate) fn with_arity(name: &str, arity: usize) -> String {
    if arity == 0 { name.to_string() } else { format!("{name}`{arity}") }
}

fn path_key(path: &[(String, Vec<Ty>)]) -> String {
    path.iter().fold(String::new(), |key, (name, arguments)| join(&key, &with_arity(name, arguments.len())))
}

/// ``A.I`1`` -> `I`.
fn last_name(key: &str) -> &str {
    let last = key.rsplit('.').next().unwrap_or(key);
    last.split('`').next().unwrap_or(last)
}

pub(crate) fn namespace_name_tokens(namespace: &SyntaxNode) -> Vec<&SyntaxToken> {
    match namespace.children().get(1) {
        Some(SyntaxElement::Token(t)) if is_ident_like(t) => vec![t],
        Some(SyntaxElement::Node(n)) if n.kind() == SyntaxKind::QualifiedName => {
            n.tokens().filter(|t| is_ident_like(t)).collect()
        }
        _ => Vec::new(),
    }
}

pub(crate) fn type_parameters(node: &SyntaxNode) -> Vec<String> {
    node.first_child_by_kind(SyntaxKind::TypeParameterList)
        .map(|list| extract_type_parameter_tokens(list).into_iter().map(symbol_name).collect())
        .unwrap_or_default()
}

fn parse_using(node: &SyntaxNode) -> Option<Using> {
    let tokens: Vec<&SyntaxToken> = node.tokens().filter(|t| !t.text.is_empty() && t.text != ";").collect();
    let start = tokens.iter().position(|t| t.text == "using")? + 1;
    let global = tokens[..start].iter().any(|t| t.text == "global");
    let mut rest = &tokens[start..];
    while rest.first().is_some_and(|t| t.is_keyword("static") || t.is_keyword("unsafe")) {
        rest = &rest[1..];
    }
    let mut alias = None;
    if rest.get(1).is_some_and(|t| t.text == "=") {
        alias = Some(symbol_name(rest[0]));
        rest = &rest[2..];
    }
    Some(Using { global, alias, target: Ty::parse(rest) })
}

/// The types in a base list, and whether the first one has constructor arguments.
fn base_types(node: &SyntaxNode) -> (Vec<Ty>, bool) {
    let Some(list) = node.first_child_by_kind(SyntaxKind::BaseList) else {
        return (Vec::new(), false);
    };
    let is_class = list.child_nodes().any(|n| n.kind() == SyntaxKind::ArgumentList);
    let bases = list
        .children()
        .iter()
        .filter(|c| match c {
            SyntaxElement::Token(t) => !matches!(t.kind, SyntaxKind::Colon | SyntaxKind::Comma) && !t.text.is_empty(),
            SyntaxElement::Node(n) => n.kind() != SyntaxKind::ArgumentList,
        })
        .map(Ty::of)
        .collect();
    (bases, is_class)
}

/// The members of a type; the parameters of a positional record as `SymbolKind::Parameter`.
fn members(node: &SyntaxNode, is_record: bool) -> Vec<Member> {
    let mut members = Vec::new();
    if is_record && let Some(parameters) = node.first_child_by_kind(SyntaxKind::ParameterList) {
        for parameter in parameters.children_by_kind(SyntaxKind::Parameter) {
            if let [_, SyntaxElement::Token(name)] = parameter_parts(parameter).1 {
                members.push(Member::positional(symbol_name(name)));
            }
        }
    }
    members.extend(node.child_nodes().flat_map(Member::declared));
    members
}

impl Member {
    fn positional(name: String) -> Self {
        Self {
            kind: SymbolKind::Parameter,
            name,
            explicit_interface: None,
            accessibility: Some(SymbolAccessibility::Public),
            is_static: false,
            is_sealed: false,
            is_partial: false,
            has_implementation: true,
            suppressed: false,
            type_parameters: Vec::new(),
            parameters: Vec::new(),
        }
    }

    fn id(&self) -> InterfaceMember {
        (self.name.clone(), (self.kind == SymbolKind::Method).then_some(self.parameters.len()))
    }

    /// The property of a positional record parameter.
    pub(crate) fn positional_property(name: &str) -> Self {
        Self::positional(name.to_string())
    }

    /// The methods, properties, events and fields `node` declares.
    pub(crate) fn declared(node: &SyntaxNode) -> Vec<Self> {
        let kind = match node.kind() {
            SyntaxKind::MethodDeclaration => SymbolKind::Method,
            SyntaxKind::PropertyDeclaration => SymbolKind::Property,
            SyntaxKind::EventDeclaration => SymbolKind::Event,
            SyntaxKind::FieldDeclaration => SymbolKind::Field,
            _ => return Vec::new(),
        };
        let header = member_header(node);
        let (name, explicit_interface) = match header.name {
            Some(MemberName::Simple(token)) => (symbol_name(token), None),
            Some(MemberName::Explicit(qualified)) => {
                let Some(name) = qualified.last_token() else {
                    return Vec::new();
                };
                let interface = qualified.children().first().map(Ty::of);
                let interface = match interface {
                    Some(Ty::Named(path)) => path.last().map(|(n, _)| n.trim_start_matches("global::").to_string()),
                    _ => None,
                };
                (symbol_name(name), Some(interface.unwrap_or_default()))
            }
            None => return Vec::new(),
        };
        let parameters = node
            .first_child_by_kind(SyntaxKind::ParameterList)
            .map(|list| list.children_by_kind(SyntaxKind::Parameter).map(parameter_type).collect())
            .unwrap_or_default();
        let member = Self {
            kind,
            name,
            explicit_interface,
            accessibility: stated_accessibility(&header.modifiers),
            is_static: header.has("static") || header.has("const"),
            is_sealed: header.has("sealed"),
            is_partial: header.has("partial"),
            has_implementation: header.has("extern") || has_implementation(node),
            suppressed: suppresses(node),
            type_parameters: type_parameters(node),
            parameters,
        };
        let more: Vec<Self> =
            header.more_names.iter().map(|name| Self { name: symbol_name(name), ..member.clone() }).collect();
        std::iter::once(member).chain(more).collect()
    }
}

fn parameter_type(parameter: &SyntaxNode) -> (&'static str, Ty) {
    let (modifiers, header) = parameter_parts(parameter);
    let has = |m: &str| modifiers.iter().any(|t| t.text == m);
    let by_ref = match () {
        () if has("out") => "out",
        () if has("in") || has("ref") && has("readonly") => "in",
        () if has("ref") => "ref",
        () => "",
    };
    (by_ref, header.first().map_or(Ty::Unknown, Ty::of))
}

/// `[SuppressMessage("Category", "IDE1006:title")]` in an attribute list of the declaration
/// (and for the declaration, not `[return: ...]`), or `[GeneratedCode]`, which makes it
/// generated code.
pub(crate) fn suppresses(declaration: &SyntaxNode) -> bool {
    declaration.children_by_kind(SyntaxKind::AttributeList).any(|list| {
        let target = attribute_target(list);
        let other_symbol = target == Some("return")
            || target == Some("field") && declaration.kind() != SyntaxKind::FieldDeclaration;
        !other_symbol && list
                .children_by_kind(SyntaxKind::Attribute)
                .any(|a| suppress_message(a).is_some() || is_generated_code(a))
    })
}

fn attribute_target(list: &SyntaxNode) -> Option<&str> {
    match list.children() {
        [_, SyntaxElement::Token(target), SyntaxElement::Token(colon), ..] if colon.kind == SyntaxKind::Colon => {
            Some(&target.text)
        }
        _ => None,
    }
}

fn global_suppressions(list: &SyntaxNode) -> Vec<GlobalSuppression> {
    if !matches!(attribute_target(list), Some("assembly" | "module")) {
        return Vec::new();
    }
    list.children_by_kind(SyntaxKind::Attribute).filter_map(suppress_message).collect()
}

fn attribute_name(attribute: &SyntaxNode) -> Option<&str> {
    let name = match attribute.children().first()? {
        SyntaxElement::Token(t) => t,
        SyntaxElement::Node(n) => n.last_token()?,
    };
    Some(name.text.strip_suffix("Attribute").unwrap_or(&name.text))
}

fn is_generated_code(attribute: &SyntaxNode) -> bool {
    attribute_name(attribute) == Some("GeneratedCode")
}

/// The scope and target of a `SuppressMessage` attribute for IDE1006.
fn suppress_message(attribute: &SyntaxNode) -> Option<GlobalSuppression> {
    let arguments: Vec<&SyntaxNode> = attribute
        .first_child_by_kind(SyntaxKind::ArgumentList)?
        .children_by_kind(SyntaxKind::Argument)
        .collect();
    let string = |node: &SyntaxNode| node.last_token().filter(|t| t.kind == SyntaxKind::StringLiteral).map(string_value);
    let applies = match string(arguments.get(1)?) {
        // Whatever the attribute is called: it can be an alias.
        Some(id) => id.split(':').next()? == NAMING_RULE_ID,
        // A constant that can be this rule's ID.
        None => matches!(attribute_name(attribute), Some("SuppressMessage" | "UnconditionalSuppressMessage")),
    };
    if !applies {
        return None;
    }
    let named = |property: &str| {
        arguments.iter().find(|a| a.first_token().is_some_and(|t| t.text == property)).and_then(|a| string(a))
    };
    Some(GlobalSuppression { scope: named("Scope").map(|s| s.to_ascii_lowercase()), target: named("Target") })
}

fn string_value(token: &SyntaxToken) -> String {
    token.text.trim_start_matches(['@', '"']).trim_end_matches('"').to_string()
}

/// The name and parameter count in the target of a suppression: a documentation id
/// (`~M:N.C.M(System.Int32)~System.String`) or the older `N.C.#M(System.Int32)`.
fn parse_target(target: &str) -> (String, Option<usize>) {
    let id = target.strip_prefix('~').unwrap_or(target);
    let (prefix, id) = match id.split_once(':') {
        Some((prefix, rest)) if prefix.len() == 1 => (prefix, rest),
        _ => ("", id),
    };
    let (name, parameters) = match id.split_once('(') {
        Some((name, list)) => {
            let list = list.rsplit_once(')').map_or(list, |(list, _)| list);
            let mut depth = 0;
            let mut count = usize::from(!list.trim().is_empty());
            for c in list.chars() {
                match c {
                    '{' | '[' | '(' | '<' => depth += 1,
                    '}' | ']' | ')' | '>' => depth -= 1,
                    ',' if depth == 0 => count += 1,
                    _ => {}
                }
            }
            (name, Some(count))
        }
        None => (id, (prefix == "M").then_some(0)),
    };
    let name = name.split('~').next().unwrap_or(name).replace('+', ".");
    (if name.contains(".#ctor") { name } else { name.replace(".#", ".") }, parameters)
}
