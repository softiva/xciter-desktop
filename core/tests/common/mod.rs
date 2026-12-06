//! Helpers shared by the integration tests of the player: the JSON-shape snapshots and a scratch directory.
//!
//! The golden-output tests of the sound itself live with the engine, in `engine/tests`.
//! To record a snapshot again after an *intended* change, run the test with `GOLDEN_RECORD=1` and review the diff.

#![allow(dead_code, reason = "each test crate uses only some of these helpers")]
#![expect(clippy::panic, reason = "test helpers fail the test by panicking")]

use std::path::PathBuf;

/// Compares a JSON value against `tests/golden/json/{name}.json` (key order does not matter, values must
/// match exactly), or writes it when `GOLDEN_RECORD` is set.
///
/// The snapshot is recorded through `serde_json::Value`, as the Tauri command results are.
pub fn check_json(name: &str, actual: &serde_json::Value) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/json")
        .join(format!("{name}.json"));
    if std::env::var_os("GOLDEN_RECORD").is_some() {
        std::fs::create_dir_all(path.parent().expect("json dir has a parent"))
            .expect("create json dir");
        let text = serde_json::to_string_pretty(actual).expect("serialise snapshot");
        std::fs::write(&path, text + "\n").expect("write json snapshot");
        return;
    }
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "missing snapshot {}: {e} (run with GOLDEN_RECORD=1)",
            path.display()
        )
    });
    // Compared as text: `serde_json::Value` keeps object keys sorted, so the text is stable whatever the
    // field order of the Rust type, and parsing the snapshot back would round its floats.
    let actual = serde_json::to_string_pretty(actual).expect("serialise snapshot") + "\n";
    assert_eq!(actual, text, "JSON shape of `{name}` changed");
}

/// A fresh, empty directory under the system temp dir, unique to this test run.
pub fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("xciter-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}
