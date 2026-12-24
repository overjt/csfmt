//! Reading and writing C# source files: encoding detection and atomic writes.
//!
//! Like Roslyn (`EncodedStringText`), a file is decoded from its byte order mark
//! (UTF-8, UTF-16 LE/BE), otherwise as UTF-8 when valid, otherwise with Roslyn's fallback
//! encoding: `Encoding.GetEncoding(0)`, the operating system's ANSI code page. That is
//! Windows-1252 on (western) Windows, and UTF-8 everywhere else. Every decoder replaces
//! invalid sequences with `U+FFFD` (.NET's replacement fallback, which, like
//! `String::from_utf8_lossy`, replaces each maximal invalid subpart). A file is written
//! back in the same encoding unless `charset` in `.editorconfig` asks for another one, as
//! `dotnet format` does; a file whose text and encoding do not change is not written, so
//! its invalid bytes stay.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use csfmt_config::Charset;

/// Encoding a source file was read with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceEncoding {
    /// UTF-8; a byte order mark, if present, is kept as a leading `U+FEFF` in the text.
    Utf8,
    Utf16Le,
    Utf16Be,
    /// Windows-1252 (a superset of ISO-8859-1 for printable characters).
    Windows1252,
}

/// A decoded source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceText {
    pub text: String,
    pub encoding: SourceEncoding,
}

/// Reads and decodes a source file.
pub fn read_source(path: &Path) -> Result<SourceText, String> {
    let bytes = fs::read(path).map_err(|err| format!("failed to read: {err}"))?;
    decode(bytes)
}

/// Decodes source bytes (see the module documentation for the rules).
pub fn decode(bytes: Vec<u8>) -> Result<SourceText, String> {
    if bytes.starts_with(&[0xFF, 0xFE, 0x00, 0x00]) || bytes.starts_with(&[0x00, 0x00, 0xFE, 0xFF])
    {
        return Err("UTF-32 encoded files are not supported".to_string());
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return Ok(SourceText {
            text: decode_utf16(rest, u16::from_le_bytes),
            encoding: SourceEncoding::Utf16Le,
        });
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return Ok(SourceText {
            text: decode_utf16(rest, u16::from_be_bytes),
            encoding: SourceEncoding::Utf16Be,
        });
    }
    let has_bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
    match String::from_utf8(bytes) {
        Ok(text) => Ok(SourceText {
            text,
            encoding: SourceEncoding::Utf8,
        }),
        // Without a byte order mark, Roslyn's fallback is the ANSI code page.
        Err(err) if cfg!(windows) && !has_bom => Ok(SourceText {
            text: err.as_bytes().iter().map(|&b| windows_1252_to_char(b)).collect(),
            encoding: SourceEncoding::Windows1252,
        }),
        Err(err) => Ok(SourceText {
            text: String::from_utf8_lossy(err.as_bytes()).into_owned(),
            encoding: SourceEncoding::Utf8,
        }),
    }
}

/// Decodes UTF-16 like .NET's `UnicodeEncoding`: a lone surrogate, or a trailing odd byte,
/// becomes `U+FFFD`.
fn decode_utf16(bytes: &[u8], from: fn([u8; 2]) -> u16) -> String {
    let (pairs, odd) = bytes.as_chunks::<2>();
    let units = pairs.iter().map(|&pair| from(pair));
    let mut text: String = char::decode_utf16(units)
        .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    if !odd.is_empty() {
        text.push(char::REPLACEMENT_CHARACTER);
    }
    text
}

/// The encoding a file is written with: the `charset` from `.editorconfig`, or the
/// encoding it was read with.
pub fn target_encoding(original: SourceEncoding, charset: Charset) -> SourceEncoding {
    match charset {
        Charset::Preserve => original,
        Charset::Utf8 | Charset::Utf8Bom => SourceEncoding::Utf8,
        Charset::Latin1 => SourceEncoding::Windows1252,
        Charset::Utf16Le => SourceEncoding::Utf16Le,
        Charset::Utf16Be => SourceEncoding::Utf16Be,
    }
}

/// Encodes formatted text. UTF-16 output always starts with a byte order mark (like .NET's
/// `Encoding.Unicode`); for UTF-8 the formatter already emitted `U+FEFF` when needed.
pub fn encode(text: &str, encoding: SourceEncoding) -> Vec<u8> {
    match encoding {
        SourceEncoding::Utf8 => text.as_bytes().to_vec(),
        SourceEncoding::Utf16Le | SourceEncoding::Utf16Be => {
            let body = text.strip_prefix('\u{feff}').unwrap_or(text);
            let mut out = Vec::with_capacity(2 + body.len() * 2);
            let le = encoding == SourceEncoding::Utf16Le;
            out.extend_from_slice(if le { &[0xFF, 0xFE] } else { &[0xFE, 0xFF] });
            for unit in body.encode_utf16() {
                out.extend_from_slice(&if le {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                });
            }
            out
        }
        SourceEncoding::Windows1252 => text
            .strip_prefix('\u{feff}')
            .unwrap_or(text)
            .chars()
            .map(|c| char_to_windows_1252(c).unwrap_or(b'?'))
            .collect(),
    }
}

/// Windows-1252 code points for bytes 0x80..=0x9F (undefined bytes map to the C1 control
/// with the same value, so every byte round-trips).
const CP1252_HIGH: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

fn windows_1252_to_char(b: u8) -> char {
    if (0x80..=0x9F).contains(&b) {
        CP1252_HIGH[usize::from(b - 0x80)]
    } else {
        char::from(b)
    }
}

fn char_to_windows_1252(c: char) -> Option<u8> {
    let code = u32::from(c);
    if code < 0x80 || (0xA0..=0xFF).contains(&code) {
        return u8::try_from(code).ok();
    }
    CP1252_HIGH
        .iter()
        .position(|&m| m == c)
        .and_then(|i| u8::try_from(0x80 + i).ok())
}

/// Writes `bytes` to `path` atomically: the data goes to a temporary file in the same
/// directory, which then replaces the original, so an interrupted run never leaves a
/// truncated file. Permissions of the original are kept and symlinks are followed.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let target: PathBuf = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => fs::canonicalize(path)?,
        _ => path.to_path_buf(),
    };
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let tmp = dir.join(format!(
        ".{name}.{}.{}.csfmt-tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));

    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.flush()?;
        drop(file);
        if let Ok(meta) = fs::metadata(&target) {
            fs::set_permissions(&tmp, meta.permissions())?;
        }
        fs::rename(&tmp, &target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_and_reencodes_every_supported_encoding() {
        let text = "class C { string s = \"café €\"; }\n";

        let utf8 = decode(text.as_bytes().to_vec()).unwrap();
        assert_eq!(utf8.encoding, SourceEncoding::Utf8);
        assert_eq!(encode(&utf8.text, utf8.encoding), text.as_bytes());

        let bom = [&[0xEF, 0xBB, 0xBF][..], text.as_bytes()].concat();
        let utf8_bom = decode(bom.clone()).unwrap();
        assert!(utf8_bom.text.starts_with('\u{feff}'));
        assert_eq!(encode(&utf8_bom.text, utf8_bom.encoding), bom);

        for enc in [SourceEncoding::Utf16Le, SourceEncoding::Utf16Be] {
            let bytes = encode(text, enc);
            let decoded = decode(bytes.clone()).unwrap();
            assert_eq!(decoded.encoding, enc);
            assert_eq!(decoded.text, text);
            assert_eq!(encode(&decoded.text, enc), bytes);
        }

        // Windows-1252 text still round-trips byte for byte when written as such.
        let legacy: Vec<u8> = b"// caf\xE9 \x80 \x81\nclass C { }\n".to_vec();
        let text: String = legacy.iter().map(|&b| windows_1252_to_char(b)).collect();
        assert!(text.contains("café €"));
        assert_eq!(encode(&text, SourceEncoding::Windows1252), legacy);

        assert!(decode(vec![0xFF, 0xFE, 0x00, 0x00]).is_err());
    }

    #[test]
    fn invalid_utf8_falls_back_to_the_ansi_code_page() {
        // Checked with dotnet format on macOS: every maximal invalid subpart becomes one
        // U+FFFD (an overlong or surrogate sequence one per byte, a truncated sequence one).
        let bytes = b"// \xE9\x85 \xC0\x80 \xED\xA0\x80 \xF4\x90 \xF0\x9F\x98 \xFF\n// \xE2\x82".to_vec();
        let decoded = decode(bytes.clone()).unwrap();
        if cfg!(windows) {
            assert_eq!(decoded.encoding, SourceEncoding::Windows1252);
            assert_eq!(encode(&decoded.text, decoded.encoding), bytes);
        } else {
            assert_eq!(decoded.encoding, SourceEncoding::Utf8);
            let r = '\u{FFFD}';
            assert_eq!(
                decoded.text,
                format!("// {r} {r}{r} {r}{r}{r} {r}{r} {r} {r}\n// {r}")
            );
        }

        // With a byte order mark the encoding is UTF-8 on every platform.
        let bom = b"\xEF\xBB\xBF// caf\xE9\n".to_vec();
        let decoded = decode(bom).unwrap();
        assert_eq!(decoded.encoding, SourceEncoding::Utf8);
        assert_eq!(decoded.text, "\u{feff}// caf\u{FFFD}\n");
    }

    #[test]
    fn invalid_utf16_is_replaced() {
        // A lone surrogate and a trailing odd byte become U+FFFD (checked with dotnet format).
        let mut bytes = vec![0xFF, 0xFE, b'a', 0, 0x00, 0xD8, b'b', 0];
        bytes.push(b'A');
        let decoded = decode(bytes).unwrap();
        assert_eq!(decoded.encoding, SourceEncoding::Utf16Le);
        assert_eq!(decoded.text, "a\u{FFFD}b\u{FFFD}");
    }

    #[test]
    fn charset_selects_the_output_encoding() {
        assert_eq!(
            target_encoding(SourceEncoding::Utf16Le, Charset::Preserve),
            SourceEncoding::Utf16Le
        );
        assert_eq!(
            target_encoding(SourceEncoding::Windows1252, Charset::Utf8),
            SourceEncoding::Utf8
        );
        assert_eq!(
            target_encoding(SourceEncoding::Utf8, Charset::Utf16Be),
            SourceEncoding::Utf16Be
        );
    }

    #[test]
    fn write_atomic_replaces_content_and_keeps_no_temp_files() {
        let dir = std::env::temp_dir().join(format!("csfmt_atomic_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("A.cs");
        fs::write(&file, "old").unwrap();
        write_atomic(&file, b"new content").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "new content");
        let leftovers: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(leftovers.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
