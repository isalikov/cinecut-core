//! The codes of diagnostics against the recorded list of the stable interface
//! (docs/schema/contract.txt): `validate::CODES`, which `Diagnostic::new` holds every code to in
//! debug builds, so a code made anywhere without being listed fails the tests that make it.

#[path = "../../cinecut-mcp/tests/recorded/mod.rs"]
mod recorded;

use cinecut_model::validate::{CODES, Severity};
use std::collections::BTreeSet;

#[test]
fn codes_are_as_recorded() {
    let mut found = BTreeSet::new();
    for (code, severity) in CODES {
        let s = match severity {
            Severity::Error => "error",
            Severity::Warn => "warn",
            Severity::Info => "info",
        };
        assert!(found.insert(format!("diag {code} {s}")), "{code} twice");
    }
    let names: Vec<&str> = CODES.iter().map(|c| c.0).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "keep validate::CODES sorted");
    recorded::check(
        env!("CARGO_MANIFEST_DIR"),
        &["diag"],
        &found,
        "cargo test -p cinecut-model --test codes",
    );
}
