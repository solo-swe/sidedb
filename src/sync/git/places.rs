//! Where a remote keeps a database (ADR-018): in a ref of sidedb's own, or on a branch when the remote takes only
//! branches and tags. Once the branch is there, it is where the database is kept.

use super::{GitConfig, fnv1a};
use crate::TransportError;

const DATABASE_REFS: &str = "refs/sidedb/db/";
const DATABASE_BRANCHES: &str = "refs/heads/sidedb/db/";

/// Ends the message of every commit pushed to a branch: GitHub and GitLab then run nothing for it.
const SKIP_CI: &str = "[skip ci]";

/// The ref the database `name` syncs through, on every remote: sidedb's to choose, never the application's.
pub(crate) fn database_ref(name: &str) -> String {
    format!("{DATABASE_REFS}{name}")
}

pub(super) fn database_branch(name: &str) -> String {
    format!("{DATABASE_BRANCHES}{name}")
}

/// What to ask `git ls-remote` for every database a remote shares.
pub(super) const EVERY_DATABASE: [&str; 2] = ["refs/sidedb/db/*", "refs/heads/sidedb/db/*"];

/// The names of the databases in what `git ls-remote` answered, in order, each once.
pub(super) fn database_names(listing: &str) -> Vec<String> {
    let mut names: Vec<String> = listing
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(_, name)| {
            name.strip_prefix(DATABASE_REFS)
                .or_else(|| name.strip_prefix(DATABASE_BRANCHES))
        })
        .map(str::to_owned)
        .collect();
    names.sort();
    names.dedup();
    names
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    Ref,
    Branch,
}

impl Place {
    /// The one `sidedb.<name>.place` chooses for the database `name`: none for most, and sidedb finds out.
    ///
    /// # Errors
    /// [`TransportError::Git`] for a value that is neither.
    pub(super) fn chosen_in(
        config: &GitConfig,
        name: &str,
    ) -> Result<Option<Self>, TransportError> {
        let key = format!("sidedb.{name}.place");
        match config.get(&key) {
            None => Ok(None),
            Some("ref") => Ok(Some(Self::Ref)),
            Some("branch") => Ok(Some(Self::Branch)),
            Some(other) => Err(TransportError::Git {
                command: "config".into(),
                stderr: format!("{key} is {other:?}: it is \"branch\" or \"ref\""),
            }),
        }
    }

    pub(super) fn message(self, message: &str) -> String {
        match self {
            Self::Ref => message.to_owned(),
            Self::Branch if message.trim().is_empty() => SKIP_CI.to_owned(),
            Self::Branch => format!("{}\n\n{SKIP_CI}", message.trim_end()),
        }
    }
}

/// A commit's message as its sync was given it: [`Place::message`] taken back.
pub(super) fn message_given(message: &str) -> &str {
    message
        .trim_end_matches('\n')
        .strip_suffix(SKIP_CI)
        .filter(|given| given.is_empty() || given.ends_with("\n\n"))
        .unwrap_or(message)
        .trim_end_matches('\n')
}

/// A name on the remote, and the clone's own ref for what the last sync saw there.
#[derive(Debug)]
pub(super) struct RemoteRef {
    pub(super) name: String,
    pub(super) tracking: String,
}

impl RemoteRef {
    fn on(remote: &str, name: String) -> Self {
        let tracking = format!(
            "refs/sidedb/{:016x}/{}",
            fnv1a(remote.as_bytes()),
            &name["refs/".len()..]
        );
        Self { name, tracking }
    }
}

#[derive(Debug)]
pub(super) struct RemotePlaces {
    data_ref: RemoteRef,
    branch: RemoteRef,
}

impl RemotePlaces {
    /// `data_ref` starts with `refs/`; the branch has the same name after it.
    pub(super) fn on(remote: &str, data_ref: String) -> Self {
        let branch = format!("refs/heads/{}", &data_ref["refs/".len()..]);
        Self {
            data_ref: RemoteRef::on(remote, data_ref),
            branch: RemoteRef::on(remote, branch),
        }
    }

    pub(super) fn at(&self, place: Place) -> &RemoteRef {
        match place {
            Place::Ref => &self.data_ref,
            Place::Branch => &self.branch,
        }
    }

    /// What `git ls-remote` answered.
    pub(super) fn on_the_remote(&self, listing: &str) -> PlaceCommits {
        PlaceCommits::read(listing, '\t', &self.data_ref.name, &self.branch.name)
    }

    /// What `git for-each-ref` answered of the clone's own refs, each a commit, a space and its name.
    pub(super) fn in_the_clone(&self, listing: &str) -> PlaceCommits {
        PlaceCommits::read(listing, ' ', &self.data_ref.tracking, &self.branch.tracking)
    }
}

/// The commit at each place, where there is one.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct PlaceCommits {
    data_ref: Option<String>,
    branch: Option<String>,
}

impl PlaceCommits {
    fn read(listing: &str, separator: char, data_ref: &str, branch: &str) -> Self {
        let commit_at = |wanted: &str| {
            listing.lines().find_map(|line| {
                let (commit, name) = line.split_once(separator)?;
                (name == wanted).then(|| commit.to_owned())
            })
        };
        Self {
            data_ref: commit_at(data_ref),
            branch: commit_at(branch),
        }
    }

    pub(super) fn at(&self, place: Place) -> Option<&String> {
        match place {
            Place::Ref => self.data_ref.as_ref(),
            Place::Branch => self.branch.as_ref(),
        }
    }

    /// Where the database is kept: on the branch once there is one.
    pub(super) fn kept(&self) -> Place {
        match self.branch {
            Some(_) => Place::Branch,
            None => Place::Ref,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_databases_ref_and_branch_are_both_listed_by_its_name_once() {
        let listing = "c1\trefs/sidedb/db/tasks\nc2\trefs/heads/sidedb/db/tasks\nc3\trefs/heads/sidedb/db/notes\n\
                       c4\trefs/heads/main\nc5\trefs/sidedb/other\nnot a line\n";
        assert_eq!(database_names(listing), ["notes", "tasks"]);
        let places = RemotePlaces::on("origin", database_ref("tasks"));
        assert_eq!(places.at(Place::Branch).name, database_branch("tasks"));
    }

    #[test]
    fn the_branch_is_where_a_database_is_kept_once_there_is_one() {
        let places = RemotePlaces::on("origin", database_ref("tasks"));
        let (data_ref, branch) = ("refs/sidedb/db/tasks", "refs/heads/sidedb/db/tasks");
        for (listing, commits, kept) in [
            (String::new(), (None, None), Place::Ref),
            (format!("c1\t{data_ref}\n"), (Some("c1"), None), Place::Ref),
            (format!("c2\t{branch}\n"), (None, Some("c2")), Place::Branch),
            (
                format!("c2\t{branch}\nc1\t{data_ref}\nc3\t{data_ref}-old\n"),
                (Some("c1"), Some("c2")),
                Place::Branch,
            ),
        ] {
            let found = places.on_the_remote(&listing);
            let at = |place| found.at(place).map(String::as_str);
            assert_eq!((at(Place::Ref), at(Place::Branch)), commits, "{listing}");
            assert_eq!(found.kept(), kept, "{listing}");
        }
        let listing = format!(
            "c1 {}\nc2 {}\n",
            places.at(Place::Ref).tracking,
            places.at(Place::Branch).tracking
        );
        let found = places.in_the_clone(&listing);
        assert_eq!(found.at(Place::Ref).unwrap(), "c1");
        assert_eq!(found.at(Place::Branch).unwrap(), "c2");
    }

    #[test]
    fn a_place_is_chosen_by_its_name_and_no_other() {
        let chosen = |config: &str| {
            let config = GitConfig::parse(config.as_bytes());
            Place::chosen_in(&config, "tasks")
        };
        assert_eq!(chosen("").unwrap(), None);
        assert_eq!(chosen("sidedb.notes.place\nbranch\0").unwrap(), None);
        for (value, place) in [("ref", Place::Ref), ("branch", Place::Branch)] {
            let config = format!("sidedb.tasks.place\n{value}\0");
            assert_eq!(chosen(&config).unwrap(), Some(place));
        }
        for value in ["", "Branch", "refs/heads/x"] {
            let refused = chosen(&format!("sidedb.tasks.place\n{value}\0")).unwrap_err();
            let said =
                format!("git config: sidedb.tasks.place is {value:?}: it is \"branch\" or \"ref\"");
            assert_eq!(refused.to_string(), said);
        }
    }

    #[test]
    fn a_message_on_a_branch_skips_ci_and_reads_back_as_given() {
        for (given, on_a_branch) in [
            ("sidedb sync", "sidedb sync\n\n[skip ci]"),
            ("two\n\nparts\n", "two\n\nparts\n\n[skip ci]"),
            ("", "[skip ci]"),
        ] {
            let read_back = given.trim_end_matches('\n');
            assert_eq!(Place::Ref.message(given), given);
            assert_eq!(message_given(given), read_back);
            assert_eq!(Place::Branch.message(given), on_a_branch);
            assert_eq!(message_given(&format!("{on_a_branch}\n")), read_back);
        }
        assert_eq!(message_given("by hand [skip ci]"), "by hand [skip ci]");
    }
}
