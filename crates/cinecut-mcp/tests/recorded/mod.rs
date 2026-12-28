//! The recorded list of the stable interface, `docs/schema/contract.txt` (docs/API.md). Each
//! test that reads a part of the interface (tools and replies here, codes in `cinecut-model`, the
//! commands in `cinecut-cli`) compares what it finds with the lines of its kinds:
//!
//! - a recorded line that is no longer found fails: a removal or a change is a breaking change,
//!   made only by deleting the line by hand and saying so under "Breaking" in CHANGELOG.md;
//! - a line found but not recorded fails too, with the lines to add; `CINECUT_RECORD=1` adds
//!   them to the file (it never deletes one).

#![allow(dead_code, reason = "each test uses a part")]

use std::collections::BTreeSet;
use std::path::PathBuf;

/// The file, from the directory of any crate of the workspace.
pub fn path(manifest_dir: &str) -> PathBuf {
    PathBuf::from(manifest_dir).join("../../docs/schema/contract.txt")
}

/// Compare the lines of `kinds` (their first words) with `found`.
pub fn check(manifest_dir: &str, kinds: &[&str], found: &BTreeSet<String>, how: &str) {
    let file = path(manifest_dir);
    let text = std::fs::read_to_string(&file)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", file.display()));
    let ours =
        |l: &&str| !l.starts_with('#') && l.split(' ').next().is_some_and(|k| kinds.contains(&k));
    let recorded: BTreeSet<String> = text
        .lines()
        .map(str::trim_end)
        .filter(ours)
        .map(String::from)
        .collect();
    let gone: Vec<&String> = recorded.difference(found).collect();
    let new: Vec<&String> = found.difference(&recorded).collect();
    assert!(
        gone.is_empty(),
        "these lines of the stable interface (docs/schema/contract.txt) are no longer true:\n{}\n\n\
         Removing or changing one breaks clients. If that is meant, delete the lines from the \
         file by hand and say what changed under \"Breaking\" in CHANGELOG.md.{}",
        lines(&gone),
        if new.is_empty() {
            String::new()
        } else {
            format!("\nFound instead (not recorded):\n{}", lines(&new))
        }
    );
    if new.is_empty() {
        return;
    }
    if std::env::var_os("CINECUT_RECORD").is_some_and(|v| v == "1") {
        let (head, body): (Vec<&str>, Vec<&str>) = text
            .lines()
            .partition(|l| l.starts_with('#') || l.trim().is_empty());
        let mut all: BTreeSet<String> = body.iter().map(|l| l.trim_end().to_string()).collect();
        all.extend(new.iter().map(|l| l.to_string()));
        let mut out = head.join("\n");
        out.push('\n');
        for l in &all {
            out.push_str(l);
            out.push('\n');
        }
        std::fs::write(&file, out).unwrap_or_else(|e| panic!("cannot write: {e}"));
        return;
    }
    panic!(
        "new in the stable interface, not recorded in docs/schema/contract.txt:\n{}\n\n\
         Record them: add the lines to the file, or run `CINECUT_RECORD=1 {how}`.",
        lines(&new)
    );
}

fn lines(v: &[&String]) -> String {
    v.iter()
        .map(|l| format!("  {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}
