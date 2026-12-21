//! JSON-RPC 2.0 LSP framing (`Content-Length` headers over `BufRead`/`Write`).

use std::io::{self, BufRead, Write};

use crate::json::JsonValue;

/// A framed message whose body could be read.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Message(JsonValue),
    /// The body is not valid UTF-8 JSON. The framing is intact, so the server can answer
    /// with a JSON-RPC parse error (-32700) and keep reading.
    Malformed(String),
}

/// Reads a single LSP JSON-RPC 2.0 message framed with `Content-Length` headers.
///
/// Returns `Ok(None)` on a clean EOF before any header bytes of the next message. A body
/// that is not valid JSON is an `InvalidData` error; use [`read_incoming`] to recover.
pub fn read_message<R: BufRead>(reader: &mut R) -> io::Result<Option<JsonValue>> {
    match read_incoming(reader)? {
        None => Ok(None),
        Some(Incoming::Message(json)) => Ok(Some(json)),
        Some(Incoming::Malformed(err)) => Err(io::Error::new(io::ErrorKind::InvalidData, err)),
    }
}

/// Like [`read_message`], but reports a body that is not valid JSON as
/// [`Incoming::Malformed`] instead of failing (header errors still fail: framing is lost).
pub fn read_incoming<R: BufRead>(reader: &mut R) -> io::Result<Option<Incoming>> {
    let mut content_length: Option<usize> = None;
    let mut saw_any_header = false;
    let mut line = String::new();

    loop {
        line.clear();
        let bytes_read = reader.read_line(&mut line)?;
        if bytes_read == 0 {
            if !saw_any_header {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF while reading LSP message headers",
            ));
        }

        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if !saw_any_header {
                // Skip stray blank lines between messages only if no headers were read yet?
                // Wait: per LSP spec headers immediately precede `\r\n`, so empty line with no
                // Content-Length is malformed.
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "missing Content-Length header",
                ));
            }
            break;
        }

        saw_any_header = true;
        let Some((name, value)) = trimmed.split_once(':') else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("malformed LSP header line: {trimmed:?}"),
            ));
        };

        if name.trim().eq_ignore_ascii_case("Content-Length") {
            let parsed_len = value.trim().parse::<usize>().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid Content-Length header value: {:?}", value.trim()),
                )
            })?;
            content_length = Some(parsed_len);
        }
        // Optional headers such as `Content-Type` are accepted and ignored.
    }

    let length = content_length.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "missing Content-Length header in LSP message",
        )
    })?;

    let mut payload_bytes = vec![0u8; length];
    reader.read_exact(&mut payload_bytes)?;

    let payload_str = match String::from_utf8(payload_bytes) {
        Ok(s) => s,
        Err(e) => {
            return Ok(Some(Incoming::Malformed(format!(
                "LSP message payload is not valid UTF-8: {e}"
            ))));
        }
    };

    Ok(Some(match JsonValue::parse(&payload_str) {
        Ok(json) => Incoming::Message(json),
        Err(e) => Incoming::Malformed(format!("parse error: {e}")),
    }))
}

/// Serializes `value` as JSON and writes it with LSP `Content-Length` framing, flushing `writer`.
pub fn write_message<W: Write>(writer: &mut W, value: &JsonValue) -> io::Result<()> {
    let payload = value.to_json_string();
    write!(writer, "Content-Length: {}\r\n\r\n{}", payload.len(), payload)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn round_trips_multiple_messages_and_returns_none_on_eof() {
        let msg1 = JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(1)),
            ("method", JsonValue::from("initialize")),
        ]);
        let msg2 = JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("initialized")),
            ("params", JsonValue::object::<&str, _>([])),
        ]);
        let msg3 = JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(2)),
            ("text", JsonValue::from("multibyte: café 🚀")),
        ]);

        let mut wire = Vec::new();
        write_message(&mut wire, &msg1).unwrap();
        write_message(&mut wire, &msg2).unwrap();
        write_message(&mut wire, &msg3).unwrap();

        let mut reader = Cursor::new(wire);
        assert_eq!(read_message(&mut reader).unwrap(), Some(msg1));
        assert_eq!(read_message(&mut reader).unwrap(), Some(msg2));
        assert_eq!(read_message(&mut reader).unwrap(), Some(msg3));
        assert_eq!(read_message(&mut reader).unwrap(), None);
    }

    #[test]
    fn handles_case_insensitive_headers_and_optional_content_type() {
        let body = r#"{"jsonrpc":"2.0","method":"exit"}"#;
        let raw = format!(
            "content-type: application/vscode-jsonrpc; charset=utf-8\r\ncontent-length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let mut reader = Cursor::new(raw.as_bytes());
        let parsed = read_message(&mut reader).unwrap().unwrap();
        assert_eq!(parsed.get("method").and_then(JsonValue::as_str), Some("exit"));
        assert_eq!(read_message(&mut reader).unwrap(), None);
    }

    #[test]
    fn rejects_missing_content_length_and_truncated_body() {
        let mut missing = Cursor::new(b"Content-Type: text/plain\r\n\r\n{}".as_slice());
        assert!(read_message(&mut missing).is_err());

        let mut truncated = Cursor::new(b"Content-Length: 50\r\n\r\n{\"a\":1}".as_slice());
        assert!(read_message(&mut truncated).is_err());
    }
}
