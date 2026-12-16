//! The task manager as a web app: `cargo run --example tasks_web -- [--db tasks.sqlite] [--port 8080]`, then open
//! the address it prints. It shares its model, and so its database, with the `tasks` CLI.
//!
//! It serves `127.0.0.1` only, and answers one request at a time from one store. Its JSON API is in `api.rs`.

mod api;
mod json;
#[path = "../tasks/model.rs"]
mod model;
mod quick;

use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use clap::Parser;
use tiny_http::{Header, Request, Server};

#[derive(Debug, Parser)]
#[command(name = "tasks_web", about = "The task manager on sidedb, as a web app")]
struct Cli {
    /// The database file, shared with the tasks CLI
    #[arg(long, value_name = "FILE", default_value = "tasks.sqlite")]
    db: PathBuf,
    /// The port on 127.0.0.1; 0 picks a free one
    #[arg(long, default_value_t = 8080)]
    port: u16,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let mut store = model::open(&cli.db)?;
    let server = Server::http(("127.0.0.1", cli.port))
        .map_err(|e| anyhow::anyhow!("{e}"))
        .with_context(|| format!("listening on 127.0.0.1:{}", cli.port))?;
    let port = server
        .server_addr()
        .to_ip()
        .context("a TCP address")?
        .port();
    println!("serving {} on http://127.0.0.1:{port}", cli.db.display());
    std::io::stdout().flush()?;
    for request in server.incoming_requests() {
        if let Err(e) = answer(&mut store, port, request) {
            eprintln!("answering a request: {e}");
        }
    }
    Ok(())
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn header<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

fn answer(store: &mut sidedb::Store, port: u16, mut request: Request) -> std::io::Result<()> {
    let method = request.method().to_string();
    let checked = api::check_origin(
        &method,
        header(&request, "Host"),
        header(&request, "Content-Type"),
        port,
    );
    let response = match checked {
        Err(refusal) => refusal,
        Ok(()) => match api::read_body(request.as_reader())? {
            None => api::Response::error(413, &format!("the body is over {} bytes", api::MAX_BODY)),
            Some(body) => api::handle(store, &method, request.url(), &body, now_millis()),
        },
    };
    let headers = [
        ("Content-Type", response.content_type),
        ("X-Content-Type-Options", "nosniff"),
        ("Cache-Control", "no-store"),
        // The page loads nothing from elsewhere, talks only to this server, and isn't framed
        ("Content-Security-Policy", api::CONTENT_SECURITY_POLICY),
        ("Referrer-Policy", "no-referrer"),
    ];
    // Every body whole, with its length: none is large enough to stream
    let mut reply = tiny_http::Response::from_string(response.body)
        .with_status_code(response.status)
        .with_chunked_threshold(usize::MAX);
    for (name, value) in headers {
        if let Ok(header) = Header::from_bytes(name, value) {
            reply = reply.with_header(header);
        }
    }
    request.respond(reply)
}

#[cfg(test)]
mod tests;
