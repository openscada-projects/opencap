//! The `dnp3` conformance vectors (`tests/conformance/dnp3/`, format 1):
//! - `addresses/`: written by hand from the address grammar of `docs/drivers/dnp3/index.md` and the "Address
//!   Descriptions" of PTC's DNP Client driver help.

use std::path::PathBuf;

use opencap_core::config::DType;
use opencap_driver_dnp3::address::prefix;
use opencap_driver_dnp3::{parse_address, Attribute};
use serde_json::{json, Value as Json};

fn root(area: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../tests/conformance/dnp3").join(area)
}

/// `(file/id, description, input, expected)` of every vector of an area.
fn vectors(area: &str) -> Vec<(String, String, Json, Json)> {
    let mut files: Vec<PathBuf> =
        std::fs::read_dir(root(area)).expect("vector directory").map(|e| e.expect("entry").path()).collect();
    files.sort();
    let mut out = Vec::new();
    for file in files.iter().filter(|f| f.extension().is_some_and(|x| x == "json")) {
        let doc: Json = serde_json::from_str(&std::fs::read_to_string(file).expect("read")).expect("json");
        assert_eq!(doc["format"], 1, "{file:?}");
        assert_eq!(doc["area"], format!("dnp3/{area}"), "{file:?}");
        let name = file.file_stem().expect("name").to_string_lossy().into_owned();
        for v in doc["vectors"].as_array().expect("vectors") {
            let id = format!("{name}/{}", v["id"].as_str().expect("id"));
            out.push((
                id,
                v["description"].as_str().expect("description").into(),
                v["input"].clone(),
                v["expected"].clone(),
            ));
        }
    }
    out
}

fn check(area: &str, at_least: usize, run: impl Fn(&Json) -> Json) {
    let all = vectors(area);
    assert!(all.len() >= at_least, "only {} vectors in {area}", all.len());
    let failures: Vec<String> = all
        .iter()
        .filter_map(|(id, description, input, expected)| {
            let got = run(input);
            (&got != expected).then(|| format!("{id}: {description}\n  expected {expected}\n  got      {got}"))
        })
        .collect();
    assert!(failures.is_empty(), "{} of {} vectors fail:\n{}", failures.len(), all.len(), failures.join("\n"));
}

#[test]
fn every_address_vector_matches() {
    check("addresses", 80, |input| {
        let dtype = DType::parse(input["dtype"].as_str().expect("dtype")).expect("a dtype");
        match parse_address(input["address"].as_str().expect("address"), dtype) {
            Err(e) => json!({"error": e.reason.as_str()}),
            Ok(a) => {
                let (attribute, mask) = match a.attribute {
                    Attribute::Value => ("value", None),
                    Attribute::Flags => ("flags", None),
                    Attribute::Time => ("time", None),
                    Attribute::Flag(m) => ("flag", Some(m)),
                };
                let mut out = json!({"point": prefix(a.kind), "index": a.index, "attribute": attribute});
                if let Some(m) = mask {
                    out["mask"] = json!(m);
                }
                out
            }
        }
    });
}
