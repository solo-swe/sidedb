#[path = "common/git.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{NAME, Scratch, create, holds, open, sync};
use sidedb::{
    Change, ChangesQuery, Database, GitRepository, Repository, RepositoryOptions, Settings,
    SyncControl, SyncMode,
};

const GUARD: Duration = Duration::from_secs(60);

struct HoldingRemote {
    path: PathBuf,
}

impl HoldingRemote {
    fn new(scratch: &Scratch) -> Self {
        let path = scratch.bare("remote.git");
        let hook = path.join("hooks").join("pre-receive");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(
            &hook,
            "#!/bin/sh\n: > push-arrived\nn=0\nwhile [ ! -e let-go ] && [ $n -lt 1200 ]; do\n  sleep 0.05\n  n=$((n + 1))\ndone\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self { path }
    }

    fn wait_for_a_push(&self) {
        let start = Instant::now();
        while !self.path.join("push-arrived").exists() {
            assert!(start.elapsed() < GUARD, "no push arrived");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn let_go(&self) {
        std::fs::write(self.path.join("let-go"), "").unwrap();
    }
}

fn open_with(clone: &Path, control: SyncControl) -> Database {
    GitRepository::open(&RepositoryOptions::new(clone))
        .unwrap()
        .database_with(NAME)
        .sync(control)
        .build()
        .unwrap()
}

#[test]
#[ignore = "holds a push for 20 s: by hand"]
fn a_push_held_longer_than_a_silence_stays_under_way() {
    let scratch = Scratch::new("long-push");
    let remote = HoldingRemote::new(&scratch);
    let clone = scratch.clone_of("a", &remote.path);
    let before = create(&open(&clone), &Change::new().set("title", "Before"));
    open_with(&clone, SyncControl::Manual)
        .update(&Settings::new().sync(SyncMode::Scheduled))
        .unwrap();
    let syncing = {
        let clone = clone.clone();
        std::thread::spawn(move || drop(open_with(&clone, SyncControl::Managed)))
    };
    remote.wait_for_a_push();
    std::thread::sleep(Duration::from_secs(20));

    let managed = open_with(&clone, SyncControl::Managed);
    assert!(holds(&managed, before));
    drop(managed);
    let status = open_with(&clone, SyncControl::Manual).status().unwrap();
    assert_eq!(status.status.last_success, None, "the push is still held");
    remote.let_go();
    syncing.join().unwrap();
}

#[test]
fn a_manual_handle_reads_and_writes_while_another_handles_push_waits_for_the_remote() {
    let scratch = Scratch::new("local-work");
    let remote = HoldingRemote::new(&scratch);
    let clone = scratch.clone_of("a", &remote.path);
    let before = create(&open(&clone), &Change::new().set("title", "Before"));
    let local = open_with(&clone, SyncControl::Manual);
    local
        .update(&Settings::new().sync(SyncMode::Scheduled))
        .unwrap();

    let syncing = {
        let clone = clone.clone();
        std::thread::spawn(move || {
            let db = open_with(&clone, SyncControl::Managed);
            let feed = ChangesQuery::new().follow().timeout(Duration::ZERO);
            for update in db.changes(&feed).unwrap() {
                update.unwrap();
            }
        })
    };
    remote.wait_for_a_push();

    let managed = open_with(&clone, SyncControl::Managed);
    assert!(
        holds(&managed, before),
        "it leaves the pending write to the sync under way"
    );
    drop(managed);

    let meanwhile = create(&local, &Change::new().set("title", "Meanwhile"));
    assert!(holds(&local, before) && holds(&local, meanwhile));
    drop(local);
    let status = open_with(&clone, SyncControl::Manual).status().unwrap();
    assert_eq!(
        status.status.last_success, None,
        "the push was held all along"
    );

    remote.let_go();
    syncing.join().unwrap();
    let elsewhere = open(&scratch.clone_of("b", &remote.path));
    sync(&elsewhere);
    assert!(holds(&elsewhere, before));
}
