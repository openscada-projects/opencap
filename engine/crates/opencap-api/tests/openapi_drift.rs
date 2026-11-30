//! Drift test for the frozen API contract (`api/openapi.json`).
//!
//! The document used to be generated from the Python (FastAPI) app; it is now a committed file, edited by
//! hand together with the routes. The Rust server serves a subset of it today; the rest is the contract the
//! engine is moving towards (`docs/plan/python-removal.md`, the v0.1 blockers).
//!
//! The test reads the router's own source for its `.route("...")` paths and fails when
//! 1. a route the engine serves is not documented in the contract (add it to `api/openapi.json`), or
//! 2. a documented path is neither served nor listed in `NOT_YET` below (so the list of gaps stays explicit
//!    and shrinks as the engine catches up: a path that becomes served must leave `NOT_YET`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Documented in the contract, not served by the Rust engine yet (a route that answers 501 counts as not served).
const NOT_YET: &[&str] = &[
    "/api/v1/devices/{}/tags/{}",
    "/api/v1/drivers",
    "/api/v1/drivers/{}",
    "/api/v1/map/defaults",
    "/api/v1/project/import",
    "/api/v1/project/import/{}",
    "/api/v1/project/import/{}/apply",
    "/api/v1/project/schema",
    "/api/v1/ws",
];

/// Served, but deliberately not part of the contract (the UI and the static files).
const NOT_DOCUMENTED: &[&str] = &["/", "/ui", "/ui/", "/ui/{}"];

/// The device sub-resources the `/devices/{*path}` catch-alls dispatch on (suffix of the path), so they are
/// served although the router has no route of their own.
const UNDER_DEVICES: &[&str] = &[
    "/api/v1/devices/{}",
    "/api/v1/devices/{}/status",
    "/api/v1/devices/{}/values",
    "/api/v1/devices/{}/plan",
    "/api/v1/devices/{}/identity",
    "/api/v1/devices/{}/read-once",
    "/api/v1/devices/{}/tags",
    "/devices/{}",
    "/devices/{}/values",
    "/devices/{}/read-once",
];

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..").join(path)
}

/// `{name}` and `{*name}` both become `{}`.
fn normalize(path: &str) -> String {
    let mut out = String::new();
    let mut rest = path;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let j = rest[i..].find('}').map_or(rest.len(), |j| i + j + 1);
        out.push_str("{}");
        rest = &rest[j..];
    }
    out.push_str(rest);
    out
}

fn documented() -> BTreeSet<String> {
    let text = std::fs::read_to_string(repo("api/openapi.json")).expect("api/openapi.json");
    let spec: Value = serde_json::from_str(&text).expect("api/openapi.json is JSON");
    assert!(spec["openapi"].as_str().is_some_and(|v| v.starts_with("3.")), "not an OpenAPI 3 document");
    spec["paths"].as_object().expect("paths").keys().map(|p| normalize(p)).collect()
}

/// Every `.route("<path>"` in the API crate's sources whose handler is not the 501 stub (`any(writes_not_yet)`).
fn served() -> BTreeSet<String> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut paths = BTreeSet::new();
    for entry in std::fs::read_dir(&src).expect("src") {
        let file = entry.expect("entry").path();
        if file.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let text = std::fs::read_to_string(&file).expect("source");
        // The router code is above the unit tests of each file.
        let code = text.split("#[cfg(test)]").next().unwrap_or(&text);
        for segment in code.split(".route(").skip(1) {
            let arg = segment.trim_start();
            if let Some(body) = arg.strip_prefix('"') {
                if let Some(end) = body.find('"') {
                    // The route's handlers run up to the next `.route(` (or the end of the router).
                    let handlers = &body[end..];
                    let handlers = handlers.split(".with_state").next().unwrap_or(handlers);
                    if !handlers.contains("any(writes_not_yet)") {
                        paths.insert(normalize(&body[..end]));
                    }
                }
            }
        }
    }
    paths
}

#[test]
fn the_contract_is_a_well_formed_openapi_document() {
    assert!(documented().len() > 20);
}

#[test]
fn every_route_the_engine_serves_is_in_the_contract() {
    let doc = documented();
    let missing: Vec<String> =
        served().into_iter().filter(|p| !NOT_DOCUMENTED.contains(&p.as_str()) && !doc.contains(p)).collect();
    assert!(missing.is_empty(), "served but not in api/openapi.json (add them): {missing:?}");
}

#[test]
fn every_documented_path_is_served_or_listed_as_not_yet() {
    let served = served();
    let mut unexplained = Vec::new();
    let mut stale = Vec::new();
    for p in documented() {
        let is_served = served.contains(&p) || UNDER_DEVICES.contains(&p.as_str());
        let listed = NOT_YET.contains(&p.as_str());
        if !is_served && !listed {
            unexplained.push(p.clone());
        }
        if is_served && listed {
            stale.push(p);
        }
    }
    assert!(unexplained.is_empty(), "documented, not served and not in NOT_YET: {unexplained:?}");
    assert!(stale.is_empty(), "now served: remove from NOT_YET: {stale:?}");
}
