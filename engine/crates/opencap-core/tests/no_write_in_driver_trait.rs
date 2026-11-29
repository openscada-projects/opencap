//! ADR-0008, amended by D-115: RFC 0002 §10 says a write is a separate `Writer` capability compiled only
//! with a `writes` feature, "not a method every driver inherits". Until that feature exists, the `Driver`
//! trait must have no method that could write, and nothing named `Writer` may exist in the core.

use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

fn code_of(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap();
    text.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n")
}

#[test]
fn the_driver_trait_has_no_write_method() {
    let src = code_of(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/driver.rs"));
    let start = src.find("trait Driver").expect("the Driver trait is in driver.rs");
    let body = &src[start..];
    for line in body.lines() {
        let l = line.trim();
        let name = l.strip_prefix("async fn ").or_else(|| l.strip_prefix("fn "));
        if let Some(name) = name {
            let name = name.split(['(', '<']).next().unwrap_or("");
            assert!(
                !["write", "set", "put", "send", "command", "operate", "select"].iter().any(|w| name.starts_with(w)),
                "Driver::{name} looks like a write: writes are a separate capability (RFC 0002 §10)"
            );
        }
    }
}

#[test]
fn no_writer_capability_exists_before_the_writes_feature() {
    let mut files = Vec::new();
    rust_files(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
    assert!(files.len() > 5, "the scan found only {} files", files.len());
    for f in files {
        let code = code_of(&f);
        for bad in ["trait Writer", "struct Writer", "trait DriverWriter", "feature = \"writes\""] {
            assert!(
                !code.contains(bad),
                "{} mentions {bad}: the writes feature is not built yet (RFC 0002)",
                f.display()
            );
        }
    }
}
