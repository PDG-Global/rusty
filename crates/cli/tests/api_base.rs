// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Where requests and keys go. Each test runs the real binary with its own
//! HOME and a mock server on 127.0.0.1, with every key and endpoint variable
//! from the outside environment removed.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc;
use std::time::Duration;

/// A fake provider: records the path, Authorization header and all header
/// lines of every request, and answers each with a 401 so the run ends.
struct Mock {
    base: String,
    requests: mpsc::Receiver<(String, String)>,
    headers: mpsc::Receiver<String>,
}

fn mock() -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let (tx, requests) = mpsc::channel();
    let (htx, headers) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (tx, htx) = (tx.clone(), htx.clone());
            std::thread::spawn(move || handle(stream, tx, htx));
        }
    });
    Mock { base, requests, headers }
}

fn handle(stream: TcpStream, tx: mpsc::Sender<(String, String)>, htx: mpsc::Sender<String>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
    let (mut auth, mut len, mut all) = (String::new(), 0usize, String::new());
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
            break;
        }
        let lower = h.to_ascii_lowercase();
        all.push_str(&lower);
        if let Some(v) = lower.strip_prefix("authorization:") {
            auth = h[h.len() - v.len()..].trim().to_string();
        } else if let Some(v) = lower.strip_prefix("content-length:") {
            len = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; len];
    let _ = reader.read_exact(&mut body);
    let _ = htx.send(all);
    let _ = tx.send((path, auth));
    let reply = "{\"error\":{\"message\":\"mock\"}}";
    let _ = (&stream).write_all(
        format!(
            "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
            reply.len()
        )
        .as_bytes(),
    );
}

fn home(name: &str, settings: Option<&str>) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rusty-api-base-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".rusty")).unwrap();
    std::fs::create_dir_all(dir.join("work")).unwrap();
    if let Some(s) = settings {
        std::fs::write(dir.join(".rusty/settings.json"), s).unwrap();
    }
    dir
}

fn run(home: &Path, env: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rusty"));
    cmd.env_clear()
        .env("HOME", home)
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .current_dir(home.join("work"))
        .args(args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A saved entry on another host, with its own key.
const SAVED: &str = r#"{
  "models": [{"group": "Saved", "name": "saved", "provider": "open_a_i",
              "api_base": "https://saved-provider.invalid/v1", "model": "saved-model"}],
  "active_model": "saved",
  "api_keys": {"saved": "saved-key-must-stay"}
}"#;

#[test]
fn fresh_config_sends_the_request_and_key_to_api_base() {
    let m = mock();
    let home = home("fresh", None);
    let out = run(
        &home,
        &[("RUSTY_API_KEY", "dummy-key")],
        &["--api-base", &m.base, "-m", "test-model", "--no-fast-model", "-p", "hi"],
    );
    let (path, auth) = m.requests.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("no request: {}", stderr(&out)));
    assert_eq!(path, "/v1/chat/completions");
    assert_eq!(auth, "Bearer dummy-key");
    // Nothing was created that would point a later run somewhere else.
    let saved = std::fs::read_to_string(home.join(".rusty/settings.json")).unwrap_or_default();
    assert!(!saved.contains("xiaomimimo"), "{saved}");
}

#[test]
fn api_base_wins_over_the_active_entry() {
    let m = mock();
    let home = home("wins", Some(SAVED));
    let out = run(
        &home,
        &[("RUSTY_API_KEY", "dummy-key")],
        &["--api-base", &m.base, "--no-fast-model", "-p", "hi"],
    );
    let (_, auth) = m.requests.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("no request: {}", stderr(&out)));
    // The key given with --api-base, never the entry's saved one.
    assert_eq!(auth, "Bearer dummy-key");
}

#[test]
fn a_saved_key_is_not_sent_to_another_host() {
    let home = home("saved", Some(SAVED));
    // A remote host with no key saved for it: Rusty stops before sending.
    let out = run(
        &home,
        &[],
        &["--api-base", "http://other-provider.invalid/v1", "--no-fast-model", "-p", "hi"],
    );
    assert!(!out.status.success());
    assert!(stderr(&out).contains("No key for"), "{}", stderr(&out));
    // A server on this machine takes the request with no key at all, never
    // the key saved for the other host.
    let m = mock();
    let out = run(&home, &[], &["--api-base", &m.base, "--no-fast-model", "-p", "hi"]);
    let (_, auth) = m.requests.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("no request: {}", stderr(&out)));
    assert_eq!(auth, "");
}

#[test]
fn a_local_entry_without_a_key_runs_without_one() {
    // What the wizard saves for a local server such as Ollama: an entry with
    // no key. It runs (no setup loop) and sends no auth header.
    let m = mock();
    let settings = format!(
        r#"{{
  "models": [{{"group": "Local", "name": "ollama", "provider": "open_a_i",
              "api_base": "{}", "model": "local-model"}}],
  "active_model": "ollama"
}}"#,
        m.base
    );
    let home = home("local-entry", Some(&settings));
    let out = run(&home, &[], &["--no-fast-model", "-p", "hi"]);
    let (_, auth) = m.requests.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("no request: {}", stderr(&out)));
    assert_eq!(auth, "");
    assert!(!stderr(&out).contains("setup"), "{}", stderr(&out));
}

#[test]
fn no_endpoint_means_no_request() {
    let home = home("none", None);
    let out = run(&home, &[("RUSTY_API_KEY", "dummy-key")], &["--no-fast-model", "-p", "hi"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("No API endpoint configured"), "{}", stderr(&out));
}

#[test]
fn preset_then_api_base_uses_the_flag() {
    let m = mock();
    let home = home("preset", None);
    let out = run(
        &home,
        &[("RUSTY_API_KEY", "dummy-key")],
        &["--preset", "openai", "--api-base", &m.base, "--no-fast-model", "-p", "hi"],
    );
    let (_, auth) = m.requests.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("no request: {}", stderr(&out)));
    assert_eq!(auth, "Bearer dummy-key");
}

/// Settings with one saved entry at `base`, with a key and a custom header.
fn saved_at(base: &str) -> String {
    format!(
        r#"{{
  "models": [{{"group": "Saved", "name": "saved", "provider": "open_a_i",
              "api_base": "{base}", "model": "saved-model",
              "extra_headers": {{"X-Entry-Secret": "entry-header-value"}}}}],
  "active_model": "saved",
  "api_keys": {{"saved": "saved-key-must-stay"}}
}}"#
    )
}

#[test]
fn a_preset_does_not_send_another_entrys_key() {
    let m = mock();
    let home = home("preset-key", Some(SAVED));
    // --preset leaves no active entry; the saved key is for another host, so
    // the local mock gets no key at all.
    let out = run(&home, &[], &["--preset", "openai", "--api-base", &m.base, "-p", "hi"]);
    let (_, auth) = m.requests.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("no request: {}", stderr(&out)));
    assert_eq!(auth, "");
    // Without --api-base the target is OpenAI, and no key is saved for it:
    // Rusty stops before sending anything.
    let out = run(&home, &[], &["--preset", "openai", "-p", "hi"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("No key for https://api.openai.com:443"), "{}", stderr(&out));
}

#[test]
fn a_shell_openai_key_is_not_sent_to_another_provider() {
    let m = mock();
    let home = home("openai-env", Some(&saved_at(&m.base)));
    let out = run(&home, &[("OPENAI_API_KEY", "shell-openai-key")], &["--no-fast-model", "-p", "hi"]);
    let (_, auth) = m
        .requests
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("no request: {}", stderr(&out)));
    // The entry's own key, not the shell's OpenAI key.
    assert_eq!(auth, "Bearer saved-key-must-stay");
}

#[test]
fn a_shell_openai_key_goes_to_its_openai_base_url() {
    let m = mock();
    let home = home("openai-base", None);
    let out = run(
        &home,
        &[("OPENAI_API_KEY", "shell-openai-key"), ("OPENAI_BASE_URL", &m.base)],
        &["-m", "test-model", "--no-fast-model", "-p", "hi"],
    );
    let (_, auth) = m
        .requests
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("no request: {}", stderr(&out)));
    assert_eq!(auth, "Bearer shell-openai-key");
}

#[test]
fn entry_headers_stay_with_the_entrys_host() {
    let m = mock();
    let h1 = home("headers", Some(&saved_at("https://saved-provider.invalid/v1")));
    let out = run(
        &h1,
        &[("RUSTY_API_KEY", "dummy-key")],
        &["--api-base", &m.base, "--no-fast-model", "-p", "hi"],
    );
    let headers = m
        .headers
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("no request: {}", stderr(&out)));
    assert!(!headers.contains("x-entry-secret"), "{headers}");
    // At the entry's own host the headers do go (same origin, path changed).
    let m2 = mock();
    let h2 = home("headers-same", Some(&saved_at(&m2.base)));
    let out = run(&h2, &[], &["--api-base", &format!("{}/", m2.base), "--no-fast-model", "-p", "hi"]);
    let headers = m2
        .headers
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("no request: {}", stderr(&out)));
    assert!(headers.contains("x-entry-secret: entry-header-value"), "{headers}");
}

#[test]
fn a_saved_key_does_not_follow_a_scheme_change() {
    let m = mock();
    // Saved for https on the same host and port as the plain-http mock.
    let https_base = m.base.replacen("http://", "https://", 1);
    let home = home("scheme", Some(&saved_at(&https_base)));
    let out = run(&home, &[], &["--api-base", &m.base, "--no-fast-model", "-p", "hi"]);
    // The mock is local, so the request goes, but without the https key or
    // the entry's headers.
    let (_, auth) = m.requests.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("no request: {}", stderr(&out)));
    assert_eq!(auth, "");
    let headers = m.headers.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(!headers.contains("x-entry-secret"), "{headers}");
    assert!(!headers.contains("saved-key-must-stay"), "{headers}");
}
