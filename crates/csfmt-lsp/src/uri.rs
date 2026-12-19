//! Conversion helpers between LSP `file://` URIs and filesystem [`PathBuf`] values.
//!
//! Handles both POSIX paths (`/Users/dev/App.cs`) and Windows paths (`C:\Users\dev\App.cs`,
//! `C:/Users/dev/App.cs`, verbatim `\\?\C:\...`, and percent-encoded drive colons such as
//! `file:///c%3A/Users/dev/App.cs`) consistently across all host platforms.

use std::path::{Path, PathBuf};

/// Converts a `file://` URI into a local filesystem [`PathBuf`], decoding percent-encoded bytes.
///
/// Handles both POSIX URIs (`file:///Users/dev/App.cs`) and Windows drive URIs
/// (`file:///C:/Users/dev/App.cs`, `file:///c%3A/Users/dev/App.cs`) by stripping the leading `/`
/// before `[A-Za-z]:` and normalizing the drive letter to uppercase.
///
/// Returns `None` if `uri` does not use the `file://` scheme, specifies a non-local authority
/// other than `localhost`, lacks a rooted path, or contains invalid UTF-8 after percent-decoding.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    if uri.len() < 7 || !uri[..7].eq_ignore_ascii_case("file://") {
        return None;
    }
    let rest = &uri[7..];

    let path_part = if rest.starts_with('/') {
        rest
    } else if rest.len() > 9
        && rest[..9].eq_ignore_ascii_case("localhost")
        && rest.as_bytes()[9] == b'/'
    {
        &rest[9..]
    } else {
        return None;
    };

    let decoded = percent_decode(path_part)?;
    let normalized = normalize_decoded_path(decoded);

    Some(PathBuf::from(normalized))
}

/// Converts a local filesystem [`Path`] into a `file://` URI, percent-encoding non-URI bytes.
///
/// Normalizes Windows backslashes (`\`), strips extended-length `\\?\` prefixes, uppercases
/// Windows drive letters (`c:\...` -> `file:///C:/...`), and percent-encodes spaces, Unicode
/// UTF-8 bytes, and reserved URI characters.
pub fn path_to_file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let normalized = normalize_path_for_uri(&raw);

    let mut out = String::with_capacity(8 + normalized.len());
    out.push_str("file://");
    if let Some(unc_rest) = normalized.strip_prefix("//") {
        if unc_rest.starts_with('/') {
            // Triple leading slash (e.g. `///foo`): keep rooted path as-is.
            encode_uri_path(&normalized, &mut out);
        } else {
            // UNC path (`//server/share/App.cs` -> `file://server/share/App.cs`).
            encode_uri_path(unc_rest, &mut out);
        }
        return out;
    }

    if !normalized.starts_with('/') {
        out.push('/');
    }
    encode_uri_path(&normalized, &mut out);

    out
}

/// Strips the leading `/` before a Windows drive designator (`/[A-Za-z]:(/|\|$)`) and normalizes
/// the drive letter to uppercase (and any decoded backslashes in Windows paths to `/`).
fn normalize_decoded_path(decoded: String) -> String {
    let bytes = decoded.as_bytes();
    if is_slashed_windows_drive(bytes) {
        let mut out = String::with_capacity(decoded.len() - 1);
        out.push(bytes[1].to_ascii_uppercase() as char);
        let tail = &decoded[2..];
        if tail.contains('\\') {
            out.push_str(&tail.replace('\\', "/"));
        } else {
            out.push_str(tail);
        }
        out
    } else {
        decoded
    }
}

/// Normalizes a filesystem path string prior to percent-encoding into a `file://` URI.
fn normalize_path_for_uri(raw: &str) -> String {
    // Strip Windows verbatim prefixes (`\\?\UNC\...` -> `//...`, `\\?\C:\...` -> `C:/...`).
    let stripped = if let Some(unc) = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix(r"\\?\unc\"))
        .or_else(|| raw.strip_prefix("//?/UNC/"))
        .or_else(|| raw.strip_prefix("//?/unc/"))
    {
        format!("//{unc}")
    } else if let Some(rest) = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix("//?/"))
    {
        rest.to_string()
    } else {
        raw.to_string()
    };

    let mut normalized = stripped.replace('\\', "/");

    // Canonicalize lowercase Windows drive letters (`c:/...` -> `C:/...`, `/c:/...` -> `/C:/...`).
    let bytes = normalized.as_bytes();
    if is_windows_drive(bytes) {
        normalized.replace_range(0..1, &(bytes[0].to_ascii_uppercase() as char).to_string());
    } else if is_slashed_windows_drive(bytes) {
        normalized.replace_range(1..2, &(bytes[1].to_ascii_uppercase() as char).to_string());
    }

    normalized
}

fn is_windows_drive(bytes: &[u8]) -> bool {
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/' || bytes[2] == b'\\')
}

fn is_slashed_windows_drive(bytes: &[u8]) -> bool {
    bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && (bytes.len() == 3 || bytes[3] == b'/' || bytes[3] == b'\\')
}

fn encode_uri_path(input: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in input.as_bytes() {
        if is_uri_path_unreserved(b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
}

fn is_uri_path_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_' | b'~' | b':')
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }

    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_posix_file_uri_to_path_with_percent_decoding() {
        assert_eq!(
            uri_to_path("file:///Users/dev/App.cs"),
            Some(PathBuf::from("/Users/dev/App.cs"))
        );
        assert_eq!(
            uri_to_path("file:///Users/dev/My%20Project/Program.cs"),
            Some(PathBuf::from("/Users/dev/My Project/Program.cs"))
        );
        assert_eq!(
            uri_to_path("file://localhost/tmp/caf%C3%A9/App.cs"),
            Some(PathBuf::from("/tmp/café/App.cs"))
        );
        assert_eq!(
            uri_to_path("FILE://LOCALHOST/tmp/Espa%C3%B1a%202026/App.cs"),
            Some(PathBuf::from("/tmp/España 2026/App.cs"))
        );
        // POSIX top-level directory containing a colon (not a Windows drive root) is preserved.
        assert_eq!(
            uri_to_path("file:///a:b/App.cs"),
            Some(PathBuf::from("/a:b/App.cs"))
        );
    }

    #[test]
    fn converts_windows_drive_uris_without_broken_leading_slash() {
        assert_eq!(
            uri_to_path("file:///C:/Users/dev/App.cs"),
            Some(PathBuf::from("C:/Users/dev/App.cs"))
        );
        assert_eq!(
            uri_to_path("file:///c%3A/Users/dev/App.cs"),
            Some(PathBuf::from("C:/Users/dev/App.cs"))
        );
        assert_eq!(
            uri_to_path("file:///c%3a/Users/dev/App.cs"),
            Some(PathBuf::from("C:/Users/dev/App.cs"))
        );
        assert_eq!(
            uri_to_path("file://localhost/d%3A/Work%20Space/Caf%C3%A9/Program.cs"),
            Some(PathBuf::from("D:/Work Space/Café/Program.cs"))
        );
        assert_eq!(
            uri_to_path("file:///C:/"),
            Some(PathBuf::from("C:/"))
        );
        assert_eq!(
            uri_to_path("file:///c%3A/Users/dev/My%20App/Program%201.cs"),
            Some(PathBuf::from("C:/Users/dev/My App/Program 1.cs"))
        );
    }

    #[test]
    fn rejects_non_file_or_invalid_uris() {
        assert_eq!(uri_to_path("untitled:Untitled-1"), None);
        assert_eq!(uri_to_path("https://example.com/App.cs"), None);
        assert_eq!(uri_to_path("file://remote-host/share/App.cs"), None);
        assert_eq!(uri_to_path("file://localhost"), None);
        assert_eq!(uri_to_path("file:///invalid/%FF/App.cs"), None);
    }

    #[test]
    fn converts_posix_and_windows_paths_to_file_uris() {
        assert_eq!(
            path_to_file_uri(Path::new("/Users/dev/App.cs")),
            "file:///Users/dev/App.cs"
        );
        assert_eq!(
            path_to_file_uri(Path::new(r"C:\Users\dev\App.cs")),
            "file:///C:/Users/dev/App.cs"
        );
        assert_eq!(
            path_to_file_uri(Path::new(r"c:\Users\dev\App.cs")),
            "file:///C:/Users/dev/App.cs"
        );
        assert_eq!(
            path_to_file_uri(Path::new("C:/Users/dev/App.cs")),
            "file:///C:/Users/dev/App.cs"
        );
        assert_eq!(
            path_to_file_uri(Path::new(r"\\?\C:\Users\dev\App.cs")),
            "file:///C:/Users/dev/App.cs"
        );
        assert_eq!(
            path_to_file_uri(Path::new(r"C:\Users\José Dev\My App\Program.cs")),
            "file:///C:/Users/Jos%C3%A9%20Dev/My%20App/Program.cs"
        );
        assert_eq!(
            path_to_file_uri(Path::new(r"\\server\share\My Project\App.cs")),
            "file://server/share/My%20Project/App.cs"
        );
        assert_eq!(
            path_to_file_uri(Path::new(r"\\?\UNC\server\share\App.cs")),
            "file://server/share/App.cs"
        );
    }

    #[test]
    fn round_trips_posix_and_windows_paths_with_spaces_and_unicode() {
        let posix = Path::new("/tmp/my app/café ñ/Program.cs");
        let posix_uri = path_to_file_uri(posix);
        assert_eq!(posix_uri, "file:///tmp/my%20app/caf%C3%A9%20%C3%B1/Program.cs");
        assert_eq!(uri_to_path(&posix_uri).as_deref(), Some(posix));

        let win_backslash = Path::new(r"C:\Users\dev\My Project\café\App.cs");
        let win_uri = path_to_file_uri(win_backslash);
        assert_eq!(win_uri, "file:///C:/Users/dev/My%20Project/caf%C3%A9/App.cs");
        assert_eq!(
            uri_to_path(&win_uri),
            Some(PathBuf::from("C:/Users/dev/My Project/café/App.cs"))
        );

        // VS Code style lowercase drive + percent-encoded colon round-trips back to canonical URI.
        let vscode_win_uri = "file:///c%3A/Users/Jos%C3%A9/My%20App/App.cs";
        let decoded = uri_to_path(vscode_win_uri).expect("decoded Windows URI");
        assert_eq!(decoded, PathBuf::from("C:/Users/José/My App/App.cs"));
        assert_eq!(
            path_to_file_uri(&decoded),
            "file:///C:/Users/Jos%C3%A9/My%20App/App.cs"
        );
    }
}
