//! The store as JSON (design §4.4): the way out without Loro, the input for debugging, and what an application's checks
//! read against its schema. The format is in the crate's docs. Written by hand: four value shapes don't need a
//! serializer.

use std::collections::BTreeSet;
use std::io::{self, Write};

use crate::{DerivedData, History, Item, Scalar, Value};

/// The export's format, in its `sidedb_export` field: a later one that changes a field's meaning is a new number.
pub(crate) const EXPORT_FORMAT: u32 = 1;

pub(crate) fn write_header(out: &mut dyn Write) -> io::Result<()> {
    write!(out, "{{\"sidedb_export\":{EXPORT_FORMAT},\"items\":[")
}

pub(crate) fn write_footer(out: &mut dyn Write) -> io::Result<()> {
    writeln!(out, "\n]}}")
}

/// One item, on a line of its own, with what is derived for it when given; `first` puts no comma before it.
pub(crate) fn write_item(
    out: &mut dyn Write,
    item: &Item,
    history: &History,
    derived: Option<&DerivedData>,
    first: bool,
) -> io::Result<()> {
    out.write_all(if first { b"\n" } else { b",\n" })?;
    out.write_all(b"{\"id\":")?;
    string(out, &item.id().to_string())?;
    out.write_all(b",\"kind\":")?;
    string(out, item.kind().as_str())?;
    write!(out, ",\"deleted\":{}", item.is_deleted())?;
    match item.schema_version() {
        // A version ID is 32 hex digits: nothing in it needs escaping
        Some(version) => write!(out, ",\"schema_version\":\"{version}\"")?,
        None => write!(out, ",\"schema_version\":null")?,
    }
    for (key, author, at) in [
        ("created", item.created_by(), item.created_at()),
        (
            "last_updated",
            item.last_updated_by(),
            item.last_updated_at(),
        ),
    ] {
        write!(out, ",\"{key}_by\":")?;
        match author {
            Some(author) => {
                out.write_all(b"{\"name\":")?;
                string(out, &author.name)?;
                out.write_all(b",\"email\":")?;
                match &author.email {
                    Some(email) => string(out, email)?,
                    None => out.write_all(b"null")?,
                }
                out.write_all(b"}")?;
            }
            None => out.write_all(b"null")?,
        }
        match at {
            Some(at) => write!(out, ",\"{key}_at\":{at}")?,
            None => write!(out, ",\"{key}_at\":null")?,
        }
    }
    out.write_all(b",\"fields\":{")?;
    for (n, (name, value)) in item.fields().enumerate() {
        if n > 0 {
            out.write_all(b",")?;
        }
        string(out, name)?;
        out.write_all(b":")?;
        match value {
            Value::Scalar(scalar) => self::scalar(out, scalar)?,
            Value::Text(text) => string(out, text)?,
            Value::List(list) => array(out, list)?,
            Value::Counter(count) => number(out, *count)?,
        }
    }
    out.write_all(b"},\"links\":[")?;
    for (n, (id, link)) in item.links().enumerate() {
        if n > 0 {
            out.write_all(b",")?;
        }
        out.write_all(b"{\"id\":")?;
        string(out, &id.to_string())?;
        out.write_all(b",\"rel\":")?;
        string(out, &link.rel)?;
        out.write_all(b",\"target\":")?;
        string(out, &link.target.to_string())?;
        out.write_all(b",\"attrs\":")?;
        self::scalar(out, &Scalar::Map(link.attrs.clone()))?;
        out.write_all(b"}")?;
    }
    let peers: BTreeSet<u64> = history.commits.iter().map(|c| c.peer).collect();
    let times = || history.commits.iter().filter_map(|c| c.time);
    write!(
        out,
        "],\"history\":{{\"commits\":{},\"peers\":{},\"first\":{},\"last\":{},\"trimmed\":{}}}",
        history.commits.len(),
        peers.len(),
        times().min().map_or("null".to_owned(), |t| t.to_string()),
        times().max().map_or("null".to_owned(), |t| t.to_string()),
        history.trimmed,
    )?;
    if let Some(derived) = derived {
        write_derived(out, derived)?;
    }
    out.write_all(b"}")
}

/// `,"derived":{"fields":{...},"events":[...]}`: the fields by name, the events in the order they were derived.
fn write_derived(out: &mut dyn Write, derived: &DerivedData) -> io::Result<()> {
    out.write_all(b",\"derived\":{\"fields\":")?;
    scalar(out, &Scalar::Map(derived.fields.clone()))?;
    out.write_all(b",\"events\":[")?;
    for (n, event) in derived.events.iter().enumerate() {
        if n > 0 {
            out.write_all(b",")?;
        }
        out.write_all(b"{\"event\":")?;
        string(out, &event.kind)?;
        write!(out, ",\"time\":{},\"subject\":", event.time)?;
        string(out, &event.subject)?;
        for (key, value) in [("group", &event.group), ("actor", &event.actor)] {
            write!(out, ",\"{key}\":")?;
            match value {
                Some(value) => string(out, value)?,
                None => out.write_all(b"null")?,
            }
        }
        out.write_all(b"}")?;
    }
    out.write_all(b"]}")
}

fn scalar(out: &mut dyn Write, value: &Scalar) -> io::Result<()> {
    match value {
        Scalar::Null => out.write_all(b"null"),
        Scalar::Bool(b) => write!(out, "{b}"),
        Scalar::Int(i) => write!(out, "{i}"),
        Scalar::Float(f) => number(out, *f),
        Scalar::String(s) => string(out, s),
        Scalar::List(list) => array(out, list),
        Scalar::Map(map) => {
            out.write_all(b"{")?;
            for (n, (key, value)) in map.iter().enumerate() {
                if n > 0 {
                    out.write_all(b",")?;
                }
                string(out, key)?;
                out.write_all(b":")?;
                scalar(out, value)?;
            }
            out.write_all(b"}")
        }
    }
}

fn array(out: &mut dyn Write, list: &[Scalar]) -> io::Result<()> {
    out.write_all(b"[")?;
    for (n, value) in list.iter().enumerate() {
        if n > 0 {
            out.write_all(b",")?;
        }
        scalar(out, value)?;
    }
    out.write_all(b"]")
}

fn number(out: &mut dyn Write, f: f64) -> io::Result<()> {
    if f.is_finite() {
        // Rust's shortest form that reads back as the same f64; JSON has no exponent-free requirement
        write!(out, "{f:?}")
    } else {
        out.write_all(b"null")
    }
}

/// A JSON string: `"` and `\` escaped, control characters as `\u00XX`, everything else as UTF-8.
fn string(out: &mut dyn Write, s: &str) -> io::Result<()> {
    out.write_all(b"\"")?;
    let mut start = 0;
    for (at, c) in s.char_indices() {
        let escaped: Option<&str> = match c {
            '"' => Some("\\\""),
            '\\' => Some("\\\\"),
            '\n' => Some("\\n"),
            '\r' => Some("\\r"),
            '\t' => Some("\\t"),
            _ => None,
        };
        if escaped.is_some() || c < ' ' {
            out.write_all(&s.as_bytes()[start..at])?;
            match escaped {
                Some(escaped) => out.write_all(escaped.as_bytes())?,
                None => write!(out, "\\u{:04x}", u32::from(c))?,
            }
            start = at + c.len_utf8();
        }
    }
    out.write_all(&s.as_bytes()[start..])?;
    out.write_all(b"\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> String {
        let mut out = Vec::new();
        write(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn strings_escape_what_json_requires_and_nothing_else() {
        let cases = [
            ("", r#""""#),
            ("plain", r#""plain""#),
            ("a \"quote\"", r#""a \"quote\"""#),
            ("back\\slash", r#""back\\slash""#),
            ("line\nbreak\ttab\rreturn", r#""line\nbreak\ttab\rreturn""#),
            ("\u{0}\u{1f}", r#""\u0000\u001f""#),
            ("ünïcödé ✓", "\"ünïcödé ✓\""),
        ];
        for (input, want) in cases {
            assert_eq!(json(|out| string(out, input)), want, "{input:?}");
        }
    }

    #[test]
    fn derived_data_is_its_fields_by_name_and_its_events_in_order() {
        let none = DerivedData::default();
        assert_eq!(
            json(|out| write_derived(out, &none)),
            r#","derived":{"fields":{},"events":[]}"#
        );
        let derived = DerivedData {
            fields: [
                ("ready".to_owned(), crate::Scalar::Bool(true)),
                ("count".to_owned(), crate::Scalar::Int(2)),
            ]
            .into(),
            events: vec![
                crate::Event::new(7, "done").subject("a \"quoted\" title"),
                crate::Event::new(-1, "started")
                    .actor("ada")
                    .group("Sprint \"4\""),
            ],
        };
        assert_eq!(
            json(|out| write_derived(out, &derived)),
            r#","derived":{"fields":{"count":2,"ready":true},"events":[{"event":"done","time":7,"subject":"a \"quoted\" title","group":null,"actor":null},{"event":"started","time":-1,"subject":"","group":"Sprint \"4\"","actor":"ada"}]}"#
        );
    }

    #[test]
    fn scalars_are_their_json() {
        let cases = [
            (Scalar::Null, "null"),
            (Scalar::Bool(true), "true"),
            (Scalar::Int(-3), "-3"),
            (Scalar::Float(2.5), "2.5"),
            (Scalar::Float(3.0), "3.0"),
            (Scalar::Float(1e300), "1e300"),
            (Scalar::Float(f64::NAN), "null"),
            (Scalar::Float(f64::INFINITY), "null"),
            (Scalar::List(vec![]), "[]"),
            (
                Scalar::List(vec![Scalar::Int(1), "a".into(), Scalar::Null]),
                r#"[1,"a",null]"#,
            ),
            (Scalar::Map(std::collections::BTreeMap::new()), "{}"),
            (
                Scalar::Map(
                    [
                        ("b".to_owned(), Scalar::Int(2)),
                        ("a".to_owned(), "x".into()),
                    ]
                    .into_iter()
                    .collect(),
                ),
                r#"{"a":"x","b":2}"#,
            ),
        ];
        for (value, want) in cases {
            assert_eq!(json(|out| scalar(out, &value)), want, "{value:?}");
        }
    }
}
