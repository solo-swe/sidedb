//! Text as a person types it on a command line, read into typed values: each a function from the text to the value,
//! failing with [`Error::InvalidArgument`] that says what was expected.

use std::time::Duration;

use crate::schema::JsonScalar;
use crate::{
    Author, ClashId, Condition, Direction, Error, ItemId, ItemVersion, LinkId, Order, Position,
    Result, Scalar, SortKey,
};

fn invalid(what: &str, text: &str) -> Error {
    Error::InvalidArgument(format!("{what}, not {text:?}"))
}

/// A whole number of a unit: `500ms`, `30s`, `5m`, `2h`, `1d`.
pub(crate) fn duration(text: &str) -> Result<Duration> {
    let expected = || {
        invalid(
            "expected a duration: a whole number and ms, s, m, h or d",
            text,
        )
    };
    let digits = text
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(expected)?;
    let (number, unit) = text.split_at(digits);
    let number: u64 = number.parse().map_err(|_| expected())?;
    let millis = match unit {
        "ms" => Some(number),
        "s" => number.checked_mul(1000),
        "m" => number.checked_mul(60_000),
        "h" => number.checked_mul(3_600_000),
        "d" => number.checked_mul(86_400_000),
        _ => None,
    };
    millis.map(Duration::from_millis).ok_or_else(expected)
}

/// A time, in milliseconds since the Unix epoch: those milliseconds, or a UTC date, `2026-12-18`, or date and time,
/// `2026-12-18T09:30Z` or `2026-12-18T09:30:15Z` (the `Z` may be left out; no other zone is read).
pub(crate) fn time(text: &str) -> Result<i64> {
    let expected = || {
        invalid(
            "expected a time: milliseconds since the Unix epoch, or YYYY-MM-DD[THH:MM[:SS]][Z] in UTC",
            text,
        )
    };
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        return text.parse().map_err(|_| expected());
    }
    let text_utc = text.strip_suffix('Z').unwrap_or(text);
    let (date, clock) = match text_utc.split_once('T') {
        Some((date, clock)) => (date, Some(clock)),
        None => (text_utc, None),
    };
    let number = |part: &str, len: usize| {
        (part.len() == len && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| part.parse::<i64>().ok())
            .flatten()
    };
    let mut date_parts = date.split('-');
    let (Some(year), Some(month), Some(day), None) = (
        date_parts.next().and_then(|p| number(p, 4)),
        date_parts.next().and_then(|p| number(p, 2)),
        date_parts.next().and_then(|p| number(p, 2)),
        date_parts.next(),
    ) else {
        return Err(expected());
    };
    let seconds_of_day = match clock {
        None => 0,
        Some(clock) => {
            let mut parts = clock.split(':');
            let hour = parts.next().and_then(|p| number(p, 2));
            let minute = parts.next().and_then(|p| number(p, 2));
            let second = match parts.next() {
                Some(p) => number(p, 2),
                None => Some(0),
            };
            match (hour, minute, second, parts.next()) {
                (Some(h), Some(m), Some(s), None) if h < 24 && m < 60 && s < 60 => {
                    h * 3600 + m * 60 + s
                }
                _ => return Err(expected()),
            }
        }
    };
    let days = days_from_civil(year, month, day).ok_or_else(expected)?;
    Ok((days * 86_400 + seconds_of_day) * 1000)
}

/// The days from 1970-01-01 to the date, by Howard Hinnant's algorithm; `None` for a date that isn't one (February
/// 30th, month 13).
fn days_from_civil(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1..=12).contains(&month) || day < 1 {
        return None;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if day > days_in_month {
        return None;
    }
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    Some(era * 146_097 + day_of_era - 719_468)
}

/// Two times, `START..END`: from the first, before the second.
pub(crate) fn between(text: &str) -> Result<(i64, i64)> {
    let (start, end) = text
        .split_once("..")
        .ok_or_else(|| invalid("expected two times, START..END", text))?;
    Ok((time(start)?, time(end)?))
}

/// A value as JSON when it reads as JSON (`3`, `true`, `null`, `"3"`, `[1,2]`), else the text itself, a string: so
/// `open` is the string `open`, and `"3"` the string `3`.
pub(crate) fn scalar(text: &str) -> Scalar {
    serde_json::from_str::<JsonScalar>(text)
        .map_or_else(|_| Scalar::String(text.to_owned()), |json| json.0)
}

/// `NAME=REST`, with a name that isn't empty.
pub(crate) fn named<'a>(text: &'a str, what: &str) -> Result<(&'a str, &'a str)> {
    match text.split_once('=') {
        Some((name, rest)) if !name.is_empty() => Ok((name, rest)),
        _ => Err(invalid(&format!("expected {what}"), text)),
    }
}

/// `FIELD=VALUE`, the value read as [`scalar`] reads it.
pub(crate) fn field_value(text: &str) -> Result<(String, Scalar)> {
    let (field, value) = named(text, "FIELD=VALUE")?;
    Ok((field.to_owned(), scalar(value)))
}

/// `FIELD=A,B,C`: the values split at commas, each read as [`scalar`] reads it; or `FIELD=[...]`, a JSON array, for
/// values with commas in them.
pub(crate) fn field_values(text: &str) -> Result<(String, Vec<Scalar>)> {
    let (field, given) = named(text, "FIELD=VALUE,VALUE,...")?;
    let values = match (given.starts_with('['), scalar(given)) {
        (true, Scalar::List(values)) => values,
        _ => given.split(',').map(scalar).collect(),
    };
    Ok((field.to_owned(), values))
}

/// `FIELD=A,B,C`, one of the values as [`field_values`] reads them; or `FIELD` alone, nothing in it.
pub(crate) fn condition(text: &str) -> Result<Condition> {
    if text.is_empty() {
        return Err(invalid("expected FIELD=VALUE,VALUE,... or FIELD", text));
    }
    if text.contains('=') {
        let (field, values) = field_values(text)?;
        return Ok(Condition::is_in(field, values));
    }
    Ok(Condition::empty(text))
}

/// An item's ID.
pub(crate) fn item_id(text: &str) -> Result<ItemId> {
    text.parse()
        .map_err(|_| invalid("expected an item's ID, a UUID", text))
}

/// An item's version, as reading the item prints it.
pub(crate) fn item_version(text: &str) -> Result<ItemVersion> {
    text.parse()
        .map_err(|_| invalid("expected an item's version, as item show gives it", text))
}

/// A link's ID.
pub(crate) fn link_id(text: &str) -> Result<LinkId> {
    text.parse()
        .map_err(|_| invalid("expected a link's ID, a UUID", text))
}

/// A clash's ID, as a list of clashes prints it.
pub(crate) fn clash_id(text: &str) -> Result<ClashId> {
    text.parse()
        .map_err(|_| invalid("expected a clash's ID, as clash list gives it", text))
}

/// `Name <email>`, as git writes an author, or a name alone.
pub(crate) fn author(text: &str) -> Result<Author> {
    let expected = || invalid("expected an author: 'Name <email>' or a name", text);
    match text.strip_suffix('>').and_then(|rest| rest.split_once('<')) {
        Some((name, email)) if !name.trim().is_empty() && !email.contains(['<', '>']) => {
            Ok(Author::new(name.trim()).email(email.trim()))
        }
        None if !text.trim().is_empty() && !text.contains(['<', '>']) => {
            Ok(Author::new(text.trim()))
        }
        Some(_) | None => Err(expected()),
    }
}

/// `id`, `created`, `created:desc`, `last-updated`, `last-updated:desc`.
/// `id`, `created`, `last-updated` (the last two with `:desc` or without), or fields: `ready:desc,rank,number`. A field with
/// one of those names is `field:created`.
pub(crate) fn order(text: &str) -> Result<Order> {
    if let Some(order) = Order::named(text) {
        return Ok(order);
    }
    let keys: Vec<SortKey> = text
        .split(',')
        .map(|key| SortKey::read(key.strip_prefix("field:").unwrap_or(key)))
        .collect();
    if keys.iter().any(|key| key.field.is_empty()) {
        return Err(invalid(
            "expected an order: id, created, created:desc, last-updated, last-updated:desc, or fields, as ready:desc,rank",
            text,
        ));
    }
    Ok(Order::by(keys))
}

/// Where a list's limit ended it, as the command prints it after `next`.
pub(crate) fn position(text: &str) -> Result<Position> {
    text.parse()
        .map_err(|_| invalid("expected a position, as a list's next gives it", text))
}

/// `out` (links the item holds), `in` (links to it) or `both`.
pub(crate) fn direction(text: &str) -> Result<Direction> {
    Ok(match text {
        "out" => Direction::Outgoing,
        "in" => Direction::Incoming,
        "both" => Direction::Both,
        _ => return Err(invalid("expected a direction: in, out or both", text)),
    })
}

/// A position or a length in a text, in characters.
pub(crate) fn count(text: &str, what: &str) -> Result<usize> {
    text.parse()
        .map_err(|_| invalid(&format!("expected {what}, a whole number"), text))
}
