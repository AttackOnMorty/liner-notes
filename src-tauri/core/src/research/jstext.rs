//! Small helpers that reproduce JavaScript string semantics the v19 code relied on:
//! what `\s` and `trim()` treat as whitespace, UTF-16 lengths, and truthiness.

use serde_json::Value;

/// The characters JavaScript's `\s` and `String.prototype.trim` treat as whitespace,
/// as a regex class body. Rust's `\s` differs (it includes U+0085, excludes U+FEFF).
pub(crate) const WS: &str =
    r"\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

pub(crate) fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// `String.prototype.trim`.
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// `String.prototype.length` (UTF-16 code units).
pub(crate) fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `/^https?:\/\//i.test(s)`, ASCII case-insensitive like a non-unicode JS regex.
pub(crate) fn is_http_url(s: &str) -> bool {
    let lower = s.get(..8).unwrap_or(s).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// JavaScript truthiness of a parsed JSON value (`undefined` is `None`).
pub(crate) fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

/// A string field, or `None` when absent or not a string.
pub(crate) fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// `value || fallback` for a string field: `None` when absent, not a string, or empty.
pub(crate) fn non_empty_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    str_field(v, key).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_javascript_whitespace_and_prefix_rules() {
        assert_eq!(js_trim("\u{FEFF} a b \u{3000}"), "a b");
        assert_eq!(js_trim("\u{85}x"), "\u{85}x");
        assert!(is_http_url("HTTPS://example.com"));
        assert!(!is_http_url("ftp://example.com"));
        assert!(!is_http_url("http:/x"));
        assert_eq!(utf16_len("a😀"), 3);
        assert!(!truthy(Some(&Value::String(String::new()))));
        assert!(truthy(Some(&Value::String("false".into()))));
    }
}
