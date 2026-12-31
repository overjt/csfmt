//! Pure-Rust ECMA-335 PE/CLI `.dll` metadata reader (Block 4a).
//!
//! Parses PE32 and PE32+ `.NET` assemblies with zero external dependencies and
//! extracts assembly identity, runtime version, assembly references, types,
//! namespaces, methods, fields, and C# extension methods (`ExtensionAttribute`).

pub mod metadata;
pub mod pe;

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::path::Path;

use crate::metadata::{CodedIndex, MetadataRoot, TableId, TablesStream, read_compressed_uint};
use crate::pe::PeFile;

/// Errors returned while parsing a PE/CLI `.dll` assembly.
#[derive(Debug)]
pub enum MetadataError {
    Io(std::io::Error),
    Truncated { context: &'static str },
    InvalidDosSignature,
    InvalidPeSignature,
    InvalidOptionalHeader { magic: u16 },
    NotCliAssembly,
    InvalidCliHeader(&'static str),
    InvalidRva { rva: u32, size: u32 },
    InvalidMetadataSignature,
    InvalidStreamHeader(&'static str),
    MissingStream(&'static str),
    InvalidTablesHeader(&'static str),
    UnsupportedTable(u8),
    InvalidUtf8(&'static str),
    InvalidIndex { context: &'static str, index: u32 },
}

impl fmt::Display for MetadataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Truncated { context } => write!(f, "truncated input while reading {context}"),
            Self::InvalidDosSignature => write!(f, "invalid DOS header signature (expected MZ)"),
            Self::InvalidPeSignature => write!(f, "invalid PE signature (expected PE\\0\\0)"),
            Self::InvalidOptionalHeader { magic } => {
                write!(f, "unsupported PE optional header magic: 0x{magic:04X}")
            }
            Self::NotCliAssembly => write!(f, "PE image does not contain a CLI (.NET) header"),
            Self::InvalidCliHeader(msg) => write!(f, "invalid CLI header: {msg}"),
            Self::InvalidRva { rva, size } => {
                write!(f, "invalid RVA 0x{rva:08X} (size {size})")
            }
            Self::InvalidMetadataSignature => {
                write!(f, "invalid ECMA-335 metadata signature (expected BSJB)")
            }
            Self::InvalidStreamHeader(msg) => write!(f, "invalid metadata stream header: {msg}"),
            Self::MissingStream(name) => write!(f, "missing required metadata stream: {name}"),
            Self::InvalidTablesHeader(msg) => write!(f, "invalid metadata tables header: {msg}"),
            Self::UnsupportedTable(id) => write!(f, "unsupported metadata table id: 0x{id:02X}"),
            Self::InvalidUtf8(context) => write!(f, "invalid UTF-8 in {context}"),
            Self::InvalidIndex { context, index } => {
                write!(f, "out-of-bounds index {index} in {context}")
            }
        }
    }
}

impl std::error::Error for MetadataError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for MetadataError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Four-part .NET assembly version (`major.minor.build.revision`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssemblyVersion {
    pub major: u16,
    pub minor: u16,
    pub build: u16,
    pub revision: u16,
}

impl AssemblyVersion {
    pub const fn new(major: u16, minor: u16, build: u16, revision: u16) -> Self {
        Self {
            major,
            minor,
            build,
            revision,
        }
    }
}

impl fmt::Display for AssemblyVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}.{}.{}.{}",
            self.major, self.minor, self.build, self.revision
        )
    }
}

/// Extracted metadata for a `.NET` assembly (`.dll` / `.exe`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssemblyMetadata {
    pub name: String,
    pub version: AssemblyVersion,
    pub runtime_version: String,
    pub assembly_refs: Vec<AssemblyRefInfo>,
    pub types: Vec<TypeInfo>,
    pub namespaces: Vec<String>,
    /// Extension methods as `(namespace, type_name, method_name)` tuples.
    pub extension_methods: Vec<(String, String, String)>,
}

/// Metadata for a single type definition (`TypeDef`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeInfo {
    pub namespace: String,
    pub name: String,
    pub full_name: String,
    pub generic_arity: u16,
    pub is_public: bool,
    pub is_interface: bool,
    pub is_value_type: bool,
    pub is_static: bool,
    pub is_nested: bool,
    pub methods: Vec<MethodInfo>,
    pub fields: Vec<FieldInfo>,
    /// The interfaces the type declares: simple name and generic arity.
    pub interfaces: Vec<(String, u16)>,
}

/// Metadata for a method definition (`MethodDef`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodInfo {
    pub name: String,
    pub is_public: bool,
    pub is_static: bool,
    pub is_extension: bool,
    pub parameter_count: u32,
}

/// Metadata for a field definition (`Field`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldInfo {
    pub name: String,
    pub is_public: bool,
    pub is_static: bool,
}

/// Metadata for a referenced assembly (`AssemblyRef`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssemblyRefInfo {
    pub name: String,
    pub version: AssemblyVersion,
}

// TypeAttributes bitmasks (ECMA-335 II.23.1.15)
const TD_VISIBILITY_MASK: u32 = 0x0000_0007;
const TD_PUBLIC: u32 = 0x0000_0001;
const TD_NESTED_PUBLIC: u32 = 0x0000_0002;
const TD_NESTED_FAM_OR_ASSEM: u32 = 0x0000_0007;
const TD_INTERFACE: u32 = 0x0000_0020;
const TD_ABSTRACT: u32 = 0x0000_0080;
const TD_SEALED: u32 = 0x0000_0100;

// MethodAttributes / FieldAttributes bitmasks (ECMA-335 II.23.1.5, II.23.1.10)
const MEMBER_ACCESS_MASK: u16 = 0x0007;
const MEMBER_PUBLIC: u16 = 0x0006;
const MEMBER_STATIC: u16 = 0x0010;

const EXTENSION_ATTR_NS: &str = "System.Runtime.CompilerServices";
const EXTENSION_ATTR_NAME: &str = "ExtensionAttribute";

impl AssemblyMetadata {
    /// Parses a `.NET` assembly directly from an in-memory PE/CLI byte slice.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, MetadataError> {
        let pe = PeFile::parse(bytes)?;
        let metadata_bytes = pe.metadata_slice(bytes)?;
        let root = MetadataRoot::parse(metadata_bytes)?;
        let tables = TablesStream::parse(root.tables_stream)?;
        extract_assembly_metadata(&root, &tables)
    }

    /// Reads and parses a `.NET` assembly from disk.
    pub fn from_file(path: &Path) -> Result<Self, MetadataError> {
        let bytes = std::fs::read(path)?;
        Self::from_bytes(&bytes)
    }

    /// Returns all types declared in the given namespace.
    pub fn types_in_namespace(&self, ns: &str) -> Vec<&TypeInfo> {
        self.types.iter().filter(|t| t.namespace == ns).collect()
    }

    /// Returns `true` if the assembly declares or exports any types in `ns`.
    pub fn has_namespace(&self, ns: &str) -> bool {
        self.namespaces.binary_search_by(|s| s.as_str().cmp(ns)).is_ok()
    }

    /// Finds a type by its full name (e.g. `"System.Linq.Enumerable"` or
    /// `"System.Collections.Generic.List`1"` or `"System.Collections.Generic.List"`).
    pub fn find_type(&self, full_name: &str) -> Option<&TypeInfo> {
        let (target_name, target_arity) = split_generic_name(full_name);
        if full_name.len() != target_name.len() {
            return self
                .types
                .iter()
                .find(|t| t.full_name == target_name && t.generic_arity == target_arity);
        }
        self.types
            .iter()
            .find(|t| t.full_name == full_name && t.generic_arity == 0)
            .or_else(|| self.types.iter().find(|t| t.full_name == full_name))
    }

    /// Returns `(type_name, method_name)` pairs for all extension methods in `ns`.
    pub fn extension_methods_in_namespace(&self, ns: &str) -> Vec<(&str, &str)> {
        self.extension_methods
            .iter()
            .filter(|(method_ns, _, _)| method_ns == ns)
            .map(|(_, ty, method)| (ty.as_str(), method.as_str()))
            .collect()
    }
}

fn extract_assembly_metadata(
    root: &MetadataRoot<'_>,
    tables: &TablesStream<'_>,
) -> Result<AssemblyMetadata, MetadataError> {
    // 1. Assembly identity & version (fall back to Module name if Assembly table is empty).
    let (name, version) = if let Some(asm_row) = tables.read_assembly(1) {
        let asm_name = root.get_string(asm_row.name)?.to_owned();
        let ver = AssemblyVersion::new(
            asm_row.major,
            asm_row.minor,
            asm_row.build,
            asm_row.revision,
        );
        (asm_name, ver)
    } else if let Some(mod_row) = tables.read_module(1) {
        (
            root.get_string(mod_row.name)?.to_owned(),
            AssemblyVersion::default(),
        )
    } else {
        (String::new(), AssemblyVersion::default())
    };

    // 2. AssemblyRef table.
    let asm_ref_count = tables.row_count(TableId::AssemblyRef);
    let mut assembly_refs = Vec::with_capacity(asm_ref_count as usize);
    for row in 1..=asm_ref_count {
        if let Some(aref) = tables.read_assembly_ref(row) {
            assembly_refs.push(AssemblyRefInfo {
                name: root.get_string(aref.name)?.to_owned(),
                version: AssemblyVersion::new(
                    aref.major,
                    aref.minor,
                    aref.build,
                    aref.revision,
                ),
            });
        }
    }

    // 3. Build NestedClass map: nested_typedef_row -> enclosing_typedef_row.
    let nested_count = tables.row_count(TableId::NestedClass);
    let mut enclosing_map: HashMap<u32, u32> = HashMap::with_capacity(nested_count as usize);
    for row in 1..=nested_count {
        if let Some(nc) = tables.read_nested_class(row) {
            enclosing_map.insert(nc.nested_class, nc.enclosing_class);
        }
    }

    // 4. Read all TypeDef rows first so we know FieldList / MethodList ranges and nesting chains.
    let type_count = tables.row_count(TableId::TypeDef);
    let mut raw_typedefs = Vec::with_capacity(type_count as usize);
    for row in 1..=type_count {
        if let Some(td) = tables.read_type_def(row) {
            raw_typedefs.push(td);
        }
    }

    let mut interfaces: HashMap<u32, Vec<(String, u16)>> = HashMap::new();
    for row in 1..=tables.row_count(TableId::InterfaceImpl) {
        if let Some(implementation) = tables.read_interface_impl(row)
            && let Some(name) = type_name(root, tables, implementation.interface)?
        {
            interfaces.entry(implementation.class).or_default().push(name);
        }
    }

    let has_field_ptr = tables.row_count(TableId::FieldPtr) > 0;
    let field_list_max = if has_field_ptr {
        tables.row_count(TableId::FieldPtr)
    } else {
        tables.row_count(TableId::Field)
    };

    let has_method_ptr = tables.row_count(TableId::MethodPtr) > 0;
    let method_list_max = if has_method_ptr {
        tables.row_count(TableId::MethodPtr)
    } else {
        tables.row_count(TableId::MethodDef)
    };

    let total_methods = tables.row_count(TableId::MethodDef) as usize;
    // Maps 1-based MethodDef row -> (index in `types`, index in `type.methods`).
    let mut method_to_type: Vec<Option<(usize, usize)>> = vec![None; total_methods + 1];
    // Maps 1-based MethodDef row -> 1-based TypeDef row (even for `<Module>`, used if needed).
    let mut method_to_typedef_row: Vec<u32> = vec![0; total_methods + 1];

    let mut types = Vec::with_capacity(raw_typedefs.len());
    let mut namespace_set: BTreeSet<String> = BTreeSet::new();

    for (idx, td) in raw_typedefs.iter().enumerate() {
        let typedef_row = (idx + 1) as u32;
        let raw_name = root.get_string(td.name)?;
        let raw_namespace = root.get_string(td.namespace)?;

        let method_start = td.method_list;
        let method_end = if idx + 1 < raw_typedefs.len() {
            raw_typedefs[idx + 1].method_list
        } else {
            method_list_max.saturating_add(1)
        };

        // Record owning TypeDef for every MethodDef row (including `<Module>`).
        if method_start >= 1 && method_start < method_end {
            let clamped_end = method_end.min(method_list_max.saturating_add(1));
            for list_idx in method_start..clamped_end {
                let method_row = if has_method_ptr {
                    tables.read_method_ptr(list_idx).unwrap_or(0)
                } else {
                    list_idx
                };
                if let Some(slot) = method_to_typedef_row.get_mut(method_row as usize) {
                    *slot = typedef_row;
                }
            }
        }

        // Skip the special `<Module>` pseudo-type (ECMA-335 II.22.37).
        if raw_name == "<Module>" && raw_namespace.is_empty() {
            continue;
        }

        let visibility = td.flags & TD_VISIBILITY_MASK;
        let is_nested = (TD_NESTED_PUBLIC..=TD_NESTED_FAM_OR_ASSEM).contains(&visibility)
            || enclosing_map.contains_key(&typedef_row);
        let is_public = visibility == TD_PUBLIC || visibility == TD_NESTED_PUBLIC;
        let is_interface = (td.flags & TD_INTERFACE) != 0;
        let is_static =
            !is_interface && (td.flags & TD_ABSTRACT) != 0 && (td.flags & TD_SEALED) != 0;

        let (clean_name, generic_arity) = split_generic_name(raw_name);
        let (namespace, full_name) =
            resolve_namespace_and_full_name(root, &raw_typedefs, &enclosing_map, typedef_row)?;

        let is_value_type = is_value_type_extends(root, tables, td.extends, &namespace, clean_name)?;

        // Extract fields belonging to this TypeDef.
        let field_start = td.field_list;
        let field_end = if idx + 1 < raw_typedefs.len() {
            raw_typedefs[idx + 1].field_list
        } else {
            field_list_max.saturating_add(1)
        };
        let mut fields = Vec::new();
        if field_start >= 1 && field_start < field_end {
            let clamped_end = field_end.min(field_list_max.saturating_add(1));
            fields.reserve((clamped_end - field_start) as usize);
            for list_idx in field_start..clamped_end {
                let field_row = if has_field_ptr {
                    tables.read_field_ptr(list_idx).unwrap_or(0)
                } else {
                    list_idx
                };
                if let Some(f) = tables.read_field(field_row) {
                    fields.push(FieldInfo {
                        name: root.get_string(f.name)?.to_owned(),
                        is_public: (f.flags & MEMBER_ACCESS_MASK) == MEMBER_PUBLIC,
                        is_static: (f.flags & MEMBER_STATIC) != 0,
                    });
                }
            }
        }

        // Extract methods belonging to this TypeDef.
        let type_idx = types.len();
        let mut methods = Vec::new();
        if method_start >= 1 && method_start < method_end {
            let clamped_end = method_end.min(method_list_max.saturating_add(1));
            methods.reserve((clamped_end - method_start) as usize);
            for list_idx in method_start..clamped_end {
                let method_row = if has_method_ptr {
                    tables.read_method_ptr(list_idx).unwrap_or(0)
                } else {
                    list_idx
                };
                if let Some(m) = tables.read_method_def(method_row) {
                    let method_idx = methods.len();
                    if let Some(slot) = method_to_type.get_mut(method_row as usize) {
                        *slot = Some((type_idx, method_idx));
                    }
                    methods.push(MethodInfo {
                        name: root.get_string(m.name)?.to_owned(),
                        is_public: (m.flags & MEMBER_ACCESS_MASK) == MEMBER_PUBLIC,
                        is_static: (m.flags & MEMBER_STATIC) != 0,
                        is_extension: false,
                        parameter_count: parameter_count(root.get_blob(m.signature)?),
                    });
                }
            }
        }

        if !namespace.is_empty() {
            namespace_set.insert(namespace.clone());
        }

        types.push(TypeInfo {
            namespace,
            name: clean_name.to_owned(),
            full_name,
            generic_arity,
            is_public,
            is_interface,
            is_value_type,
            is_static,
            is_nested,
            methods,
            fields,
            interfaces: interfaces.remove(&typedef_row).unwrap_or_default(),
        });
    }

    // 5. Collect namespaces from ExportedType (important for facade assemblies like System.Runtime.dll).
    let exported_count = tables.row_count(TableId::ExportedType);
    for row in 1..=exported_count {
        if let Some(et) = tables.read_exported_type(row) {
            let ns = root.get_string(et.namespace)?;
            if !ns.is_empty() {
                namespace_set.insert(ns.to_owned());
            }
        }
    }

    // 6. Inspect CustomAttribute table for System.Runtime.CompilerServices.ExtensionAttribute
    //    applied to MethodDef rows.
    let ca_count = tables.row_count(TableId::CustomAttribute);
    let mut extension_set: BTreeSet<(String, String, String)> = BTreeSet::new();
    for row in 1..=ca_count {
        let Some(ca) = tables.read_custom_attribute(row) else {
            continue;
        };
        let (parent_tag, parent_row) = CodedIndex::HasCustomAttribute.decode(ca.parent);
        // Tag 0 in HasCustomAttribute is MethodDef.
        if parent_tag != 0 {
            continue;
        }
        let Some(&(type_idx, method_idx)) = method_to_type
            .get(parent_row as usize)
            .and_then(|opt| opt.as_ref())
        else {
            continue;
        };

        if is_extension_attribute(root, tables, ca.attr_type, &method_to_typedef_row)? {
            let ty = &mut types[type_idx];
            ty.methods[method_idx].is_extension = true;
            extension_set.insert((
                ty.namespace.clone(),
                ty.name.clone(),
                ty.methods[method_idx].name.clone(),
            ));
        }
    }

    Ok(AssemblyMetadata {
        name,
        version,
        runtime_version: root.runtime_version.clone(),
        assembly_refs,
        types,
        namespaces: namespace_set.into_iter().collect(),
        extension_methods: extension_set.into_iter().collect(),
    })
}

/// The parameter count of a method signature (ECMA-335 II.23.2.1).
fn parameter_count(signature: &[u8]) -> u32 {
    const GENERIC: u8 = 0x10;
    let count = |mut rest: &[u8]| {
        if signature.first()? & GENERIC != 0 {
            rest = &rest[read_compressed_uint(rest)?.1..];
        }
        read_compressed_uint(rest).map(|(count, _)| count)
    };
    signature.get(1..).and_then(count).unwrap_or(0)
}

/// The simple name and arity of a `TypeDefOrRef`; of the generic type for an instantiation.
fn type_name(
    root: &MetadataRoot<'_>,
    tables: &TablesStream<'_>,
    coded: u32,
) -> Result<Option<(String, u16)>, MetadataError> {
    const GENERIC_INSTANCE: u8 = 0x15;
    const TYPE_SPEC: u8 = 2;
    let (mut tag, mut row) = CodedIndex::TypeDefOrRef.decode(coded);
    if tag == TYPE_SPEC {
        let Some(blob) = tables.read_type_spec(row) else {
            return Ok(None);
        };
        // GENERICINST (CLASS | VALUETYPE) TypeDefOrRefEncoded ...
        let [GENERIC_INSTANCE, _, rest @ ..] = root.get_blob(blob)? else {
            return Ok(None);
        };
        let Some((encoded, _)) = read_compressed_uint(rest) else {
            return Ok(None);
        };
        (tag, row) = CodedIndex::TypeDefOrRef.decode(encoded);
    }
    let name = match tag {
        0 => tables.read_type_def(row).map(|t| t.name),
        1 => tables.read_type_ref(row).map(|t| t.name),
        _ => None,
    };
    let Some(name) = name else {
        return Ok(None);
    };
    let (name, arity) = split_generic_name(root.get_string(name)?);
    Ok(Some((name.to_owned(), arity)))
}

/// Splits a metadata type name like `"Dictionary`2"` into `("Dictionary", 2)`.
fn split_generic_name(raw: &str) -> (&str, u16) {
    let Some((base, suffix)) = raw.rsplit_once('`') else {
        return (raw, 0);
    };
    if base.is_empty() || suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return (raw, 0);
    }
    match suffix.parse::<u16>() {
        Ok(arity) => (base, arity),
        Err(_) => (raw, 0),
    }
}

/// Resolves the namespace and full name for a `TypeDef`, walking `NestedClass` enclosing chains
/// with cycle protection.
fn resolve_namespace_and_full_name(
    root: &MetadataRoot<'_>,
    raw_typedefs: &[crate::metadata::TypeDefRow],
    enclosing_map: &HashMap<u32, u32>,
    typedef_row: u32,
) -> Result<(String, String), MetadataError> {
    let mut chain: Vec<u32> = Vec::with_capacity(4);
    let mut current = typedef_row;
    // Guard against cyclic NestedClass tables in malformed binaries.
    for _ in 0..64 {
        chain.push(current);
        match enclosing_map.get(&current) {
            Some(&enclosing)
                if enclosing >= 1
                    && (enclosing as usize) <= raw_typedefs.len()
                    && !chain.contains(&enclosing) =>
            {
                current = enclosing;
            }
            _ => break,
        }
    }
    chain.reverse();

    let outer_td = &raw_typedefs[(chain[0] - 1) as usize];
    let namespace = root.get_string(outer_td.namespace)?.to_owned();

    let mut full_name = String::new();
    if !namespace.is_empty() {
        full_name.push_str(&namespace);
        full_name.push('.');
    }
    for (i, &row) in chain.iter().enumerate() {
        if i > 0 {
            full_name.push('+');
        }
        let td = &raw_typedefs[(row - 1) as usize];
        let raw_name = root.get_string(td.name)?;
        let (clean_name, _) = split_generic_name(raw_name);
        full_name.push_str(clean_name);
    }

    Ok((namespace, full_name))
}

/// Checks whether a `TypeDef`'s `Extends` coded index points to `System.ValueType` or `System.Enum`.
fn is_value_type_extends(
    root: &MetadataRoot<'_>,
    tables: &TablesStream<'_>,
    extends: u32,
    type_ns: &str,
    type_name: &str,
) -> Result<bool, MetadataError> {
    if extends == 0 {
        return Ok(false);
    }
    // `System.Enum` itself extends `System.ValueType`, yet is a reference class.
    if type_ns == "System" && type_name == "Enum" {
        return Ok(false);
    }
    let (tag, row) = CodedIndex::TypeDefOrRef.decode(extends);
    let (base_ns, base_name) = match tag {
        0 => match tables.read_type_def(row) {
            Some(td) => (root.get_string(td.namespace)?, root.get_string(td.name)?),
            None => return Ok(false),
        },
        1 => match tables.read_type_ref(row) {
            Some(tr) => (root.get_string(tr.namespace)?, root.get_string(tr.name)?),
            None => return Ok(false),
        },
        _ => return Ok(false),
    };
    Ok(base_ns == "System" && (base_name == "ValueType" || base_name == "Enum"))
}

/// Checks whether a `CustomAttribute.Type` coded index resolves to
/// `System.Runtime.CompilerServices.ExtensionAttribute`.
fn is_extension_attribute(
    root: &MetadataRoot<'_>,
    tables: &TablesStream<'_>,
    attr_type: u32,
    method_to_typedef_row: &[u32],
) -> Result<bool, MetadataError> {
    let (tag, row) = CodedIndex::CustomAttributeType.decode(attr_type);
    match tag {
        // Tag 2: MethodDef (attribute defined in the same assembly)
        2 => {
            let Some(&td_row) = method_to_typedef_row.get(row as usize) else {
                return Ok(false);
            };
            let Some(td) = tables.read_type_def(td_row) else {
                return Ok(false);
            };
            Ok(root.get_string(td.namespace)? == EXTENSION_ATTR_NS
                && root.get_string(td.name)? == EXTENSION_ATTR_NAME)
        }
        // Tag 3: MemberRef (most common — constructor ref on ExtensionAttribute TypeRef/TypeDef)
        3 => {
            let Some(mr) = tables.read_member_ref(row) else {
                return Ok(false);
            };
            let (parent_tag, parent_row) = CodedIndex::MemberRefParent.decode(mr.class);
            let (ns, name) = match parent_tag {
                0 => match tables.read_type_def(parent_row) {
                    Some(td) => (root.get_string(td.namespace)?, root.get_string(td.name)?),
                    None => return Ok(false),
                },
                1 => match tables.read_type_ref(parent_row) {
                    Some(tr) => (root.get_string(tr.namespace)?, root.get_string(tr.name)?),
                    None => return Ok(false),
                },
                _ => return Ok(false),
            };
            Ok(ns == EXTENSION_ATTR_NS && name == EXTENSION_ATTR_NAME)
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::read_compressed_uint;

    // -------------------------------------------------------------------------
    // Synthetic ECMA-335 PE/CLI binary builder for self-contained tests
    // -------------------------------------------------------------------------

    struct StringHeapBuilder {
        buf: Vec<u8>,
    }

    impl StringHeapBuilder {
        fn new() -> Self {
            Self { buf: vec![0] } // Index 0 is always empty string
        }

        fn add(&mut self, s: &str) -> u16 {
            if s.is_empty() {
                return 0;
            }
            let offset = self.buf.len() as u16;
            self.buf.extend_from_slice(s.as_bytes());
            self.buf.push(0);
            offset
        }

        fn finish(mut self) -> Vec<u8> {
            while !self.buf.len().is_multiple_of(4) {
                self.buf.push(0);
            }
            self.buf
        }
    }

    /// Builds a valid PE32 or PE32+ ECMA-335 `.dll` in memory containing:
    /// - Assembly: `SampleLib` v1.2.3.4
    /// - AssemblyRef: `System.Runtime` v10.0.0.0
    /// - TypeRef: `System.Object`, `System.ValueType`, `System.Runtime.CompilerServices.ExtensionAttribute`
    /// - TypeDef:
    ///   1. `<Module>`
    ///   2. `Sample.Utils.StringExtensions` (public static class, with extension method `Reverse` & static method `Helper` & public static field `Version`)
    ///   3. `Sample.Models.Point` (public struct / ValueType, with public field `X`, private field `_y`)
    ///   4. `Sample.Models.IRepository`1` (public interface, generic arity 1)
    ///   5. `NestedItem` nested inside `Sample.Models.Point` (NestedPublic)
    /// - MemberRef: `ExtensionAttribute..ctor`
    /// - CustomAttribute: attaches `ExtensionAttribute` to `StringExtensions.Reverse`
    fn build_synthetic_pe(pe32_plus: bool) -> Vec<u8> {
        let mut strings = StringHeapBuilder::new();
        let s_module = strings.add("SampleLib.dll");
        let s_asm_name = strings.add("SampleLib");
        let s_sys_runtime = strings.add("System.Runtime");
        let s_sys_ns = strings.add("System");
        let s_object = strings.add("Object");
        let s_value_type = strings.add("ValueType");
        let s_comp_services = strings.add("System.Runtime.CompilerServices");
        let s_ext_attr = strings.add("ExtensionAttribute");
        let s_ctor = strings.add(".ctor");

        let s_mod_type = strings.add("<Module>");
        let s_utils_ns = strings.add("Sample.Utils");
        let s_str_ext = strings.add("StringExtensions");
        let s_models_ns = strings.add("Sample.Models");
        let s_point = strings.add("Point");
        let s_irepo = strings.add("IRepository`1");
        let s_nested = strings.add("NestedItem");

        let s_m_reverse = strings.add("Reverse");
        let s_m_helper = strings.add("Helper");
        let s_m_get_by_id = strings.add("GetById");

        let s_f_version = strings.add("Version");
        let s_f_x = strings.add("X");
        let s_f_y = strings.add("_y");
        let strings_bytes = strings.finish();

        let blob_bytes = vec![0u8, 0, 0, 0];
        let guid_bytes = vec![0u8; 16];

        // Build `#~` tables stream.
        // Present tables:
        // 0x00 Module (1)
        // 0x01 TypeRef (3)
        // 0x02 TypeDef (5)
        // 0x04 Field (3)
        // 0x06 MethodDef (3)
        // 0x0A MemberRef (1)
        // 0x0C CustomAttribute (1)
        // 0x20 Assembly (1)
        // 0x23 AssemblyRef (1)
        // 0x29 NestedClass (1)
        let valid_mask: u64 = (1 << 0x00)
            | (1 << 0x01)
            | (1 << 0x02)
            | (1 << 0x04)
            | (1 << 0x06)
            | (1 << 0x0A)
            | (1 << 0x0C)
            | (1 << 0x20)
            | (1 << 0x23)
            | (1 << 0x29);

        let mut tables = Vec::new();
        tables.extend_from_slice(&0u32.to_le_bytes()); // Reserved
        tables.push(2); // MajorVersion
        tables.push(0); // MinorVersion
        tables.push(0); // HeapSizes (all 2-byte)
        tables.push(1); // Reserved
        tables.extend_from_slice(&valid_mask.to_le_bytes());
        tables.extend_from_slice(&0u64.to_le_bytes()); // Sorted

        // Row counts in ascending table ID order:
        for count in [1u32, 3, 5, 3, 3, 1, 1, 1, 1, 1] {
            tables.extend_from_slice(&count.to_le_bytes());
        }

        // 0x00 Module (1 row): Generation(2) + Name(2) + Mvid(2) + EncId(2) + EncBaseId(2)
        tables.extend_from_slice(&0u16.to_le_bytes());
        tables.extend_from_slice(&s_module.to_le_bytes());
        tables.extend_from_slice(&1u16.to_le_bytes());
        tables.extend_from_slice(&0u16.to_le_bytes());
        tables.extend_from_slice(&0u16.to_le_bytes());

        // 0x01 TypeRef (3 rows): ResolutionScope(2) + Name(2) + Namespace(2)
        // ResolutionScope: AssemblyRef tag = 2, row 1 => (1 << 2) | 2 = 6
        let rs_asm_ref1: u16 = (1 << 2) | 2;
        for (name, ns) in [
            (s_object, s_sys_ns),
            (s_value_type, s_sys_ns),
            (s_ext_attr, s_comp_services),
        ] {
            tables.extend_from_slice(&rs_asm_ref1.to_le_bytes());
            tables.extend_from_slice(&name.to_le_bytes());
            tables.extend_from_slice(&ns.to_le_bytes());
        }

        // 0x02 TypeDef (5 rows): Flags(4) + Name(2) + Namespace(2) + Extends(2) + FieldList(2) + MethodList(2)
        // TypeDefOrRef: TypeRef tag = 1 => Object=(1<<2)|1=5, ValueType=(2<<2)|1=9
        let extends_object: u16 = (1 << 2) | 1;
        let extends_value_type: u16 = (2 << 2) | 1;
        let typedefs: [(u32, u16, u16, u16, u16, u16); 5] = [
            // 1. <Module>
            (0x0000_0000, s_mod_type, 0, 0, 1, 1),
            // 2. public static class Sample.Utils.StringExtensions (Field 1, Methods 1..3)
            (
                TD_PUBLIC | TD_ABSTRACT | TD_SEALED,
                s_str_ext,
                s_utils_ns,
                extends_object,
                1,
                1,
            ),
            // 3. public struct Sample.Models.Point (Fields 2..4, no methods)
            (
                TD_PUBLIC | TD_SEALED,
                s_point,
                s_models_ns,
                extends_value_type,
                2,
                3,
            ),
            // 4. public interface Sample.Models.IRepository`1 (Method 3)
            (
                TD_PUBLIC | TD_INTERFACE | TD_ABSTRACT,
                s_irepo,
                s_models_ns,
                0,
                4,
                3,
            ),
            // 5. public nested class NestedItem (enclosed by Point, row 3)
            (TD_NESTED_PUBLIC, s_nested, 0, extends_object, 4, 4),
        ];
        for (flags, name, ns, extends, flist, mlist) in typedefs {
            tables.extend_from_slice(&flags.to_le_bytes());
            tables.extend_from_slice(&name.to_le_bytes());
            tables.extend_from_slice(&ns.to_le_bytes());
            tables.extend_from_slice(&extends.to_le_bytes());
            tables.extend_from_slice(&flist.to_le_bytes());
            tables.extend_from_slice(&mlist.to_le_bytes());
        }

        // 0x04 Field (3 rows): Flags(2) + Name(2) + Signature(2)
        let fields: [(u16, u16); 3] = [
            (MEMBER_PUBLIC | MEMBER_STATIC, s_f_version),
            (MEMBER_PUBLIC, s_f_x),
            (0x0001, s_f_y), // Private
        ];
        for (flags, name) in fields {
            tables.extend_from_slice(&flags.to_le_bytes());
            tables.extend_from_slice(&name.to_le_bytes());
            tables.extend_from_slice(&0u16.to_le_bytes());
        }

        // 0x06 MethodDef (3 rows): RVA(4) + ImplFlags(2) + Flags(2) + Name(2) + Sig(2) + ParamList(2)
        let methods: [(u16, u16); 3] = [
            (MEMBER_PUBLIC | MEMBER_STATIC, s_m_reverse),
            (0x0001 | MEMBER_STATIC, s_m_helper), // private static
            (MEMBER_PUBLIC, s_m_get_by_id),
        ];
        for (flags, name) in methods {
            tables.extend_from_slice(&0u32.to_le_bytes());
            tables.extend_from_slice(&0u16.to_le_bytes());
            tables.extend_from_slice(&flags.to_le_bytes());
            tables.extend_from_slice(&name.to_le_bytes());
            tables.extend_from_slice(&0u16.to_le_bytes());
            tables.extend_from_slice(&1u16.to_le_bytes());
        }

        // 0x0A MemberRef (1 row): Class(MemberRefParent:2) + Name(2) + Sig(2)
        // TypeRef row 3 (ExtensionAttribute): tag 1 => (3 << 3) | 1 = 25
        let mr_class: u16 = (3 << 3) | 1;
        tables.extend_from_slice(&mr_class.to_le_bytes());
        tables.extend_from_slice(&s_ctor.to_le_bytes());
        tables.extend_from_slice(&0u16.to_le_bytes());

        // 0x0C CustomAttribute (1 row): Parent(HasCustomAttribute:2) + Type(CustomAttributeType:2) + Value(2)
        // Parent: MethodDef row 1 (`Reverse`), tag 0 => (1 << 5) | 0 = 32
        // Type: MemberRef row 1 (`ExtensionAttribute..ctor`), tag 3 => (1 << 3) | 3 = 11
        let ca_parent: u16 = 1 << 5;
        let ca_type: u16 = (1 << 3) | 3;
        tables.extend_from_slice(&ca_parent.to_le_bytes());
        tables.extend_from_slice(&ca_type.to_le_bytes());
        tables.extend_from_slice(&0u16.to_le_bytes());

        // 0x20 Assembly (1 row): HashAlgId(4) + Ver(8) + Flags(4) + PubKey(2) + Name(2) + Culture(2)
        tables.extend_from_slice(&0x8004u32.to_le_bytes());
        tables.extend_from_slice(&1u16.to_le_bytes()); // major
        tables.extend_from_slice(&2u16.to_le_bytes()); // minor
        tables.extend_from_slice(&3u16.to_le_bytes()); // build
        tables.extend_from_slice(&4u16.to_le_bytes()); // revision
        tables.extend_from_slice(&0u32.to_le_bytes()); // flags
        tables.extend_from_slice(&0u16.to_le_bytes()); // public key
        tables.extend_from_slice(&s_asm_name.to_le_bytes());
        tables.extend_from_slice(&0u16.to_le_bytes()); // culture

        // 0x23 AssemblyRef (1 row): Ver(8) + Flags(4) + PubKey(2) + Name(2) + Culture(2) + Hash(2)
        tables.extend_from_slice(&10u16.to_le_bytes());
        tables.extend_from_slice(&0u16.to_le_bytes());
        tables.extend_from_slice(&0u16.to_le_bytes());
        tables.extend_from_slice(&0u16.to_le_bytes());
        tables.extend_from_slice(&0u32.to_le_bytes());
        tables.extend_from_slice(&0u16.to_le_bytes());
        tables.extend_from_slice(&s_sys_runtime.to_le_bytes());
        tables.extend_from_slice(&0u16.to_le_bytes());
        tables.extend_from_slice(&0u16.to_le_bytes());

        // 0x29 NestedClass (1 row): NestedClass(2) + EnclosingClass(2)
        tables.extend_from_slice(&5u16.to_le_bytes()); // NestedItem
        tables.extend_from_slice(&3u16.to_le_bytes()); // Point

        while !tables.len().is_multiple_of(4) {
            tables.push(0);
        }

        // Build Metadata Root (`BSJB`) with 4 streams: `#~`, `#Strings`, `#GUID`, `#Blob`.
        let version_str = b"v4.0.30319\0\0"; // 12 bytes (multiple of 4)
        let stream_defs: [(&[u8], &[u8]); 4] = [
            (b"#~\0\0", &tables),
            (b"#Strings\0\0\0\0", &strings_bytes),
            (b"#GUID\0\0\0", &guid_bytes),
            (b"#Blob\0\0\0", &blob_bytes),
        ];

        let header_size = 16
            + version_str.len()
            + 4
            + stream_defs
                .iter()
                .map(|(name, _)| 8 + name.len())
                .sum::<usize>();

        let mut metadata_root = Vec::new();
        metadata_root.extend_from_slice(b"BSJB");
        metadata_root.extend_from_slice(&1u16.to_le_bytes()); // Major
        metadata_root.extend_from_slice(&1u16.to_le_bytes()); // Minor
        metadata_root.extend_from_slice(&0u32.to_le_bytes()); // Reserved
        metadata_root.extend_from_slice(&(version_str.len() as u32).to_le_bytes());
        metadata_root.extend_from_slice(version_str);
        metadata_root.extend_from_slice(&0u16.to_le_bytes()); // Flags
        metadata_root.extend_from_slice(&(stream_defs.len() as u16).to_le_bytes());

        let mut cur_offset = header_size;
        for (name, payload) in &stream_defs {
            metadata_root.extend_from_slice(&(cur_offset as u32).to_le_bytes());
            metadata_root.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            metadata_root.extend_from_slice(name);
            cur_offset += payload.len();
        }
        for (_, payload) in &stream_defs {
            metadata_root.extend_from_slice(payload);
        }

        // Build PE32 or PE32+ wrapper with `.text` section at RVA 0x2000, file offset 0x200.
        let text_rva: u32 = 0x2000;
        let text_raw_offset: usize = 0x200;
        let cli_header_rva: u32 = text_rva;
        let metadata_rva: u32 = text_rva + 72;

        let mut text_section = Vec::new();
        // IMAGE_COR20_HEADER (72 bytes)
        text_section.extend_from_slice(&72u32.to_le_bytes()); // cb
        text_section.extend_from_slice(&2u16.to_le_bytes()); // MajorRuntimeVersion
        text_section.extend_from_slice(&5u16.to_le_bytes()); // MinorRuntimeVersion
        text_section.extend_from_slice(&metadata_rva.to_le_bytes());
        text_section.extend_from_slice(&(metadata_root.len() as u32).to_le_bytes());
        text_section.extend_from_slice(&1u32.to_le_bytes()); // Flags (ILONLY)
        text_section.resize(72, 0);
        text_section.extend_from_slice(&metadata_root);

        let mut pe = vec![0u8; text_raw_offset];
        // DOS Header
        pe[0] = b'M';
        pe[1] = b'Z';
        let pe_offset: usize = 0x80;
        pe[0x3C..0x40].copy_from_slice(&(pe_offset as u32).to_le_bytes());

        // PE Signature
        pe[pe_offset..pe_offset + 4].copy_from_slice(b"PE\0\0");

        // COFF Header (20 bytes)
        let coff = pe_offset + 4;
        let opt_size: u16 = if pe32_plus { 240 } else { 224 };
        pe[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes()); // NumberOfSections = 1
        pe[coff + 16..coff + 18].copy_from_slice(&opt_size.to_le_bytes());

        // Optional Header
        let opt = coff + 20;
        if pe32_plus {
            pe[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes());
            pe[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes
            pe[opt + 224..opt + 228].copy_from_slice(&cli_header_rva.to_le_bytes());
            pe[opt + 228..opt + 232].copy_from_slice(&72u32.to_le_bytes());
        } else {
            pe[opt..opt + 2].copy_from_slice(&0x010Bu16.to_le_bytes());
            pe[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes
            pe[opt + 208..opt + 212].copy_from_slice(&cli_header_rva.to_le_bytes());
            pe[opt + 212..opt + 216].copy_from_slice(&72u32.to_le_bytes());
        }

        // Section Header (`.text`, 40 bytes)
        let sec = opt + opt_size as usize;
        pe[sec..sec + 5].copy_from_slice(b".text");
        let text_len = text_section.len() as u32;
        pe[sec + 8..sec + 12].copy_from_slice(&text_len.to_le_bytes()); // VirtualSize
        pe[sec + 12..sec + 16].copy_from_slice(&text_rva.to_le_bytes()); // VirtualAddress
        pe[sec + 16..sec + 20].copy_from_slice(&text_len.to_le_bytes()); // SizeOfRawData
        pe[sec + 20..sec + 24].copy_from_slice(&(text_raw_offset as u32).to_le_bytes());

        pe.extend_from_slice(&text_section);
        pe
    }

    #[test]
    fn parse_synthetic_pe32_and_pe32_plus() {
        for pe32_plus in [false, true] {
            let bytes = build_synthetic_pe(pe32_plus);
            let pe = PeFile::parse(&bytes).expect("PE header should parse");
            assert_eq!(pe.is_pe32_plus, pe32_plus);
            assert_eq!(pe.rva_to_offset(0x2000), Some(0x200));
            assert_eq!(pe.rva_to_offset(0x9999), None);

            let asm = AssemblyMetadata::from_bytes(&bytes).expect("metadata should parse");
            assert_eq!(asm.name, "SampleLib");
            assert_eq!(asm.version, AssemblyVersion::new(1, 2, 3, 4));
            assert_eq!(asm.version.to_string(), "1.2.3.4");
            assert_eq!(asm.runtime_version, "v4.0.30319");

            // AssemblyRef
            assert_eq!(asm.assembly_refs.len(), 1);
            assert_eq!(asm.assembly_refs[0].name, "System.Runtime");
            assert_eq!(asm.assembly_refs[0].version, AssemblyVersion::new(10, 0, 0, 0));

            // Namespaces
            assert!(asm.has_namespace("Sample.Utils"));
            assert!(asm.has_namespace("Sample.Models"));
            assert!(!asm.has_namespace("NonExistent"));
            assert_eq!(asm.namespaces, vec!["Sample.Models", "Sample.Utils"]);

            // Types (4 real types; `<Module>` excluded)
            assert_eq!(asm.types.len(), 4);
            assert_eq!(asm.types_in_namespace("Sample.Utils").len(), 1);
            assert_eq!(asm.types_in_namespace("Sample.Models").len(), 3);

            // Static class with extension method
            let ext_ty = asm
                .find_type("Sample.Utils.StringExtensions")
                .expect("StringExtensions found");
            assert!(ext_ty.is_public);
            assert!(ext_ty.is_static);
            assert!(!ext_ty.is_interface);
            assert!(!ext_ty.is_value_type);
            assert!(!ext_ty.is_nested);
            assert_eq!(ext_ty.generic_arity, 0);
            assert_eq!(ext_ty.fields.len(), 1);
            assert_eq!(ext_ty.fields[0].name, "Version");
            assert!(ext_ty.fields[0].is_public);
            assert!(ext_ty.fields[0].is_static);

            assert_eq!(ext_ty.methods.len(), 2);
            assert_eq!(ext_ty.methods[0].name, "Reverse");
            assert!(ext_ty.methods[0].is_public);
            assert!(ext_ty.methods[0].is_static);
            assert!(ext_ty.methods[0].is_extension);

            assert_eq!(ext_ty.methods[1].name, "Helper");
            assert!(!ext_ty.methods[1].is_public);
            assert!(ext_ty.methods[1].is_static);
            assert!(!ext_ty.methods[1].is_extension);

            // Extension methods list & lookup
            assert_eq!(
                asm.extension_methods,
                vec![(
                    "Sample.Utils".to_owned(),
                    "StringExtensions".to_owned(),
                    "Reverse".to_owned()
                )]
            );
            assert_eq!(
                asm.extension_methods_in_namespace("Sample.Utils"),
                vec![("StringExtensions", "Reverse")]
            );
            assert!(asm.extension_methods_in_namespace("Sample.Models").is_empty());

            // ValueType (struct)
            let point = asm.find_type("Sample.Models.Point").expect("Point found");
            assert!(point.is_public);
            assert!(point.is_value_type);
            assert!(!point.is_static);
            assert!(!point.is_interface);
            assert_eq!(point.fields.len(), 2);
            assert_eq!(point.fields[0].name, "X");
            assert!(point.fields[0].is_public);
            assert!(!point.fields[0].is_static);
            assert_eq!(point.fields[1].name, "_y");
            assert!(!point.fields[1].is_public);

            // Generic interface (findable with or without backtick arity)
            let irepo = asm
                .find_type("Sample.Models.IRepository`1")
                .expect("IRepository`1 found");
            assert_eq!(
                asm.find_type("Sample.Models.IRepository"),
                Some(irepo)
            );
            assert_eq!(irepo.name, "IRepository");
            assert_eq!(irepo.full_name, "Sample.Models.IRepository");
            assert_eq!(irepo.generic_arity, 1);
            assert!(irepo.is_interface);
            assert!(!irepo.is_static);
            assert_eq!(irepo.methods.len(), 1);
            assert_eq!(irepo.methods[0].name, "GetById");

            // Nested type
            let nested = asm
                .find_type("Sample.Models.Point+NestedItem")
                .expect("NestedItem found");
            assert!(nested.is_nested);
            assert!(nested.is_public);
            assert_eq!(nested.namespace, "Sample.Models");
            assert_eq!(nested.name, "NestedItem");
        }
    }

    #[test]
    fn compressed_uint_decoding() {
        assert_eq!(read_compressed_uint(&[0x00]), Some((0, 1)));
        assert_eq!(read_compressed_uint(&[0x03]), Some((0x03, 1)));
        assert_eq!(read_compressed_uint(&[0x7F]), Some((0x7F, 1)));
        assert_eq!(read_compressed_uint(&[0x80, 0x80]), Some((0x80, 2)));
        assert_eq!(read_compressed_uint(&[0xAE, 0x57]), Some((0x2E57, 2)));
        assert_eq!(read_compressed_uint(&[0xBF, 0xFF]), Some((0x3FFF, 2)));
        assert_eq!(
            read_compressed_uint(&[0xC0, 0x00, 0x40, 0x00]),
            Some((0x4000, 4))
        );
        assert_eq!(
            read_compressed_uint(&[0xDF, 0xFF, 0xFF, 0xFF]),
            Some((0x1FFF_FFFF, 4))
        );
        // Invalid / truncated
        assert_eq!(read_compressed_uint(&[]), None);
        assert_eq!(read_compressed_uint(&[0x80]), None);
        assert_eq!(read_compressed_uint(&[0xC0, 0x00, 0x01]), None);
        assert_eq!(read_compressed_uint(&[0xE0, 0x00, 0x00, 0x00]), None);
    }

    #[test]
    fn error_handling_on_corrupted_and_non_cli_inputs() {
        // Empty & tiny inputs
        assert!(matches!(
            AssemblyMetadata::from_bytes(&[]),
            Err(MetadataError::Truncated { .. })
        ));
        assert!(matches!(
            AssemblyMetadata::from_bytes(b"hello"),
            Err(MetadataError::Truncated { .. })
        ));

        // Non-PE (wrong DOS signature)
        let mut bad_dos = vec![0u8; 128];
        bad_dos[0..4].copy_from_slice(b"\x7FELF");
        assert!(matches!(
            AssemblyMetadata::from_bytes(&bad_dos),
            Err(MetadataError::InvalidDosSignature)
        ));

        // Invalid PE signature
        let mut bad_pe = build_synthetic_pe(false);
        bad_pe[0x80..0x84].copy_from_slice(b"NOPE");
        assert!(matches!(
            AssemblyMetadata::from_bytes(&bad_pe),
            Err(MetadataError::InvalidPeSignature)
        ));

        // Native PE without CLI header (zero out CLI data directory)
        let mut no_cli = build_synthetic_pe(true);
        let cli_dir = 0x80 + 4 + 20 + 224;
        no_cli[cli_dir..cli_dir + 8].fill(0);
        assert!(matches!(
            AssemblyMetadata::from_bytes(&no_cli),
            Err(MetadataError::NotCliAssembly)
        ));

        // Bad BSJB signature
        let mut bad_bsjb = build_synthetic_pe(false);
        let md_off = 0x200 + 72;
        bad_bsjb[md_off..md_off + 4].copy_from_slice(b"XXXX");
        assert!(matches!(
            AssemblyMetadata::from_bytes(&bad_bsjb),
            Err(MetadataError::InvalidMetadataSignature)
        ));

        // Systematic truncation test: truncating a valid PE at every prefix length must never panic!
        let valid = build_synthetic_pe(true);
        for len in 0..valid.len() {
            let res = AssemblyMetadata::from_bytes(&valid[..len]);
            assert!(
                res.is_err(),
                "expected error when truncated to {len}/{} bytes",
                valid.len()
            );
        }
    }

    fn find_local_dotnet_shared_dir() -> Option<std::path::PathBuf> {
        let mut roots = Vec::new();
        if let Ok(r) = std::env::var("DOTNET_ROOT") {
            roots.push(std::path::PathBuf::from(r));
        }
        if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            roots.push(std::path::PathBuf::from(home).join(".dotnet"));
        }
        roots.push(std::path::PathBuf::from("/usr/local/share/dotnet"));
        roots.push(std::path::PathBuf::from("/usr/share/dotnet"));
        for root in roots {
            let shared = root.join("shared").join("Microsoft.NETCore.App");
            if let Ok(entries) = std::fs::read_dir(&shared) {
                let mut versions: Vec<_> = entries
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.is_dir())
                    .collect();
                versions.sort();
                if let Some(latest) = versions.pop() {
                    return Some(latest);
                }
            }
        }
        None
    }

    #[test]
    fn integration_read_real_dotnet10_assemblies() {
        let Some(dotnet_dir) = find_local_dotnet_shared_dir() else {
            return;
        };

        // 1. System.Linq.dll — verify Enumerable, Where/Select extension methods, namespaces, AssemblyRef
        let linq_path = dotnet_dir.join("System.Linq.dll");
        if linq_path.exists() {
            let linq = AssemblyMetadata::from_file(&linq_path)
                .expect("should parse real System.Linq.dll");
            assert_eq!(linq.name, "System.Linq");
            assert!(linq.version.major >= 6);
            assert!(linq.runtime_version.starts_with("v4.0."));
            assert!(linq.has_namespace("System.Linq"));
            assert!(!linq.assembly_refs.is_empty());
            assert!(
                linq.assembly_refs
                    .iter()
                    .any(|r| r.name == "System.Runtime"),
                "System.Linq should reference System.Runtime"
            );

            let enumerable = linq
                .find_type("System.Linq.Enumerable")
                .expect("System.Linq.Enumerable should be present");
            assert!(enumerable.is_public);
            assert!(enumerable.is_static);
            assert!(
                enumerable
                    .methods
                    .iter()
                    .any(|m| m.name == "Where" && m.is_public && m.is_static && m.is_extension),
                "Enumerable.Where should be detected as an extension method"
            );
            assert!(
                enumerable
                    .methods
                    .iter()
                    .any(|m| m.name == "Select" && m.is_public && m.is_static && m.is_extension),
                "Enumerable.Select should be detected as an extension method"
            );

            let linq_exts = linq.extension_methods_in_namespace("System.Linq");
            assert!(linq_exts.contains(&("Enumerable", "Where")));
            assert!(linq_exts.contains(&("Enumerable", "Select")));
            assert!(linq_exts.contains(&("Enumerable", "OrderBy")));
            assert!(linq_exts.contains(&("Enumerable", "ToList")));
        }

        // 2. System.Runtime.dll — verify facade assembly parses cleanly
        let runtime_path = dotnet_dir.join("System.Runtime.dll");
        if runtime_path.exists() {
            let rt = AssemblyMetadata::from_file(&runtime_path)
                .expect("should parse real System.Runtime.dll");
            assert_eq!(rt.name, "System.Runtime");
            assert!(rt.version.major >= 6);
            assert!(rt.has_namespace("System"));
            assert!(
                rt.assembly_refs
                    .iter()
                    .any(|r| r.name == "System.Private.CoreLib")
            );
        }

        // 3. System.Private.CoreLib.dll — huge assembly (4-byte heaps & coded indices!)
        let corelib_path = dotnet_dir.join("System.Private.CoreLib.dll");
        if corelib_path.exists() {
            let corelib = AssemblyMetadata::from_file(&corelib_path)
                .expect("should parse real System.Private.CoreLib.dll");
            assert_eq!(corelib.name, "System.Private.CoreLib");
            assert!(corelib.has_namespace("System"));
            assert!(corelib.has_namespace("System.Collections.Generic"));

            let string_ty = corelib
                .find_type("System.String")
                .expect("System.String should exist");
            assert!(string_ty.is_public);
            assert!(!string_ty.is_value_type);

            let int32_ty = corelib
                .find_type("System.Int32")
                .expect("System.Int32 should exist");
            assert!(int32_ty.is_public);
            assert!(int32_ty.is_value_type);

            let list_ty = corelib
                .find_type("System.Collections.Generic.List`1")
                .expect("List`1 should exist");
            assert_eq!(list_ty.name, "List");
            assert_eq!(list_ty.generic_arity, 1);
            assert!(list_ty.is_public);

            // System.Enum is a reference class; concrete enums like System.DayOfWeek are value types
            let enum_ty = corelib.find_type("System.Enum").expect("System.Enum");
            assert!(!enum_ty.is_value_type);
            let dow_ty = corelib
                .find_type("System.DayOfWeek")
                .expect("System.DayOfWeek");
            assert!(dow_ty.is_value_type);

            eprintln!(
                "System.Private.CoreLib.dll: version={}, types={}, namespaces={}, refs={}, ext_methods={}",
                corelib.version,
                corelib.types.len(),
                corelib.namespaces.len(),
                corelib.assembly_refs.len(),
                corelib.extension_methods.len()
            );
        }
    }

    #[test]
    fn integration_parse_all_dotnet10_dlls() {
        let Some(dotnet_dir) = find_local_dotnet_shared_dir() else {
            return;
        };

        let mut parsed_count = 0usize;
        let mut total_types = 0usize;
        let mut total_extensions = 0usize;

        let mut entries: Vec<_> = std::fs::read_dir(dotnet_dir)
            .expect("read dotnet dir")
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("dll"))
            .collect();
        entries.sort();

        for path in &entries {
            match AssemblyMetadata::from_file(path) {
                Ok(asm) => {
                    parsed_count += 1;
                    total_types += asm.types.len();
                    total_extensions += asm.extension_methods.len();
                    if matches!(
                        asm.name.as_str(),
                        "System.Linq" | "System.Runtime" | "System.Private.CoreLib"
                    ) {
                        eprintln!(
                            "  {}: v{}, runtime={}, types={}, namespaces={}, refs={}, ext_methods={}",
                            asm.name,
                            asm.version,
                            asm.runtime_version,
                            asm.types.len(),
                            asm.namespaces.len(),
                            asm.assembly_refs.len(),
                            asm.extension_methods.len()
                        );
                    }
                }
                Err(MetadataError::NotCliAssembly) => {
                    // Native PE DLL without CLI header (expected if present)
                }
                Err(err) => {
                    panic!("Failed to parse {}: {err}", path.display());
                }
            }
        }

        eprintln!(
            "Parsed {parsed_count}/{} .NET 10 DLLs: total_types={total_types}, total_extension_methods={total_extensions}",
            entries.len()
        );
        assert!(parsed_count > 100, "expected >100 managed .NET 10 DLLs");
    }

    #[test]
    fn error_display_and_blob_reader() {
        // Verify Display formatting on error variants and get_blob on synthetic PE
        let bytes = build_synthetic_pe(false);
        let pe = PeFile::parse(&bytes).unwrap();
        let md_slice = pe.metadata_slice(&bytes).unwrap();
        let root = MetadataRoot::parse(md_slice).unwrap();
        assert_eq!(root.get_string(0).unwrap(), "");
        assert_eq!(root.get_blob(0).unwrap(), &[] as &[u8]);
        assert!(root.get_string(99_999).is_err());

        let err = MetadataError::NotCliAssembly;
        assert!(err.to_string().contains("CLI"));
    }
}
