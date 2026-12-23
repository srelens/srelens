//! The one place srelens reads and writes YAML (#1111).
//!
//! `serde_yaml` is deprecated and sits on `unsafe-libyaml`, an archived
//! machine translation of libyaml (RUSTSEC-2024-0449). This module puts
//! `serde-saphyr`, a parser in safe Rust, behind the reading rules the app
//! was built on, so a manifest or kubeconfig means what it meant before:
//!
//! - only `true`/`false` spellings are booleans; `yes`, `on` and `y` are text;
//! - `012` and `1_000` are text, not numbers;
//! - a repeated key keeps its last value in an untyped document;
//! - `<<` is an ordinary key.
//!
//! Every crate that touches YAML goes through here. A second call site with
//! the library's own defaults would read `enabled: yes` as a boolean.

use std::fmt;

use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A YAML mapping that keeps its keys in the order they were read or inserted.
///
/// `serde_json::Value` cannot stand in for this: its maps sort their keys
/// unless a crate somewhere in the build turns `preserve_order` on, and only
/// the desktop binary's build does.
pub type Mapping = indexmap::IndexMap<String, Value>;

/// An untyped YAML value whose mappings keep their key order.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    I64(i64),
    U64(u64),
    F64(f64),
    String(String),
    Sequence(Vec<Value>),
    Mapping(Mapping),
}

/// Why a YAML read or write failed. Carries no excerpt of the input: these
/// messages reach logs, MCP clients and the audit trail, and the input may be
/// a Secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// How every read is configured: the rules in the module doc, plus limits
/// wide enough for a multi-megabyte manifest bundle.
fn read_options() -> serde_saphyr::Options {
    let mut options = serde_saphyr::Options::default();
    options.strict_booleans = true;
    options.leading_zero_numbers_as_strings = true;
    options.underscored_numbers_as_strings = true;
    options.null_as_string = true;
    // Both values of a repeated key reach the target: an untyped map keeps the
    // last, a derived struct reports a duplicate field.
    options.duplicate_keys = serde_saphyr::options::DuplicateKeyPolicy::PassThrough;
    options.merge_keys = serde_saphyr::options::MergeKeyPolicy::AsOrdinary;
    // The snippet is an excerpt of the input, which may be a Secret.
    options.with_snippet = false;
    let mut budget = serde_saphyr::Budget::default();
    // The defaults (250k nodes) refuse a large CRD bundle. Nesting depth stays
    // at the library's 64: it bounds the parser's recursion.
    budget.max_nodes = 5_000_000;
    budget.max_events = 20_000_000;
    options.budget = Some(budget);
    options
}

/// How every write is configured.
fn write_options() -> serde_saphyr::SerializerOptions {
    let mut options = serde_saphyr::SerializerOptions::default();
    // Never fold a long single-line string over several lines: a base64 value
    // or a token must stay `key: value` for the text views that mask and diff
    // by line.
    options.folded_wrap_chars = usize::MAX;
    options
}

/// Read one YAML document.
pub fn from_str<T: DeserializeOwned>(yaml: &str) -> Result<T, Error> {
    serde_saphyr::from_str_with_options(yaml, read_options()).map_err(|e| Error(e.to_string()))
}

/// Read every document of a multi-document YAML string, leaving out the empty
/// and comment-only ones.
pub fn documents(yaml: &str) -> Result<Vec<serde_json::Value>, Error> {
    let all: Vec<serde_json::Value> =
        serde_saphyr::from_multiple_with_options(yaml, read_options())
            .map_err(|e| Error(e.to_string()))?;
    Ok(all.into_iter().filter(|doc| !doc.is_null()).collect())
}

/// Write `value` as YAML.
pub fn to_string<T: Serialize>(value: &T) -> Result<String, Error> {
    serde_saphyr::to_string_with_options(value, write_options()).map_err(|e| Error(e.to_string()))
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_mapping(&self) -> Option<&Mapping> {
        match self {
            Value::Mapping(m) => Some(m),
            _ => None,
        }
    }

    pub fn as_mapping_mut(&mut self) -> Option<&mut Mapping> {
        match self {
            Value::Mapping(m) => Some(m),
            _ => None,
        }
    }

    pub fn as_sequence(&self) -> Option<&Vec<Value>> {
        match self {
            Value::Sequence(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_sequence_mut(&mut self) -> Option<&mut Vec<Value>> {
        match self {
            Value::Sequence(s) => Some(s),
            _ => None,
        }
    }

    /// The value under `key`, when this is a mapping that has it.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_mapping()?.get(key)
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::String(s.to_string())
    }
}

impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::String(s)
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Bool(b)
    }
}

impl From<Mapping> for Value {
    fn from(m: Mapping) -> Self {
        Value::Mapping(m)
    }
}

impl From<Vec<Value>> for Value {
    fn from(s: Vec<Value>) -> Self {
        Value::Sequence(s)
    }
}

impl Serialize for Value {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Value::Null => serializer.serialize_unit(),
            Value::Bool(b) => serializer.serialize_bool(*b),
            Value::I64(n) => serializer.serialize_i64(*n),
            Value::U64(n) => serializer.serialize_u64(*n),
            Value::F64(n) => serializer.serialize_f64(*n),
            Value::String(s) => serializer.serialize_str(s),
            Value::Sequence(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Value::Mapping(entries) => {
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (key, value) in entries {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ValueVisitor;

        impl<'de> Visitor<'de> for ValueVisitor {
            type Value = Value;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any YAML value")
            }

            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }

            fn visit_none<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }

            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
                Value::deserialize(d)
            }

            fn visit_bool<E>(self, b: bool) -> Result<Value, E> {
                Ok(Value::Bool(b))
            }

            fn visit_i64<E>(self, n: i64) -> Result<Value, E> {
                Ok(Value::I64(n))
            }

            fn visit_u64<E>(self, n: u64) -> Result<Value, E> {
                Ok(i64::try_from(n).map(Value::I64).unwrap_or(Value::U64(n)))
            }

            fn visit_f64<E>(self, n: f64) -> Result<Value, E> {
                Ok(Value::F64(n))
            }

            fn visit_str<E>(self, s: &str) -> Result<Value, E> {
                Ok(Value::String(s.to_string()))
            }

            fn visit_string<E>(self, s: String) -> Result<Value, E> {
                Ok(Value::String(s))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
                let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(1024));
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Value::Sequence(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
                let mut entries = Mapping::new();
                while let Some((key, value)) = map.next_entry::<String, Value>()? {
                    entries.insert(key, value);
                }
                Ok(Value::Mapping(entries))
            }
        }

        deserializer.deserialize_any(ValueVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn untyped(yaml: &str) -> serde_json::Value {
        from_str(yaml).expect("parses")
    }

    #[test]
    fn only_true_and_false_spellings_are_booleans() {
        let v = untyped("a: yes\nb: on\nc: y\nd: NO\ne: Off\nf: True\ng: false\n");
        assert_eq!(
            v,
            json!({"a": "yes", "b": "on", "c": "y", "d": "NO", "e": "Off", "f": true, "g": false})
        );
    }

    #[test]
    fn leading_zero_and_underscored_numbers_stay_text() {
        let v = untyped("mode: 0755\nzip: 012\ncount: 1_000\nport: 8080\nratio: 0.5\n");
        assert_eq!(
            v,
            json!({"mode": "0755", "zip": "012", "count": "1_000", "port": 8080, "ratio": 0.5})
        );
    }

    #[test]
    fn a_repeated_key_keeps_its_last_value_in_an_untyped_document() {
        assert_eq!(untyped("a: 1\na: 2\n"), json!({"a": 2}));
    }

    #[test]
    fn a_repeated_field_of_a_typed_document_is_an_error() {
        #[derive(Debug, Deserialize)]
        struct Named {
            #[allow(dead_code)]
            name: String,
        }
        let err = from_str::<Named>("name: a\nname: b\n").expect_err("a repeated field");
        assert!(err.to_string().contains("duplicate"), "{err}");
    }

    #[test]
    fn a_merge_key_is_an_ordinary_key() {
        let v = untyped("base: &b {x: 1}\nuse:\n  <<: *b\n  y: 2\n");
        assert_eq!(v["use"], json!({"<<": {"x": 1}, "y": 2}));
    }

    #[test]
    fn a_null_looking_scalar_reads_as_text_into_a_string_field() {
        #[derive(Debug, Deserialize)]
        struct Named {
            name: String,
        }
        assert_eq!(from_str::<Named>("name: ~\n").expect("parses").name, "~");
        assert_eq!(untyped("name: ~\n"), json!({"name": null}));
    }

    #[test]
    fn an_empty_or_comment_only_document_is_null() {
        assert_eq!(untyped(""), json!(null));
        assert_eq!(untyped("# nothing here\n"), json!(null));
    }

    #[test]
    fn a_single_document_read_refuses_a_second_document() {
        assert!(from_str::<serde_json::Value>("a: 1\n---\nb: 2\n").is_err());
    }

    #[test]
    fn documents_leaves_out_the_empty_and_comment_only_ones() {
        let docs = documents("---\na: 1\n---\n---\n# only a comment\n---\nb: 2\n").expect("parses");
        assert_eq!(docs, vec![json!({"a": 1}), json!({"b": 2})]);
        assert_eq!(documents("").expect("parses"), Vec::<serde_json::Value>::new());
    }

    #[test]
    fn documents_fails_whole_when_one_document_is_malformed() {
        assert!(documents("a: 1\n---\nb: [\n").is_err());
    }

    #[test]
    fn an_error_does_not_quote_the_input() {
        let err = from_str::<serde_json::Value>("data:\n  password: hunter2secret\n  other: [unclosed\n")
            .expect_err("malformed");
        assert!(!err.to_string().contains("hunter2secret"), "{err}");
        let err = documents("data:\n  password: hunter2secret\n  other: [unclosed\n")
            .expect_err("malformed");
        assert!(!err.to_string().contains("hunter2secret"), "{err}");
    }

    #[test]
    fn nesting_past_the_limit_is_an_error_not_a_crash() {
        let deep = format!("{}1{}", "[".repeat(70), "]".repeat(70));
        assert!(from_str::<serde_json::Value>(&deep).is_err());
        let fine = format!("{}1{}", "[".repeat(40), "]".repeat(40));
        assert!(from_str::<serde_json::Value>(&fine).is_ok());
    }

    #[test]
    fn a_manifest_bundle_of_several_megabytes_parses() {
        let mut big = String::from("items:\n");
        for i in 0..120_000 {
            big.push_str(&format!("- name: item{i}\n  value: {i}\n  tags: [a, b]\n"));
        }
        let v: serde_json::Value = from_str(&big).expect("a large document parses");
        assert_eq!(v["items"].as_array().map(Vec::len), Some(120_000));
    }

    #[test]
    fn a_long_single_line_string_stays_on_one_line() {
        let token = "a".repeat(60) + " " + &"b".repeat(60);
        let out = to_string(&json!({"token": token})).expect("writes");
        assert_eq!(out, format!("token: {token}\n"));
    }

    #[test]
    fn a_multi_line_string_is_a_literal_block() {
        let out = to_string(&json!({"script": "#!/bin/sh\necho hi\n"})).expect("writes");
        assert_eq!(out, "script: |\n  #!/bin/sh\n  echo hi\n");
    }

    #[test]
    fn nested_lists_sit_at_their_key_indent() {
        // Keys in sorted order: `json!` sorts them unless a crate in the build
        // turns serde_json's preserve_order on, and a workspace test run does.
        let out = to_string(&json!({"spec": {"containers": [{"args": ["-a"], "name": "c"}]}}))
            .expect("writes");
        assert_eq!(
            out,
            "spec:\n  containers:\n  - args:\n    - -a\n    name: c\n"
        );
    }

    #[test]
    fn strings_that_would_read_back_as_another_type_are_quoted() {
        let original = json!({
            "a": "yes", "b": "true", "c": "null", "d": "1.0", "e": "012", "f": "~",
            "g": "", "h": " lead", "i": "trail ", "j": "a: b", "k": "#c", "l": "- x",
            "m": "0x10", "n": "1e3", "o": "on", "p": "N", "q": "2024-01-01",
        });
        let out = to_string(&original).expect("writes");
        assert_eq!(untyped(&out), original, "{out}");
        // A reader on YAML 1.1 rules (kubectl, client-go) must also see text.
        for line in out.lines() {
            let (_, value) = line.split_once(": ").expect("key: value");
            assert!(value.starts_with('"') || value.starts_with('\''), "unquoted: {line}");
        }
    }

    #[test]
    fn awkward_strings_survive_a_round_trip() {
        let original = json!({
            "trailing spaces": "a  \nb\n",
            "crlf": "a\r\nb",
            "leading newline": "\na",
            "two trailing newlines": "a\n\n",
            "no final newline": "a\nb",
            "indented first line": "  a\nb\n",
            "double spaces": format!("{}  {}", "x".repeat(70), "y".repeat(70)),
            "tab": "a\tb",
            "nel": "a\u{0085}b",
            "line separator": "a\u{2028}b",
            "bell": "a\u{0007}b",
            "quote": "it's \"quoted\"",
            "unicode": "héllo ☃ 🚀",
        });
        let out = to_string(&original).expect("writes");
        assert_eq!(untyped(&out), original, "{out}");
    }

    #[test]
    fn value_keeps_mapping_keys_in_document_order() {
        let yaml = "zeta: 1\nalpha:\n  x: 1\n  b: 2\nmiddle:\n- q: 1\n  a: 2\n";
        let value: Value = from_str(yaml).expect("parses");
        assert_eq!(to_string(&value).expect("writes"), yaml);
    }

    #[test]
    fn value_reads_json_in_the_order_it_was_sent() {
        let object: Mapping =
            serde_json::from_str(r#"{"kind":"Pod","apiVersion":"v1","spec":{"z":1,"a":2}}"#)
                .expect("parses");
        assert_eq!(
            to_string(&object).expect("writes"),
            "kind: Pod\napiVersion: v1\nspec:\n  z: 1\n  a: 2\n"
        );
    }

    #[test]
    fn value_carries_every_scalar_type() {
        let yaml = "nothing: null\nt: true\ni: -5\nu: 18446744073709551615\nf: 1.5\ns: text\n";
        let value: Value = from_str(yaml).expect("parses");
        let m = value.as_mapping().expect("a mapping");
        assert_eq!(m["nothing"], Value::Null);
        assert_eq!(m["t"], Value::Bool(true));
        assert_eq!(m["i"], Value::I64(-5));
        assert_eq!(m["u"], Value::U64(u64::MAX));
        assert_eq!(m["f"], Value::F64(1.5));
        assert_eq!(m["s"], Value::String("text".into()));
        assert_eq!(to_string(&value).expect("writes"), yaml);
    }

    #[test]
    fn value_takes_scalar_keys_as_text() {
        let value: Value = from_str("1: a\ntrue: b\n").expect("parses");
        let m = value.as_mapping().expect("a mapping");
        assert_eq!(m.get("1").and_then(Value::as_str), Some("a"));
        assert_eq!(m.get("true").and_then(Value::as_str), Some("b"));
    }
}
