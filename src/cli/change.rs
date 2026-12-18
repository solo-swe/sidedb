//! The flags of `item create` and `item update`: an item's operations, in the order given. clap's derive collects
//! each flag's values apart, which loses the order between flags (`--insert-text` then `--delete-text` on one text
//! differ from the other way round), so this one reads where each value stood.

use clap::{Arg, ArgAction, ArgMatches, FromArgMatches};

use super::parse;
use crate::{Change, Error, Result};

/// An operation's flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Operation {
    Set,
    Unset,
    SetText,
    InsertText,
    DeleteText,
    Push,
    Increment,
    Link,
    Unlink,
}

/// Each flag: its operation, its name, its value's name and its help.
const FLAGS: [(Operation, &str, &str, &str); 9] = [
    (
        Operation::Set,
        "set",
        "FIELD=VALUE",
        "Write a scalar field: VALUE as JSON when it reads as JSON (3, true, null, \"3\"), else as a string",
    ),
    (
        Operation::Unset,
        "unset",
        "FIELD",
        "Take a scalar field away",
    ),
    (
        Operation::SetText,
        "set-text",
        "FIELD=TEXT",
        "Replace a text field's whole text",
    ),
    (
        Operation::InsertText,
        "insert-text",
        "FIELD@POSITION=TEXT",
        "Insert TEXT into a text field at POSITION, in characters",
    ),
    (
        Operation::DeleteText,
        "delete-text",
        "FIELD@POSITION+LENGTH",
        "Delete LENGTH characters of a text field from POSITION",
    ),
    (
        Operation::Push,
        "push",
        "FIELD=VALUE",
        "Append VALUE, read as --set reads it, to a list field",
    ),
    (
        Operation::Increment,
        "increment",
        "FIELD=NUMBER",
        "Add NUMBER to a counter field",
    ),
    (
        Operation::Link,
        "link",
        "RELATION=ID",
        "Add a link of RELATION to the item ID",
    ),
    (
        Operation::Unlink,
        "unlink",
        "LINK",
        "Remove the link LINK, by its ID",
    ),
];

/// An item's operations as given, in order, and the change's message. [`Change::try_from`] reads them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangeArgs {
    /// Each operation's flag and its text, in the order they were given.
    pub operations: Vec<(Operation, String)>,
    /// The message the change's revision records.
    pub message: Option<String>,
}

impl FromArgMatches for ChangeArgs {
    fn from_arg_matches(matches: &ArgMatches) -> std::result::Result<Self, clap::Error> {
        let mut operations = Vec::new();
        for (operation, name, ..) in FLAGS {
            if let (Some(values), Some(indices)) =
                (matches.get_many::<String>(name), matches.indices_of(name))
            {
                operations.extend(
                    indices
                        .zip(values)
                        .map(|(at, value)| (at, operation, value.clone())),
                );
            }
        }
        operations.sort_by_key(|(at, ..)| *at);
        Ok(Self {
            operations: operations
                .into_iter()
                .map(|(_, operation, value)| (operation, value))
                .collect(),
            message: matches.get_one::<String>("message").cloned(),
        })
    }

    fn update_from_arg_matches(
        &mut self,
        matches: &ArgMatches,
    ) -> std::result::Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

impl clap::Args for ChangeArgs {
    fn augment_args(command: clap::Command) -> clap::Command {
        FLAGS
            .iter()
            .fold(command, |command, (_, name, value, help)| {
                command.arg(
                    Arg::new(*name)
                        .long(*name)
                        .value_name(*value)
                        .help(*help)
                        .action(ArgAction::Append),
                )
            })
            .arg(
                Arg::new("message")
                    .long("message")
                    .value_name("TEXT")
                    .help("The message the change's revision records"),
            )
    }

    fn augment_args_for_update(command: clap::Command) -> clap::Command {
        Self::augment_args(command)
    }
}

impl TryFrom<&ChangeArgs> for Change {
    type Error = Error;

    /// The change with each operation, in order, and the message.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for an operation's text that doesn't read as its flag says.
    fn try_from(args: &ChangeArgs) -> Result<Self> {
        let mut change = Change::new();
        for (operation, text) in &args.operations {
            change = operation.apply(change, text)?;
        }
        if let Some(message) = &args.message {
            change = change.message(message);
        }
        Ok(change)
    }
}

impl Operation {
    /// `change` with this operation, read from `text`.
    fn apply(self, change: Change, text: &str) -> Result<Change> {
        Ok(match self {
            Self::Set => {
                let (field, value) = parse::field_value(text)?;
                change.set(field, value)
            }
            Self::Unset => change.unset(field_name(text)?),
            Self::SetText => {
                let (field, text) = parse::named(text, "FIELD=TEXT")?;
                change.set_text(field, text)
            }
            Self::InsertText => {
                let (place, inserted) = parse::named(text, "FIELD@POSITION=TEXT")?;
                let (field, position) = place_in(place, text, "FIELD@POSITION=TEXT")?;
                change.insert_text(field, parse::count(position, "a position")?, inserted)
            }
            Self::DeleteText => {
                let (field, span) = place_in(text, text, "FIELD@POSITION+LENGTH")?;
                let (position, len) = span.split_once('+').ok_or_else(|| {
                    Error::InvalidArgument(format!("expected FIELD@POSITION+LENGTH, not {text:?}"))
                })?;
                change.delete_text(
                    field,
                    parse::count(position, "a position")?,
                    parse::count(len, "a length")?,
                )
            }
            Self::Push => {
                let (field, value) = parse::field_value(text)?;
                change.push(field, value)
            }
            Self::Increment => {
                let (field, by) = parse::named(text, "FIELD=NUMBER")?;
                let by: f64 = by
                    .parse()
                    .ok()
                    .filter(|by: &f64| by.is_finite())
                    .ok_or_else(|| {
                        Error::InvalidArgument(format!("expected FIELD=NUMBER, not {text:?}"))
                    })?;
                change.increment(field, by)
            }
            Self::Link => {
                let (rel, target) = parse::named(text, "RELATION=ID")?;
                change.link(rel, parse::item_id(target)?)
            }
            Self::Unlink => change.unlink(parse::link_id(text)?),
        })
    }
}

/// A field's name alone: not empty.
fn field_name(text: &str) -> Result<&str> {
    if text.is_empty() {
        Err(Error::InvalidArgument(
            "expected a field's name, not \"\"".into(),
        ))
    } else {
        Ok(text)
    }
}

/// `FIELD@REST`, with a field that isn't empty; `whole` and `form` say what was given and expected.
fn place_in<'a>(place: &'a str, whole: &str, form: &str) -> Result<(&'a str, &'a str)> {
    match place.split_once('@') {
        Some((field, rest)) if !field.is_empty() => Ok((field, rest)),
        _ => Err(Error::InvalidArgument(format!(
            "expected {form}, not {whole:?}"
        ))),
    }
}
