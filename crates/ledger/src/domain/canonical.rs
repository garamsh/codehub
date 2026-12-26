//! The bytes of RFC 8785 (JSON Canonicalization Scheme) for the values a record holds.
//!
//! A record holds no fractions, so a number is a [`Count`] and is written as its decimal digits,
//! which is what RFC 8785 gives every integer below 2^53.

use std::collections::BTreeMap;

use super::field::Count;

/// A value of a record's JSON object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// A number.
    Count(Count),
    /// A string.
    Text(String),
    /// `true` or `false`.
    Bool(bool),
    /// An array, in the order given.
    List(Vec<Value>),
    /// An object.
    Object(Object),
}

/// A JSON object: each name once. A field with no value is not inserted, so a field added later
/// changes no digest already made (ADR 0115).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Object(BTreeMap<String, Value>);

impl Object {
    /// An object with no fields.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets `name` to `value`.
    pub fn set(&mut self, name: impl Into<String>, value: Value) {
        self.0.insert(name.into(), value);
    }

    /// Sets `name` to `value` where there is one.
    pub fn set_some(&mut self, name: impl Into<String>, value: Option<Value>) {
        if let Some(value) = value {
            self.set(name, value);
        }
    }

    /// Sets `name` to the list of `values` where it holds any: an empty list is no value.
    pub fn set_list(&mut self, name: impl Into<String>, values: Vec<Value>) {
        if !values.is_empty() {
            self.set(name, Value::List(values));
        }
    }

    /// Takes `name` out, with its value where it had one.
    pub fn remove(&mut self, name: &str) -> Option<Value> {
        self.0.remove(name)
    }

    /// The value of `name`, to change in place.
    pub fn get_mut(&mut self, name: &str) -> Option<&mut Value> {
        self.0.get_mut(name)
    }

    /// Whether the object has no fields.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The object as a value, or none where it has no fields.
    #[must_use]
    pub fn into_value(self) -> Option<Value> {
        if self.is_empty() {
            None
        } else {
            Some(Value::Object(self))
        }
    }
}

impl Value {
    /// The bytes of RFC 8785 for this value.
    #[must_use]
    pub fn canonical(&self) -> Vec<u8> {
        let mut out = Vec::new();
        write(self, &mut out);
        out
    }
}

fn write(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Count(count) => out.extend_from_slice(count.get().to_string().as_bytes()),
        Value::Text(text) => write_string(text, out),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::List(values) => {
            out.push(b'[');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write(value, out);
            }
            out.push(b']');
        }
        Value::Object(object) => {
            // RFC 8785 §3.2.3: names in the order of their UTF-16 code units.
            let mut fields: Vec<(&String, &Value)> = object.0.iter().collect();
            fields.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            out.push(b'{');
            for (index, (name, value)) in fields.into_iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_string(name, out);
                out.push(b':');
                write(value, out);
            }
            out.push(b'}');
        }
    }
}

/// A string as ECMAScript's `JSON.stringify` writes it (RFC 8785 §3.2.2.2).
fn write_string(text: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    for character in text.chars() {
        match character {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\u{8}' => out.extend_from_slice(b"\\b"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\u{c}' => out.extend_from_slice(b"\\f"),
            '\r' => out.extend_from_slice(b"\\r"),
            control if u32::from(control) < 0x20 => {
                out.extend_from_slice(format!("\\u{:04x}", u32::from(control)).as_bytes());
            }
            other => {
                let mut buffer = [0; 4];
                out.extend_from_slice(other.encode_utf8(&mut buffer).as_bytes());
            }
        }
    }
    out.push(b'"');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> Value {
        Value::Text(value.to_owned())
    }

    #[test]
    fn writes_strings_as_rfc_8785_escapes_them() {
        let written = text("a\"b\\c\u{8}\t\n\u{c}\r\u{1}\u{1f}\u{7f}é€😀").canonical();
        assert_eq!(
            String::from_utf8(written).unwrap(),
            "\"a\\\"b\\\\c\\b\\t\\n\\f\\r\\u0001\\u001f\u{7f}é€😀\""
        );
    }

    #[test]
    fn orders_names_by_their_utf16_code_units() {
        // U+1F600 sorts before U+E000 in UTF-16 (0xD83D < 0xE000) and after it in UTF-8.
        let mut object = Object::new();
        object.set("\u{1f600}", Value::Bool(true));
        object.set("\u{e000}", Value::Bool(false));
        object.set("b", Value::Count(Count::new(2).unwrap()));
        object.set("a", Value::List(vec![text("x"), Value::Count(Count::ZERO)]));
        assert_eq!(
            String::from_utf8(Value::Object(object).canonical()).unwrap(),
            "{\"a\":[\"x\",0],\"b\":2,\"\u{1f600}\":true,\"\u{e000}\":false}"
        );
    }

    #[test]
    fn leaves_out_an_empty_list_and_an_empty_object() {
        let mut object = Object::new();
        object.set_list("empty", Vec::new());
        object.set_some("absent", None);
        object.set_some("inner", Object::new().into_value());
        assert!(object.is_empty());
        assert_eq!(object.into_value(), None);
    }
}
