//! The history page brings back a deleted file and saves an old version beside the current one.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use satchel_desktop::{Desktop, Language, MemoryStore, start_setup_page_with_picker};
use tempfile::tempdir;

fn http(host: &str, method: &str, path: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(host).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(90)))
        .expect("timeout");
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).expect("write");
    let mut text = String::new();
    stream.read_to_string(&mut text).expect("read");
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    text.split("\r\n\r\n").nth(1).unwrap_or("").to_string()
}

fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' || byte == b'.' {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn form(pairs: &[(&str, &str)]) -> String {
    let mut parts = Vec::new();
    for (name, value) in pairs {
        parts.push(format!("{name}={}", encode(value)));
    }
    parts.join("&")
}

/// The snapshot ids of the restore forms on a page, in order.
fn snapshots(body: &str) -> Vec<String> {
    let mut found = Vec::new();
    for part in body.split("name=\"snapshot\" value=\"").skip(1) {
        found.push(part.split('"').next().expect("value").to_string());
    }
    found
}

#[test]
fn the_history_page_brings_back_a_deleted_file_and_an_old_version() {
    let root = tempdir().expect("temp");
    let docs = root.path().join("Documentos");
    fs::create_dir_all(docs.join("notes")).expect("docs");
    let store = Arc::new(MemoryStore::default());
    let desktop = Arc::new(Mutex::new(
        Desktop::open(root.path().join("config"))
            .expect("open")
            .with_language(Language::En),
    ));
    let page =
        start_setup_page_with_picker(Arc::clone(&desktop), Arc::clone(&store), None).expect("page");
    let rest = page.url().strip_prefix("http://").expect("http");
    let (host, path) = rest.split_once('/').expect("path");
    let base = format!("/{path}");
    let created = http(
        host,
        "POST",
        &format!("{base}create"),
        &form(&[
            ("kind", "folder"),
            ("folder", docs.to_str().expect("path")),
            (
                "repository",
                root.path().join("copies").to_str().expect("path"),
            ),
        ]),
    );
    assert!(created.contains("Repository created"));
    let sync = || {
        desktop
            .lock()
            .expect("lock")
            .publish(&*store)
            .expect("sync");
    };
    // An empty folder reads as a new device and is filled back, so another file stays.
    fs::write(docs.join("keep.txt"), b"stays").expect("keep");
    fs::write(docs.join("notes/plan.txt"), b"first").expect("v1");
    sync();
    fs::write(docs.join("notes/plan.txt"), b"second, longer").expect("v2");
    sync();
    fs::remove_file(docs.join("notes/plan.txt")).expect("delete");
    sync();

    let dashboard = http(host, "GET", &base, "");
    assert!(
        dashboard.contains(&format!("href=\"{base}history?lane=\"")),
        "every kept folder links its history: {dashboard}"
    );
    let history = http(host, "GET", &format!("{base}history?lane="), "");
    assert!(history.contains("<h2>Deleted files</h2>"), "{history}");
    assert!(history.contains("<h3>notes/plan.txt</h3>"), "{history}");
    assert!(history.contains("14 bytes"), "the last version: {history}");
    let removed = snapshots(&history);
    assert_eq!(removed.len(), 1, "{history}");

    let restored = http(
        host,
        "POST",
        &format!("{base}history/restore"),
        &form(&[
            ("lane", ""),
            ("snapshot", &removed[0]),
            ("path", "notes/plan.txt"),
        ]),
    );
    assert!(
        restored.contains("Saved as “notes/plan.txt” and sent to the other devices."),
        "{restored}"
    );
    // The restore syncs at once, so the answer no longer offers it as deleted.
    assert!(
        restored.contains("No file was deleted from this folder."),
        "a second click must not be offered: {restored}"
    );
    assert_eq!(
        fs::read(docs.join("notes/plan.txt")).expect("back"),
        b"second, longer"
    );
    let after = http(host, "GET", &format!("{base}history?lane="), "");
    assert!(
        after.contains("No file was deleted from this folder."),
        "{after}"
    );
    assert!(
        after.contains(&format!(
            "href=\"{base}history/file?lane=&amp;path=notes%2Fplan.txt\""
        )),
        "{after}"
    );

    let versions = http(
        host,
        "GET",
        &format!("{base}history/file?lane=&path=notes%2Fplan.txt"),
        "",
    );
    assert!(versions.contains("newest"), "{versions}");
    let older = snapshots(&versions);
    assert_eq!(older.len(), 1, "the newest has no button: {versions}");
    let beside = http(
        host,
        "POST",
        &format!("{base}history/restore"),
        &form(&[
            ("lane", ""),
            ("snapshot", &older[0]),
            ("path", "notes/plan.txt"),
        ]),
    );
    assert!(beside.contains("Saved as “notes/plan ("), "{beside}");
    assert_eq!(
        fs::read(docs.join("notes/plan.txt")).expect("current"),
        b"second, longer",
        "the current file is untouched"
    );
    let copies: Vec<_> = fs::read_dir(docs.join("notes"))
        .expect("list")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.starts_with("plan ("))
        .collect();
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert_eq!(
        fs::read(docs.join("notes").join(&copies[0])).expect("copy"),
        b"first"
    );

    let unknown = http(host, "GET", &format!("{base}history?lane=nope"), "");
    assert!(unknown.contains("role=\"alert\""), "{unknown}");

    // A name that ends in a space comes back with that exact name.
    fs::write(docs.join("edge .txt"), b"edge").expect("edge");
    sync();
    fs::remove_file(docs.join("edge .txt")).expect("delete edge");
    sync();
    let edge_history = http(host, "GET", &format!("{base}history?lane="), "");
    let edge = snapshots(&edge_history);
    assert_eq!(edge.len(), 1, "{edge_history}");
    let edge_back = http(
        host,
        "POST",
        &format!("{base}history/restore"),
        &form(&[("lane", ""), ("snapshot", &edge[0]), ("path", "edge .txt")]),
    );
    assert!(edge_back.contains("Saved as “edge .txt”"), "{edge_back}");
    assert_eq!(
        fs::read(docs.join("edge .txt")).expect("edge back"),
        b"edge"
    );

    // When the sync after a restore fails, the file in the folder is not offered again.
    fs::write(docs.join("again.txt"), b"again").expect("again");
    sync();
    fs::remove_file(docs.join("again.txt")).expect("delete again");
    sync();
    let gone = http(host, "GET", &format!("{base}history?lane="), "");
    assert!(gone.contains("<h3>again.txt</h3>"), "{gone}");
    fs::write(docs.join("again.txt"), b"typed back by hand").expect("back by hand");
    let waiting = http(host, "GET", &format!("{base}history?lane="), "");
    assert!(!waiting.contains("<h3>again.txt</h3>"), "{waiting}");

    // A folder on a disk that is not there is not created by opening its history.
    let moved = root.path().join("Documentos-fora");
    fs::rename(&docs, &moved).expect("disconnect");
    let away = http(host, "GET", &format!("{base}history?lane="), "");
    assert!(away.contains("role=\"alert\""), "{away}");
    assert!(!docs.exists(), "the missing folder stays missing");
}
