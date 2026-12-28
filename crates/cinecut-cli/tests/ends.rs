//! The server ends with its client (D63): a pipe that closes stdin still gets every answer; a
//! client that is gone, a server that is terminated or killed leave no FFmpeg running and no
//! folder beside the output. Real servers, real renders, the process list and the folder.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

#[path = "../../cinecut-engine/tests/common/mod.rs"]
mod common;

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

/// Generous: CI machines are slow and busy. The times measured are printed.
const WITHIN: Duration = Duration::from_secs(15);

fn server(dir: &Path) -> (Child, ChildStdin, BufReader<ChildStdout>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_cinecut-core"))
        .arg("mcp")
        .args(["--root", &dir.to_string_lossy()])
        .args(["--cache", &dir.join(".cache").to_string_lossy()])
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let out = BufReader::new(child.stdout.take().unwrap());
    (child, stdin, out)
}

fn send(stdin: &mut ChildStdin, v: &Value) {
    writeln!(stdin, "{v}").unwrap();
    stdin.flush().unwrap();
}

fn answer(out: &mut BufReader<ChildStdout>, id: i64) -> Value {
    loop {
        let mut line = String::new();
        assert!(out.read_line(&mut line).unwrap() > 0, "no answer for {id}");
        let v: Value = serde_json::from_str(&line).unwrap();
        if v["id"] == json!(id) {
            return v;
        }
    }
}

fn call(id: i64, tool: &str, args: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": tool, "arguments": args } })
}

/// A server that has an edit and is rendering a long export of it to `big.mp4`, with its FFmpeg
/// running.
fn rendering(
    tag: &str,
) -> Option<(
    std::path::PathBuf,
    Child,
    ChildStdin,
    BufReader<ChildStdout>,
)> {
    if !common::ffmpeg_available() {
        return None;
    }
    let dir = common::workdir(tag);
    let (child, mut stdin, mut out) = server(&dir);
    send(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } } }),
    );
    answer(&mut out, 1);
    let script = "project(fps=60, size=(3840,2160))\nred = load(\"red.mp4\")\nc = red | trim(0, 4s)\ntimeline(c, c, c, c, c, c, c, c, c, c, c, c)";
    send(&mut stdin, &call(2, "eval", json!({ "code": script })));
    assert_eq!(answer(&mut out, 2)["result"]["isError"], false);
    send(
        &mut stdin,
        &call(3, "export", json!({ "kind": "final", "out": "big.mp4" })),
    );
    let t0 = Instant::now();
    while others(&dir, child.id()).is_empty() || parts(&dir).is_empty() {
        assert!(
            t0.elapsed() < Duration::from_secs(60),
            "FFmpeg and the folder of parts never came"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    Some((dir, child, stdin, out))
}

/// Command lines of the processes other than `server` that name `dir` (FFmpeg reads and writes
/// there).
fn others(dir: &Path, server: u32) -> Vec<String> {
    let dir = dir.to_string_lossy().into_owned();
    let mut found = Vec::new();
    #[cfg(target_os = "linux")]
    for e in std::fs::read_dir("/proc").unwrap().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(cmd) = std::fs::read(e.path().join("cmdline")) else {
            continue;
        };
        let cmd = String::from_utf8_lossy(&cmd).replace('\0', " ");
        if pid != server && cmd.contains(&dir) {
            found.push(cmd);
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let ps = Command::new("ps")
            .args(["-axww", "-o", "pid=,command="])
            .output()
            .unwrap();
        for l in String::from_utf8_lossy(&ps.stdout).lines() {
            let l = l.trim_start();
            let (pid, cmd) = l.split_once(' ').unwrap_or((l, ""));
            if pid.parse::<u32>().is_ok_and(|p| p != server) && cmd.contains(&dir) {
                found.push(cmd.to_string());
            }
        }
    }
    found
}

/// What renders leave beside `big.mp4`.
fn parts(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".big.mp4.") || n == "big.mp4")
        .collect()
}

/// Waits until nothing names `dir` and nothing is left beside the output; returns how long.
fn all_gone(dir: &Path, server: u32, what: &str) -> Duration {
    let t0 = Instant::now();
    loop {
        let (procs, left) = (others(dir, server), parts(dir));
        if procs.is_empty() && left.is_empty() {
            let t = t0.elapsed();
            eprintln!("{what}: FFmpeg and folder gone after {t:?}");
            return t;
        }
        assert!(
            t0.elapsed() < WITHIN,
            "{what}: after {WITHIN:?} still running {procs:?}, left {left:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn exits(child: &mut Child, what: &str) {
    let t0 = Instant::now();
    while child.try_wait().unwrap().is_none() {
        assert!(t0.elapsed() < WITHIN, "{what}: the server is still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_pipe_that_closes_stdin_gets_every_answer() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("ends-pipe");
    let (mut child, mut stdin, mut out) = server(&dir);
    let script = "red = load(\"red.mp4\")\ntimeline(red | trim(0, 2s))";
    for m in [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } } }),
        call(2, "eval", json!({ "code": script })),
        call(3, "export", json!({ "kind": "final", "out": "small.mp4" })),
        call(4, "inspect", json!({ "q": "status" })),
    ] {
        send(&mut stdin, &m);
    }
    drop(stdin);
    let mut all = String::new();
    out.read_to_string(&mut all).unwrap();
    let answers: Vec<Value> = all
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l:?}")))
        .collect();
    // `inspect` may be answered while the export runs.
    let mut ids: Vec<i64> = answers.iter().filter_map(|a| a["id"].as_i64()).collect();
    ids.sort();
    assert_eq!(ids, [1, 2, 3, 4], "{all}");
    let export = answers.iter().find(|a| a["id"] == json!(3)).unwrap();
    assert_eq!(export["result"]["isError"], false, "{export}");
    assert!(dir.join("small.mp4").is_file());
    exits(&mut child, "after the answers");
    assert!(child.wait().unwrap().success());
}

#[test]
fn a_client_that_is_gone_ends_the_export() {
    let Some((dir, mut child, stdin, out)) = rendering("ends-gone") else {
        return;
    };
    // A client that crashed: both pipes closed (by the system, on every system).
    drop(stdin);
    drop(out);
    let t = all_gone(&dir, child.id(), "client gone");
    exits(&mut child, "client gone");
    assert!(t < WITHIN);
}

#[cfg(unix)]
#[test]
fn a_terminated_server_leaves_nothing() {
    let Some((dir, mut child, _stdin, _out)) = rendering("ends-term") else {
        return;
    };
    let st = Command::new("kill")
        .args(["-s", "TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(st.success());
    child.wait().unwrap();
    all_gone(&dir, child.id(), "SIGTERM");
}

#[test]
fn a_killed_server_leaves_nothing() {
    let Some((dir, mut child, _stdin, _out)) = rendering("ends-kill") else {
        return;
    };
    child.kill().unwrap();
    child.wait().unwrap();
    if cfg!(unix) {
        all_gone(&dir, child.id(), "SIGKILL");
    }
}
