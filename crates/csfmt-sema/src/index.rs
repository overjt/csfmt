use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use csfmt_metadata::{AssemblyMetadata, MetadataError};
use csfmt_syntax::{
    LineIndex, Parse, SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken, TextRange, parse,
};

/// Category of a declared C# symbol in workspace source files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymbolKind {
    Namespace,
    Class,
    Struct,
    Record,
    Interface,
    Enum,
    EnumMember,
    Delegate,
    Method,
    Constructor,
    Property,
    Field,
    Event,
    Parameter,
    LocalVariable,
    LocalFunction,
}

impl SymbolKind {
    /// Returns `true` if this symbol kind represents a C# type declaration.
    pub const fn is_type(self) -> bool {
        matches!(
            self,
            Self::Class
                | Self::Struct
                | Self::Record
                | Self::Interface
                | Self::Enum
                | Self::Delegate
        )
    }

    /// Returns `true` if this symbol kind represents a type member declaration.
    pub const fn is_member(self) -> bool {
        matches!(
            self,
            Self::Method
                | Self::Constructor
                | Self::Property
                | Self::Field
                | Self::Event
                | Self::EnumMember
        )
    }

    /// Returns `true` if this symbol is scoped locally inside a method/block/member.
    pub const fn is_local(self) -> bool {
        matches!(
            self,
            Self::Parameter | Self::LocalVariable | Self::LocalFunction
        )
    }

    /// Returns a human-readable lowercase label for display in hover cards.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Namespace => "namespace",
            Self::Class => "class",
            Self::Struct => "struct",
            Self::Record => "record",
            Self::Interface => "interface",
            Self::Enum => "enum",
            Self::EnumMember => "enum member",
            Self::Delegate => "delegate",
            Self::Method => "method",
            Self::Constructor => "constructor",
            Self::Property => "property",
            Self::Field => "field",
            Self::Event => "event",
            Self::Parameter => "parameter",
            Self::LocalVariable => "local variable",
            Self::LocalFunction => "local function",
        }
    }
}

/// A symbol declared in a C# source file within the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    pub qualified_name: String,
    pub namespace: String,
    pub kind: SymbolKind,
    pub uri: String,
    pub range: TextRange,
    pub selection_range: TextRange,
    pub signature_preview: String,
    pub is_static: bool,
    pub is_extension: bool,
    /// Declared type (return type for methods/delegates/local functions; value type for fields/properties/params/locals).
    pub declared_type: Option<String>,
    /// Qualified name of the enclosing type or member, if any.
    pub container: Option<String>,
    /// Lexical scope range in the file (used for resolving locals, parameters, and local functions).
    pub scope_range: Option<TextRange>,
}

/// Classification of a C# `using` directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsingKind {
    /// `using System.Linq;`
    Namespace,
    /// `using static System.Math;`
    Static,
    /// `using Alias = Target.Type;`
    Alias { alias: String },
}

/// Parsed metadata for a `using` directive in a C# file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsingDirectiveInfo {
    /// Target namespace or type name (e.g. `"System.Linq"`, `"System.Math"`).
    pub target: String,
    pub kind: UsingKind,
    pub is_global: bool,
    pub range: TextRange,
    /// 1-indexed line number.
    pub line: usize,
    /// 1-indexed column number.
    pub column: usize,
    pub directive_text: String,
    /// Enclosing namespace if the directive appears inside a `namespace { ... }` or after a file-scoped namespace.
    pub enclosing_namespace: String,
}

/// Origin of an indexed type or extension method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeSource {
    Workspace { uri: String, range: TextRange },
    Assembly { assembly_name: String },
}

/// Unified representation of a C# type from either a workspace `.cs` file or a `.dll` assembly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedType {
    pub name: String,
    pub full_name: String,
    pub namespace: String,
    pub generic_arity: u16,
    pub is_static: bool,
    pub is_interface: bool,
    pub is_value_type: bool,
    pub source: TypeSource,
}

/// Unified representation of a C# extension method from either a workspace `.cs` file or a `.dll` assembly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionMethodInfo {
    pub namespace: String,
    pub declaring_type: String,
    pub method_name: String,
    pub return_type: Option<String>,
    pub source: TypeSource,
}

/// Parsed and indexed representation of a single `.cs` file in the workspace.
#[derive(Debug, Clone)]
pub(crate) struct SourceFile {
    pub(crate) uri: String,
    pub(crate) source: String,
    pub(crate) parse: Parse,
    pub(crate) line_index: LineIndex,
    pub(crate) namespaces: Vec<String>,
    pub(crate) usings: Vec<UsingDirectiveInfo>,
    pub(crate) symbols: Vec<Symbol>,
    pub(crate) types: Vec<IndexedType>,
    pub(crate) extension_methods: Vec<ExtensionMethodInfo>,
    /// Byte ranges of top-level `#if ... #endif` conditional compilation blocks.
    pub(crate) conditional_ranges: Vec<TextRange>,
    /// Names the file declares in ways `symbols` does not cover: pattern and `foreach` variables,
    /// tuple elements, members of anonymous types and of extension blocks, ...
    pub(crate) declared_names: HashSet<String>,
    /// Names of the type parameters declared in the file.
    pub(crate) type_parameters: HashSet<String>,
    /// Selection ranges of bodyless `partial` method/property declarations (stubs).
    pub(crate) partial_stubs: HashSet<TextRange>,
}

impl SourceFile {
    /// Returns `true` if `range` lies inside any `#if ... #endif` conditional compilation directive.
    pub(crate) fn is_in_conditional_block(&self, range: TextRange) -> bool {
        self.conditional_ranges
            .iter()
            .any(|r| r.start <= range.start && range.end <= r.end)
    }
}

/// In-memory workspace semantic index combining `.cs` source files (`csfmt-syntax`)
/// and `.NET` ECMA-335 assembly metadata (`csfmt-metadata`).
#[derive(Debug, Clone, Default)]
pub struct WorkspaceIndex {
    pub(crate) files: BTreeMap<String, SourceFile>,
    pub(crate) assemblies: Vec<AssemblyMetadata>,

    // Fast indexes separated by origin so editing a single `.cs` file never re-indexes loaded DLLs.
    pub(crate) source_types_by_namespace: HashMap<String, Vec<IndexedType>>,
    pub(crate) source_extensions_by_namespace: HashMap<String, Vec<ExtensionMethodInfo>>,
    pub(crate) source_namespaces: HashSet<String>,
    /// Maps a type's `qualified_name` -> all `(uri, symbol_index)` declarations across files (groups `partial` types).
    pub(crate) type_declarations_by_qname: HashMap<String, Vec<(String, usize)>>,
    /// Maps a type's `qualified_name` -> all member `(uri, symbol_index)` declarations merged across `partial` parts.
    pub(crate) members_by_type_qname: HashMap<String, Vec<(String, usize)>>,

    /// Names declared in sources: types, members, locals, namespace segments.
    pub(crate) source_names: HashSet<String>,
    /// Names of the types nested in others, in sources.
    pub(crate) source_nested_types: HashSet<String>,

    pub(crate) dll_types_by_namespace: HashMap<String, Vec<IndexedType>>,
    pub(crate) dll_extensions_by_namespace: HashMap<String, Vec<ExtensionMethodInfo>>,
    pub(crate) dll_namespaces: HashSet<String>,
    /// Names of the types, members and namespace segments of the assemblies.
    pub(crate) dll_names: HashSet<String>,
    /// Names of the nested types of the assemblies: any type that inherits them can use them.
    pub(crate) dll_nested_types: HashSet<String>,

    /// Namespaces imported by the projects rather than by a source file (`<ImplicitUsings>`).
    pub(crate) project_usings: HashSet<String>,
    /// Files compiled with references that are not in the index.
    pub(crate) unresolved_files: HashSet<String>,
    /// Files whose `global using`s are also used by sources that are not in the index.
    pub(crate) hidden_global_usages: HashSet<String>,
}

impl WorkspaceIndex {
    /// Creates an empty `WorkspaceIndex`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses and indexes a C# source file. If `uri` already exists, its previous data is replaced.
    pub fn add_source_file(&mut self, uri: impl Into<String>, source: impl Into<String>) {
        let uri = uri.into();
        let source = source.into();
        let parsed_file = extract_source_file(uri.clone(), source);
        self.files.insert(uri, parsed_file);
        self.rebuild_source_indexes();
    }

    /// Adds several source files, like [`Self::add_source_file`] does one.
    pub fn add_source_files(&mut self, sources: impl IntoIterator<Item = (String, String)>) {
        for (uri, source) in sources {
            let file = extract_source_file(uri.clone(), source);
            self.files.insert(uri, file);
        }
        self.rebuild_source_indexes();
    }

    /// Marks `uri` as compiled with references that are not in the index: no `using` that they
    /// could need is reported as unused with confidence.
    pub fn mark_unresolved(&mut self, uri: impl Into<String>) {
        self.unresolved_files.insert(uri.into());
    }

    /// Marks `uri` as part of a project with generated sources (Razor) that are not in the index:
    /// they also use its `global using` directives.
    pub fn mark_hidden_global_usages(&mut self, uri: impl Into<String>) {
        self.hidden_global_usages.insert(uri.into());
    }

    /// Adds a namespace that projects import for all their files.
    pub fn add_project_using(&mut self, namespace: impl Into<String>) {
        self.project_usings.insert(namespace.into());
    }

    /// Adds a class generated by a source generator, known only by its name.
    pub fn add_generated_type(&mut self, namespace: &str, name: &str) {
        self.dll_names.extend(namespace.split('.').chain([name]).map(str::to_string));
        self.dll_types_by_namespace.entry(namespace.to_string()).or_default().push(IndexedType {
            name: name.to_string(),
            full_name: join_qualified(namespace, name),
            namespace: namespace.to_string(),
            generic_arity: 0,
            is_static: false,
            is_interface: false,
            is_value_type: false,
            source: TypeSource::Assembly { assembly_name: "generated".to_string() },
        });
        self.dll_namespaces.insert(namespace.to_string());
    }

    /// Removes a C# source file from the workspace index. Returns `true` if the file was present.
    pub fn remove_source_file(&mut self, uri: &str) -> bool {
        let removed = self.files.remove(uri).is_some();
        if removed {
            self.rebuild_source_indexes();
        }
        removed
    }

    /// Adds a parsed `.NET` assembly (`AssemblyMetadata`) into the workspace index.
    pub fn add_assembly(&mut self, assembly: AssemblyMetadata) {
        for ns in &assembly.namespaces {
            if !ns.is_empty() {
                self.dll_namespaces.insert(ns.clone());
            }
        }

        for ns in &assembly.namespaces {
            add_names(&mut self.dll_names, ns.split('.'));
        }
        for ty in &assembly.types {
            if !ty.namespace.is_empty() {
                self.dll_namespaces.insert(ty.namespace.clone());
            }
            add_names(&mut self.dll_names, [ty.name.as_str()]);
            add_names(&mut self.dll_names, ty.methods.iter().map(|m| member_name(&m.name)));
            add_names(&mut self.dll_names, ty.fields.iter().map(|f| f.name.as_str()));
            if ty.is_nested {
                self.dll_nested_types.insert(ty.name.clone());
            }
            let indexed = IndexedType {
                name: ty.name.clone(),
                full_name: ty.full_name.clone(),
                namespace: ty.namespace.clone(),
                generic_arity: ty.generic_arity,
                is_static: ty.is_static,
                is_interface: ty.is_interface,
                is_value_type: ty.is_value_type,
                source: TypeSource::Assembly {
                    assembly_name: assembly.name.clone(),
                },
            };
            self.dll_types_by_namespace
                .entry(ty.namespace.clone())
                .or_default()
                .push(indexed);
        }

        for (ns, ty_name, method_name) in assembly.extension_methods.iter().chain(&extension_block_members(&assembly)) {
            if !ns.is_empty() {
                self.dll_namespaces.insert(ns.clone());
            }
            self.dll_extensions_by_namespace
                .entry(ns.clone())
                .or_default()
                .push(ExtensionMethodInfo {
                    namespace: ns.clone(),
                    declaring_type: ty_name.clone(),
                    method_name: method_name.clone(),
                    return_type: None,
                    source: TypeSource::Assembly {
                        assembly_name: assembly.name.clone(),
                    },
                });
        }

        self.assemblies.push(assembly);
    }

    /// Reads, parses, and indexes a `.NET` `.dll` assembly from disk.
    pub fn add_dll_file(&mut self, path: &Path) -> Result<(), MetadataError> {
        let assembly = AssemblyMetadata::from_file(path)?;
        self.add_assembly(assembly);
        Ok(())
    }

    /// Returns the raw source text for `uri`, if indexed.
    pub fn source_text(&self, uri: &str) -> Option<&str> {
        self.files.get(uri).map(|f| f.source.as_str())
    }

    /// Returns the `LineIndex` for `uri`, if indexed.
    pub fn line_index(&self, uri: &str) -> Option<&LineIndex> {
        self.files.get(uri).map(|f| &f.line_index)
    }

    /// Returns all `using` directives extracted from `uri`.
    pub fn file_usings(&self, uri: &str) -> &[UsingDirectiveInfo] {
        self.files.get(uri).map_or(&[], |f| &f.usings)
    }

    /// Returns all declared namespaces in `uri`.
    pub fn file_namespaces(&self, uri: &str) -> &[String] {
        self.files.get(uri).map_or(&[], |f| &f.namespaces)
    }

    /// Returns all indexed `.cs` file URIs in deterministic order.
    pub fn file_uris(&self) -> Vec<&str> {
        self.files.keys().map(String::as_str).collect()
    }

    /// Returns all loaded `.NET` assemblies.
    pub fn assemblies(&self) -> &[AssemblyMetadata] {
        &self.assemblies
    }

    /// Returns `true` if `namespace` itself has types or extension methods in the index. That a
    /// longer namespace is known says nothing: another assembly can hold the types of this one.
    pub fn is_namespace_indexed(&self, namespace: &str) -> bool {
        self.source_types_by_namespace.contains_key(namespace)
            || self.dll_types_by_namespace.contains_key(namespace)
            || self.source_extensions_by_namespace.contains_key(namespace)
            || self.dll_extensions_by_namespace.contains_key(namespace)
    }

    /// Returns `true` if `namespace` or a namespace inside it is in the index.
    fn has_namespace(&self, namespace: &str) -> bool {
        self.source_namespaces.contains(namespace)
            || self.dll_namespaces.contains(namespace)
            || self.source_namespaces.iter().chain(&self.dll_namespaces).any(|ns| {
                ns.strip_prefix(namespace).is_some_and(|rest| rest.starts_with('.'))
            })
    }

    /// Returns all types declared in `namespace` across workspace `.cs` files and loaded `.dll` assemblies.
    pub fn types_in_namespace(&self, namespace: &str) -> Vec<&IndexedType> {
        let mut out = Vec::new();
        if let Some(src_types) = self.source_types_by_namespace.get(namespace) {
            out.extend(src_types.iter());
        }
        if let Some(dll_types) = self.dll_types_by_namespace.get(namespace) {
            out.extend(dll_types.iter());
        }
        out
    }

    /// Returns all extension methods exported in `namespace` across workspace `.cs` files and loaded `.dll` assemblies.
    pub fn extension_methods_in_namespace(&self, namespace: &str) -> Vec<&ExtensionMethodInfo> {
        let mut out = Vec::new();
        if let Some(src_exts) = self.source_extensions_by_namespace.get(namespace) {
            out.extend(src_exts.iter());
        }
        if let Some(dll_exts) = self.dll_extensions_by_namespace.get(namespace) {
            out.extend(dll_exts.iter());
        }
        out
    }

    /// Returns a merged snapshot of `types_by_namespace` combining `.cs` and `.dll` types.
    pub fn types_by_namespace(&self) -> BTreeMap<String, Vec<IndexedType>> {
        let mut merged: BTreeMap<String, Vec<IndexedType>> = BTreeMap::new();
        for (ns, list) in &self.source_types_by_namespace {
            merged.entry(ns.clone()).or_default().extend(list.iter().cloned());
        }
        for (ns, list) in &self.dll_types_by_namespace {
            merged.entry(ns.clone()).or_default().extend(list.iter().cloned());
        }
        merged
    }

    /// Returns a merged snapshot of `extension_methods_by_namespace` combining `.cs` and `.dll` extension methods.
    pub fn extension_methods_by_namespace(&self) -> BTreeMap<String, Vec<ExtensionMethodInfo>> {
        let mut merged: BTreeMap<String, Vec<ExtensionMethodInfo>> = BTreeMap::new();
        for (ns, list) in &self.source_extensions_by_namespace {
            merged.entry(ns.clone()).or_default().extend(list.iter().cloned());
        }
        for (ns, list) in &self.dll_extensions_by_namespace {
            merged.entry(ns.clone()).or_default().extend(list.iter().cloned());
        }
        merged
    }

    /// Iterates over every declared symbol across all `.cs` files in the workspace.
    pub fn all_symbols(&self) -> impl Iterator<Item = &Symbol> {
        self.files.values().flat_map(|f| f.symbols.iter())
    }

    /// Finds all workspace `.cs` symbols with the exact simple name `name`.
    pub fn find_symbols_by_name(&self, name: &str) -> Vec<&Symbol> {
        self.all_symbols().filter(|s| s.name == name).collect()
    }

    /// Returns all workspace declarations of the type identified by `qualified_name`
    /// (returns multiple entries for `partial` classes/structs/records/interfaces split across files).
    pub fn type_declarations(&self, qualified_name: &str) -> Vec<&Symbol> {
        let Some(entries) = self.type_declarations_by_qname.get(qualified_name) else {
            return Vec::new();
        };
        entries
            .iter()
            .filter_map(|(uri, idx)| self.files.get(uri)?.symbols.get(*idx))
            .collect()
    }

    /// Returns all members declared on `qualified_name` merged across all `partial` parts in the workspace.
    pub fn members_of_type(&self, qualified_name: &str) -> Vec<&Symbol> {
        let Some(entries) = self.members_by_type_qname.get(qualified_name) else {
            return Vec::new();
        };
        entries
            .iter()
            .filter_map(|(uri, idx)| self.files.get(uri)?.symbols.get(*idx))
            .collect()
    }

    /// Returns all known sub-namespace direct child segments under `parent_ns`.
    pub(crate) fn has_sub_namespace_child(&self, parent_ns: &str, child_segment: &str) -> bool {
        let candidate = if parent_ns.is_empty() {
            child_segment.to_string()
        } else {
            format!("{parent_ns}.{child_segment}")
        };
        self.has_namespace(&candidate)
    }

    /// Returns all `global using` directives across the workspace.
    pub(crate) fn global_usings(&self) -> Vec<&UsingDirectiveInfo> {
        self.files
            .values()
            .flat_map(|f| f.usings.iter())
            .filter(|u| u.is_global)
            .collect()
    }

    fn rebuild_source_indexes(&mut self) {
        self.source_types_by_namespace.clear();
        self.source_extensions_by_namespace.clear();
        self.source_namespaces.clear();
        self.type_declarations_by_qname.clear();
        self.members_by_type_qname.clear();
        self.source_names.clear();
        self.source_nested_types.clear();

        for (uri, file) in &self.files {
            add_names(&mut self.source_names, file.declared_names.iter().map(String::as_str));
            add_names(&mut self.source_names, file.namespaces.iter().flat_map(|ns| ns.split('.')));
            add_names(&mut self.source_names, file.symbols.iter().map(|s| strip_verbatim_prefix(&s.name)));
            for ns in &file.namespaces {
                if !ns.is_empty() {
                    self.source_namespaces.insert(ns.clone());
                }
            }
            add_names(
                &mut self.source_nested_types,
                file.types
                    .iter()
                    .filter(|t| t.full_name.len() > join_qualified(&t.namespace, &t.name).len())
                    .map(|t| strip_verbatim_prefix(&t.name)),
            );
            for ty in &file.types {
                if !ty.namespace.is_empty() {
                    self.source_namespaces.insert(ty.namespace.clone());
                }
                self.source_types_by_namespace
                    .entry(ty.namespace.clone())
                    .or_default()
                    .push(ty.clone());
            }
            for ext in &file.extension_methods {
                if !ext.namespace.is_empty() {
                    self.source_namespaces.insert(ext.namespace.clone());
                }
                self.source_extensions_by_namespace
                    .entry(ext.namespace.clone())
                    .or_default()
                    .push(ext.clone());
            }
            for (idx, sym) in file.symbols.iter().enumerate() {
                if sym.kind.is_type() {
                    self.type_declarations_by_qname
                        .entry(sym.qualified_name.clone())
                        .or_default()
                        .push((uri.clone(), idx));
                }
                if let Some(container) = &sym.container
                    && (sym.kind.is_member()
                        || sym.kind.is_type()
                        || sym.kind == SymbolKind::Parameter)
                {
                    self.members_by_type_qname
                        .entry(container.clone())
                        .or_default()
                        .push((uri.clone(), idx));
                }
            }
        }
    }
}

/// Adds `names` to `set`, allocating only for new ones.
fn add_names<'a>(set: &mut HashSet<String>, names: impl IntoIterator<Item = &'a str>) {
    for name in names {
        if !name.is_empty() && !set.contains(name) {
            set.insert(name.to_string());
        }
    }
}

/// The C# name of a metadata method: the property or event for an accessor.
pub(crate) fn member_name(method: &str) -> &str {
    ["get_", "set_", "add_", "remove_"].iter().find_map(|p| method.strip_prefix(p)).unwrap_or(method)
}

/// The members of the C# 14 `extension` blocks of an assembly, in the form of its
/// `extension_methods`. The compiler emits them as static methods of the enclosing class, without
/// `ExtensionAttribute` for properties, operators and static members, and describes the blocks in
/// nested types named `<G>$...`.
fn extension_block_members(assembly: &AssemblyMetadata) -> Vec<(String, String, String)> {
    let containers: HashSet<&str> = assembly
        .types
        .iter()
        .filter(|ty| ty.name.starts_with("<G>$"))
        .filter_map(|ty| ty.full_name.rsplit_once(['+', '.']).map(|(container, _)| container))
        .collect();
    let mut out = Vec::new();
    for ty in assembly.types.iter().filter(|ty| containers.contains(ty.full_name.as_str())) {
        for method in ty.methods.iter().filter(|m| m.is_static) {
            let name = if method.name.starts_with("op_") { EXTENSION_OPERATOR } else { member_name(&method.name) };
            out.push((ty.namespace.clone(), ty.name.clone(), name.to_string()));
        }
    }
    out
}

/// The `method_name` of an extension operator: any expression can use one.
pub(crate) const EXTENSION_OPERATOR: &str = "operator";

// =============================================================================
// CST -> SourceFile extraction
// =============================================================================

fn extract_source_file(uri: String, source: String) -> SourceFile {
    let parse_result = parse(&source);
    let line_index = LineIndex::new(&source);
    let conditional_ranges = extract_conditional_ranges(parse_result.syntax(), source.len());
    let mut extractor = FileExtractor {
        uri: uri.clone(),
        line_index: &line_index,
        namespaces: Vec::new(),
        usings: Vec::new(),
        symbols: Vec::new(),
        types: Vec::new(),
        extension_methods: Vec::new(),
        partial_stubs: HashSet::new(),
    };

    let root = parse_result.syntax();
    let declared_names = extract_declared_names(root);
    let type_parameters = root
        .descendants()
        .filter(|n| n.kind() == SyntaxKind::TypeParameterList)
        .flat_map(|n| n.child_tokens())
        .filter(|t| is_ident_like_token(t))
        .map(|t| strip_verbatim_prefix(&t.text).to_string())
        .collect();
    extractor.visit_container(root, "", &[], Some(root.trimmed_range()));

    let FileExtractor {
        namespaces,
        usings,
        symbols,
        types,
        extension_methods,
        partial_stubs,
        ..
    } = extractor;

    SourceFile {
        uri,
        source,
        parse: parse_result,
        line_index,
        namespaces,
        usings,
        symbols,
        types,
        extension_methods,
        conditional_ranges,
        declared_names,
        type_parameters,
        partial_stubs,
    }
}

/// Every identifier in a position that declares a name: after a type (`Foo x`, `List<int> x`,
/// `int[] x`, `var x`), in a parenthesized designation or parameter list (`(a, b)`), or before
/// `=`, `:` or `=>`. Positions that only might declare one count too.
fn extract_declared_names(root: &SyntaxNode) -> HashSet<String> {
    let mut names = HashSet::new();
    let tokens: Vec<&SyntaxToken> = root.tokens().collect();
    for (i, tok) in tokens.iter().enumerate() {
        if !is_ident_like_token(tok) {
            continue;
        }
        let after_type = i.checked_sub(1).is_some_and(|p| {
            let prev = tokens[p];
            is_ident_like_token(prev)
                || matches!(prev.text.as_str(), ">" | ">>" | "]" | "?" | "*")
                || (prev.text == ")" && !tok.has_leading_newline())
                || (prev.kind == SyntaxKind::Keyword && is_predefined_type(&prev.text))
        });
        let before = tokens.get(i + 1).is_some_and(|next| matches!(next.text.as_str(), "=" | ":" | "=>"));
        if after_type || before {
            let name = strip_verbatim_prefix(&tok.text);
            if !names.contains(name) {
                names.insert(name.to_string());
            }
        }
    }
    names
}

fn is_predefined_type(text: &str) -> bool {
    matches!(
        text,
        "bool" | "byte" | "sbyte" | "short" | "ushort" | "int" | "uint" | "long" | "ulong" | "char" | "float"
            | "double" | "decimal" | "string" | "object" | "void"
    )
}

fn extract_conditional_ranges(root: &SyntaxNode, source_len: usize) -> Vec<TextRange> {
    let mut ranges = Vec::new();
    let mut if_stack: Vec<usize> = Vec::new();

    for tok in root.tokens() {
        for trivia in tok.leading_trivia.iter().chain(tok.trailing_trivia.iter()) {
            if trivia.kind != SyntaxKind::PreprocessorDirective {
                continue;
            }
            let Some(keyword) = preprocessor_directive_keyword(&trivia.text) else {
                continue;
            };
            match keyword {
                "if" => if_stack.push(trivia.range.start),
                "endif" => {
                    if let Some(start) = if_stack.pop()
                        && if_stack.is_empty()
                    {
                        ranges.push(TextRange::new(start, trivia.range.end));
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(&start) = if_stack.first() {
        ranges.push(TextRange::new(start, source_len));
    }
    ranges
}

fn preprocessor_directive_keyword(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix('#')?.trim_start();
    let end = rest
        .bytes()
        .position(|b| !b.is_ascii_alphabetic())
        .unwrap_or(rest.len());
    if end == 0 {
        None
    } else {
        Some(&rest[..end])
    }
}

struct FileExtractor<'a> {
    uri: String,
    line_index: &'a LineIndex,
    namespaces: Vec<String>,
    usings: Vec<UsingDirectiveInfo>,
    symbols: Vec<Symbol>,
    types: Vec<IndexedType>,
    extension_methods: Vec<ExtensionMethodInfo>,
    partial_stubs: HashSet<TextRange>,
}

impl<'a> FileExtractor<'a> {
    fn visit_container(
        &mut self,
        node: &SyntaxNode,
        current_ns: &str,
        enclosing_types: &[String],
        scope_range: Option<TextRange>,
    ) {
        for child in node.child_nodes() {
            match child.kind() {
                SyntaxKind::UsingDirective => {
                    if let Some(info) = self.extract_using(child, current_ns) {
                        self.usings.push(info);
                    }
                }
                SyntaxKind::FileScopedNamespaceDeclaration | SyntaxKind::NamespaceDeclaration => {
                    let ns_part = extract_namespace_name(child);
                    let full_ns = join_qualified(current_ns, &ns_part);
                    if !full_ns.is_empty() && !self.namespaces.contains(&full_ns) {
                        self.namespaces.push(full_ns.clone());
                    }
                    self.visit_container(child, &full_ns, enclosing_types, Some(child.trimmed_range()));
                }
                SyntaxKind::ClassDeclaration
                | SyntaxKind::StructDeclaration
                | SyntaxKind::RecordDeclaration
                | SyntaxKind::InterfaceDeclaration
                | SyntaxKind::EnumDeclaration
                | SyntaxKind::DelegateDeclaration => {
                    self.extract_type_declaration(child, current_ns, enclosing_types);
                }
                // Top-level statements (C# 9+)
                kind if kind.is_statement() => {
                    self.extract_statement_symbols(child, current_ns, enclosing_types, None, scope_range);
                }
                _ => {}
            }
        }
    }

    fn extract_using(&self, node: &SyntaxNode, enclosing_ns: &str) -> Option<UsingDirectiveInfo> {
        let mut is_global = false;
        let mut is_static = false;
        let mut alias: Option<String> = None;
        let mut target = String::new();

        let children = node.children();
        let mut i = 0;
        while i < children.len() {
            match &children[i] {
                SyntaxElement::Token(tok) if tok.is_keyword("global") => {
                    is_global = true;
                }
                SyntaxElement::Token(tok) if tok.is_keyword("using") || tok.is_keyword("unsafe") => {}
                SyntaxElement::Token(tok) if tok.is_keyword("static") => {
                    is_static = true;
                }
                SyntaxElement::Token(tok) if tok.kind == SyntaxKind::Semicolon => break,
                SyntaxElement::Token(tok)
                    if is_ident_like_token(tok)
                        && matches!(
                            children.get(i + 1),
                            Some(SyntaxElement::Token(eq)) if eq.text == "="
                        ) =>
                {
                    alias = Some(tok.text.clone());
                    i += 1; // skip '='
                }
                elem => {
                    if target.is_empty() {
                        target = clean_name_or_type(elem);
                    }
                }
            }
            i += 1;
        }

        let target = target.strip_prefix("global::").unwrap_or(&target).to_string();
        if target.is_empty() {
            return None;
        }

        let kind = if let Some(alias_name) = alias {
            UsingKind::Alias { alias: alias_name }
        } else if is_static {
            UsingKind::Static
        } else {
            UsingKind::Namespace
        };

        let range = node.trimmed_range();
        let (line, column) = self.line_index.line_col_one_based(range.start);

        Some(UsingDirectiveInfo {
            target,
            kind,
            is_global,
            range,
            line,
            column,
            directive_text: node.trimmed_text(),
            enclosing_namespace: enclosing_ns.to_string(),
        })
    }

    fn extract_type_declaration(
        &mut self,
        node: &SyntaxNode,
        current_ns: &str,
        enclosing_types: &[String],
    ) {
        let kind = match node.kind() {
            SyntaxKind::ClassDeclaration => SymbolKind::Class,
            SyntaxKind::StructDeclaration => SymbolKind::Struct,
            SyntaxKind::RecordDeclaration => SymbolKind::Record,
            SyntaxKind::InterfaceDeclaration => SymbolKind::Interface,
            SyntaxKind::EnumDeclaration => SymbolKind::Enum,
            SyntaxKind::DelegateDeclaration => SymbolKind::Delegate,
            _ => return,
        };

        let is_static = has_modifier(node, "static");
        let (name_tok, return_type) = if kind == SymbolKind::Delegate {
            extract_delegate_name_and_return(node)
        } else {
            (extract_type_name_token(node), None)
        };

        let Some(name_tok) = name_tok else {
            return;
        };
        let type_name = name_tok.text.clone();
        let generic_arity = node
            .first_child_by_kind(SyntaxKind::TypeParameterList)
            .map_or(0, count_type_parameters);

        let container = build_container_name(current_ns, enclosing_types);
        let qualified_name = match &container {
            Some(c) => format!("{c}.{type_name}"),
            None => type_name.clone(),
        };

        let range = node.trimmed_range();
        let selection_range = name_tok.range;
        let signature_preview = header_preview(node);

        let is_value_type = matches!(kind, SymbolKind::Struct | SymbolKind::Enum)
            || (kind == SymbolKind::Record && has_direct_keyword(node, "struct"));

        self.types.push(IndexedType {
            name: type_name.clone(),
            full_name: qualified_name.clone(),
            namespace: current_ns.to_string(),
            generic_arity,
            is_static,
            is_interface: kind == SymbolKind::Interface,
            is_value_type,
            source: TypeSource::Workspace {
                uri: self.uri.clone(),
                range: selection_range,
            },
        });

        self.symbols.push(Symbol {
            name: type_name.clone(),
            qualified_name: qualified_name.clone(),
            namespace: current_ns.to_string(),
            kind,
            uri: self.uri.clone(),
            range,
            selection_range,
            signature_preview,
            is_static,
            is_extension: false,
            declared_type: return_type,
            container,
            scope_range: None,
        });

        let mut next_enclosing = enclosing_types.to_vec();
        next_enclosing.push(type_name.clone());

        // Primary constructor parameters (records, C# 12 classes/structs) or delegate parameters.
        if let Some(param_list) = node.first_child_by_kind(SyntaxKind::ParameterList) {
            let param_kind = if kind == SymbolKind::Record {
                // Record positional parameters act as both parameters and public properties.
                SymbolKind::Property
            } else {
                SymbolKind::Parameter
            };
            self.extract_parameters(
                param_list,
                current_ns,
                &qualified_name,
                Some(range),
                param_kind,
            );
        }

        // Members & nested types.
        for child in node.child_nodes() {
            match child.kind() {
                SyntaxKind::ClassDeclaration
                | SyntaxKind::StructDeclaration
                | SyntaxKind::RecordDeclaration
                | SyntaxKind::InterfaceDeclaration
                | SyntaxKind::EnumDeclaration
                | SyntaxKind::DelegateDeclaration => {
                    self.extract_type_declaration(child, current_ns, &next_enclosing);
                }
                SyntaxKind::MethodDeclaration => {
                    self.extract_method(child, current_ns, &next_enclosing, &qualified_name);
                }
                SyntaxKind::ConstructorDeclaration => {
                    self.extract_constructor(child, current_ns, &next_enclosing, &qualified_name);
                }
                SyntaxKind::PropertyDeclaration => {
                    self.extract_property(child, current_ns, &next_enclosing, &qualified_name);
                }
                SyntaxKind::FieldDeclaration => {
                    self.extract_field(child, current_ns, &qualified_name);
                }
                SyntaxKind::EventDeclaration => {
                    self.extract_event(child, current_ns, &qualified_name);
                }
                SyntaxKind::ExtensionDeclaration => {
                    self.extract_extension_block(child, current_ns, &type_name);
                }
                SyntaxKind::EnumMemberDeclaration => {
                    self.extract_enum_member(child, current_ns, &type_name, &qualified_name);
                }
                _ => {}
            }
        }
    }

    /// The members of a C# 14 `extension(...) { }` block.
    fn extract_extension_block(&mut self, node: &SyntaxNode, current_ns: &str, declaring_type: &str) {
        for member in node.child_nodes() {
            let (name, range) = match member.kind() {
                SyntaxKind::OperatorDeclaration => (EXTENSION_OPERATOR.to_string(), member.trimmed_range()),
                SyntaxKind::MethodDeclaration | SyntaxKind::PropertyDeclaration => {
                    match extract_typed_member_header(member) {
                        Some((_, name)) => (strip_verbatim_prefix(&name.text).to_string(), name.range),
                        None => continue,
                    }
                }
                _ => continue,
            };
            self.extension_methods.push(ExtensionMethodInfo {
                namespace: current_ns.to_string(),
                declaring_type: declaring_type.to_string(),
                method_name: name,
                return_type: None,
                source: TypeSource::Workspace { uri: self.uri.clone(), range },
            });
        }
    }

    fn extract_method(
        &mut self,
        node: &SyntaxNode,
        current_ns: &str,
        enclosing_types: &[String],
        enclosing_type_qname: &str,
    ) {
        let is_static = has_modifier(node, "static");
        let Some((ret_ty, name_tok)) = extract_typed_member_header(node) else {
            return;
        };

        let method_name = name_tok.text.clone();
        let qualified_name = format!("{enclosing_type_qname}.{method_name}");
        let range = node.trimmed_range();
        let selection_range = name_tok.range;
        let signature_preview = header_preview(node);

        let param_list = node.first_child_by_kind(SyntaxKind::ParameterList);
        let is_extension = is_static && param_list.is_some_and(first_parameter_has_this);
        let is_partial_stub = has_modifier(node, "partial")
            && node.first_child_by_kind(SyntaxKind::Block).is_none()
            && node
                .first_child_by_kind(SyntaxKind::ArrowExpressionClause)
                .is_none();
        if is_partial_stub {
            self.partial_stubs.insert(selection_range);
        }

        if is_extension {
            let declaring_type = enclosing_types.last().cloned().unwrap_or_default();
            self.extension_methods.push(ExtensionMethodInfo {
                namespace: current_ns.to_string(),
                declaring_type,
                method_name: method_name.clone(),
                return_type: Some(ret_ty.clone()),
                source: TypeSource::Workspace {
                    uri: self.uri.clone(),
                    range: selection_range,
                },
            });
        }

        self.symbols.push(Symbol {
            name: method_name,
            qualified_name: qualified_name.clone(),
            namespace: current_ns.to_string(),
            kind: SymbolKind::Method,
            uri: self.uri.clone(),
            range,
            selection_range,
            signature_preview,
            is_static,
            is_extension,
            declared_type: Some(ret_ty),
            container: Some(enclosing_type_qname.to_string()),
            scope_range: None,
        });

        if let Some(params) = param_list {
            self.extract_parameters(
                params,
                current_ns,
                &qualified_name,
                Some(range),
                SymbolKind::Parameter,
            );
        }

        self.extract_body_locals(node, current_ns, enclosing_types, &qualified_name, range);
    }

    fn extract_constructor(
        &mut self,
        node: &SyntaxNode,
        current_ns: &str,
        enclosing_types: &[String],
        enclosing_type_qname: &str,
    ) {
        let is_static = has_modifier(node, "static");
        let Some(name_tok) = extract_first_non_modifier_ident(node) else {
            return;
        };

        let ctor_name = name_tok.text.clone();
        let qualified_name = format!("{enclosing_type_qname}.{ctor_name}");
        let range = node.trimmed_range();
        let selection_range = name_tok.range;
        let signature_preview = header_preview(node);

        self.symbols.push(Symbol {
            name: ctor_name.clone(),
            qualified_name: qualified_name.clone(),
            namespace: current_ns.to_string(),
            kind: SymbolKind::Constructor,
            uri: self.uri.clone(),
            range,
            selection_range,
            signature_preview,
            is_static,
            is_extension: false,
            declared_type: Some(ctor_name),
            container: Some(enclosing_type_qname.to_string()),
            scope_range: None,
        });

        if let Some(params) = node.first_child_by_kind(SyntaxKind::ParameterList) {
            self.extract_parameters(
                params,
                current_ns,
                &qualified_name,
                Some(range),
                SymbolKind::Parameter,
            );
        }

        self.extract_body_locals(node, current_ns, enclosing_types, &qualified_name, range);
    }

    fn extract_property(
        &mut self,
        node: &SyntaxNode,
        current_ns: &str,
        enclosing_types: &[String],
        enclosing_type_qname: &str,
    ) {
        let is_static = has_modifier(node, "static");
        let Some((prop_ty, name_tok)) = extract_typed_member_header(node) else {
            return;
        };

        let prop_name = name_tok.text.clone();
        let qualified_name = format!("{enclosing_type_qname}.{prop_name}");
        let range = node.trimmed_range();
        let selection_range = name_tok.range;
        let signature_preview = compact_whitespace(&node.trimmed_text());

        if has_modifier(node, "partial")
            && node
                .first_child_by_kind(SyntaxKind::ArrowExpressionClause)
                .is_none()
        {
            let all_accessors_bodyless = node
                .first_child_by_kind(SyntaxKind::AccessorList)
                .is_some_and(|list| {
                    list.children_by_kind(SyntaxKind::AccessorDeclaration)
                        .all(|acc| {
                            acc.first_child_by_kind(SyntaxKind::Block).is_none()
                                && acc
                                    .first_child_by_kind(SyntaxKind::ArrowExpressionClause)
                                    .is_none()
                        })
                });
            if all_accessors_bodyless {
                self.partial_stubs.insert(selection_range);
            }
        }

        self.symbols.push(Symbol {
            name: prop_name,
            qualified_name: qualified_name.clone(),
            namespace: current_ns.to_string(),
            kind: SymbolKind::Property,
            uri: self.uri.clone(),
            range,
            selection_range,
            signature_preview: truncate_preview(&signature_preview),
            is_static,
            is_extension: false,
            declared_type: Some(prop_ty),
            container: Some(enclosing_type_qname.to_string()),
            scope_range: None,
        });

        if let Some(accessors) = node.first_child_by_kind(SyntaxKind::AccessorList) {
            for acc in accessors.children_by_kind(SyntaxKind::AccessorDeclaration) {
                self.extract_body_locals(
                    acc,
                    current_ns,
                    enclosing_types,
                    &qualified_name,
                    acc.trimmed_range(),
                );
            }
        }
    }

    fn extract_field(
        &mut self,
        node: &SyntaxNode,
        current_ns: &str,
        enclosing_type_qname: &str,
    ) {
        let is_static = has_modifier(node, "static") || has_modifier(node, "const");
        let range = node.trimmed_range();
        let preview = compact_whitespace(&node.trimmed_text());

        let mut children_iter = node.children().iter().peekable();
        // Skip attributes and modifiers.
        while let Some(elem) = children_iter.peek() {
            match elem {
                SyntaxElement::Node(n) if n.kind() == SyntaxKind::AttributeList => {
                    children_iter.next();
                }
                SyntaxElement::Token(t) if is_member_modifier_token(t) => {
                    children_iter.next();
                }
                _ => break,
            }
        }

        let Some(type_elem) = children_iter.next() else {
            return;
        };
        let field_ty = clean_name_or_type(type_elem);

        // Extract one or more declarators: `a = 1, b = 2;`
        let mut expect_name = true;
        for elem in children_iter {
            match elem {
                SyntaxElement::Token(tok) if tok.kind == SyntaxKind::Comma => {
                    expect_name = true;
                }
                SyntaxElement::Token(tok) if tok.kind == SyntaxKind::Semicolon => break,
                SyntaxElement::Token(tok) if expect_name && is_ident_like_token(tok) => {
                    expect_name = false;
                    let field_name = tok.text.clone();
                    self.symbols.push(Symbol {
                        name: field_name.clone(),
                        qualified_name: format!("{enclosing_type_qname}.{field_name}"),
                        namespace: current_ns.to_string(),
                        kind: SymbolKind::Field,
                        uri: self.uri.clone(),
                        range,
                        selection_range: tok.range,
                        signature_preview: truncate_preview(&preview),
                        is_static,
                        is_extension: false,
                        declared_type: Some(field_ty.clone()),
                        container: Some(enclosing_type_qname.to_string()),
                        scope_range: None,
                    });
                }
                SyntaxElement::Node(n) if expect_name && n.kind() == SyntaxKind::QualifiedName => {
                    expect_name = false;
                    if let Some(tok) = last_ident_token(n) {
                        let field_name = tok.text.clone();
                        self.symbols.push(Symbol {
                            name: field_name.clone(),
                            qualified_name: format!("{enclosing_type_qname}.{field_name}"),
                            namespace: current_ns.to_string(),
                            kind: SymbolKind::Field,
                            uri: self.uri.clone(),
                            range,
                            selection_range: tok.range,
                            signature_preview: truncate_preview(&preview),
                            is_static,
                            is_extension: false,
                            declared_type: Some(field_ty.clone()),
                            container: Some(enclosing_type_qname.to_string()),
                            scope_range: None,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    fn extract_event(
        &mut self,
        node: &SyntaxNode,
        current_ns: &str,
        enclosing_type_qname: &str,
    ) {
        let is_static = has_modifier(node, "static");
        let range = node.trimmed_range();
        let preview = header_preview(node);

        let mut iter = node.children().iter().peekable();
        while let Some(elem) = iter.peek() {
            match elem {
                SyntaxElement::Node(n) if n.kind() == SyntaxKind::AttributeList => {
                    iter.next();
                }
                SyntaxElement::Token(t)
                    if is_member_modifier_token(t) || t.is_keyword("event") =>
                {
                    iter.next();
                }
                _ => break,
            }
        }
        let Some(type_elem) = iter.next() else {
            return;
        };
        let event_ty = clean_name_or_type(type_elem);
        let Some(name_elem) = iter.next() else {
            return;
        };
        let Some(name_tok) = rightmost_ident_token(name_elem) else {
            return;
        };

        let event_name = name_tok.text.clone();
        self.symbols.push(Symbol {
            name: event_name.clone(),
            qualified_name: format!("{enclosing_type_qname}.{event_name}"),
            namespace: current_ns.to_string(),
            kind: SymbolKind::Event,
            uri: self.uri.clone(),
            range,
            selection_range: name_tok.range,
            signature_preview: preview,
            is_static,
            is_extension: false,
            declared_type: Some(event_ty),
            container: Some(enclosing_type_qname.to_string()),
            scope_range: None,
        });
    }

    fn extract_enum_member(
        &mut self,
        node: &SyntaxNode,
        current_ns: &str,
        enum_name: &str,
        enclosing_type_qname: &str,
    ) {
        let Some(name_tok) = node
            .child_tokens()
            .find(|t| is_ident_like_token(t))
        else {
            return;
        };
        let member_name = name_tok.text.clone();
        self.symbols.push(Symbol {
            name: member_name.clone(),
            qualified_name: format!("{enclosing_type_qname}.{member_name}"),
            namespace: current_ns.to_string(),
            kind: SymbolKind::EnumMember,
            uri: self.uri.clone(),
            range: node.trimmed_range(),
            selection_range: name_tok.range,
            signature_preview: format!("{enum_name}.{member_name}"),
            is_static: true,
            is_extension: false,
            declared_type: Some(enum_name.to_string()),
            container: Some(enclosing_type_qname.to_string()),
            scope_range: None,
        });
    }

    fn extract_parameters(
        &mut self,
        param_list: &SyntaxNode,
        current_ns: &str,
        owner_qname: &str,
        scope_range: Option<TextRange>,
        kind: SymbolKind,
    ) {
        for param in param_list.children_by_kind(SyntaxKind::Parameter) {
            let mut iter = param.children().iter().peekable();
            while let Some(elem) = iter.peek() {
                match elem {
                    SyntaxElement::Node(n) if n.kind() == SyntaxKind::AttributeList => {
                        iter.next();
                    }
                    SyntaxElement::Token(t) if is_param_modifier_token(t) => {
                        iter.next();
                    }
                    _ => break,
                }
            }

            let Some(first) = iter.next() else {
                continue;
            };
            let second = iter.next();

            let (param_ty, name_tok) = match second {
                Some(SyntaxElement::Token(tok)) if is_ident_like_token(tok) => {
                    (Some(clean_name_or_type(first)), tok)
                }
                _ => match first {
                    SyntaxElement::Token(tok) if is_ident_like_token(tok) => (None, tok),
                    _ => continue,
                },
            };

            let name = name_tok.text.clone();
            let preview = compact_whitespace(&param.trimmed_text());
            self.symbols.push(Symbol {
                name: name.clone(),
                qualified_name: format!("{owner_qname}.{name}"),
                namespace: current_ns.to_string(),
                kind,
                uri: self.uri.clone(),
                range: param.trimmed_range(),
                selection_range: name_tok.range,
                signature_preview: preview,
                is_static: false,
                is_extension: false,
                declared_type: param_ty,
                container: Some(owner_qname.to_string()),
                scope_range,
            });
        }
    }

    fn extract_body_locals(
        &mut self,
        owner_node: &SyntaxNode,
        current_ns: &str,
        enclosing_types: &[String],
        owner_qname: &str,
        owner_range: TextRange,
    ) {
        for child in owner_node.child_nodes() {
            if matches!(
                child.kind(),
                SyntaxKind::Block | SyntaxKind::ArrowExpressionClause
            ) {
                self.extract_statement_symbols(
                    child,
                    current_ns,
                    enclosing_types,
                    Some(owner_qname),
                    Some(owner_range),
                );
            }
        }
    }

    fn extract_statement_symbols(
        &mut self,
        node: &SyntaxNode,
        current_ns: &str,
        enclosing_types: &[String],
        owner_qname: Option<&str>,
        scope_range: Option<TextRange>,
    ) {
        let effective_scope = if node.kind() == SyntaxKind::Block {
            Some(node.trimmed_range())
        } else {
            scope_range
        };

        match node.kind() {
            SyntaxKind::LocalDeclarationStatement => {
                self.extract_local_declaration_elements(
                    node.children(),
                    node.trimmed_range(),
                    current_ns,
                    owner_qname,
                    effective_scope,
                );
            }
            SyntaxKind::UsingStatement | SyntaxKind::ForStatement | SyntaxKind::FixedStatement => {
                // May contain an inline local declaration inside `using var x = ...;` or `for (int i = 0; ...)`.
                self.extract_inline_local_declaration(
                    node,
                    current_ns,
                    owner_qname,
                    Some(node.trimmed_range()),
                );
                for child in node.child_nodes() {
                    if child.kind().is_statement() {
                        self.extract_statement_symbols(
                            child,
                            current_ns,
                            enclosing_types,
                            owner_qname,
                            Some(node.trimmed_range()),
                        );
                    }
                }
            }
            SyntaxKind::ForEachStatement => {
                self.extract_foreach_local(node, current_ns, owner_qname);
                for child in node.child_nodes() {
                    if child.kind().is_statement() {
                        self.extract_statement_symbols(
                            child,
                            current_ns,
                            enclosing_types,
                            owner_qname,
                            Some(node.trimmed_range()),
                        );
                    }
                }
            }
            SyntaxKind::CatchClause => {
                self.extract_catch_local(node, current_ns, owner_qname);
                for child in node.child_nodes() {
                    if child.kind().is_statement() {
                        self.extract_statement_symbols(
                            child,
                            current_ns,
                            enclosing_types,
                            owner_qname,
                            Some(node.trimmed_range()),
                        );
                    }
                }
            }
            SyntaxKind::LocalFunctionStatement => {
                self.extract_local_function(
                    node,
                    current_ns,
                    enclosing_types,
                    owner_qname,
                    effective_scope,
                );
            }
            _ => {
                for child in node.child_nodes() {
                    if child.kind().is_statement()
                        || matches!(
                            child.kind(),
                            SyntaxKind::ElseClause
                                | SyntaxKind::SwitchSection
                                | SyntaxKind::CatchClause
                                | SyntaxKind::FinallyClause
                                | SyntaxKind::ArrowExpressionClause
                        )
                    {
                        self.extract_statement_symbols(
                            child,
                            current_ns,
                            enclosing_types,
                            owner_qname,
                            effective_scope,
                        );
                    }
                }
            }
        }
    }

    fn extract_local_declaration_elements(
        &mut self,
        elements: &[SyntaxElement],
        decl_range: TextRange,
        current_ns: &str,
        owner_qname: Option<&str>,
        scope_range: Option<TextRange>,
    ) {
        let mut iter = elements.iter().peekable();
        while let Some(SyntaxElement::Token(tok)) = iter.peek() {
            if tok.kind.is_keyword()
                && matches!(
                    tok.text.as_str(),
                    "const" | "ref" | "readonly" | "scoped" | "await" | "using"
                )
            {
                iter.next();
            } else {
                break;
            }
        }

        let Some(type_elem) = iter.next() else {
            return;
        };
        let declared_ty = clean_name_or_type(type_elem);
        if declared_ty.is_empty() {
            return;
        }

        let mut expect_name = true;
        for elem in iter {
            match elem {
                SyntaxElement::Token(tok) if tok.kind == SyntaxKind::Comma => {
                    expect_name = true;
                }
                SyntaxElement::Token(tok)
                    if tok.kind == SyntaxKind::Semicolon || tok.kind == SyntaxKind::CloseParen =>
                {
                    break;
                }
                SyntaxElement::Token(tok) if expect_name && is_ident_like_token(tok) => {
                    expect_name = false;
                    let name = tok.text.clone();
                    let qualified_name = match owner_qname {
                        Some(owner) => format!("{owner}.{name}"),
                        None => name.clone(),
                    };
                    self.symbols.push(Symbol {
                        name: name.clone(),
                        qualified_name,
                        namespace: current_ns.to_string(),
                        kind: SymbolKind::LocalVariable,
                        uri: self.uri.clone(),
                        range: decl_range,
                        selection_range: tok.range,
                        signature_preview: format!("{declared_ty} {name}"),
                        is_static: false,
                        is_extension: false,
                        declared_type: Some(declared_ty.clone()),
                        container: owner_qname.map(str::to_string),
                        scope_range,
                    });
                }
                _ => {}
            }
        }
    }

    fn extract_inline_local_declaration(
        &mut self,
        node: &SyntaxNode,
        current_ns: &str,
        owner_qname: Option<&str>,
        scope_range: Option<TextRange>,
    ) {
        let children = node.children();
        // Case 1: `using var x = expr;` (no parens)
        let has_open_paren = children
            .iter()
            .any(|c| matches!(c, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen));

        let slice = if has_open_paren {
            let start = children
                .iter()
                .position(|c| matches!(c, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen))
                .map_or(0, |p| p + 1);
            let end = children[start..]
                .iter()
                .position(|c| {
                    matches!(
                        c,
                        SyntaxElement::Token(t)
                            if t.kind == SyntaxKind::Semicolon || t.kind == SyntaxKind::CloseParen
                    )
                })
                .map_or(children.len(), |p| start + p);
            &children[start..end]
        } else {
            children
        };

        // Ensure this actually looks like `<type> <ident>` (not `using (expr)`).
        if looks_like_inline_decl_slice(slice) {
            // For C# 8 `using var x = ...;` (no parens), the variable is scoped to the enclosing block!
            let effective_scope = if has_open_paren {
                scope_range
            } else {
                None
            };
            self.extract_local_declaration_elements(
                slice,
                node.trimmed_range(),
                current_ns,
                owner_qname,
                effective_scope.or(scope_range),
            );
        }
    }

    fn extract_foreach_local(
        &mut self,
        node: &SyntaxNode,
        current_ns: &str,
        owner_qname: Option<&str>,
    ) {
        let children = node.children();
        let Some(open_idx) = children
            .iter()
            .position(|c| matches!(c, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen))
        else {
            return;
        };
        let Some(in_idx) = children[open_idx + 1..]
            .iter()
            .position(|c| matches!(c, SyntaxElement::Token(t) if t.is_keyword("in")))
            .map(|p| open_idx + 1 + p)
        else {
            return;
        };

        let header = &children[open_idx + 1..in_idx];
        let mut idx = 0;
        while idx < header.len() {
            if matches!(&header[idx], SyntaxElement::Token(t) if t.is_keyword("ref") || t.is_keyword("readonly"))
            {
                idx += 1;
            } else {
                break;
            }
        }
        if idx + 1 >= header.len() {
            return;
        }
        let declared_ty = clean_name_or_type(&header[idx]);
        if let SyntaxElement::Token(name_tok) = &header[idx + 1]
            && is_ident_like_token(name_tok)
        {
            let name = name_tok.text.clone();
            let qualified_name = match owner_qname {
                Some(owner) => format!("{owner}.{name}"),
                None => name.clone(),
            };
            self.symbols.push(Symbol {
                name: name.clone(),
                qualified_name,
                namespace: current_ns.to_string(),
                kind: SymbolKind::LocalVariable,
                uri: self.uri.clone(),
                range: node.trimmed_range(),
                selection_range: name_tok.range,
                signature_preview: format!("{declared_ty} {name}"),
                is_static: false,
                is_extension: false,
                declared_type: Some(declared_ty),
                container: owner_qname.map(str::to_string),
                scope_range: Some(node.trimmed_range()),
            });
        }
    }

    fn extract_catch_local(
        &mut self,
        node: &SyntaxNode,
        current_ns: &str,
        owner_qname: Option<&str>,
    ) {
        let children = node.children();
        let Some(open_idx) = children
            .iter()
            .position(|c| matches!(c, SyntaxElement::Token(t) if t.kind == SyntaxKind::OpenParen))
        else {
            return;
        };
        let Some(close_idx) = children[open_idx + 1..]
            .iter()
            .position(|c| matches!(c, SyntaxElement::Token(t) if t.kind == SyntaxKind::CloseParen))
            .map(|p| open_idx + 1 + p)
        else {
            return;
        };
        let header = &children[open_idx + 1..close_idx];
        if header.len() >= 2
            && let SyntaxElement::Token(name_tok) = &header[1]
            && is_ident_like_token(name_tok)
        {
            let exc_ty = clean_name_or_type(&header[0]);
            let name = name_tok.text.clone();
            let qualified_name = match owner_qname {
                Some(owner) => format!("{owner}.{name}"),
                None => name.clone(),
            };
            self.symbols.push(Symbol {
                name: name.clone(),
                qualified_name,
                namespace: current_ns.to_string(),
                kind: SymbolKind::LocalVariable,
                uri: self.uri.clone(),
                range: node.trimmed_range(),
                selection_range: name_tok.range,
                signature_preview: format!("{exc_ty} {name}"),
                is_static: false,
                is_extension: false,
                declared_type: Some(exc_ty),
                container: owner_qname.map(str::to_string),
                scope_range: Some(node.trimmed_range()),
            });
        }
    }

    fn extract_local_function(
        &mut self,
        node: &SyntaxNode,
        current_ns: &str,
        enclosing_types: &[String],
        owner_qname: Option<&str>,
        scope_range: Option<TextRange>,
    ) {
        let is_static = has_modifier(node, "static");
        let Some((ret_ty, name_tok)) = extract_typed_member_header(node) else {
            return;
        };
        let func_name = name_tok.text.clone();
        let qualified_name = match owner_qname {
            Some(owner) => format!("{owner}.{func_name}"),
            None => func_name.clone(),
        };
        let range = node.trimmed_range();

        self.symbols.push(Symbol {
            name: func_name,
            qualified_name: qualified_name.clone(),
            namespace: current_ns.to_string(),
            kind: SymbolKind::LocalFunction,
            uri: self.uri.clone(),
            range,
            selection_range: name_tok.range,
            signature_preview: header_preview(node),
            is_static,
            is_extension: false,
            declared_type: Some(ret_ty),
            container: owner_qname.map(str::to_string),
            scope_range,
        });

        if let Some(params) = node.first_child_by_kind(SyntaxKind::ParameterList) {
            self.extract_parameters(
                params,
                current_ns,
                &qualified_name,
                Some(range),
                SymbolKind::Parameter,
            );
        }

        self.extract_body_locals(node, current_ns, enclosing_types, &qualified_name, range);
    }
}

// =============================================================================
// Shared CST utility helpers
// =============================================================================

pub(crate) fn is_ident_like_token(tok: &SyntaxToken) -> bool {
    matches!(
        tok.kind,
        SyntaxKind::Identifier | SyntaxKind::ContextualKeyword
    )
}

pub(crate) fn strip_verbatim_prefix(ident: &str) -> &str {
    ident.strip_prefix('@').unwrap_or(ident)
}

pub(crate) fn join_qualified(prefix: &str, suffix: &str) -> String {
    if prefix.is_empty() {
        suffix.to_string()
    } else if suffix.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}.{suffix}")
    }
}

fn build_container_name(ns: &str, enclosing_types: &[String]) -> Option<String> {
    let mut parts = Vec::new();
    if !ns.is_empty() {
        parts.push(ns);
    }
    for ty in enclosing_types {
        parts.push(ty.as_str());
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("."))
    }
}

fn extract_namespace_name(node: &SyntaxNode) -> String {
    let mut after_kw = false;
    for child in node.children() {
        match child {
            SyntaxElement::Token(tok) if tok.is_keyword("namespace") => {
                after_kw = true;
            }
            SyntaxElement::Token(tok)
                if after_kw
                    && matches!(tok.kind, SyntaxKind::Semicolon | SyntaxKind::OpenBrace) =>
            {
                break;
            }
            elem if after_kw => {
                return clean_name_or_type(elem);
            }
            _ => {}
        }
    }
    String::new()
}

fn has_modifier(node: &SyntaxNode, modifier: &str) -> bool {
    node.child_tokens().any(|t| t.is_keyword(modifier))
}

fn has_direct_keyword(node: &SyntaxNode, kw: &str) -> bool {
    node.child_tokens().any(|t| t.is_keyword(kw))
}

fn is_member_modifier_token(tok: &SyntaxToken) -> bool {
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

fn is_param_modifier_token(tok: &SyntaxToken) -> bool {
    tok.kind.is_keyword()
        && matches!(
            tok.text.as_str(),
            "this" | "params" | "ref" | "out" | "in" | "scoped" | "readonly"
        )
}

fn extract_type_name_token(node: &SyntaxNode) -> Option<&SyntaxToken> {
    let mut saw_decl_kw = false;
    for tok in node.child_tokens() {
        if !saw_decl_kw {
            if tok.kind.is_keyword()
                && matches!(
                    tok.text.as_str(),
                    "class" | "struct" | "record" | "interface" | "enum"
                )
            {
                saw_decl_kw = true;
            }
            continue;
        }
        // `record class Foo` / `record struct Foo`
        if tok.is_keyword("class") || tok.is_keyword("struct") {
            continue;
        }
        if is_ident_like_token(tok) {
            return Some(tok);
        }
    }
    None
}

fn extract_delegate_name_and_return(node: &SyntaxNode) -> (Option<&SyntaxToken>, Option<String>) {
    let mut iter = node.children().iter().peekable();
    while let Some(elem) = iter.peek() {
        match elem {
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::AttributeList => {
                iter.next();
            }
            SyntaxElement::Token(t)
                if is_member_modifier_token(t) || t.is_keyword("delegate") =>
            {
                iter.next();
            }
            _ => break,
        }
    }
    let Some(ret_elem) = iter.next() else {
        return (None, None);
    };
    let ret_ty = clean_name_or_type(ret_elem);
    let name_tok = iter.next().and_then(|e| match e {
        SyntaxElement::Token(t) if is_ident_like_token(t) => Some(t),
        _ => None,
    });
    (name_tok, Some(ret_ty))
}

fn extract_typed_member_header(node: &SyntaxNode) -> Option<(String, &SyntaxToken)> {
    let mut iter = node.children().iter().peekable();
    while let Some(elem) = iter.peek() {
        match elem {
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::AttributeList => {
                iter.next();
            }
            SyntaxElement::Token(t) if is_member_modifier_token(t) => {
                iter.next();
            }
            _ => break,
        }
    }
    let type_elem = iter.next()?;
    let ret_ty = clean_name_or_type(type_elem);
    let name_elem = iter.next()?;
    let name_tok = rightmost_ident_token(name_elem)?;
    Some((ret_ty, name_tok))
}

fn extract_first_non_modifier_ident(node: &SyntaxNode) -> Option<&SyntaxToken> {
    for child in node.children() {
        match child {
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::AttributeList => {}
            SyntaxElement::Token(t) if is_member_modifier_token(t) => {}
            SyntaxElement::Token(t) if is_ident_like_token(t) => return Some(t),
            _ => break,
        }
    }
    None
}

pub(crate) fn rightmost_ident_token(elem: &SyntaxElement) -> Option<&SyntaxToken> {
    match elem {
        SyntaxElement::Token(tok) if is_ident_like_token(tok) => Some(tok),
        SyntaxElement::Node(node) => last_ident_token(node),
        _ => None,
    }
}

pub(crate) fn last_ident_token(node: &SyntaxNode) -> Option<&SyntaxToken> {
    match node.kind() {
        SyntaxKind::GenericName => node.child_tokens().find(|t| is_ident_like_token(t)),
        SyntaxKind::QualifiedName => node
            .children()
            .iter()
            .rev()
            .find_map(rightmost_ident_token),
        _ => node
            .tokens()
            .filter(|t| is_ident_like_token(t))
            .last(),
    }
}

fn first_parameter_has_this(param_list: &SyntaxNode) -> bool {
    param_list
        .first_child_by_kind(SyntaxKind::Parameter)
        .is_some_and(|param| param.child_tokens().any(|t| t.is_keyword("this")))
}

fn count_type_parameters(type_param_list: &SyntaxNode) -> u16 {
    let mut count = 0u16;
    for tok in type_param_list.child_tokens() {
        if is_ident_like_token(tok) {
            count = count.saturating_add(1);
        }
    }
    count
}

fn looks_like_inline_decl_slice(slice: &[SyntaxElement]) -> bool {
    let mut idx = 0;
    while idx < slice.len() {
        if matches!(
            &slice[idx],
            SyntaxElement::Token(t)
                if t.kind.is_keyword()
                    && matches!(
                        t.text.as_str(),
                        "const" | "ref" | "readonly" | "scoped" | "await" | "using"
                    )
        ) {
            idx += 1;
        } else {
            break;
        }
    }
    if idx + 1 >= slice.len() {
        return false;
    }
    matches!(&slice[idx + 1], SyntaxElement::Token(t) if is_ident_like_token(t))
}

/// Formats a type or qualified name CST element cleanly without comments or extraneous whitespace.
pub(crate) fn clean_name_or_type(elem: &SyntaxElement) -> String {
    match elem {
        SyntaxElement::Token(tok) => tok.text.clone(),
        SyntaxElement::Node(node) => {
            let mut out = String::new();
            let mut prev: Option<&str> = None;
            for tok in node.tokens() {
                if tok.kind == SyntaxKind::Eof {
                    continue;
                }
                let text = tok.text.as_str();
                if let Some(p) = prev {
                    let need_space = p == ","
                        || (is_word_like(p) && is_word_like(text));
                    if need_space {
                        out.push(' ');
                    }
                }
                out.push_str(text);
                prev = Some(text);
            }
            out
        }
    }
}

fn is_word_like(s: &str) -> bool {
    s.chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '@')
}

/// Extracts a concise single-line declaration header before `{`, `=>`, or `;` (skipping leading attributes).
fn header_preview(node: &SyntaxNode) -> String {
    let mut tokens = Vec::new();
    for child in node.children() {
        match child {
            SyntaxElement::Node(n) if n.kind() == SyntaxKind::AttributeList => continue,
            SyntaxElement::Node(n)
                if matches!(
                    n.kind(),
                    SyntaxKind::Block
                        | SyntaxKind::AccessorList
                        | SyntaxKind::ArrowExpressionClause
                ) =>
            {
                break;
            }
            SyntaxElement::Token(tok)
                if matches!(tok.kind, SyntaxKind::OpenBrace | SyntaxKind::Semicolon)
                    || tok.text == "=>" =>
            {
                break;
            }
            SyntaxElement::Token(tok) if tok.kind != SyntaxKind::Eof => {
                tokens.push(tok.text.as_str());
            }
            SyntaxElement::Node(n) => {
                for tok in n.tokens() {
                    if tok.kind != SyntaxKind::Eof {
                        tokens.push(tok.text.as_str());
                    }
                }
            }
            _ => {}
        }
    }

    let mut out = String::new();
    for (i, text) in tokens.iter().enumerate() {
        if i > 0 {
            let prev = tokens[i - 1];
            let no_space = matches!(
                *text,
                "(" | ")" | "[" | "]" | "," | "." | ";" | "?" | ">" | "::"
            ) || matches!(prev, "(" | "[" | "." | "<" | "::")
                || (*text == "<" && is_word_like(prev));
            if !no_space {
                out.push(' ');
            }
        }
        out.push_str(text);
    }
    truncate_preview(&out)
}

fn compact_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_preview(s: &str) -> String {
    const MAX_LEN: usize = 160;
    if s.len() <= MAX_LEN {
        s.to_string()
    } else {
        let mut end = MAX_LEN;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &s[..end])
    }
}

/// Strips nullability (`?`), array suffixes (`[]`), and generic arguments (`<...>`) from a type string,
/// returning `(full_without_generics, simple_short_name)`.
pub(crate) fn simplify_type_name(raw: &str) -> (String, String) {
    let trimmed = raw
        .trim()
        .strip_prefix("global::")
        .unwrap_or(raw.trim());
    // Strip trailing `?` and `[]` / `[,]`
    let mut base = trimmed;
    loop {
        if let Some(stripped) = base.strip_suffix('?') {
            base = stripped.trim_end();
        } else if let Some(open_idx) = base.rfind('[')
            && base.ends_with(']')
            && base[open_idx + 1..base.len() - 1]
                .chars()
                .all(|c| c == ',' || c.is_whitespace())
        {
            base = base[..open_idx].trim_end();
        } else {
            break;
        }
    }

    // Strip generic argument lists `<...>` while keeping dots in outer qualified names.
    let mut full = String::with_capacity(base.len());
    let mut depth = 0usize;
    for ch in base.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => full.push(ch),
            _ => {}
        }
    }

    let short = full
        .rsplit('.')
        .next()
        .unwrap_or(&full)
        .to_string();
    (full, short)
}
