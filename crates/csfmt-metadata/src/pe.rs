//! PE32 / PE32+ binary parser and CLI header (`IMAGE_COR20_HEADER`) reader.

use crate::MetadataError;

/// DOS header magic (`"MZ"`).
const DOS_MAGIC: u16 = 0x5A4D;
/// Offset in DOS header of `e_lfanew` (`u32` file offset to PE signature).
const DOS_LFANEW_OFFSET: usize = 0x3C;
/// PE signature (`"PE\0\0"`).
const PE_SIGNATURE: [u8; 4] = *b"PE\0\0";
/// COFF File Header size in bytes.
const COFF_HEADER_SIZE: usize = 20;
/// PE32 Optional Header magic.
const PE32_MAGIC: u16 = 0x010B;
/// PE32+ Optional Header magic.
const PE32_PLUS_MAGIC: u16 = 0x020B;
/// PE32 offset of `NumberOfRvaAndSizes` within Optional Header.
const PE32_NUM_RVA_OFFSET: usize = 92;
/// PE32+ offset of `NumberOfRvaAndSizes` within Optional Header.
const PE32_PLUS_NUM_RVA_OFFSET: usize = 108;
/// PE32 offset of Data Directory #14 (CLI Header) within Optional Header (`96 + 14 * 8`).
const PE32_CLI_DIR_OFFSET: usize = 208;
/// PE32+ offset of Data Directory #14 (CLI Header) within Optional Header (`112 + 14 * 8`).
const PE32_PLUS_CLI_DIR_OFFSET: usize = 224;
/// Index of the CLI header entry in the PE Data Directories array.
const CLI_DATA_DIR_INDEX: u32 = 14;
/// Size of a PE Section Header entry in bytes.
const SECTION_HEADER_SIZE: usize = 40;
/// Minimum size of `IMAGE_COR20_HEADER` (CLI Header) in bytes.
const CLI_HEADER_MIN_SIZE: u32 = 72;

/// Parsed PE section header needed for RVA-to-file-offset translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionHeader {
    pub name: [u8; 8],
    pub virtual_size: u32,
    pub virtual_address: u32,
    pub size_of_raw_data: u32,
    pub pointer_to_raw_data: u32,
}

/// Parsed `IMAGE_COR20_HEADER` (ECMA-335 II.25.3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CliHeader {
    pub cb: u32,
    pub major_runtime_version: u16,
    pub minor_runtime_version: u16,
    pub metadata_rva: u32,
    pub metadata_size: u32,
    pub flags: u32,
    pub entry_point_token: u32,
}

/// Parsed PE32 / PE32+ image containing section headers and CLI header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeFile {
    pub is_pe32_plus: bool,
    pub sections: Vec<SectionHeader>,
    pub cli_header: CliHeader,
}

impl PeFile {
    /// Parses a PE32 or PE32+ binary image and locates its CLI header.
    pub fn parse(bytes: &[u8]) -> Result<Self, MetadataError> {
        // 1. Validate DOS header ("MZ" + e_lfanew at 0x3C).
        if bytes.len() < DOS_LFANEW_OFFSET + 4 {
            return Err(MetadataError::Truncated {
                context: "DOS header",
            });
        }
        let dos_magic = read_u16(bytes, 0, "DOS magic")?;
        if dos_magic != DOS_MAGIC {
            return Err(MetadataError::InvalidDosSignature);
        }
        let pe_offset = read_u32(bytes, DOS_LFANEW_OFFSET, "DOS e_lfanew")? as usize;

        // 2. Validate PE\0\0 signature.
        let sig_end = pe_offset
            .checked_add(4)
            .ok_or(MetadataError::Truncated {
                context: "PE signature",
            })?;
        let sig = bytes
            .get(pe_offset..sig_end)
            .ok_or(MetadataError::Truncated {
                context: "PE signature",
            })?;
        if sig != PE_SIGNATURE {
            return Err(MetadataError::InvalidPeSignature);
        }

        // 3. Parse COFF File Header (20 bytes).
        let coff_offset = sig_end;
        let opt_offset = coff_offset
            .checked_add(COFF_HEADER_SIZE)
            .ok_or(MetadataError::Truncated {
                context: "COFF header",
            })?;
        if opt_offset > bytes.len() {
            return Err(MetadataError::Truncated {
                context: "COFF header",
            });
        }
        let number_of_sections = read_u16(bytes, coff_offset + 2, "COFF NumberOfSections")? as usize;
        let size_of_optional_header =
            read_u16(bytes, coff_offset + 16, "COFF SizeOfOptionalHeader")? as usize;

        let sections_offset = opt_offset
            .checked_add(size_of_optional_header)
            .ok_or(MetadataError::Truncated {
                context: "PE optional header",
            })?;
        if sections_offset > bytes.len() {
            return Err(MetadataError::Truncated {
                context: "PE optional header",
            });
        }
        if size_of_optional_header < 2 {
            return Err(MetadataError::NotCliAssembly);
        }

        // 4. Parse Optional Header (PE32 vs PE32+) and CLI Data Directory (#14).
        let magic = read_u16(bytes, opt_offset, "Optional Header magic")?;
        let (is_pe32_plus, num_rva_offset, cli_dir_offset) = match magic {
            PE32_MAGIC => (false, PE32_NUM_RVA_OFFSET, PE32_CLI_DIR_OFFSET),
            PE32_PLUS_MAGIC => (true, PE32_PLUS_NUM_RVA_OFFSET, PE32_PLUS_CLI_DIR_OFFSET),
            _ => return Err(MetadataError::InvalidOptionalHeader { magic }),
        };

        if size_of_optional_header < cli_dir_offset + 8 {
            return Err(MetadataError::NotCliAssembly);
        }
        let num_rva_and_sizes = read_u32(
            bytes,
            opt_offset + num_rva_offset,
            "Optional Header NumberOfRvaAndSizes",
        )?;
        if num_rva_and_sizes <= CLI_DATA_DIR_INDEX {
            return Err(MetadataError::NotCliAssembly);
        }

        let cli_header_rva = read_u32(
            bytes,
            opt_offset + cli_dir_offset,
            "CLI Data Directory RVA",
        )?;
        let cli_header_size = read_u32(
            bytes,
            opt_offset + cli_dir_offset + 4,
            "CLI Data Directory Size",
        )?;
        if cli_header_rva == 0 || cli_header_size < CLI_HEADER_MIN_SIZE {
            return Err(MetadataError::NotCliAssembly);
        }

        // 5. Parse Section Table.
        let sections_bytes = number_of_sections
            .checked_mul(SECTION_HEADER_SIZE)
            .ok_or(MetadataError::Truncated {
                context: "section headers",
            })?;
        let sections_end = sections_offset
            .checked_add(sections_bytes)
            .ok_or(MetadataError::Truncated {
                context: "section headers",
            })?;
        if sections_end > bytes.len() {
            return Err(MetadataError::Truncated {
                context: "section headers",
            });
        }

        let mut sections = Vec::with_capacity(number_of_sections);
        for i in 0..number_of_sections {
            let base = sections_offset + i * SECTION_HEADER_SIZE;
            let mut name = [0u8; 8];
            name.copy_from_slice(&bytes[base..base + 8]);
            let virtual_size = read_u32(bytes, base + 8, "section VirtualSize")?;
            let virtual_address = read_u32(bytes, base + 12, "section VirtualAddress")?;
            let size_of_raw_data = read_u32(bytes, base + 16, "section SizeOfRawData")?;
            let pointer_to_raw_data = read_u32(bytes, base + 20, "section PointerToRawData")?;
            sections.push(SectionHeader {
                name,
                virtual_size,
                virtual_address,
                size_of_raw_data,
                pointer_to_raw_data,
            });
        }

        // 6. Parse IMAGE_COR20_HEADER (CLI Header).
        let cli_offset = rva_to_offset_in(&sections, cli_header_rva).ok_or(
            MetadataError::InvalidRva {
                rva: cli_header_rva,
                size: cli_header_size,
            },
        )?;
        let cli_end = cli_offset
            .checked_add(CLI_HEADER_MIN_SIZE as usize)
            .ok_or(MetadataError::Truncated {
                context: "CLI header",
            })?;
        if cli_end > bytes.len() {
            return Err(MetadataError::Truncated {
                context: "CLI header",
            });
        }

        let cb = read_u32(bytes, cli_offset, "CLI cb")?;
        if cb < CLI_HEADER_MIN_SIZE {
            return Err(MetadataError::InvalidCliHeader("CLI header cb < 72"));
        }
        let major_runtime_version = read_u16(bytes, cli_offset + 4, "CLI MajorRuntimeVersion")?;
        let minor_runtime_version = read_u16(bytes, cli_offset + 6, "CLI MinorRuntimeVersion")?;
        let metadata_rva = read_u32(bytes, cli_offset + 8, "CLI MetaData RVA")?;
        let metadata_size = read_u32(bytes, cli_offset + 12, "CLI MetaData Size")?;
        let flags = read_u32(bytes, cli_offset + 16, "CLI Flags")?;
        let entry_point_token = read_u32(bytes, cli_offset + 20, "CLI EntryPointToken")?;

        if metadata_rva == 0 || metadata_size == 0 {
            return Err(MetadataError::InvalidCliHeader(
                "missing metadata RVA or size",
            ));
        }

        Ok(Self {
            is_pe32_plus,
            sections,
            cli_header: CliHeader {
                cb,
                major_runtime_version,
                minor_runtime_version,
                metadata_rva,
                metadata_size,
                flags,
                entry_point_token,
            },
        })
    }

    /// Converts a Relative Virtual Address (RVA) to a raw file byte offset.
    pub fn rva_to_offset(&self, rva: u32) -> Option<usize> {
        rva_to_offset_in(&self.sections, rva)
    }

    /// Returns the raw byte slice corresponding to the CLI MetaData directory.
    pub fn metadata_slice<'a>(&self, bytes: &'a [u8]) -> Result<&'a [u8], MetadataError> {
        let rva = self.cli_header.metadata_rva;
        let size = self.cli_header.metadata_size;
        let offset = self
            .rva_to_offset(rva)
            .ok_or(MetadataError::InvalidRva { rva, size })?;
        let end = offset
            .checked_add(size as usize)
            .ok_or(MetadataError::InvalidRva { rva, size })?;
        bytes
            .get(offset..end)
            .ok_or(MetadataError::Truncated {
                context: "CLI metadata root",
            })
    }
}

fn rva_to_offset_in(sections: &[SectionHeader], rva: u32) -> Option<usize> {
    for section in sections {
        let span = if section.virtual_size != 0 {
            section.virtual_size
        } else {
            section.size_of_raw_data
        };
        let virtual_end = section.virtual_address.checked_add(span)?;
        if rva >= section.virtual_address && rva < virtual_end {
            let delta = rva - section.virtual_address;
            if delta < section.size_of_raw_data {
                return section
                    .pointer_to_raw_data
                    .checked_add(delta)
                    .map(|off| off as usize);
            }
        }
    }
    None
}

pub(crate) fn read_u16(
    bytes: &[u8],
    offset: usize,
    context: &'static str,
) -> Result<u16, MetadataError> {
    let end = offset
        .checked_add(2)
        .ok_or(MetadataError::Truncated { context })?;
    let slice = bytes
        .get(offset..end)
        .ok_or(MetadataError::Truncated { context })?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

pub(crate) fn read_u32(
    bytes: &[u8],
    offset: usize,
    context: &'static str,
) -> Result<u32, MetadataError> {
    let end = offset
        .checked_add(4)
        .ok_or(MetadataError::Truncated { context })?;
    let slice = bytes
        .get(offset..end)
        .ok_or(MetadataError::Truncated { context })?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

pub(crate) fn read_u64(
    bytes: &[u8],
    offset: usize,
    context: &'static str,
) -> Result<u64, MetadataError> {
    let end = offset
        .checked_add(8)
        .ok_or(MetadataError::Truncated { context })?;
    let slice = bytes
        .get(offset..end)
        .ok_or(MetadataError::Truncated { context })?;
    Ok(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}
