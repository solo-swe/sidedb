use std::path::Path;

use super::*;

#[test]
fn a_repositorys_options_default_to_this_folder_and_its_git_user() {
    let options = RepositoryOptions::default();
    assert_eq!(options.repo, Path::new("."));
    assert_eq!(options.author, None);

    let options = RepositoryOptions::new("/a/clone").author(Author::new("Ada"));
    assert_eq!(options.repo, Path::new("/a/clone"));
    assert_eq!(options.author, Some(Author::new("Ada")));
}

#[test]
fn a_sync_runs_now_unless_only_when_due_with_sidedbs_message_unless_another() {
    let options = SyncOptions::new();
    assert!(!options.if_due);
    assert_eq!(options.message, None);

    let options = SyncOptions::new().if_due().message("nightly");
    assert!(options.if_due);
    assert_eq!(options.message.as_deref(), Some("nightly"));
}
