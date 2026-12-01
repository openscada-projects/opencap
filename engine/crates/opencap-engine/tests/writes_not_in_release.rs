//! D-115: the cargo feature `writes` is **not** enabled in any build that is shipped until the lead says so. This test
//! reads the files that decide what is shipped and fails if one of them turns the feature on (CI's own test job
//! builds with it, and that is the one place it is named).

use std::path::Path;

fn repo(path: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..").join(path);
    std::fs::read_to_string(&p).unwrap_or_default()
}

#[test]
fn the_writes_feature_is_in_no_default_and_in_no_shipped_build() {
    for manifest in [
        "engine/Cargo.toml",
        "engine/crates/opencap-core/Cargo.toml",
        "engine/crates/opencap-api/Cargo.toml",
        "engine/crates/opencap-engine/Cargo.toml",
        "engine/crates/opencap-drivers/Cargo.toml",
        "engine/drivers/simulator/Cargo.toml",
    ] {
        let text = repo(manifest);
        assert!(!text.is_empty(), "{manifest} not found");
        for line in text.lines().filter(|l| l.trim_start().starts_with("default")) {
            assert!(!line.contains("writes"), "{manifest}: `writes` is in a default feature set: {line}");
        }
    }
    for shipped in [".github/workflows/release.yml", ".github/workflows/desktop.yml", "Dockerfile"] {
        let text = repo(shipped);
        for line in text.lines().filter(|l| l.contains("cargo") || l.contains("features")) {
            assert!(!line.contains("writes"), "{shipped} builds with the writes feature: {line}");
        }
    }
    // the desktop app bundles the engine it builds itself: look at its manifest too
    let tauri = repo("desktop/src-tauri/Cargo.toml");
    assert!(
        !tauri.contains("opencap-engine/writes") && !tauri.contains("features = [\"writes\"]"),
        "the desktop app turns writes on"
    );
}
