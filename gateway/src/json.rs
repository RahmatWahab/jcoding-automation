use std::fmt::Write as _;
use std::fmt;

pub const MAX_JSON_DEPTH: usize = 32;

#[derive(Clone, PartialEq, Eq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl fmt::Debug for JsonValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => formatter.write_str("JsonValue::Null"),
            Self::Bool(value) => formatter.debug_tuple("JsonValue::Bool").field(value).finish(),
            Self::Number(value) => formatter
                .debug_tuple("JsonValue::Number")
                .field(value)
                .finish(),
            Self::String(_) => formatter.write_str("JsonValue::String([REDACTED])"),
            Self::Array(values) => formatter
                .debug_struct("JsonValue::Array")
                .field("len", &values.len())
                .finish(),
            Self::Object(entries) => formatter
                .debug_struct("JsonValue::Object")
                .field("len", &entries.len())
                .finish(),
        }
    }
}

impl JsonValue {
    pub fn as_object(&self) -> Option<&[(String, JsonValue)]> {
        match self {
            Self::Object(entries) => Some(entries),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Number(raw)
                if !raw
                    .bytes()
                    .any(|byte| matches!(byte, b'.' | b'e' | b'E')) =>
            {
                raw.parse().ok()
            }
            _ => None,
        }
    }

    pub fn to_json(&self) -> String {
        let mut output = String::new();
        self.write_json(&mut output);
        output
    }

    fn write_json(&self, output: &mut String) {
        match self {
            Self::Null => output.push_str("null"),
            Self::Bool(value) => output.push_str(if *value { "true" } else { "false" }),
            Self::Number(raw) => output.push_str(raw),
            Self::String(value) => write_quoted(output, value),
            Self::Array(values) => {
                output.push('[');
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    value.write_json(output);
                }
                output.push(']');
            }
            Self::Object(entries) => {
                output.push('{');
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    write_quoted(output, key);
                    output.push(':');
                    value.write_json(output);
                }
                output.push('}');
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonError {
    UnexpectedEnd,
    UnexpectedByte,
    InvalidString,
    InvalidEscape,
    InvalidNumber,
    DuplicateKey,
    DepthExceeded,
    TrailingCharacters,
}

pub fn parse(input: &str) -> Result<JsonValue, JsonError> {
    let mut parser = Parser {
        input,
        bytes: input.as_bytes(),
        position: 0,
    };
    parser.skip_whitespace();
    let value = parser.parse_value(0)?;
    parser.skip_whitespace();
    if parser.position != parser.bytes.len() {
        return Err(JsonError::TrailingCharacters);
    }
    Ok(value)
}

pub fn write_quoted(output: &mut String, value: &str) {
    output.push('"');
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\u{08}' => output.push_str("\\b"),
            '\u{0c}' => output.push_str("\\f"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            character if character <= '\u{1f}' => {
                let _ = write!(output, "\\u{:04x}", u32::from(character));
            }
            character => output.push(character),
        }
    }
    output.push('"');
}

struct Parser<'a> {
    input: &'a str,
    bytes: &'a [u8],
    position: usize,
}

impl Parser<'_> {
    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        let byte = *self.bytes.get(self.position).ok_or(JsonError::UnexpectedEnd)?;
        match byte {
            b'n' => {
                self.expect_literal(b"null")?;
                Ok(JsonValue::Null)
            }
            b't' => {
                self.expect_literal(b"true")?;
                Ok(JsonValue::Bool(true))
            }
            b'f' => {
                self.expect_literal(b"false")?;
                Ok(JsonValue::Bool(false))
            }
            b'"' => self.parse_string().map(JsonValue::String),
            b'-' | b'0'..=b'9' => self.parse_number().map(JsonValue::Number),
            b'[' => self.parse_array(depth),
            b'{' => self.parse_object(depth),
            _ => Err(JsonError::UnexpectedByte),
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        if depth >= MAX_JSON_DEPTH {
            return Err(JsonError::DepthExceeded);
        }
        self.position += 1;
        self.skip_whitespace();
        let mut entries = Vec::new();
        if self.consume(b'}') {
            return Ok(JsonValue::Object(entries));
        }

        loop {
            self.skip_whitespace();
            if self.bytes.get(self.position) != Some(&b'"') {
                return Err(JsonError::UnexpectedByte);
            }
            let key = self.parse_string()?;
            if entries.iter().any(|(existing, _)| existing == &key) {
                return Err(JsonError::DuplicateKey);
            }
            self.skip_whitespace();
            if !self.consume(b':') {
                return Err(JsonError::UnexpectedByte);
            }
            self.skip_whitespace();
            let value = self.parse_value(depth + 1)?;
            entries.push((key, value));
            self.skip_whitespace();
            if self.consume(b'}') {
                return Ok(JsonValue::Object(entries));
            }
            if !self.consume(b',') {
                return Err(JsonError::UnexpectedByte);
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        if depth >= MAX_JSON_DEPTH {
            return Err(JsonError::DepthExceeded);
        }
        self.position += 1;
        self.skip_whitespace();
        let mut values = Vec::new();
        if self.consume(b']') {
            return Ok(JsonValue::Array(values));
        }

        loop {
            self.skip_whitespace();
            values.push(self.parse_value(depth + 1)?);
            self.skip_whitespace();
            if self.consume(b']') {
                return Ok(JsonValue::Array(values));
            }
            if !self.consume(b',') {
                return Err(JsonError::UnexpectedByte);
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, JsonError> {
        if !self.consume(b'"') {
            return Err(JsonError::UnexpectedByte);
        }
        let mut output = String::new();
        loop {
            let byte = *self.bytes.get(self.position).ok_or(JsonError::UnexpectedEnd)?;
            match byte {
                b'"' => {
                    self.position += 1;
                    return Ok(output);
                }
                b'\\' => {
                    self.position += 1;
                    self.parse_escape(&mut output)?;
                }
                0x00..=0x1f => return Err(JsonError::InvalidString),
                0x20..=0x7f => {
                    output.push(char::from(byte));
                    self.position += 1;
                }
                _ => {
                    let character = self.input[self.position..]
                        .chars()
                        .next()
                        .ok_or(JsonError::UnexpectedEnd)?;
                    output.push(character);
                    self.position += character.len_utf8();
                }
            }
        }
    }

    fn parse_escape(&mut self, output: &mut String) -> Result<(), JsonError> {
        let escape = *self
            .bytes
            .get(self.position)
            .ok_or(JsonError::InvalidEscape)?;
        self.position += 1;
        match escape {
            b'"' => output.push('"'),
            b'\\' => output.push('\\'),
            b'/' => output.push('/'),
            b'b' => output.push('\u{08}'),
            b'f' => output.push('\u{0c}'),
            b'n' => output.push('\n'),
            b'r' => output.push('\r'),
            b't' => output.push('\t'),
            b'u' => {
                let first = self.parse_hex_quad()?;
                let scalar = if (0xd800..=0xdbff).contains(&first) {
                    if !self.consume(b'\\') || !self.consume(b'u') {
                        return Err(JsonError::InvalidEscape);
                    }
                    let second = self.parse_hex_quad()?;
                    if !(0xdc00..=0xdfff).contains(&second) {
                        return Err(JsonError::InvalidEscape);
                    }
                    0x10000
                        + ((u32::from(first) - 0xd800) << 10)
                        + (u32::from(second) - 0xdc00)
                } else if (0xdc00..=0xdfff).contains(&first) {
                    return Err(JsonError::InvalidEscape);
                } else {
                    u32::from(first)
                };
                output.push(char::from_u32(scalar).ok_or(JsonError::InvalidEscape)?);
            }
            _ => return Err(JsonError::InvalidEscape),
        }
        Ok(())
    }

    fn parse_hex_quad(&mut self) -> Result<u16, JsonError> {
        let mut value = 0_u16;
        for _ in 0..4 {
            let byte = *self
                .bytes
                .get(self.position)
                .ok_or(JsonError::InvalidEscape)?;
            let digit = match byte {
                b'0'..=b'9' => u16::from(byte - b'0'),
                b'a'..=b'f' => u16::from(byte - b'a' + 10),
                b'A'..=b'F' => u16::from(byte - b'A' + 10),
                _ => return Err(JsonError::InvalidEscape),
            };
            value = (value << 4) | digit;
            self.position += 1;
        }
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<String, JsonError> {
        let start = self.position;
        self.consume(b'-');
        match self.bytes.get(self.position).copied() {
            Some(b'0') => {
                self.position += 1;
                if matches!(
                    self.bytes.get(self.position).copied(),
                    Some(b'0'..=b'9')
                ) {
                    return Err(JsonError::InvalidNumber);
                }
            }
            Some(b'1'..=b'9') => {
                self.position += 1;
                while matches!(
                    self.bytes.get(self.position).copied(),
                    Some(b'0'..=b'9')
                ) {
                    self.position += 1;
                }
            }
            _ => return Err(JsonError::InvalidNumber),
        }

        if self.consume(b'.') {
            let fraction_start = self.position;
            while matches!(
                self.bytes.get(self.position).copied(),
                Some(b'0'..=b'9')
            ) {
                self.position += 1;
            }
            if self.position == fraction_start {
                return Err(JsonError::InvalidNumber);
            }
        }

        if matches!(
            self.bytes.get(self.position).copied(),
            Some(b'e' | b'E')
        ) {
            self.position += 1;
            if matches!(
                self.bytes.get(self.position).copied(),
                Some(b'+' | b'-')
            ) {
                self.position += 1;
            }
            let exponent_start = self.position;
            while matches!(
                self.bytes.get(self.position).copied(),
                Some(b'0'..=b'9')
            ) {
                self.position += 1;
            }
            if self.position == exponent_start {
                return Err(JsonError::InvalidNumber);
            }
        }

        Ok(self.input[start..self.position].to_owned())
    }

    fn expect_literal(&mut self, literal: &[u8]) -> Result<(), JsonError> {
        if self.bytes.get(self.position..self.position + literal.len()) == Some(literal) {
            self.position += literal.len();
            Ok(())
        } else {
            Err(JsonError::UnexpectedByte)
        }
    }

    fn skip_whitespace(&mut self) {
        while matches!(
            self.bytes.get(self.position).copied(),
            Some(b' ' | b'\n' | b'\r' | b'\t')
        ) {
            self.position += 1;
        }
    }

    fn consume(&mut self, expected: u8) -> bool {
        if self.bytes.get(self.position) == Some(&expected) {
            self.position += 1;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse, JsonError, JsonValue};

    #[test]
    fn parses_strict_objects_and_round_trips_escaped_strings() {
        let input = r#"{"text":"line\n\u263a\ud83d\ude00","items":[1,-2,true,false,null]}"#;
        let value = parse(input).unwrap();
        assert_eq!(
            value.to_json(),
            r#"{"text":"line\n☺😀","items":[1,-2,true,false,null]}"#
        );
        let object = value.as_object().unwrap();
        assert_eq!(object[0].0, "text");
        assert_eq!(object[0].1.as_str(), Some("line\n☺😀"));
        assert_eq!(
            object[1].1,
            JsonValue::Array(vec![
                JsonValue::Number("1".into()),
                JsonValue::Number("-2".into()),
                JsonValue::Bool(true),
                JsonValue::Bool(false),
                JsonValue::Null,
            ])
        );
    }

    #[test]
    fn rejects_duplicate_keys_trailing_data_and_malformed_values() {
        assert_eq!(
            parse(r#"{"a":1,"a":2}"#),
            Err(JsonError::DuplicateKey)
        );
        assert_eq!(parse("{} trailing"), Err(JsonError::TrailingCharacters));
        assert_eq!(parse(r#""\ud800""#), Err(JsonError::InvalidEscape));
        assert_eq!(parse("01"), Err(JsonError::InvalidNumber));
        assert_eq!(parse("[1,]"), Err(JsonError::UnexpectedByte));
        assert_eq!(parse("\"line\nbreak\""), Err(JsonError::InvalidString));
    }

    #[test]
    fn enforces_bounded_nesting() {
        let input = format!("{}0{}", "[".repeat(33), "]".repeat(33));
        assert_eq!(parse(&input), Err(JsonError::DepthExceeded));
    }

    #[test]
    fn deterministic_truncation_matrix_rejects_partial_requests() {
        let cases = [
            r#"{"version":1,"operation":"health"}"#,
            r#"{"version":1,"operation":"create","route":"primary","model":"model-a"}"#,
            r#"{"version":1,"operation":"revoke","grant_id":"0123456789abcdef0123456789abcdef"}"#,
        ];
        for case in cases {
            for end in 0..case.len() {
                assert!(parse(&case[..end]).is_err(), "accepted prefix {end}");
            }
            parse(case).unwrap();
        }
    }
}
