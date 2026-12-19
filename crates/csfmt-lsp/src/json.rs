//! Zero-dependency RFC 8259 JSON parser, DOM (`JsonValue`), and serializer.

use std::collections::BTreeMap;
use std::fmt;

/// Maximum nesting depth permitted during JSON parsing to avoid stack overflow.
const MAX_DEPTH: usize = 256;

/// Error returned when parsing malformed JSON input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonError {
    pub message: String,
    pub offset: usize,
}

impl JsonError {
    fn new(offset: usize, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            offset,
        }
    }
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "JSON parse error at byte {}: {}", self.offset, self.message)
    }
}

impl std::error::Error for JsonError {}

/// Dynamically typed JSON value conforming to RFC 8259.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

/// Parses a JSON document according to RFC 8259.
pub fn parse_json(input: &str) -> Result<JsonValue, JsonError> {
    JsonValue::parse(input)
}

impl JsonValue {
    /// Parses a JSON document according to RFC 8259.
    pub fn parse(input: &str) -> Result<Self, JsonError> {
        let mut parser = Parser::new(input);
        parser.skip_ws();
        let value = parser.parse_value(0)?;
        parser.skip_ws();
        if !parser.is_eof() {
            return Err(JsonError::new(
                parser.pos,
                format!("unexpected trailing character '{}'", parser.peek_char().unwrap_or('\0')),
            ));
        }
        Ok(value)
    }

    /// Serializes this value into a compact RFC 8259 JSON string.
    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    fn write_json(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Number(n) => write_json_number(*n, out),
            Self::String(s) => write_json_string(s, out),
            Self::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_json(out);
                }
                out.push(']');
            }
            Self::Object(map) => {
                out.push('{');
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_json_string(k, out);
                    out.push(':');
                    v.write_json(out);
                }
                out.push('}');
            }
        }
    }

    /// Constructs a JSON object from an iterator of `(key, value)` pairs.
    pub fn object<K, I>(entries: I) -> Self
    where
        K: Into<String>,
        I: IntoIterator<Item = (K, JsonValue)>,
    {
        let mut map = BTreeMap::new();
        for (k, v) in entries {
            map.insert(k.into(), v);
        }
        Self::Object(map)
    }

    /// Returns `true` if this value is `JsonValue::Null`.
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Returns the boolean value if this is `JsonValue::Bool`.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// Returns the numeric value as `f64` if this is `JsonValue::Number`.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(n) => Some(*n),
            _ => None,
        }
    }

    /// Returns the numeric value as an exact `i64` if this is an integral `JsonValue::Number`.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Number(n)
                if n.is_finite()
                    && n.fract() == 0.0
                    && *n >= -9_007_199_254_740_992.0
                    && *n <= 9_007_199_254_740_992.0 =>
            {
                Some(*n as i64)
            }
            _ => None,
        }
    }

    /// Returns the numeric value as an exact `u64` if this is a non-negative integral `JsonValue::Number`.
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Number(n)
                if n.is_finite()
                    && n.fract() == 0.0
                    && *n >= 0.0
                    && *n <= 9_007_199_254_740_992.0 =>
            {
                Some(*n as u64)
            }
            _ => None,
        }
    }

    /// Returns the numeric value as `usize` if it is a non-negative integer fitting in `usize`.
    pub fn as_usize(&self) -> Option<usize> {
        self.as_u64().and_then(|v| usize::try_from(v).ok())
    }

    /// Returns the string slice if this is `JsonValue::String`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Returns the slice of elements if this is `JsonValue::Array`.
    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    /// Returns the map of key-value pairs if this is `JsonValue::Object`.
    pub fn as_object(&self) -> Option<&BTreeMap<String, JsonValue>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }

    /// Looks up `key` if this is `JsonValue::Object`.
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        self.as_object().and_then(|map| map.get(key))
    }

    /// Looks up element at `index` if this is `JsonValue::Array`.
    pub fn get_index(&self, index: usize) -> Option<&JsonValue> {
        self.as_array().and_then(|items| items.get(index))
    }
}

impl fmt::Display for JsonValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_json_string())
    }
}

impl From<bool> for JsonValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<i32> for JsonValue {
    fn from(value: i32) -> Self {
        Self::Number(f64::from(value))
    }
}

impl From<i64> for JsonValue {
    fn from(value: i64) -> Self {
        Self::Number(value as f64)
    }
}

impl From<u32> for JsonValue {
    fn from(value: u32) -> Self {
        Self::Number(f64::from(value))
    }
}

impl From<u64> for JsonValue {
    fn from(value: u64) -> Self {
        Self::Number(value as f64)
    }
}

impl From<usize> for JsonValue {
    fn from(value: usize) -> Self {
        Self::Number(value as f64)
    }
}

impl From<f64> for JsonValue {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl From<&str> for JsonValue {
    fn from(value: &str) -> Self {
        Self::String(value.to_string())
    }
}

impl From<String> for JsonValue {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<Vec<JsonValue>> for JsonValue {
    fn from(value: Vec<JsonValue>) -> Self {
        Self::Array(value)
    }
}

impl From<BTreeMap<String, JsonValue>> for JsonValue {
    fn from(value: BTreeMap<String, JsonValue>) -> Self {
        Self::Object(value)
    }
}

fn write_json_number(n: f64, out: &mut String) {
    if !n.is_finite() {
        out.push_str("null");
        return;
    }
    if n == 0.0 {
        out.push('0');
        return;
    }
    if n.fract() == 0.0 && (-9_007_199_254_740_992.0..=9_007_199_254_740_992.0).contains(&n) {
        out.push_str(&(n as i64).to_string());
    } else {
        out.push_str(&n.to_string());
    }
}

fn write_json_string(s: &str, out: &mut String) {
    use std::fmt::Write;

    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_char(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            match b {
                b' ' | b'\t' | b'\n' | b'\r' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        if depth > MAX_DEPTH {
            return Err(JsonError::new(self.pos, "maximum nesting depth exceeded"));
        }
        self.skip_ws();
        let Some(b) = self.peek() else {
            return Err(JsonError::new(self.pos, "unexpected end of input"));
        };

        match b {
            b'n' => self.parse_literal(b"null", JsonValue::Null),
            b't' => self.parse_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.parse_literal(b"false", JsonValue::Bool(false)),
            b'"' => self.parse_string().map(JsonValue::String),
            b'[' => self.parse_array(depth + 1),
            b'{' => self.parse_object(depth + 1),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(JsonError::new(
                self.pos,
                format!(
                    "unexpected character '{}'",
                    self.peek_char().unwrap_or('\0')
                ),
            )),
        }
    }

    fn parse_literal(&mut self, expected: &[u8], value: JsonValue) -> Result<JsonValue, JsonError> {
        let start = self.pos;
        if self.bytes.get(start..start + expected.len()) == Some(expected) {
            self.pos += expected.len();
            Ok(value)
        } else {
            Err(JsonError::new(
                start,
                format!(
                    "expected '{}'",
                    std::str::from_utf8(expected).unwrap_or("literal")
                ),
            ))
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue, JsonError> {
        let start = self.pos;

        if self.peek() == Some(b'-') {
            self.pos += 1;
        }

        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(JsonError::new(self.pos, "leading zeros are not allowed in JSON numbers"));
                }
            }
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(JsonError::new(self.pos, "expected digit in number")),
        }

        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(JsonError::new(self.pos, "expected digit after decimal point"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }

        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(JsonError::new(self.pos, "expected digit in exponent"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }

        let slice = &self.src[start..self.pos];
        let num = slice
            .parse::<f64>()
            .map_err(|_| JsonError::new(start, format!("invalid number '{slice}'")))?;
        if !num.is_finite() {
            return Err(JsonError::new(start, format!("number out of range '{slice}'")));
        }
        Ok(JsonValue::Number(num))
    }

    fn parse_string(&mut self) -> Result<String, JsonError> {
        let quote_pos = self.pos;
        if self.bump() != Some(b'"') {
            return Err(JsonError::new(quote_pos, "expected '\"'"));
        }

        let mut out = String::new();
        while !self.is_eof() {
            let b = self.bytes[self.pos];
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let esc_pos = self.pos;
                    let Some(esc) = self.bump() else {
                        return Err(JsonError::new(esc_pos, "unterminated escape sequence"));
                    };
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code_unit = self.parse_hex_u16()?;
                            if (0xD800..=0xDBFF).contains(&code_unit) {
                                // High surrogate: must be immediately followed by \uXXXX low surrogate.
                                let sur_pos = self.pos;
                                if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                    return Err(JsonError::new(
                                        sur_pos,
                                        "expected low surrogate escape after high surrogate",
                                    ));
                                }
                                self.pos += 2;
                                let low = self.parse_hex_u16()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(JsonError::new(
                                        sur_pos,
                                        format!("invalid low surrogate 0x{low:04X}"),
                                    ));
                                }
                                let scalar = 0x10000
                                    + ((u32::from(code_unit) - 0xD800) << 10)
                                    + (u32::from(low) - 0xDC00);
                                let ch = char::from_u32(scalar).ok_or_else(|| {
                                    JsonError::new(sur_pos, "invalid Unicode scalar value")
                                })?;
                                out.push(ch);
                            } else if (0xDC00..=0xDFFF).contains(&code_unit) {
                                return Err(JsonError::new(
                                    esc_pos,
                                    format!("unexpected lone low surrogate 0x{code_unit:04X}"),
                                ));
                            } else {
                                let ch = char::from_u32(u32::from(code_unit)).ok_or_else(|| {
                                    JsonError::new(esc_pos, "invalid Unicode escape")
                                })?;
                                out.push(ch);
                            }
                        }
                        other => {
                            return Err(JsonError::new(
                                esc_pos,
                                format!("invalid escape character '\\{}'", other as char),
                            ));
                        }
                    }
                }
                0x00..=0x1F => {
                    return Err(JsonError::new(
                        self.pos,
                        format!("unescaped control character 0x{b:02X} in string"),
                    ));
                }
                _ => {
                    let ch = self.peek_char().ok_or_else(|| {
                        JsonError::new(self.pos, "invalid UTF-8 sequence in string")
                    })?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }

        Err(JsonError::new(quote_pos, "unterminated string literal"))
    }

    fn parse_hex_u16(&mut self) -> Result<u16, JsonError> {
        let start = self.pos;
        if self.pos + 4 > self.bytes.len() {
            return Err(JsonError::new(start, "expected 4 hex digits after \\u"));
        }
        let mut val: u16 = 0;
        for _ in 0..4 {
            let b = self.bytes[self.pos];
            let digit = match b {
                b'0'..=b'9' => u16::from(b - b'0'),
                b'a'..=b'f' => u16::from(b - b'a' + 10),
                b'A'..=b'F' => u16::from(b - b'A' + 10),
                _ => {
                    return Err(JsonError::new(
                        self.pos,
                        format!("invalid hex digit '{}' in \\u escape", b as char),
                    ));
                }
            };
            val = (val << 4) | digit;
            self.pos += 1;
        }
        Ok(val)
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        let open_pos = self.pos;
        self.pos += 1; // consume '['
        self.skip_ws();

        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }

        loop {
            let item = self.parse_value(depth)?;
            items.push(item);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                Some(_) => {
                    return Err(JsonError::new(self.pos, "expected ',' or ']' in array"));
                }
                None => {
                    return Err(JsonError::new(open_pos, "unterminated array"));
                }
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        let open_pos = self.pos;
        self.pos += 1; // consume '{'
        self.skip_ws();

        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }

        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(JsonError::new(self.pos, "expected string key in object"));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bump() != Some(b':') {
                return Err(JsonError::new(self.pos, "expected ':' after object key"));
            }
            let value = self.parse_value(depth)?;
            map.insert(key, value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                Some(_) => {
                    return Err(JsonError::new(self.pos, "expected ',' or '}' in object"));
                }
                None => {
                    return Err(JsonError::new(open_pos, "unterminated object"));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_primitives_and_numbers() {
        assert_eq!(JsonValue::parse("null").unwrap(), JsonValue::Null);
        assert_eq!(JsonValue::parse("true").unwrap(), JsonValue::Bool(true));
        assert_eq!(JsonValue::parse("false").unwrap(), JsonValue::Bool(false));
        assert_eq!(JsonValue::parse("0").unwrap().as_i64(), Some(0));
        assert_eq!(JsonValue::parse("-42").unwrap().as_i64(), Some(-42));
        assert_eq!(JsonValue::parse("12345").unwrap().as_u64(), Some(12345));
        assert_eq!(JsonValue::parse("3.5").unwrap().as_f64(), Some(3.5));
        assert_eq!(JsonValue::parse("1.25e2").unwrap().as_f64(), Some(125.0));
        assert_eq!(JsonValue::parse("-2.5E-1").unwrap().as_f64(), Some(-0.25));
    }

    #[test]
    fn parses_string_escapes_and_utf16_surrogate_pairs() {
        let val = JsonValue::parse(
            r#""line1\nline2\r\t\"quoted\"\\\/\b\f\u0041\u00e9\uD83D\uDE80""#,
        )
        .unwrap();
        assert_eq!(
            val.as_str(),
            Some("line1\nline2\r\t\"quoted\"\\/\u{0008}\u{000C}Aé🚀")
        );
    }

    #[test]
    fn round_trips_nested_objects_arrays_and_control_chars() {
        let original = JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(7)),
            ("ok", JsonValue::from(true)),
            ("nothing", JsonValue::Null),
            ("ratio", JsonValue::from(0.75)),
            (
                "text",
                JsonValue::from("Hello \"world\"\n\t\\path\u{0001}🚀"),
            ),
            (
                "nested",
                JsonValue::object([
                    (
                        "items",
                        JsonValue::Array(vec![
                            JsonValue::from(1),
                            JsonValue::from("two"),
                            JsonValue::object([("flag", JsonValue::from(false))]),
                        ]),
                    ),
                ]),
            ),
        ]);

        let serialized = original.to_json_string();
        assert!(serialized.contains(r#""id":7"#), "integer serialized cleanly: {serialized}");
        assert!(serialized.contains(r#"\u0001"#), "control char escaped: {serialized}");

        let reparsed = JsonValue::parse(&serialized).unwrap();
        assert_eq!(reparsed, original);
        assert_eq!(reparsed.get("id").and_then(JsonValue::as_i64), Some(7));
        assert_eq!(
            reparsed
                .get("nested")
                .and_then(|n| n.get("items"))
                .and_then(|a| a.get_index(1))
                .and_then(JsonValue::as_str),
            Some("two")
        );
    }

    #[test]
    fn rejects_invalid_json_inputs() {
        for bad in [
            "",
            "   ",
            "01",
            "-01",
            "1.",
            "1e",
            "\"unterminated",
            "\"raw\nnewline\"",
            "\"\\uD83D\"",
            "\"\\uDE80\"",
            "\"\\uD83D\\u0041\"",
            "\"\\u123Z\"",
            "[1,]",
            "{\"a\":1,}",
            "{1:2}",
            "true false",
            "tru",
        ] {
            assert!(
                JsonValue::parse(bad).is_err(),
                "expected parse error for {bad:?}"
            );
        }
    }
}
