//! The web task manager example (`examples/tasks_web`), end to end: its built server on a free port, called over
//! HTTP, every endpoint and its refusals; and the CLI writing the same database while the server runs.

#[path = "common/example.rs"]
mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use common::{example, scratch};

/// The server, stopped when dropped
struct Server {
    child: Child,
    port: u16,
}

impl Server {
    fn start(db: &Path) -> Self {
        let mut child = Command::new(example("tasks_web"))
            .arg("--db")
            .arg(db)
            .args(["--port", "0"])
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
    let dir = scratch("example-tasks-web");
    let db = dir.join("tasks.sqlite");
    let server = Server::start(&db);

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
    let (status, updated) = server.json("PATCH", &url, r#"{"title": "Pay the rent"}"#);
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

    // The CLI writes the same file while the server runs, and the server sees it
    let cli = Command::new(example("tasks"))
        .arg("--db")
        .arg(&db)
        .args(["add", "Added from the CLI"])
        .output()
        .unwrap();
    assert!(cli.status.success(), "{cli:?}");
    assert!(server.get("/api/tasks").1.contains("Added from the CLI"));

    refuses(&server);
    drop(server);
    std::fs::remove_dir_all(dir).unwrap();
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
