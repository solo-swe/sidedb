//! The web task manager example (`examples/tasks_web`), end to end: its built server on a free port, called over
//! HTTP, every endpoint and its refusals; and the CLI writing the same repository's tasks while the server runs.

#[path = "common/example.rs"]
mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use common::{Scratch, TODAY, example, git, repository};

/// The server, stopped when dropped
struct Server {
    child: Child,
    port: u16,
}

impl Server {
    /// The server on the tasks of `repo`, which sidedb syncs through the repository's remote
    fn start(repo: &Path) -> Self {
        let mut child = Command::new(example("tasks_web"))
            .arg("-C")
            .arg(repo)
            .args(["--port", "0"])
            .env(TODAY.0, TODAY.1)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // It prints its address once it listens
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let port = line
            .trim()
            .rsplit(':')
            .next()
            .and_then(|p| p.parse().ok())
            .unwrap_or_else(|| panic!("no address in {line:?}"));
        Self { child, port }
    }

    /// Sends a request; its status and body. `headers` come after `Host`, which names the server.
    fn send(&self, method: &str, path: &str, headers: &[&str], body: &[u8]) -> (u16, String) {
        let (head, body) = self.exchange(method, path, headers, body);
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, body)
    }

    /// Sends a request; the response's head (status line and headers) and body.
    fn exchange(
        &self,
        method: &str,
        path: &str,
        headers: &[&str],
        body: &[u8],
    ) -> (String, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n",
            body.len()
        );
        for header in headers {
            request.push_str(header);
            request.push_str("\r\n");
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes()).unwrap();
        // The server may answer and close before reading a body it refuses
        let _ = stream.write_all(body);
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        let response = String::from_utf8(response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        (head.to_owned(), body.to_owned())
    }

    fn host(&self) -> String {
        format!("Host: 127.0.0.1:{}", self.port)
    }

    fn get(&self, path: &str) -> (u16, String) {
        self.send("GET", path, &[&self.host()], b"")
    }

    /// `GET /api/live` until its body passes `done`: the server's watch runs on its own thread. Asked every 20 ms; the
    /// limit only keeps a broken build from hanging
    fn live_until(&self, done: impl Fn(&str) -> bool) -> String {
        for _ in 0..30_000 {
            let (status, body) = self.get("/api/live");
            assert_eq!(status, 200, "{body}");
            if done(&body) {
                return body;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("the live view never got there: {}", self.get("/api/live").1);
    }

    fn json(&self, method: &str, path: &str, body: &str) -> (u16, String) {
        self.send(
            method,
            path,
            &[&self.host(), "Content-Type: application/json"],
            body.as_bytes(),
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        // Waited for, so the database file is closed before the folder is removed
        let _ = self.child.wait();
    }
}

/// The value of `"key":"…"` in a JSON body, the first one
fn string_field(body: &str, key: &str) -> String {
    let start = body
        .find(&format!("\"{key}\":\""))
        .unwrap_or_else(|| panic!("no {key} in {body}"))
        + key.len()
        + 4;
    body[start..start + body[start..].find('"').unwrap()].to_owned()
}

#[test]
fn every_endpoint_answers_over_http_and_refuses_what_it_should() {
    let scratch = Scratch::new("example-tasks-web");
    let dir = &scratch.0;
    let remote = dir.join("remote.git");
    std::fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "--bare", "--quiet"]);
    let repo = repository(dir, "repo", Some(&remote));
    let server = Server::start(&repo);

    // The page, which may load nothing from elsewhere nor be framed
    let (head, page) = server.exchange("GET", "/", &[&server.host()], b"");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(page.starts_with("<!DOCTYPE html>"), "{page}");
    let head = head.to_ascii_lowercase();
    for header in [
        "content-security-policy: default-src 'none';",
        "frame-ancestors 'none'",
        "x-content-type-options: nosniff",
        "referrer-policy: no-referrer",
    ] {
        assert!(head.contains(header), "{header} not in {head}");
    }

    let (status, project) = server.json("POST", "/api/projects", r#"{"name": "Home"}"#);
    assert_eq!(status, 201, "{project}");
    let home = string_field(&project, "id");
    let (status, task) = server.json(
        "POST",
        "/api/tasks",
        &format!(
            r#"{{"title": "Pay rent", "project": "{home}", "due": "+2", "labels": ["bills"]}}"#
        ),
    );
    assert_eq!(status, 201, "{task}");
    let id = string_field(&task, "id");
    let url = format!("/api/tasks/{id}");

    let (status, list) = server.get("/api/tasks?view=upcoming");
    assert_eq!(status, 200);
    assert!(list.contains("Pay rent"), "{list}");
    assert_eq!(server.get(&url).0, 200);
    let read_at = string_field(&task, "version");
    let change = format!(r#"{{"read_at": "{read_at}", "title": "Pay the rent"}}"#);
    let (status, updated) = server.json("PATCH", &url, &change);
    assert_eq!(
        (status, string_field(&updated, "title").as_str()),
        (200, "Pay the rent")
    );
    assert!(
        server
            .json("POST", &format!("{url}/complete"), "")
            .1
            .contains("\"done\":true")
    );
    assert!(
        server
            .json("POST", &format!("{url}/reopen"), "")
            .1
            .contains("\"done\":false")
    );
    assert!(
        server
            .json("DELETE", &url, "")
            .1
            .contains("\"removed\":true")
    );
    assert!(
        server
            .json("POST", &format!("{url}/restore"), "")
            .1
            .contains("\"removed\":false")
    );
    assert_eq!(
        server.get("/api/labels"),
        (200, r#"{"labels":[{"name":"bills","open":1}]}"#.to_owned())
    );
    assert!(server.get("/api/projects").1.contains("\"open\":1"));

    // The quick-add bar's text, read by the server
    let (status, quick) = server.json(
        "POST",
        "/api/quick-add",
        r#"{"text": "Water the plants p2 #home @garden today"}"#,
    );
    assert_eq!(status, 201, "{quick}");
    assert_eq!(string_field(&quick, "title"), "Water the plants");
    assert_eq!(string_field(&quick, "project"), home);
    assert!(quick.contains("\"priority\":2,"), "{quick}");
    assert!(
        server
            .get("/api/tasks?view=today")
            .1
            .contains("Water the plants")
    );

    // The CLI writes the same tasks while the server runs, and the server sees it
    let cli = Command::new(example("tasks"))
        .arg("-C")
        .arg(&repo)
        .args(["add", "Added from the CLI"])
        .output()
        .unwrap();
    assert!(cli.status.success(), "{cli:?}");
    assert!(server.get("/api/tasks").1.contains("Added from the CLI"));

    watches(&server, &repo);
    refuses(&server);
}

/// The watch on its own thread: the tasks synced through the remote, and it counts the changes it sees, the CLI's
/// included
fn watches(server: &Server, repo: &Path) {
    let synced = server.live_until(|body| {
        body.contains("\"last_success\":") && !body.contains("\"last_success\":null")
    });
    assert!(synced.contains("\"syncing\":true"), "{synced}");
    assert!(synced.contains("\"stopped\":null"), "{synced}");
    let changes = |body: &str| -> i64 {
        let start = body.find("\"changes\":").unwrap() + 10;
        let end = start + body[start..].find(',').unwrap();
        body[start..end].parse().unwrap()
    };
    let seen = changes(&synced);
    let cli = Command::new(example("tasks"))
        .arg("-C")
        .arg(repo)
        .args(["add", "Seen by the watch"])
        .output()
        .unwrap();
    assert!(cli.status.success(), "{cli:?}");
    server.live_until(|body| changes(body) > seen);
}

/// Refusals over HTTP, each with its status; nothing refused is written
fn refuses(server: &Server) {
    let host = server.host();
    let too_large = vec![b' '; 64 * 1024 + 1];
    for (method, path, headers, body, status) in [
        ("GET", "/nowhere", vec![host.as_str()], &b""[..], 404),
        (
            "PUT",
            "/api/tasks",
            vec![host.as_str(), "Content-Type: application/json"],
            b"",
            405,
        ),
        ("GET", "/api/tasks/abc", vec![host.as_str()], b"", 400),
        (
            "POST",
            "/api/tasks",
            vec![host.as_str(), "Content-Type: application/json"],
            b"{",
            400,
        ),
        (
            "POST",
            "/api/tasks",
            vec![host.as_str(), "Content-Type: application/json"],
            &too_large,
            413,
        ),
        // Another website's page: its own host name, or a form it could post without asking
        ("GET", "/api/tasks", vec!["Host: evil.example"], b"", 403),
        (
            "POST",
            "/api/tasks",
            vec![host.as_str(), "Content-Type: text/plain"],
            br#"{"title": "x"}"#,
            415,
        ),
    ] {
        let (got, body) = server.send(method, path, &headers, body);
        assert_eq!(got, status, "{method} {path} {headers:?}: {body}");
        assert!(body.starts_with("{\"error\":"), "{body}");
    }
    assert!(!server.get("/api/tasks").1.contains("\"title\":\"x\""));
}
