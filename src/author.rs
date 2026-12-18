//! Who wrote an item, and when (SDB-39): each write records its author and its time twice.
//! - In its commit's message, as a first line of sidedb's own, `sidedb:by {"at":…,"name":…,"email":…}`, followed by
//!   the application's message: each revision of an item's history says who made it ([`crate::ItemRevision::author`]).
//! - In the item's document, the `item` map's `created` (written once, by the write that creates it) and `updated`
//!   (written by every write), each `{at, name, email}`: they survive a trim, which drops revisions, and merge as any
//!   value does, so every replica reads the same.
//!
//! Both come from a remote (design §5): an author is what its writer claimed, never checked. A record that doesn't
//! read is none, and its name and email are cut at [`MAX_CHARS`] characters.

use std::collections::HashMap;
use std::fmt;

use loro::LoroValue;

/// The most characters of an author's name, and of its email, that sidedb writes and reads.
pub(crate) const MAX_CHARS: usize = 256;

/// The start of the line sidedb writes first in a commit's message.
const LINE: &str = "sidedb:by ";

/// The `item` map's keys for the record of the write that created the item, and of its latest.
pub(crate) const CREATED: &str = "created";
pub(crate) const UPDATED: &str = "updated";

/// Who wrote a change: the name and the email of the person, as the writer's git configuration (`user.name`,
/// `user.email`) or its application gave them. It is the writer's claim: anyone who can push to a database can write
/// any name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
#[non_exhaustive]
pub struct Author {
    pub name: String,
    /// `None` when the writer left it out (`git config sidedb.<name>.author name-only`) or had none.
    pub email: Option<String>,
}

impl Author {
    /// `name`, without an email. Cut at 256 characters.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: cut(name.into()),
            email: None,
        }
    }

    /// The author with `email`, cut at 256 characters; an empty one is none.
    #[must_use]
    pub fn email(mut self, email: impl Into<String>) -> Self {
        let email = cut(email.into());
        self.email = (!email.is_empty()).then_some(email);
        self
    }
}

/// `Name <email>`, or the name alone, as git writes an author.
impl fmt::Display for Author {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.email {
            Some(email) => write!(f, "{} <{email}>", self.name),
            None => f.write_str(&self.name),
        }
    }
}

/// What a write records: when, in milliseconds since the Unix epoch, and who, when the writer knew.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub(crate) author: Option<Author>,
    pub(crate) at: i64,
}

impl Stamp {
    /// The commit message: this stamp's line, then the application's message when there is one.
    pub(crate) fn message(&self, own: Option<&str>) -> String {
        let mut line = String::from(LINE);
        line.push_str(&serde_json::Value::Object(self.json()).to_string());
        if let Some(own) = own {
            line.push('\n');
            line.push_str(own);
        }
        line
    }

    fn json(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut json = serde_json::Map::new();
        json.insert("at".to_owned(), self.at.into());
        if let Some(author) = &self.author {
            json.insert("name".to_owned(), author.name.clone().into());
            if let Some(email) = &author.email {
                json.insert("email".to_owned(), email.clone().into());
            }
        }
        json
    }

    /// The stamp as the document keeps it, in the `item` map.
    pub(crate) fn value(&self) -> LoroValue {
        let mut map: HashMap<String, LoroValue> = HashMap::new();
        map.insert("at".to_owned(), LoroValue::I64(self.at));
        if let Some(author) = &self.author {
            map.insert("name".to_owned(), author.name.clone().into());
            if let Some(email) = &author.email {
                map.insert("email".to_owned(), email.clone().into());
            }
        }
        map.into()
    }

    /// A stamp read from the document: `None` when `value` isn't a map with an integer `at`. A name that isn't a
    /// string is no author; an email that isn't one is none.
    pub(crate) fn of_value(value: &LoroValue) -> Option<Self> {
        let LoroValue::Map(map) = value else {
            return None;
        };
        let LoroValue::I64(at) = map.get("at")? else {
            return None;
        };
        let text = |key: &str| match map.get(key) {
            Some(LoroValue::String(s)) => Some(s.to_string()),
            _ => None,
        };
        Some(Self {
            author: author(text("name"), text("email")),
            at: *at,
        })
    }

    /// The stamp a commit's message starts with, and the application's message after it: `(None, message)` when it
    /// starts with no line sidedb wrote. A line that starts as sidedb's but doesn't read is the application's: a
    /// message is data from a remote (design §5).
    pub(crate) fn of_message(message: &str) -> (Option<Self>, Option<&str>) {
        let Some(rest) = message.strip_prefix(LINE) else {
            return (None, Some(message));
        };
        let (json, own) = match rest.split_once('\n') {
            Some((json, own)) => (json, Some(own)),
            None => (rest, None),
        };
        let Ok(serde_json::Value::Object(map)) = serde_json::from_str(json) else {
            return (None, Some(message));
        };
        let Some(at) = map.get("at").and_then(serde_json::Value::as_i64) else {
            return (None, Some(message));
        };
        let text = |key: &str| map.get(key).and_then(|v| v.as_str()).map(str::to_owned);
        let stamp = Self {
            author: author(text("name"), text("email")),
            at,
        };
        (Some(stamp), own)
    }
}

fn author(name: Option<String>, email: Option<String>) -> Option<Author> {
    let author = Author::new(name?);
    Some(match email {
        Some(email) => author.email(email),
        None => author,
    })
}

/// `text`, cut at [`MAX_CHARS`] characters.
fn cut(text: String) -> String {
    match text.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => text[..end].to_owned(),
        None => text,
    }
}

#[cfg(test)]
mod tests;
