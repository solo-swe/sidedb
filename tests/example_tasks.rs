//! The task manager example (`examples/tasks`), end to end: its built binary through a whole session, as a person would
//! run it, and syncs between two clones through their remote and through a folder.

#[path = "common/example.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::{example, git, repository, scratch};

struct Session {
    bin: PathBuf,
    repo: PathBuf,
}

impl Session {
    fn output(&self, args: &[&str]) -> Output {
        Command::new(&self.bin)
            .current_dir(&self.repo)
            .args(args)
            .output()
            .unwrap()
    }

    /// Runs a command that succeeds, and returns what it printed
    fn run(&self, args: &[&str]) -> String {
        let output = self.output(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// Runs a command that fails, and returns its error
    fn fail(&self, args: &[&str]) -> String {
        let output = self.output(args);
        assert!(!output.status.success(), "{args:?} succeeded: {output:?}");
        String::from_utf8(output.stderr).unwrap()
    }

    /// Adds a task and returns its short ID
    fn add(&self, args: &[&str]) -> String {
        let printed = self.run(&[&["add"], args].concat());
        printed.trim().strip_prefix("added ").unwrap().to_owned()
    }
}

/// The titles a listing printed, in its order
fn titles(listing: &str) -> Vec<String> {
    listing
        .lines()
        .map(|line| {
            // `[ ] id  pN  date  title  #project  @label`: the title is the field after the date's column
            let fields: Vec<&str> = line.split("  ").filter(|f| !f.trim().is_empty()).collect();
            let title = fields
                .iter()
                .position(|f| f.starts_with('p') && f.len() == 2)
                .unwrap()
                + 1;
            let field = fields[title].trim();
            if field.len() == 10 && field.as_bytes()[4] == b'-' {
                fields[title + 1].trim().to_owned()
            } else {
                field.to_owned()
            }
        })
        .collect()
}

/// A clone `name` in `dir`, whose `origin` is `remote`, and the task manager run in it
fn session(bin: &Path, dir: &Path, name: &str, remote: &Path) -> Session {
    Session {
        bin: bin.to_path_buf(),
        repo: repository(dir, name, Some(remote)),
    }
}

#[test]
fn a_whole_session_and_syncs_through_the_remote_and_a_folder() {
    let bin = example("tasks");
    let dir = scratch("example-tasks");
    let remote = dir.join("remote.git");
    std::fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "--bare", "--quiet"]);
    let a = session(&bin, &dir, "a", &remote);
    let tasks = adds(&a);
    lists_and_finds(&a, &tasks);
    changes(&a, &tasks);
    // The tasks are the repository's, kept out of its working tree; and found from any folder in it
    let status = a.run_git(&["status", "--porcelain", "--ignored"]);
    assert_eq!(status, "", "the working tree has {status}");
    let inner = a.repo.join("src");
    std::fs::create_dir_all(&inner).unwrap();
    let from_inner = Session {
        bin: bin.clone(),
        repo: inner,
    };
    assert_eq!(from_inner.run(&["list"]), a.run(&["list"]));
    let b = session(&bin, &dir, "b", &remote);
    assert_eq!(b.run(&["list"]), "no tasks\n");
    through_the_remote(&a, &b, &tasks);
    syncs(&a, &b, &dir.join("shared"), &tasks);
    drop((a, b));
    std::fs::remove_dir_all(dir).unwrap();
}

impl Session {
    /// Runs git in the session's repository; what it printed
    fn run_git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(&self.repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }
}

/// Two clones of one remote: `sync` pushes one's tasks and pulls them into the other
fn through_the_remote(a: &Session, b: &Session, Tasks { report, .. }: &Tasks) {
    assert!(a.run(&["sync"]).starts_with("pulled 0, pushed "));
    assert!(b.run(&["sync"]).starts_with("pulled "));
    assert_eq!(titles(&b.run(&["list"])), titles(&a.run(&["list"])));
    // --sync pushes a command's write before it exits
    b.run(&[
        "update",
        report,
        "--title",
        "Write the report today",
        "--sync",
    ]);
    assert!(a.run(&["sync"]).starts_with("pulled 1,"));
    assert!(a.run(&["list"]).contains("Write the report today"));
}

/// The short IDs of the tasks [`adds`] adds
struct Tasks {
    rent: String,
    late: String,
    report: String,
    dentist: String,
    sort: String,
}

/// Projects and tasks
fn adds(a: &Session) -> Tasks {
    assert_eq!(
        a.run(&["project-add", "Home", "--color", "#c8553d"]),
        "added the project Home\n"
    );
    a.run(&["project-add", "Work"]);
    let rent = a.add(&[
        "Pay rent", "-p", "Home", "-P", "1", "-d", "+3", "-l", "bills",
    ]);
    let late = a.add(&[
        "Pay the electricity bill",
        "-p",
        "Home",
        "-P",
        "2",
        "-d",
        "-1",
        "-l",
        "bills",
    ]);
    let report = a.add(&[
        "Write the report",
        "-p",
        "Work",
        "-d",
        "today",
        "--description",
        "Numbers from finance first",
    ]);
    let dentist = a.add(&["Call the dentist", "-l", "phone"]);
    let sort = a.add(&["Sort the boxes", "-p", "Home", "--parent", &rent]);
    assert_eq!(rent.len(), 8);
    assert!(a.fail(&["add", "x", "-p", "Garden"]).contains("Garden"));
    assert!(a.fail(&["add", "x", "-d", "+x"]).contains("is no date"));
    Tasks {
        rent,
        late,
        report,
        dentist,
        sort,
    }
}

/// Listing, with each filter; search; a task in full
fn lists_and_finds(a: &Session, Tasks { rent, sort, .. }: &Tasks) {
    assert_eq!(
        titles(&a.run(&["list"])),
        [
            "Pay the electricity bill",
            "Write the report",
            "Pay rent",
            "Call the dentist",
            "Sort the boxes"
        ]
    );
    assert_eq!(
        titles(&a.run(&["list", "-p", "Home"])),
        ["Pay the electricity bill", "Pay rent", "Sort the boxes"]
    );
    assert_eq!(titles(&a.run(&["list", "--inbox"])), ["Call the dentist"]);
    assert_eq!(
        titles(&a.run(&["list", "-l", "bills"])),
        ["Pay the electricity bill", "Pay rent"]
    );
    assert_eq!(titles(&a.run(&["list", "-P", "1"])), ["Pay rent"]);
    assert_eq!(
        titles(&a.run(&["list", "-d", "overdue"])),
        ["Pay the electricity bill"]
    );
    // Today is what's due by today, overdue included; upcoming is today and later
    assert_eq!(
        titles(&a.run(&["list", "-d", "today"])),
        ["Pay the electricity bill", "Write the report"]
    );
    assert_eq!(
        titles(&a.run(&["list", "-d", "upcoming"])),
        ["Write the report", "Pay rent"]
    );

    // Search, and a task in full
    assert_eq!(titles(&a.run(&["find", "finance"])), ["Write the report"]);
    // In the order of relevance
    let mut found = titles(&a.run(&["find", "pay*"]));
    found.sort();
    assert_eq!(found, ["Pay rent", "Pay the electricity bill"]);
    let shown = a.run(&["show", rent]);
    assert!(shown.starts_with("Pay rent"), "{shown}");
    assert!(shown.contains("project   Home"), "{shown}");
    assert!(shown.contains("subtasks, 1 open:"), "{shown}");
    assert!(
        a.run(&["show", sort])
            .contains(&format!("subtask of {rent}"))
    );
    assert!(a.fail(&["show", "zzzzzzzz"]).contains("zzzzzzzz"));
}

/// Changes, and the projects, labels and history after them
fn changes(
    a: &Session,
    Tasks {
        late,
        report,
        dentist,
        ..
    }: &Tasks,
) {
    assert_eq!(
        a.run(&[
            "update",
            dentist,
            "--title",
            "Call the dentist back",
            "-P",
            "2"
        ]),
        format!("updated {dentist}\n")
    );
    a.run(&["update", report, "--due", "none", "--add-label", "writing"]);
    assert_eq!(
        titles(&a.run(&["list", "-d", "today"])),
        ["Pay the electricity bill"]
    );
    assert_eq!(a.run(&["complete", late]), format!("completed {late}\n"));
    assert!(!titles(&a.run(&["list"])).contains(&"Pay the electricity bill".to_owned()));
    assert!(titles(&a.run(&["list", "--all"])).contains(&"Pay the electricity bill".to_owned()));
    assert!(a.run(&["log"]).contains("Pay the electricity bill"));
    assert_eq!(a.run(&["reopen", late]), format!("reopened {late}\n"));
    assert_eq!(a.run(&["log"]), "nothing completed yet\n");
    assert!(
        a.run(&["remove", dentist])
            .starts_with(&format!("removed {dentist}"))
    );
    assert!(!a.run(&["list"]).contains("dentist"));
    assert_eq!(
        a.run(&["restore", dentist]),
        format!("restored {dentist}\n")
    );
    assert!(a.run(&["list"]).contains("Call the dentist back"));

    // Projects, labels, history
    assert_eq!(
        a.run(&["projects"]),
        "Inbox  1\nHome  3  #c8553d\nWork  1  #808080\n"
    );
    assert_eq!(a.run(&["labels"]), "@bills  2\n@phone  1\n@writing  1\n");
    let history = a.run(&["history", dentist]);
    assert_eq!(history.lines().count(), 4, "{history}");
}

/// A second database, synced through a folder: each one's change reaches the other
fn syncs(a: &Session, b: &Session, shared: &Path, Tasks { rent, .. }: &Tasks) {
    assert!(
        a.run(&["sync", "--folder", shared.to_str().unwrap()])
            .starts_with("pulled 0, pushed ")
    );
    assert!(
        b.run(&["sync", "--folder", shared.to_str().unwrap()])
            .starts_with("pulled ")
    );
    assert_eq!(titles(&b.run(&["list"])), titles(&a.run(&["list"])));
    b.run(&["complete", rent]);
    let new = b.add(&["Book the holiday", "-p", "Work"]);
    b.run(&["sync", "--folder", shared.to_str().unwrap()]);
    a.run(&["sync", "--folder", shared.to_str().unwrap()]);
    let listing = a.run(&["list"]);
    assert!(!listing.contains("Pay rent"), "{listing}");
    assert!(listing.contains(&new), "{listing}");

    // With a remote configured, a command that writes pushes it before it exits
    let folder = ["--sync-folder", shared.to_str().unwrap()];
    let pushed = a.add(&[&["Water the plants"], folder.as_slice()].concat());
    let pulled = b.run(&["sync", "--folder", shared.to_str().unwrap()]);
    assert!(pulled.starts_with("pulled 1,"), "{pulled}");
    assert!(b.run(&["list"]).contains(&pushed));
    // A remote it can't reach: the change is kept, and the command still succeeds
    let not_a_folder = shared.with_file_name("not-a-folder");
    std::fs::write(&not_a_folder, "a file").unwrap();
    let output = a.output(&[
        "add",
        "Offline",
        "--sync-folder",
        not_a_folder.to_str().unwrap(),
    ]);
    assert!(output.status.success(), "{output:?}");
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(said.starts_with("not synced (1 in a row): "), "{said}");
    assert!(a.run(&["find", "Offline"]).contains("Offline"));
}
