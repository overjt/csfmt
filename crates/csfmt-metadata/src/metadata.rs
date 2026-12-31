//! ECMA-335 Metadata Root (`BSJB`), streams (`#~`/`#-`, `#Strings`, `#Blob`, `#GUID`, `#US`),
//! compressed integers, coded indices, and metadata tables parser.

use crate::MetadataError;
use crate::pe::{read_u16, read_u32, read_u64};

/// ECMA-335 Metadata Root signature (`"BSJB"` = `0x424A5342` LE).
const METADATA_SIGNATURE: u32 = 0x424A_5342;

/// Standard ECMA-335 (0x00..=0x2C) and Portable PDB (0x30..=0x37) metadata table IDs.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TableId {
    Module = 0x00,
    TypeRef = 0x01,
    TypeDef = 0x02,
    FieldPtr = 0x03,
    Field = 0x04,
    MethodPtr = 0x05,
    MethodDef = 0x06,
    ParamPtr = 0x07,
    Param = 0x08,
    InterfaceImpl = 0x09,
    MemberRef = 0x0A,
    Constant = 0x0B,
    CustomAttribute = 0x0C,
    FieldMarshal = 0x0D,
    DeclSecurity = 0x0E,
    ClassLayout = 0x0F,
    FieldLayout = 0x10,
    StandAloneSig = 0x11,
    EventMap = 0x12,
    EventPtr = 0x13,
    Event = 0x14,
    PropertyMap = 0x15,
    PropertyPtr = 0x16,
    Property = 0x17,
    MethodSemantics = 0x18,
    MethodImpl = 0x19,
    ModuleRef = 0x1A,
    TypeSpec = 0x1B,
    ImplMap = 0x1C,
    FieldRva = 0x1D,
    EncLog = 0x1E,
    EncMap = 0x1F,
    Assembly = 0x20,
    AssemblyProcessor = 0x21,
    AssemblyOs = 0x22,
    AssemblyRef = 0x23,
    AssemblyRefProcessor = 0x24,
    AssemblyRefOs = 0x25,
    File = 0x26,
    ExportedType = 0x27,
    ManifestResource = 0x28,
    NestedClass = 0x29,
    GenericParam = 0x2A,
    MethodSpec = 0x2B,
    GenericParamConstraint = 0x2C,
    // Portable PDB tables
    Document = 0x30,
    MethodDebugInformation = 0x31,
    LocalScope = 0x32,
    LocalVariable = 0x33,
    LocalConstant = 0x34,
    ImportScope = 0x35,
    StateMachineMethod = 0x36,
    CustomDebugInformation = 0x37,
}

impl TableId {
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// ECMA-335 coded index kinds (II.24.2.6) plus Portable PDB's `HasCustomDebugInformation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodedIndex {
    TypeDefOrRef,
    HasConstant,
    HasCustomAttribute,
    HasFieldMarshal,
    HasDeclSecurity,
    MemberRefParent,
    HasSemantics,
    MethodDefOrRef,
    MemberForwarded,
    Implementation,
    CustomAttributeType,
    ResolutionScope,
    TypeOrMethodDef,
    HasCustomDebugInformation,
}

impl CodedIndex {
    /// Number of tag bits used by this coded index.
    #[inline]
    pub const fn tag_bits(self) -> u32 {
        match self {
            Self::TypeDefOrRef
            | Self::HasConstant
            | Self::HasDeclSecurity
            | Self::Implementation
            | Self::ResolutionScope => 2,
            Self::HasCustomAttribute | Self::HasCustomDebugInformation => 5,
            Self::HasFieldMarshal
            | Self::HasSemantics
            | Self::MethodDefOrRef
            | Self::MemberForwarded
            | Self::TypeOrMethodDef => 1,
            Self::MemberRefParent | Self::CustomAttributeType => 3,
        }
    }

    /// The tables referenced by this coded index (used for 2-byte vs 4-byte sizing).
    pub const fn tables(self) -> &'static [TableId] {
        use TableId::*;
        match self {
            Self::TypeDefOrRef => &[TypeDef, TypeRef, TypeSpec],
            Self::HasConstant => &[Field, Param, Property],
            Self::HasCustomAttribute => &[
                MethodDef,
                Field,
                TypeRef,
                TypeDef,
                Param,
                InterfaceImpl,
                MemberRef,
                Module,
                DeclSecurity,
                Property,
                Event,
                StandAloneSig,
                ModuleRef,
                TypeSpec,
                Assembly,
                AssemblyRef,
                File,
                ExportedType,
                ManifestResource,
                GenericParam,
                GenericParamConstraint,
                MethodSpec,
            ],
            Self::HasFieldMarshal => &[Field, Param],
            Self::HasDeclSecurity => &[TypeDef, MethodDef, Assembly],
            Self::MemberRefParent => &[TypeDef, TypeRef, ModuleRef, MethodDef, TypeSpec],
            Self::HasSemantics => &[Event, Property],
            Self::MethodDefOrRef => &[MethodDef, MemberRef],
            Self::MemberForwarded => &[Field, MethodDef],
            Self::Implementation => &[File, AssemblyRef, ExportedType],
            Self::CustomAttributeType => &[MethodDef, MemberRef],
            Self::ResolutionScope => &[Module, ModuleRef, AssemblyRef, TypeRef],
            Self::TypeOrMethodDef => &[TypeDef, MethodDef],
            Self::HasCustomDebugInformation => &[
                MethodDef,
                Field,
                TypeRef,
                TypeDef,
                Param,
                InterfaceImpl,
                MemberRef,
                Module,
                DeclSecurity,
                Property,
                Event,
                StandAloneSig,
                ModuleRef,
                TypeSpec,
                Assembly,
                AssemblyRef,
                File,
                ExportedType,
                ManifestResource,
                GenericParam,
                GenericParamConstraint,
                MethodSpec,
                Document,
                LocalScope,
                LocalVariable,
                LocalConstant,
                ImportScope,
            ],
        }
    }

    /// Byte width (2 or 4) of this coded index given table row counts.
    #[inline]
    pub fn byte_size(self, rows: &[u32; 64]) -> usize {
        let threshold = 1u32 << (16 - self.tag_bits());
        let max_rows = self
            .tables()
            .iter()
            .map(|t| rows[t.index()])
            .max()
            .unwrap_or(0);
        if max_rows < threshold { 2 } else { 4 }
    }

    /// Decodes a raw coded index into `(tag, 1-based row index)`.
    #[inline]
    pub const fn decode(self, raw: u32) -> (u8, u32) {
        let bits = self.tag_bits();
        let mask = (1u32 << bits) - 1;
        ((raw & mask) as u8, raw >> bits)
    }
}

/// Decodes an ECMA-335 compressed unsigned integer (II.23.2).
///
/// Returns `Some((value, bytes_consumed))` or `None` if truncated or invalid.
pub fn read_compressed_uint(data: &[u8]) -> Option<(u32, usize)> {
    let b0 = *data.first()?;
    if (b0 & 0x80) == 0 {
        Some((u32::from(b0), 1))
    } else if (b0 & 0xC0) == 0x80 {
        let b1 = *data.get(1)?;
        let val = (u32::from(b0 & 0x3F) << 8) | u32::from(b1);
        Some((val, 2))
    } else if (b0 & 0xE0) == 0xC0 {
        let b1 = *data.get(1)?;
        let b2 = *data.get(2)?;
        let b3 = *data.get(3)?;
        let val = (u32::from(b0 & 0x1F) << 24)
            | (u32::from(b1) << 16)
            | (u32::from(b2) << 8)
            | u32::from(b3);
        Some((val, 4))
    } else {
        None
    }
}

/// A parsed stream header inside the ECMA-335 Metadata Root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamHeader<'a> {
    pub name: &'a str,
    pub offset: usize,
    pub size: usize,
}

/// Parsed ECMA-335 Metadata Root (`BSJB`) and slices to standard streams.
#[derive(Debug, Clone)]
pub struct MetadataRoot<'a> {
    pub major_version: u16,
    pub minor_version: u16,
    pub runtime_version: String,
    pub streams: Vec<StreamHeader<'a>>,
    pub tables_stream: &'a [u8],
    pub strings_heap: &'a [u8],
    pub blob_heap: &'a [u8],
    pub guid_heap: &'a [u8],
    pub us_heap: &'a [u8],
}

impl<'a> MetadataRoot<'a> {
    /// Parses the ECMA-335 Metadata Root starting at the `BSJB` signature.
    pub fn parse(data: &'a [u8]) -> Result<Self, MetadataError> {
        if data.len() < 20 {
            return Err(MetadataError::Truncated {
                context: "metadata root header",
            });
        }

        let signature = read_u32(data, 0, "metadata root signature")?;
        if signature != METADATA_SIGNATURE {
            return Err(MetadataError::InvalidMetadataSignature);
        }

        let major_version = read_u16(data, 4, "metadata MajorVersion")?;
        let minor_version = read_u16(data, 6, "metadata MinorVersion")?;
        let version_len = read_u32(data, 12, "metadata Version length")? as usize;

        let version_end = 16usize
            .checked_add(version_len)
            .ok_or(MetadataError::Truncated {
                context: "metadata runtime version",
            })?;
        let version_raw = data
            .get(16..version_end)
            .ok_or(MetadataError::Truncated {
                context: "metadata runtime version",
            })?;
        // Trim at first NUL byte if present.
        let trimmed = match version_raw.iter().position(|&b| b == 0) {
            Some(nul) => &version_raw[..nul],
            None => version_raw,
        };
        let runtime_version = std::str::from_utf8(trimmed)
            .map_err(|_| MetadataError::InvalidUtf8("metadata runtime version"))?
            .to_owned();

        let padded_version_len = version_len
            .checked_add(3)
            .ok_or(MetadataError::Truncated {
                context: "metadata runtime version padding",
            })?
            & !3;
        let mut pos = 16usize
            .checked_add(padded_version_len)
            .ok_or(MetadataError::Truncated {
                context: "metadata flags/streams",
            })?;

        // Flags (u16) + Streams (u16)
        let num_streams = read_u16(data, pos + 2, "metadata stream count")? as usize;
        pos = pos.checked_add(4).ok_or(MetadataError::Truncated {
            context: "metadata stream headers",
        })?;

        let mut streams = Vec::with_capacity(num_streams);
        let mut tables_stream: Option<&'a [u8]> = None;
        let mut strings_heap: &'a [u8] = &[];
        let mut blob_heap: &'a [u8] = &[];
        let mut guid_heap: &'a [u8] = &[];
        let mut us_heap: &'a [u8] = &[];

        for _ in 0..num_streams {
            let offset = read_u32(data, pos, "stream offset")? as usize;
            let size = read_u32(data, pos + 4, "stream size")? as usize;
            pos = pos.checked_add(8).ok_or(MetadataError::Truncated {
                context: "stream header name",
            })?;

            let rest = data.get(pos..).ok_or(MetadataError::Truncated {
                context: "stream header name",
            })?;
            let nul_rel = rest
                .iter()
                .position(|&b| b == 0)
                .ok_or(MetadataError::InvalidStreamHeader(
                    "unterminated stream name",
                ))?;
            let name = std::str::from_utf8(&rest[..nul_rel])
                .map_err(|_| MetadataError::InvalidUtf8("stream header name"))?;

            // Name including NUL terminator, padded up to 4-byte boundary.
            let padded_name_len = (nul_rel + 1 + 3) & !3;
            pos = pos
                .checked_add(padded_name_len)
                .ok_or(MetadataError::Truncated {
                    context: "stream header padding",
                })?;
            if pos > data.len() {
                return Err(MetadataError::Truncated {
                    context: "stream header padding",
                });
            }

            let stream_end = offset
                .checked_add(size)
                .ok_or(MetadataError::InvalidStreamHeader("stream offset overflow"))?;
            let slice = data
                .get(offset..stream_end)
                .ok_or(MetadataError::Truncated {
                    context: "metadata stream payload",
                })?;

            match name {
                "#~" | "#-" => tables_stream = Some(slice),
                "#Strings" => strings_heap = slice,
                "#Blob" => blob_heap = slice,
                "#GUID" => guid_heap = slice,
                "#US" => us_heap = slice,
                _ => {}
            }

            streams.push(StreamHeader { name, offset, size });
        }

        let tables_stream = tables_stream.ok_or(MetadataError::MissingStream("#~ / #-"))?;

        Ok(Self {
            major_version,
            minor_version,
            runtime_version,
            streams,
            tables_stream,
            strings_heap,
            blob_heap,
            guid_heap,
            us_heap,
        })
    }

    /// Reads a NUL-terminated UTF-8 string from the `#Strings` heap at `index`.
    pub fn get_string(&self, index: u32) -> Result<&'a str, MetadataError> {
        let idx = index as usize;
        if idx == 0 {
            return Ok("");
        }
        let rest = self
            .strings_heap
            .get(idx..)
            .ok_or(MetadataError::InvalidIndex {
                context: "#Strings heap",
                index,
            })?;
        let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        std::str::from_utf8(&rest[..end])
            .map_err(|_| MetadataError::InvalidUtf8("#Strings heap entry"))
    }

    /// Reads a length-prefixed slice from the `#Blob` heap at `index`.
    pub fn get_blob(&self, index: u32) -> Result<&'a [u8], MetadataError> {
        let idx = index as usize;
        if idx == 0 {
            return Ok(&[]);
        }
        let rest = self
            .blob_heap
            .get(idx..)
            .ok_or(MetadataError::InvalidIndex {
                context: "#Blob heap",
                index,
            })?;
        let (len, prefix_len) =
            read_compressed_uint(rest).ok_or(MetadataError::InvalidIndex {
                context: "#Blob length prefix",
                index,
            })?;
        let end = prefix_len
            .checked_add(len as usize)
            .ok_or(MetadataError::InvalidIndex {
                context: "#Blob entry",
                index,
            })?;
        rest.get(prefix_len..end)
            .ok_or(MetadataError::InvalidIndex {
                context: "#Blob entry",
                index,
            })
    }
}

/// Parsed `#~` or `#-` metadata tables stream with computed offsets for every table.
#[derive(Debug, Clone)]
pub struct TablesStream<'a> {
    data: &'a [u8],
    pub major_version: u8,
    pub minor_version: u8,
    pub heap_sizes: u8,
    pub valid_mask: u64,
    pub sorted_mask: u64,
    pub rows: [u32; 64],
    table_offsets: [usize; 64],
    row_sizes: [usize; 64],
}

impl<'a> TablesStream<'a> {
    /// Parses the `#~` / `#-` tables stream header and computes exact offsets and row sizes
    /// for all present tables.
    pub fn parse(data: &'a [u8]) -> Result<Self, MetadataError> {
        if data.len() < 24 {
            return Err(MetadataError::Truncated {
                context: "#~ tables header",
            });
        }

        let major_version = data[4];
        let minor_version = data[5];
        let heap_sizes = data[6];
        let valid_mask = read_u64(data, 8, "#~ Valid bitmask")?;
        let sorted_mask = read_u64(data, 16, "#~ Sorted bitmask")?;

        let mut rows = [0u32; 64];
        let mut pos = 24usize;
        for tid in 0..64u8 {
            if (valid_mask & (1u64 << tid)) != 0 {
                rows[tid as usize] = read_u32(data, pos, "#~ table row count")?;
                pos = pos.checked_add(4).ok_or(MetadataError::Truncated {
                    context: "#~ table row counts",
                })?;
            }
        }

        // Uncompressed `#-` streams with bit 0x40 set include a 4-byte extra data field.
        if (heap_sizes & 0x40) != 0 {
            pos = pos.checked_add(4).ok_or(MetadataError::Truncated {
                context: "#- extra data",
            })?;
            if pos > data.len() {
                return Err(MetadataError::Truncated {
                    context: "#- extra data",
                });
            }
        }

        let mut table_offsets = [0usize; 64];
        let mut row_sizes = [0usize; 64];

        for tid in 0..64u8 {
            if (valid_mask & (1u64 << tid)) != 0 {
                let row_size =
                    compute_row_size(tid, heap_sizes, &rows, major_version, minor_version)?;
                row_sizes[tid as usize] = row_size;
                table_offsets[tid as usize] = pos;
                let table_bytes = (rows[tid as usize] as usize)
                    .checked_mul(row_size)
                    .ok_or(MetadataError::InvalidTablesHeader("table byte size overflow"))?;
                pos = pos
                    .checked_add(table_bytes)
                    .ok_or(MetadataError::Truncated {
                        context: "metadata table rows",
                    })?;
                if pos > data.len() {
                    return Err(MetadataError::Truncated {
                        context: "metadata table rows",
                    });
                }
            }
        }

        Ok(Self {
            data,
            major_version,
            minor_version,
            heap_sizes,
            valid_mask,
            sorted_mask,
            rows,
            table_offsets,
            row_sizes,
        })
    }

    #[inline]
    pub fn row_count(&self, table: TableId) -> u32 {
        self.rows[table.index()]
    }

    #[inline]
    pub fn string_index_size(&self) -> usize {
        if (self.heap_sizes & 0x01) != 0 { 4 } else { 2 }
    }

    #[inline]
    pub fn guid_index_size(&self) -> usize {
        if (self.heap_sizes & 0x02) != 0 { 4 } else { 2 }
    }

    #[inline]
    pub fn blob_index_size(&self) -> usize {
        if (self.heap_sizes & 0x04) != 0 { 4 } else { 2 }
    }

    #[inline]
    pub fn table_index_size(&self, table: TableId) -> usize {
        table_idx_size(&self.rows, table)
    }

    #[inline]
    pub fn coded_index_size(&self, coded: CodedIndex) -> usize {
        coded.byte_size(&self.rows)
    }

    /// Returns the raw byte slice for 1-based row `row` in `table`.
    pub fn row_slice(&self, table: TableId, row: u32) -> Option<&'a [u8]> {
        let count = self.rows[table.index()];
        if row == 0 || row > count {
            return None;
        }
        let row_size = self.row_sizes[table.index()];
        let start = self.table_offsets[table.index()] + ((row - 1) as usize) * row_size;
        self.data.get(start..start + row_size)
    }

    pub fn read_module(&self, row: u32) -> Option<ModuleRow> {
        let s = self.row_slice(TableId::Module, row)?;
        let name = read_index(s, 2, self.string_index_size());
        Some(ModuleRow { name })
    }

    pub fn read_type_ref(&self, row: u32) -> Option<TypeRefRow> {
        let s = self.row_slice(TableId::TypeRef, row)?;
        let rs_sz = self.coded_index_size(CodedIndex::ResolutionScope);
        let str_sz = self.string_index_size();
        let resolution_scope = read_index(s, 0, rs_sz);
        let name = read_index(s, rs_sz, str_sz);
        let namespace = read_index(s, rs_sz + str_sz, str_sz);
        Some(TypeRefRow {
            resolution_scope,
            name,
            namespace,
        })
    }

    pub fn read_type_def(&self, row: u32) -> Option<TypeDefRow> {
        let s = self.row_slice(TableId::TypeDef, row)?;
        let str_sz = self.string_index_size();
        let tdr_sz = self.coded_index_size(CodedIndex::TypeDefOrRef);
        let field_sz = list_idx_size(&self.rows, TableId::Field, TableId::FieldPtr);
        let method_sz = list_idx_size(&self.rows, TableId::MethodDef, TableId::MethodPtr);

        let flags = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        let mut off = 4;
        let name = read_index(s, off, str_sz);
        off += str_sz;
        let namespace = read_index(s, off, str_sz);
        off += str_sz;
        let extends = read_index(s, off, tdr_sz);
        off += tdr_sz;
        let field_list = read_index(s, off, field_sz);
        off += field_sz;
        let method_list = read_index(s, off, method_sz);

        Some(TypeDefRow {
            flags,
            name,
            namespace,
            extends,
            field_list,
            method_list,
        })
    }

    pub fn read_field_ptr(&self, row: u32) -> Option<u32> {
        let s = self.row_slice(TableId::FieldPtr, row)?;
        Some(read_index(s, 0, self.table_index_size(TableId::Field)))
    }

    pub fn read_field(&self, row: u32) -> Option<FieldRow> {
        let s = self.row_slice(TableId::Field, row)?;
        let str_sz = self.string_index_size();
        let blob_sz = self.blob_index_size();
        let flags = u16::from_le_bytes([s[0], s[1]]);
        let name = read_index(s, 2, str_sz);
        let signature = read_index(s, 2 + str_sz, blob_sz);
        Some(FieldRow {
            flags,
            name,
            signature,
        })
    }

    pub fn read_method_ptr(&self, row: u32) -> Option<u32> {
        let s = self.row_slice(TableId::MethodPtr, row)?;
        Some(read_index(s, 0, self.table_index_size(TableId::MethodDef)))
    }

    pub fn read_method_def(&self, row: u32) -> Option<MethodDefRow> {
        let s = self.row_slice(TableId::MethodDef, row)?;
        let str_sz = self.string_index_size();
        let blob_sz = self.blob_index_size();
        let param_sz = list_idx_size(&self.rows, TableId::Param, TableId::ParamPtr);

        let rva = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        let impl_flags = u16::from_le_bytes([s[4], s[5]]);
        let flags = u16::from_le_bytes([s[6], s[7]]);
        let name = read_index(s, 8, str_sz);
        let signature = read_index(s, 8 + str_sz, blob_sz);
        let param_list = read_index(s, 8 + str_sz + blob_sz, param_sz);

        Some(MethodDefRow {
            rva,
            impl_flags,
            flags,
            name,
            signature,
            param_list,
        })
    }

    pub fn read_member_ref(&self, row: u32) -> Option<MemberRefRow> {
        let s = self.row_slice(TableId::MemberRef, row)?;
        let mrp_sz = self.coded_index_size(CodedIndex::MemberRefParent);
        let str_sz = self.string_index_size();
        let blob_sz = self.blob_index_size();

        let class = read_index(s, 0, mrp_sz);
        let name = read_index(s, mrp_sz, str_sz);
        let signature = read_index(s, mrp_sz + str_sz, blob_sz);
        Some(MemberRefRow {
            class,
            name,
            signature,
        })
    }

    pub fn read_custom_attribute(&self, row: u32) -> Option<CustomAttributeRow> {
        let s = self.row_slice(TableId::CustomAttribute, row)?;
        let parent_sz = self.coded_index_size(CodedIndex::HasCustomAttribute);
        let type_sz = self.coded_index_size(CodedIndex::CustomAttributeType);
        let blob_sz = self.blob_index_size();

        let parent = read_index(s, 0, parent_sz);
        let attr_type = read_index(s, parent_sz, type_sz);
        let value = read_index(s, parent_sz + type_sz, blob_sz);
        Some(CustomAttributeRow {
            parent,
            attr_type,
            value,
        })
    }

    pub fn read_assembly(&self, row: u32) -> Option<AssemblyRow> {
        let s = self.row_slice(TableId::Assembly, row)?;
        let blob_sz = self.blob_index_size();
        let str_sz = self.string_index_size();

        let major = u16::from_le_bytes([s[4], s[5]]);
        let minor = u16::from_le_bytes([s[6], s[7]]);
        let build = u16::from_le_bytes([s[8], s[9]]);
        let revision = u16::from_le_bytes([s[10], s[11]]);
        let flags = u32::from_le_bytes([s[12], s[13], s[14], s[15]]);
        let name = read_index(s, 16 + blob_sz, str_sz);
        let culture = read_index(s, 16 + blob_sz + str_sz, str_sz);

        Some(AssemblyRow {
            major,
            minor,
            build,
            revision,
            flags,
            name,
            culture,
        })
    }

    pub fn read_assembly_ref(&self, row: u32) -> Option<AssemblyRefRow> {
        let s = self.row_slice(TableId::AssemblyRef, row)?;
        let blob_sz = self.blob_index_size();
        let str_sz = self.string_index_size();

        let major = u16::from_le_bytes([s[0], s[1]]);
        let minor = u16::from_le_bytes([s[2], s[3]]);
        let build = u16::from_le_bytes([s[4], s[5]]);
        let revision = u16::from_le_bytes([s[6], s[7]]);
        let flags = u32::from_le_bytes([s[8], s[9], s[10], s[11]]);
        let name = read_index(s, 12 + blob_sz, str_sz);
        let culture = read_index(s, 12 + blob_sz + str_sz, str_sz);

        Some(AssemblyRefRow {
            major,
            minor,
            build,
            revision,
            flags,
            name,
            culture,
        })
    }

    pub fn read_exported_type(&self, row: u32) -> Option<ExportedTypeRow> {
        let s = self.row_slice(TableId::ExportedType, row)?;
        let str_sz = self.string_index_size();
        let impl_sz = self.coded_index_size(CodedIndex::Implementation);

        let flags = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        let type_def_id = u32::from_le_bytes([s[4], s[5], s[6], s[7]]);
        let name = read_index(s, 8, str_sz);
        let namespace = read_index(s, 8 + str_sz, str_sz);
        let implementation = read_index(s, 8 + 2 * str_sz, impl_sz);

        Some(ExportedTypeRow {
            flags,
            type_def_id,
            name,
            namespace,
            implementation,
        })
    }

    pub fn read_nested_class(&self, row: u32) -> Option<NestedClassRow> {
        let s = self.row_slice(TableId::NestedClass, row)?;
        let td_sz = self.table_index_size(TableId::TypeDef);
        let nested_class = read_index(s, 0, td_sz);
        let enclosing_class = read_index(s, td_sz, td_sz);
        Some(NestedClassRow {
            nested_class,
            enclosing_class,
        })
    }

    pub fn read_interface_impl(&self, row: u32) -> Option<InterfaceImplRow> {
        let s = self.row_slice(TableId::InterfaceImpl, row)?;
        let td_sz = self.table_index_size(TableId::TypeDef);
        let class = read_index(s, 0, td_sz);
        let interface = read_index(s, td_sz, self.coded_index_size(CodedIndex::TypeDefOrRef));
        Some(InterfaceImplRow { class, interface })
    }

    /// The signature blob of a `TypeSpec` row.
    pub fn read_type_spec(&self, row: u32) -> Option<u32> {
        let s = self.row_slice(TableId::TypeSpec, row)?;
        Some(read_index(s, 0, self.blob_index_size()))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct InterfaceImplRow {
    pub class: u32,
    pub interface: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct ModuleRow {
    pub name: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct TypeRefRow {
    pub resolution_scope: u32,
    pub name: u32,
    pub namespace: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct TypeDefRow {
    pub flags: u32,
    pub name: u32,
    pub namespace: u32,
    pub extends: u32,
    pub field_list: u32,
    pub method_list: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct FieldRow {
    pub flags: u16,
    pub name: u32,
    pub signature: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct MethodDefRow {
    pub rva: u32,
    pub impl_flags: u16,
    pub flags: u16,
    pub name: u32,
    pub signature: u32,
    pub param_list: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct MemberRefRow {
    pub class: u32,
    pub name: u32,
    pub signature: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct CustomAttributeRow {
    pub parent: u32,
    pub attr_type: u32,
    pub value: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct AssemblyRow {
    pub major: u16,
    pub minor: u16,
    pub build: u16,
    pub revision: u16,
    pub flags: u32,
    pub name: u32,
    pub culture: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct AssemblyRefRow {
    pub major: u16,
    pub minor: u16,
    pub build: u16,
    pub revision: u16,
    pub flags: u32,
    pub name: u32,
    pub culture: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct ExportedTypeRow {
    pub flags: u32,
    pub type_def_id: u32,
    pub name: u32,
    pub namespace: u32,
    pub implementation: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct NestedClassRow {
    pub nested_class: u32,
    pub enclosing_class: u32,
}

#[inline]
fn read_index(slice: &[u8], offset: usize, width: usize) -> u32 {
    if width == 2 {
        u32::from(u16::from_le_bytes([slice[offset], slice[offset + 1]]))
    } else {
        u32::from_le_bytes([
            slice[offset],
            slice[offset + 1],
            slice[offset + 2],
            slice[offset + 3],
        ])
    }
}

#[inline]
fn table_idx_size(rows: &[u32; 64], table: TableId) -> usize {
    if rows[table.index()] < 65_536 { 2 } else { 4 }
}

/// For list pointer columns (`FieldList`, `MethodList`, `ParamList`, `EventList`, `PropertyList`),
/// uncompressed `#-` streams indirect through `*Ptr` tables when those tables have rows.
#[inline]
fn list_idx_size(rows: &[u32; 64], target: TableId, ptr_table: TableId) -> usize {
    if rows[ptr_table.index()] > 0 {
        table_idx_size(rows, ptr_table)
    } else {
        table_idx_size(rows, target)
    }
}

/// Computes the exact row size in bytes for any standard ECMA-335 (0x00..=0x2C)
/// or Portable PDB (0x30..=0x37) table.
fn compute_row_size(
    tid: u8,
    heap_sizes: u8,
    rows: &[u32; 64],
    major_version: u8,
    minor_version: u8,
) -> Result<usize, MetadataError> {
    use CodedIndex::*;
    use TableId::*;

    let s = if (heap_sizes & 0x01) != 0 { 4 } else { 2 };
    let g = if (heap_sizes & 0x02) != 0 { 4 } else { 2 };
    let b = if (heap_sizes & 0x04) != 0 { 4 } else { 2 };
    let t = |table: TableId| table_idx_size(rows, table);
    let c = |coded: CodedIndex| coded.byte_size(rows);

    let size = match tid {
        0x00 => 2 + s + g + g + g, // Module
        0x01 => c(ResolutionScope) + s + s, // TypeRef
        0x02 => {
            // TypeDef
            4 + s
                + s
                + c(TypeDefOrRef)
                + list_idx_size(rows, Field, FieldPtr)
                + list_idx_size(rows, MethodDef, MethodPtr)
        }
        0x03 => t(Field),     // FieldPtr
        0x04 => 2 + s + b,    // Field
        0x05 => t(MethodDef), // MethodPtr
        0x06 => 4 + 2 + 2 + s + b + list_idx_size(rows, Param, ParamPtr), // MethodDef
        0x07 => t(Param),     // ParamPtr
        0x08 => 2 + 2 + s,    // Param
        0x09 => t(TypeDef) + c(TypeDefOrRef), // InterfaceImpl
        0x0A => c(MemberRefParent) + s + b, // MemberRef
        0x0B => 2 + c(HasConstant) + b, // Constant (Type: u8, Padding: u8, Parent, Value)
        0x0C => c(HasCustomAttribute) + c(CustomAttributeType) + b, // CustomAttribute
        0x0D => c(HasFieldMarshal) + b, // FieldMarshal
        0x0E => 2 + c(HasDeclSecurity) + b, // DeclSecurity
        0x0F => 2 + 4 + t(TypeDef), // ClassLayout
        0x10 => 4 + t(Field), // FieldLayout
        0x11 => b,            // StandAloneSig
        0x12 => t(TypeDef) + list_idx_size(rows, Event, EventPtr), // EventMap
        0x13 => t(Event),     // EventPtr
        0x14 => 2 + s + c(TypeDefOrRef), // Event
        0x15 => t(TypeDef) + list_idx_size(rows, Property, PropertyPtr), // PropertyMap
        0x16 => t(Property),  // PropertyPtr
        0x17 => 2 + s + b,    // Property
        0x18 => 2 + t(MethodDef) + c(HasSemantics), // MethodSemantics
        0x19 => t(TypeDef) + c(MethodDefOrRef) + c(MethodDefOrRef), // MethodImpl
        0x1A => s,            // ModuleRef
        0x1B => b,            // TypeSpec
        0x1C => 2 + c(MemberForwarded) + s + t(ModuleRef), // ImplMap
        0x1D => 4 + t(Field), // FieldRVA
        0x1E => 4 + 4,        // ENCLog
        0x1F => 4,            // ENCMap
        0x20 => 4 + 2 + 2 + 2 + 2 + 4 + b + s + s, // Assembly
        0x21 => 4,            // AssemblyProcessor
        0x22 => 4 + 4 + 4,    // AssemblyOS
        0x23 => 2 + 2 + 2 + 2 + 4 + b + s + s + b, // AssemblyRef
        0x24 => 4 + t(AssemblyRef), // AssemblyRefProcessor
        0x25 => 4 + 4 + 4 + t(AssemblyRef), // AssemblyRefOS
        0x26 => 4 + s + b,    // File
        0x27 => 4 + 4 + s + s + c(Implementation), // ExportedType
        0x28 => 4 + 4 + s + c(Implementation), // ManifestResource
        0x29 => t(TypeDef) + t(TypeDef), // NestedClass
        0x2A => {
            // GenericParam (v1.0 beta had an extra Kind column; standard v2.0 does not)
            if major_version == 1 && minor_version == 0 {
                2 + 2 + c(TypeOrMethodDef) + s + c(TypeDefOrRef)
            } else {
                2 + 2 + c(TypeOrMethodDef) + s
            }
        }
        0x2B => c(MethodDefOrRef) + b, // MethodSpec
        0x2C => t(GenericParam) + c(TypeDefOrRef), // GenericParamConstraint
        // Portable PDB tables (0x30..=0x37)
        0x30 => b + g + b + g, // Document
        0x31 => t(Document) + b, // MethodDebugInformation
        0x32 => {
            t(MethodDef)
                + t(ImportScope)
                + t(LocalVariable)
                + t(LocalConstant)
                + 4
                + 4
        } // LocalScope
        0x33 => 2 + 2 + s,     // LocalVariable
        0x34 => s + b,         // LocalConstant
        0x35 => t(ImportScope) + b, // ImportScope
        0x36 => t(MethodDef) + t(MethodDef), // StateMachineMethod
        0x37 => c(HasCustomDebugInformation) + g + b, // CustomDebugInformation
        other => return Err(MetadataError::UnsupportedTable(other)),
    };
    Ok(size)
}
