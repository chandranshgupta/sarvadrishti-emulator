//! Zero-dependency JSON value + encoder, sirf event lines ke liye (parse nahi karta).

use std::fmt::Write;

/// Event field ki value.
#[derive(Debug, Clone, PartialEq)]
pub enum V {
    S(String),
    I(i64),
    U(u64),
    F(f64),
    B(bool),
}

impl From<&str> for V {
    fn from(s: &str) -> Self {
        V::S(s.to_string())
    }
}
impl From<String> for V {
    fn from(s: String) -> Self {
        V::S(s)
    }
}
impl From<&String> for V {
    fn from(s: &String) -> Self {
        V::S(s.clone())
    }
}
impl From<u64> for V {
    fn from(v: u64) -> Self {
        V::U(v)
    }
}
impl From<u32> for V {
    fn from(v: u32) -> Self {
        V::U(v as u64)
    }
}
impl From<usize> for V {
    fn from(v: usize) -> Self {
        V::U(v as u64)
    }
}
impl From<i64> for V {
    fn from(v: i64) -> Self {
        V::I(v)
    }
}
impl From<i32> for V {
    fn from(v: i32) -> Self {
        V::I(v as i64)
    }
}
impl From<f64> for V {
    fn from(v: f64) -> Self {
        V::F(v)
    }
}
impl From<bool> for V {
    fn from(v: bool) -> Self {
        V::B(v)
    }
}

/// JSON string escaping (RFC 8259): quotes, backslash, control chars `\u00XX`.
pub fn escape_into(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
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

pub fn value_into(out: &mut String, v: &V) {
    match v {
        V::S(s) => escape_into(out, s),
        V::I(i) => {
            let _ = write!(out, "{i}");
        }
        V::U(u) => {
            let _ = write!(out, "{u}");
        }
        // NaN/inf JSON me valid nahi — null likho, jhootha number nahi.
        V::F(f) if f.is_finite() => {
            let _ = write!(out, "{f}");
        }
        V::F(_) => out.push_str("null"),
        V::B(b) => out.push_str(if *b { "true" } else { "false" }),
    }
}

/// Secret jaisi keys ki value tracer par hi `***` ban jaati hai (callers par bharosa nahi).
pub fn is_secret_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    ["token", "password", "passwd", "secret", "apikey", "api_key", "authorization", "cookie", "credential"]
        .iter()
        .any(|s| k.contains(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_quotes_backslashes_and_control_chars() {
        let mut s = String::new();
        escape_into(&mut s, "a\"b\\c\nd\u{1}é");
        assert_eq!(s, r#""a\"b\\c\nd\u0001é""#);
    }

    #[test]
    fn non_finite_floats_become_null() {
        let mut s = String::new();
        value_into(&mut s, &V::F(f64::NAN));
        assert_eq!(s, "null");
    }

    #[test]
    fn secret_keys_are_detected_case_insensitively() {
        assert!(is_secret_key("Auth_Token"));
        assert!(is_secret_key("PASSWORD"));
        assert!(!is_secret_key("bytes"));
    }
}
