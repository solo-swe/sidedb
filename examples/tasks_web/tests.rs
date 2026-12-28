//! The web app's JSON, its checks and its API on a database in memory (`cargo test --example tasks_web`). The built
//! server, called over HTTP, is in `tests/example_tasks_web.rs`.

use sidedb::{Database, InMemoryRepository, Repository};

use crate::api::{self, Response};
use crate::json::Json;
use crate::model::{self, Date};
use crate::watch::WatchState;

const NOW: i64 = 1_765_000_000_000;

/// A repository in memory, kept while its tasks are used, and its tasks at the example's schema version.
fn store() -> (InMemoryRepository, Database) {
    let repo = InMemoryRepository::new();
    let db = repo.create(model::NAME).unwrap();
    let db = model::at_own_version(&db).unwrap();
    (repo, db)
}

/// Calls the API, and returns the status and the body parsed
fn call(db: &Database, method: &str, url: &str, body: &str) -> (u16, Json) {
    let response = api::handle(db, method, url, body.as_bytes(), NOW);
    let parsed = Json::parse(&response.body)
        .unwrap_or_else(|e| panic!("{method} {url}: {e}: {}", response.body));
    (response.status, parsed)
}

fn ok(db: &Database, method: &str, url: &str, body: &str) -> Json {
    let (status, json) = call(db, method, url, body);
    assert!(
        status == 200 || status == 201,
        "{method} {url} {body}: {status} {json}"
    );
    json
}

/// The error a refused call answers, with its status
fn refused(db: &Database, method: &str, url: &str, body: &str) -> (u16, String) {
    let (status, json) = call(db, method, url, body);
    assert!(status >= 400, "{method} {url} {body}: {status} {json}");
    let message = json.get("error").and_then(Json::as_str).unwrap();
    (status, message.to_owned())
}

fn field<'a>(json: &'a Json, key: &str) -> &'a str {
    json.get(key)
        .and_then(Json::as_str)
        .unwrap_or_else(|| panic!("no {key} in {json}"))
}

/// The body of a change to `task` as the page read it, with these members.
fn change(task: &Json, members: &str) -> String {
    format!(r#"{{"read_at": "{}", {members}}}"#, field(task, "version"))
}

fn titles(json: &Json) -> Vec<String> {
    let Some(Json::Array(tasks)) = json.get("tasks") else {
        panic!("no tasks in {json}")
    };
    tasks.iter().map(|t| field(t, "title").to_owned()).collect()
}

#[test]
fn json_reads_what_it_writes_and_refuses_what_isnt_json() {
    for text in [
        "null",
        "true",
        "false",
        "0",
        "-12",
        "3.5",
        "1e3",
        "-2.5E-3",
        "\"\"",
        "\"a \\\"quoted\\\" word\"",
        "[]",
        "[1,[2,[]],{}]",
        "{\"a\":1,\"b\":[\"x\",null],\"c\":{\"d\":false}}",
    ] {
        let value = Json::parse(text).unwrap();
        assert_eq!(Json::parse(&value.to_string()).unwrap(), value, "{text}");
    }
    assert_eq!(
        Json::parse(" { \"a\" : [ 1 , 2 ] } ").unwrap().to_string(),
        "{\"a\":[1,2]}"
    );
    assert_eq!(
        Json::parse(r#""\n\t\r\b\f\/\\ \u00e9 \ud83d\ude00""#).unwrap(),
        Json::from("\n\t\r\u{8}\u{c}/\\ é 😀")
    );
    // Written so that it's safe inside a page's script, and a control character is escaped
    assert_eq!(
        Json::from("</script>&\u{1}\u{2028}").to_string(),
        r#""\u003c/script\u003e\u0026\u0001\u2028""#
    );
    assert_eq!(Json::Number(f64::NAN).to_string(), "null");
    assert_eq!(Json::from(Some(3_i64)).to_string(), "3");
    assert_eq!(Json::from(None::<String>).to_string(), "null");
    // The last of a repeated key
    assert_eq!(
        Json::parse("{\"a\":1,\"a\":2}").unwrap().get("a"),
        Some(&Json::Number(2.0))
    );
    assert_eq!(Json::Null.get("a"), None);
    for (text, whole) in [
        ("2", Some(2)),
        ("-7", Some(-7)),
        ("2.5", None),
        ("1e300", None),
        ("\"2\"", None),
    ] {
        assert_eq!(Json::parse(text).unwrap().as_i64(), whole, "{text}");
    }
    let deep = format!("{}{}", "[".repeat(33), "]".repeat(33));
    let at_limit = format!("{}{}", "[".repeat(32), "]".repeat(32));
    assert!(Json::parse(&at_limit).is_ok());
    for wrong in [
        "",
        " ",
        "nul",
        "tru",
        "01x",
        "-",
        "1.",
        "1e",
        ".5",
        "+1",
        "1e999",
        "\"open",
        "\"a\u{1}b\"",
        "\"\\x\"",
        "\"\\u12\"",
        "\"\\ud83d\"",
        "\"\\ud83d\\u0041\"",
        "\"\\udc00\"",
        "\"\\",
        "[1,]",
        "[1 2]",
        "{\"a\"}",
        "{\"a\":1,}",
        "{a:1}",
        "{\"a\":1 \"b\":2}",
        "[",
        "{",
        "1 2",
        "@",
        &deep,
    ] {
        assert!(Json::parse(wrong).is_err(), "{wrong:?}");
    }
}

#[test]
fn a_request_another_site_could_send_is_refused() {
    let json = Some("application/json; charset=utf-8");
    for (method, host, content_type, allowed) in [
        ("GET", Some("127.0.0.1:8080"), None, true),
        ("GET", Some("localhost:8080"), None, true),
        ("GET", Some("LOCALHOST:8080"), None, true),
        ("POST", Some("127.0.0.1:8080"), json, true),
        (
            "PATCH",
            Some("127.0.0.1:8080"),
            Some("Application/JSON"),
            true,
        ),
        ("GET", None, None, false),
        ("GET", Some("evil.example:8080"), None, false),
        ("GET", Some("127.0.0.1:9090"), None, false),
        ("GET", Some("127.0.0.1"), None, false),
        ("POST", Some("127.0.0.1:8080"), None, false),
        ("POST", Some("127.0.0.1:8080"), Some("text/plain"), false),
        (
            "DELETE",
            Some("127.0.0.1:8080"),
            Some("application/x-www-form-urlencoded"),
            false,
        ),
        (
            "POST",
            Some("127.0.0.1:8080"),
            Some("application/jsonx"),
            false,
        ),
    ] {
        let checked = api::check_origin(method, host, content_type, 8080);
        assert_eq!(
            checked.is_ok(),
            allowed,
            "{method} {host:?} {content_type:?}"
        );
        if let Err(refusal) = checked {
            assert!(
                refusal.status == 403 || refusal.status == 415,
                "{refusal:?}"
            );
        }
    }
}

#[test]
fn a_body_is_read_up_to_its_limit() {
    for (len, read) in [
        (0, true),
        (10, true),
        (api::MAX_BODY, true),
        (api::MAX_BODY + 1, false),
    ] {
        let body = vec![b'x'; len];
        assert_eq!(
            api::read_body(body.as_slice()).unwrap().is_some(),
            read,
            "{len}"
        );
    }
}

#[test]
fn tasks_are_added_listed_by_view_and_found() {
    let (_repo, store) = store();
    let home = ok(
        &store,
        "POST",
        "/api/projects",
        r##"{"name": "Home", "color": "#c8553d"}"##,
    );
    let home_id = field(&home, "id").to_owned();
    let today = Date::today();
    let add = |store: &Database, body: String| ok(store, "POST", "/api/tasks", &body);
    let rent = add(
        &store,
        format!(
            r#"{{"title": "Pay rent", "project": "{home_id}", "priority": 1, "due": "{}", "labels": ["bills"]}}"#,
            today.plus_days(3)
        ),
    );
    add(
        &store,
        format!(
            r#"{{"title": "Late bill", "due": "{}"}}"#,
            today.plus_days(-1)
        ),
    );
    add(
        &store,
        r#"{"title": "Read", "description": "the design, slowly"}"#.to_owned(),
    );
    let sub = add(
        &store,
        format!(
            r#"{{"title": "Find the lease", "parent": "{}"}}"#,
            field(&rent, "id")
        ),
    );

    assert_eq!(field(&rent, "title"), "Pay rent");
    assert_eq!(rent.get("priority"), Some(&Json::Number(1.0)));
    assert_eq!(rent.get("labels"), Some(&Json::from(vec!["bills"])));
    assert_eq!(field(&rent, "project"), home_id);
    assert_eq!(field(&rent, "short").len(), 8);
    assert_eq!(field(&sub, "parent"), field(&rent, "id"));

    let list = |store: &Database, query: &str| {
        titles(&ok(store, "GET", &format!("/api/tasks{query}"), ""))
    };
    // By due date, none last; then priority; then creation
    assert_eq!(
        list(&store, ""),
        ["Late bill", "Pay rent", "Read", "Find the lease"]
    );
    assert_eq!(list(&store, "?view=all"), list(&store, ""));
    assert_eq!(
        list(&store, "?view=inbox"),
        ["Late bill", "Read", "Find the lease"]
    );
    assert_eq!(list(&store, "?view=today"), ["Late bill"]);
    assert_eq!(list(&store, "?view=upcoming"), ["Pay rent"]);
    assert_eq!(list(&store, &format!("?project={home_id}")), ["Pay rent"]);
    assert_eq!(list(&store, "?label=bills"), ["Pay rent"]);
    assert_eq!(list(&store, "?label="), list(&store, ""));
    assert_eq!(list(&store, "?q=slowly"), ["Read"]);
    assert_eq!(list(&store, "?q=the+design"), ["Read"]);
    assert_eq!(list(&store, "?q=%22the%20design%22"), ["Read"]);
    assert_eq!(list(&store, "?q=read&view=today"), Vec::<String>::new());
    assert_eq!(list(&store, "?q=+"), list(&store, ""));

    // A task in full: its subtasks, and how many are open
    let shown = ok(
        &store,
        "GET",
        &format!("/api/tasks/{}", field(&rent, "id")),
        "",
    );
    assert_eq!(shown.get("open_subtasks"), Some(&Json::Number(1.0)));
    let Some(Json::Array(subtasks)) = shown.get("subtasks") else {
        panic!("{shown}")
    };
    assert_eq!(field(&subtasks[0], "title"), "Find the lease");

    // Projects and labels, with their open tasks
    let projects = ok(&store, "GET", "/api/projects", "");
    assert_eq!(projects.get("inbox"), Some(&Json::Number(3.0)));
    let Some(Json::Array(projects)) = projects.get("projects") else {
        panic!()
    };
    assert_eq!(field(&projects[0], "name"), "Home");
    assert_eq!(field(&projects[0], "color"), "#c8553d");
    assert_eq!(projects[0].get("open"), Some(&Json::Number(1.0)));
    assert_eq!(
        ok(&store, "GET", "/api/labels", "").to_string(),
        r#"{"labels":[{"name":"bills","open":1}]}"#
    );
    let gray = ok(&store, "POST", "/api/projects", r#"{"name": "Work"}"#);
    assert_eq!(field(&gray, "color"), "#808080");
}

#[test]
fn a_task_is_updated_completed_reopened_removed_and_restored() {
    let (_repo, store) = store();
    let work = ok(&store, "POST", "/api/projects", r#"{"name": "Work"}"#);
    let task = ok(
        &store,
        "POST",
        "/api/tasks",
        r#"{"title": "Draft", "due": "2030-01-02", "labels": ["a", "b"], "priority": 3}"#,
    );
    let url = format!("/api/tasks/{}", field(&task, "id"));

    let updated = ok(
        &store,
        "PATCH",
        &url,
        &change(
            &task,
            &format!(
                r#""title": "Final", "description": "more", "project": "{}", "labels": ["b", "c"], "priority": 2"#,
                field(&work, "id")
            ),
        ),
    );
    assert_eq!(field(&updated, "title"), "Final");
    assert_eq!(field(&updated, "description"), "more");
    assert_eq!(field(&updated, "project"), field(&work, "id"));
    assert_eq!(updated.get("labels"), Some(&Json::from(vec!["b", "c"])));
    assert_eq!(updated.get("priority"), Some(&Json::Number(2.0)));
    // What a patch leaves out stays
    assert_eq!(field(&updated, "due"), "2030-01-02");
    // null clears what may be empty
    let cleared = ok(
        &store,
        "PATCH",
        &url,
        &change(&updated, r#""due": null, "project": null, "labels": []"#),
    );
    assert_eq!(cleared.get("due"), Some(&Json::Null));
    assert_eq!(cleared.get("project"), Some(&Json::Null));
    assert_eq!(cleared.get("labels"), Some(&Json::Array(vec![])));
    assert_eq!(field(&cleared, "title"), "Final");

    let done = ok(&store, "POST", &format!("{url}/complete"), "");
    assert_eq!(done.get("done"), Some(&Json::Bool(true)));
    assert_eq!(done.get("completed_at"), Some(&Json::from(NOW)));
    assert_eq!(
        titles(&ok(&store, "GET", "/api/tasks", "")),
        Vec::<String>::new()
    );
    assert_eq!(
        titles(&ok(&store, "GET", "/api/tasks?done=true", "")),
        ["Final"]
    );
    let open = ok(&store, "POST", &format!("{url}/reopen"), "");
    assert_eq!(open.get("done"), Some(&Json::Bool(false)));
    assert_eq!(open.get("completed_at"), Some(&Json::Null));

    let removed = ok(&store, "DELETE", &url, "");
    assert_eq!(removed.get("removed"), Some(&Json::Bool(true)));
    assert_eq!(
        titles(&ok(&store, "GET", "/api/tasks", "")),
        Vec::<String>::new()
    );
    let restored = ok(&store, "POST", &format!("{url}/restore"), "");
    assert_eq!(restored.get("removed"), Some(&Json::Bool(false)));
    assert_eq!(titles(&ok(&store, "GET", "/api/tasks", "")), ["Final"]);
}

#[test]
fn a_change_from_an_older_page_is_kept_unless_someone_else_changed_the_same_field() {
    let (_repo, store) = store();
    let task = ok(&store, "POST", "/api/tasks", r#"{"title": "Draft"}"#);
    let url = format!("/api/tasks/{}", field(&task, "id"));
    let patch = |members: &str| call(&store, "PATCH", &url, &change(&task, members));
    assert_eq!(patch(r#""title": "Theirs""#).0, 200);
    let (status, merged) = patch(r#""priority": 1"#);
    assert_eq!((status, field(&merged, "title")), (200, "Theirs"));
    let (status, refused) = patch(r#""title": "Ours""#);
    assert_eq!(
        (status, field(&refused, "error")),
        (409, "someone else changed the title meanwhile")
    );
    assert_eq!(field(&ok(&store, "GET", &url, ""), "title"), "Theirs");
}

#[test]
fn what_isnt_allowed_is_refused_with_its_status_and_why() {
    let (_repo, store) = store();
    let task = ok(&store, "POST", "/api/tasks", r#"{"title": "One"}"#);
    let id = field(&task, "id").to_owned();
    let url = format!("/api/tasks/{id}");
    let project = ok(&store, "POST", "/api/projects", r#"{"name": "Home"}"#);
    let unknown = "01a27d37-f8bb-7372-9247-b95c19dc4be9";

    for (method, url, body, status, says) in [
        // Paths and methods
        ("GET", "/nowhere", "", 404, "no such path"),
        ("GET", "/api/tasks/x/y/z", "", 404, "no such path"),
        ("PUT", "/api/tasks", "", 405, "PUT isn't allowed"),
        ("POST", "/", "", 405, "isn't allowed"),
        ("GET", &format!("{url}/complete"), "", 405, "isn't allowed"),
        // IDs
        ("GET", "/api/tasks/abc", "", 400, "is no task ID"),
        ("GET", &format!("/api/tasks/{unknown}"), "", 404, "no task"),
        (
            "GET",
            &format!("/api/tasks/{}", field(&project, "id")),
            "",
            404,
            "no task",
        ),
        (
            "POST",
            &format!("/api/tasks/{unknown}/complete"),
            "",
            404,
            "no task",
        ),
        ("GET", "/api/tasks?project=abc", "", 400, "is no project ID"),
        (
            "GET",
            &format!("/api/tasks?project={unknown}"),
            "",
            400,
            "no project",
        ),
        ("GET", "/api/tasks?view=week", "", 400, "no view"),
        ("GET", "/api/tasks?sort=due", "", 400, "unknown parameter"),
        ("GET", "/api/tasks?q=%22open", "", 400, "searching"),
        // Bodies
        ("POST", "/api/tasks", "", 400, "malformed JSON"),
        ("POST", "/api/tasks", "[1]", 400, "must be a JSON object"),
        (
            "POST",
            "/api/tasks",
            "{\"title\": \"x\"",
            400,
            "malformed JSON",
        ),
        (
            "POST",
            "/api/tasks",
            r#"{"titel": "x"}"#,
            400,
            "unknown field \"titel\"",
        ),
        ("POST", "/api/tasks", r#"{}"#, 400, "needs a title"),
        (
            "POST",
            "/api/tasks",
            r#"{"title": "  "}"#,
            400,
            "needs a title",
        ),
        (
            "POST",
            "/api/tasks",
            r#"{"title": 3}"#,
            400,
            "title must be a string",
        ),
        (
            "POST",
            "/api/tasks",
            r#"{"title": "x", "priority": 5}"#,
            400,
            "priority",
        ),
        (
            "POST",
            "/api/tasks",
            r#"{"title": "x", "priority": 1.5}"#,
            400,
            "whole number",
        ),
        (
            "POST",
            "/api/tasks",
            r#"{"title": "x", "priority": "1"}"#,
            400,
            "whole number",
        ),
        (
            "POST",
            "/api/tasks",
            r#"{"title": "x", "due": "2026-02-30"}"#,
            400,
            "no day of the calendar",
        ),
        (
            "POST",
            "/api/tasks",
            r#"{"title": "x", "due": 3}"#,
            400,
            "due must be a string",
        ),
        (
            "POST",
            "/api/tasks",
            r#"{"title": "x", "labels": "a"}"#,
            400,
            "list of strings",
        ),
        (
            "POST",
            "/api/tasks",
            r#"{"title": "x", "labels": [1]}"#,
            400,
            "list of strings",
        ),
        (
            "POST",
            "/api/tasks",
            &format!(r#"{{"title": "x", "project": "{unknown}"}}"#),
            400,
            "no project",
        ),
        (
            "POST",
            "/api/tasks",
            &format!(r#"{{"title": "x", "parent": "{unknown}"}}"#),
            400,
            "no task",
        ),
        ("PATCH", &url, r#"{"done": true}"#, 400, "unknown field"),
        ("PATCH", &url, r#"{"title": "x"}"#, 400, "read_at must be"),
        ("PATCH", &url, r#"{"read_at": "x"}"#, 400, "read_at must be"),
        (
            "PATCH",
            &url,
            &change(&task, r#""title": """#),
            400,
            "needs a title",
        ),
        (
            "PATCH",
            &url,
            &change(&task, r#""due": 1"#),
            400,
            "string or null",
        ),
        (
            "PATCH",
            &url,
            &change(&task, r#""project": "abc""#),
            400,
            "is no project ID",
        ),
        (
            "POST",
            "/api/projects",
            r##"{"color": "#ffffff"}"##,
            400,
            "needs a name",
        ),
        (
            "POST",
            "/api/projects",
            r#"{"name": "home"}"#,
            400,
            "already",
        ),
        (
            "POST",
            "/api/projects",
            r#"{"name": "X", "color": "red"}"#,
            400,
            "is no color",
        ),
        (
            "POST",
            "/api/projects",
            r##"{"name": "X", "color": "#12345"}"##,
            400,
            "is no color",
        ),
        (
            "POST",
            "/api/projects",
            r##"{"name": "X", "color": "#1234567"}"##,
            400,
            "is no color",
        ),
        (
            "POST",
            "/api/projects",
            r##"{"name": "X", "color": "#12345g"}"##,
            400,
            "is no color",
        ),
    ] {
        let (got, message) = refused(&store, method, url, body);
        assert_eq!(got, status, "{method} {url} {body}: {message}");
        assert!(
            message.contains(says),
            "{method} {url} {body}: {message:?} lacks {says:?}"
        );
    }
    // A body that isn't UTF-8
    let response = api::handle(&store, "POST", "/api/tasks", &[0xff, 0xfe], NOW);
    assert_eq!(response.status, 400);
    assert!(response.body.contains("UTF-8"), "{}", response.body);
    // Nothing refused was written
    assert_eq!(titles(&ok(&store, "GET", "/api/tasks", "")), ["One"]);
}

#[test]
fn the_quick_add_bar_writes_a_task_with_the_views_defaults_and_its_own_words_win() {
    let (_repo, store) = store();
    let side = ok(
        &store,
        "POST",
        "/api/projects",
        r#"{"name": "Side project"}"#,
    );
    let work = ok(&store, "POST", "/api/projects", r#"{"name": "Work"}"#);
    let (side_id, work_id) = (field(&side, "id"), field(&work, "id"));
    let today = Date::today();

    let rent = ok(
        &store,
        "POST",
        "/api/quick-add",
        r#"{"text": "Pay rent p1 #side_project @bills tomorrow"}"#,
    );
    assert_eq!(field(&rent, "title"), "Pay rent");
    assert_eq!(rent.get("priority"), Some(&Json::Number(1.0)));
    assert_eq!(field(&rent, "project"), side_id);
    assert_eq!(rent.get("labels"), Some(&Json::from(vec!["bills"])));
    assert_eq!(field(&rent, "due"), today.plus_days(1).to_string());

    // The view's defaults: the project shown, today in Today
    let call = ok(
        &store,
        "POST",
        "/api/quick-add",
        &format!(r#"{{"text": "Call the bank", "project": "{work_id}", "due": "today"}}"#),
    );
    assert_eq!(field(&call, "project"), work_id);
    assert_eq!(field(&call, "due"), today.to_string());
    assert_eq!(call.get("priority"), Some(&Json::Number(4.0)));
    // What the text names wins over them
    let named = ok(
        &store,
        "POST",
        "/api/quick-add",
        &format!(
            r#"{{"text": "Plan #Side-Project 2030-01-31", "project": "{work_id}", "due": "today"}}"#
        ),
    );
    assert_eq!(field(&named, "project"), side_id);
    assert_eq!(field(&named, "due"), "2030-01-31");
    // A subtask, from the edit panel
    let sub = ok(
        &store,
        "POST",
        "/api/quick-add",
        &format!(
            r#"{{"text": "Find the lease", "parent": "{}"}}"#,
            field(&rent, "id")
        ),
    );
    assert_eq!(field(&sub, "parent"), field(&rent, "id"));
    assert_eq!(sub.get("project"), Some(&Json::Null));

    let unknown = "01a27d37-f8bb-7372-9247-b95c19dc4be9";
    for (body, says) in [
        (
            r#"{"text": "x #nowhere"}"#.to_owned(),
            "no project named \"nowhere\"",
        ),
        (r#"{"text": "p1 #work @a"}"#.to_owned(), "needs a title"),
        (r#"{}"#.to_owned(), "needs a title"),
        (
            r#"{"text": "x 2026-02-30"}"#.to_owned(),
            "no day of the calendar",
        ),
        (r#"{"text": 1}"#.to_owned(), "text must be a string"),
        (
            r#"{"text": "x", "title": "y"}"#.to_owned(),
            "unknown field \"title\"",
        ),
        (r#"{"text": "x", "due": "soon"}"#.to_owned(), "is no date"),
        (
            format!(r#"{{"text": "x", "project": "{unknown}"}}"#),
            "no project",
        ),
        (
            format!(r#"{{"text": "x", "parent": "{unknown}"}}"#),
            "no task",
        ),
    ] {
        let (status, message) = refused(&store, "POST", "/api/quick-add", &body);
        assert_eq!(status, 400, "{body}: {message}");
        assert!(message.contains(says), "{body}: {message:?} lacks {says:?}");
    }
    let (status, _) = refused(&store, "GET", "/api/quick-add", "");
    assert_eq!(status, 405);
    assert_eq!(
        titles(&ok(&store, "GET", "/api/tasks", "")).len(),
        4,
        "nothing refused was written"
    );
}

#[test]
fn the_page_loads_nothing_from_elsewhere_and_shows_task_text_as_text() {
    let (_repo, store) = store();
    let page = api::handle(&store, "GET", "/", b"", NOW).body;
    assert!(page.contains("<title>Sidelist</title>"));
    // No address of another site: scripts, styles, fonts and images are all in the page
    for elsewhere in [
        "src=\"http",
        "href=\"http",
        "url(http",
        "@import",
        "fetch(\"http",
    ] {
        assert!(!page.contains(elsewhere), "{elsewhere}");
    }
    // Task text goes in with textContent; innerHTML takes only the page's own icons
    assert_eq!(page.matches("innerHTML").count(), 1);
    assert!(page.contains("t.innerHTML = ICONS[name];"));
    for policy in [
        "default-src 'none'",
        "connect-src 'self'",
        "frame-ancestors 'none'",
    ] {
        assert!(api::CONTENT_SECURITY_POLICY.contains(policy), "{policy}");
    }
}

#[test]
fn the_live_view_counts_changes_keeps_the_last_status_and_numbers_its_notices() {
    use sidedb::{ChangesQuery, Update};
    use sidedb::{Refusal, RefusedItem, SyncStatus};

    let (_repo, store) = store();
    let id = model::add(
        &store,
        model::NewTask {
            title: "Seen".into(),
            ..model::NewTask::default()
        },
    )
    .unwrap();
    // The feed from the start: a reset, then the item
    let updates: Vec<Update> = store
        .changes(&ChangesQuery::new())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(matches!(
        updates.as_slice(),
        [Update::Reset { .. }, Update::Item { .. }]
    ));
    let cursor = updates[1].cursor();
    let live = |state: &WatchState| Json::parse(&api::live(state).body).unwrap();
    let mut state = WatchState::default();
    let empty = live(&state);
    assert_eq!(empty.get("changes").and_then(Json::as_i64), Some(0));
    assert_eq!(empty.get("syncing"), Some(&Json::Bool(false)));
    for key in ["sync", "notice", "stopped"] {
        assert_eq!(empty.get(key), Some(&Json::Null), "{key}");
    }
    // A reset, a changed item and one set aside: three changes for the page to reload at
    for update in &updates {
        state.record(update);
    }
    state.record(&Update::Removed { cursor, id });
    let mut status = store.status().unwrap();
    let mut sync = SyncStatus::default();
    sync.last_success = Some(NOW);
    sync.failures = 2;
    sync.next_due = Some(NOW + 60_000);
    sync.pending_writes = true;
    status.status = sync;
    state.record_status(&status);
    for reason in [Refusal::Corrupt, Refusal::WrongItem] {
        state.record(&Update::Refused {
            cursor,
            refused: RefusedItem { item: id, reason },
        });
    }
    let mut recovered = state.clone();
    recovered.record(&Update::SyncRecovered { cursor, time: NOW });
    assert_eq!(recovered.notice, Some((3, "synced again".to_owned())));
    state.stopped = Some("the file is gone".into());
    let json = live(&state);
    assert_eq!(json.get("changes").and_then(Json::as_i64), Some(3));
    // A repository in memory has its replicas to sync with
    assert_eq!(json.get("syncing"), Some(&Json::Bool(true)));
    let shown = json.get("sync").unwrap();
    assert_eq!(shown.get("last_success").and_then(Json::as_i64), Some(NOW));
    assert_eq!(shown.get("failures").and_then(Json::as_i64), Some(2));
    assert_eq!(shown.get("failure"), Some(&Json::Null));
    assert_eq!(
        shown.get("next_due").and_then(Json::as_i64),
        Some(NOW + 60_000)
    );
    assert_eq!(shown.get("pending_writes"), Some(&Json::Bool(true)));
    let notice = json.get("notice").unwrap();
    assert_eq!(notice.get("n").and_then(Json::as_i64), Some(2));
    assert!(field(notice, "text").ends_with("its document holds another item"));
    assert_eq!(field(&json, "stopped"), "the file is gone");
}

#[test]
fn the_page_is_html_and_errors_are_json() {
    let (_repo, store) = store();
    let page = api::handle(&store, "GET", "/", b"", NOW);
    assert_eq!(
        (page.status, page.content_type),
        (200, "text/html; charset=utf-8")
    );
    assert!(page.body.starts_with("<!DOCTYPE html>"));
    assert_eq!(
        Response::error(404, "x"),
        Response {
            status: 404,
            content_type: "application/json",
            body: r#"{"error":"x"}"#.to_owned()
        }
    );
    // A query string that doesn't decode to UTF-8 is left out; a lone % stays as it is
    assert_eq!(
        titles(&ok(&store, "GET", "/api/tasks?q=%ff", "")),
        Vec::<String>::new()
    );
    let (status, message) = refused(&store, "GET", "/api/tasks?view=%zz", "");
    assert_eq!(status, 400);
    assert!(message.contains("\"%zz\""), "{message}");
    let (_, message) = refused(&store, "GET", "/api/tasks?view=a%", "");
    assert!(message.contains("\"a%\""), "{message}");
}
