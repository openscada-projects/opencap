//! The tag groups of a device over HTTP (TAG-15, API-24): list, read, create, describe, rename or move, delete, with
//! the rules of the config writes (roles, `If-Match`, the audit entry) and what happens to the rest of the project
//! when the tags of a group get new names. The engine is faked here; `opencap-engine/tests/group_edit_e2e.rs` runs
//! a rename against a real one.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

use opencap_api::{router_with_audit, Auth, EngineView, ReadOnceError, Role, TokenSpec};

struct View;

#[async_trait]
impl EngineView for View {
    fn health(&self) -> Value {
        json!({})
    }
    fn channels_summary(&self) -> Value {
        json!({})
    }
    fn device_detail(&self, _: &str) -> Option<Value> {
        None
    }
    fn device_values(&self, _: &str) -> Option<Value> {
        // a device that is "polled": `GET …/values` answers, so a group named `values` can be told from it
        Some(json!({"LEVEL": {"value": 1}}))
    }
    async fn read_once(&self, _: &str) -> Result<Value, ReadOnceError> {
        Err(ReadOnceError::UnknownDevice)
    }
    async fn reload(&self) -> Result<Value, String> {
        Ok(json!({}))
    }
    fn metrics(&self) -> String {
        String::new()
    }
    fn readiness(&self) -> Value {
        json!({})
    }
    fn about(&self) -> Value {
        json!({})
    }
    fn support(&self) -> Value {
        json!({})
    }
}

const DEV: &str = "/api/v1/devices/Plant A/PLC1";

fn project() -> Value {
    let stream = |id: &str, include: Value| {
        json!({"id": id, "select": {"include": include}, "trigger": {"kind": "on_change"},
               "shape": {"kind": "template", "content_type": "json", "template": "{\"v\":{{value | json}}}"},
               "sink": {"type": "mqtt", "connection": "broker", "topic": "t/{{device.name | slug}}"}})
    };
    json!({"version": 2, "revision": 1, "channels": [{"name": "Plant A", "devices": [
        {"id": "Plant A/PLC1", "channel": "Plant A", "name": "PLC1", "driver": "simulator", "host": "192.0.2.1", "port": 1,
         "tags": [{"name": "LEVEL", "address": "1", "dtype": "float32"},
                  {"name": "Pump.Speed", "address": "2", "dtype": "float32", "description": "rpm"},
                  {"name": "Pump.Run", "address": "3", "dtype": "bool"},
                  {"name": "Pump.Motor.Temp", "address": "4", "dtype": "float32"},
                  {"name": "Valve.Open", "address": "5", "dtype": "bool"}]},
        {"id": "Plant A/groups", "channel": "Plant A", "name": "groups", "driver": "simulator", "host": "192.0.2.2", "port": 1,
         "tags": [{"name": "X", "address": "1", "dtype": "float32"}]}]}],
    "alarms": [{"id": "pump-run", "tag": "Plant A/PLC1/Pump.Run", "type": "digital", "state": true}],
    "derived": [{"id": "d1", "path": "Derived/Calc/A", "dtype": "float64",
                 "inputs": {"a": "Plant A/PLC1/Pump.Speed"}, "expression": "a * 2"}],
    "streams": [stream("exact", json!(["Plant A/PLC1/Pump.*", "group:Plant A/PLC1/Pump"])),
                stream("wide", json!(["Plant A/**"]))],
    "log_groups": [{"id": "pumps", "select": {"include": ["Plant A/PLC1/Pump.Speed"]},
                    "trigger": {"kind": "interval", "every_ms": 1000}, "destination": "files", "table": "pumps",
                    "layout": "wide", "columns": {"Plant A/PLC1/Pump.Speed": "speed"}}]})
}

const NODE: &str = "instance: t
connections:
  broker: {type: mqtt, host: 192.0.2.31}
logger:
  destinations:
    files: {type: csv, directory: data/logs}
";

fn setup(name: &str) -> (PathBuf, Router) {
    let d = std::env::temp_dir().join(format!("opencap-api-groups-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("project.json"), serde_json::to_string_pretty(&project()).unwrap()).unwrap();
    std::fs::write(d.join("node.yaml"), NODE).unwrap();
    opencap_core::config::load_config(&d).expect("the fixture project loads");
    let spec = |name: &str, role, env: &str| TokenSpec { name: name.into(), role, token_env: env.into() };
    let auth = Auth::new(
        None,
        &[spec("boss", Role::Admin, "A"), spec("shift", Role::Operator, "O"), spec("wall", Role::Viewer, "V")],
        |e| {
            Some(
                match e {
                    "A" => "adm",
                    "O" => "ope",
                    _ => "view",
                }
                .to_string(),
            )
        },
    )
    .unwrap();
    let a = router_with_audit(Arc::new(View), auth, Some(d.clone()), Some(d.join("audit.jsonl")));
    (d, a)
}

struct Answer {
    status: StatusCode,
    body: Value,
    etag: Option<String>,
}

async fn call(
    a: &Router,
    method: &str,
    path: &str,
    token: &str,
    body: Option<Value>,
    if_match: Option<&str>,
) -> Answer {
    let mut req = Request::builder()
        .method(method)
        .uri(path.replace(' ', "%20"))
        .header("Host", "127.0.0.1")
        .header("Authorization", format!("Bearer {token}"));
    if let Some(r) = if_match {
        req = req.header("If-Match", r);
    }
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let resp = a.clone().oneshot(req.body(Body::from(body)).unwrap()).await.unwrap();
    let status = resp.status();
    let etag = resp.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_string);
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    Answer { status, body: serde_json::from_slice(&bytes).unwrap_or(Value::Null), etag }
}

async fn get(a: &Router, path: &str) -> Value {
    let r = call(a, "GET", path, "view", None, None).await;
    assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
    r.body
}

/// One change by the admin with the current revision; the answer must have the status.
async fn change(a: &Router, method: &str, path: &str, body: Option<Value>, want: StatusCode) -> Value {
    let rev = get(a, "/api/v1/project/status").await["revision"].as_str().unwrap().to_string();
    let r = call(a, method, path, "adm", body.clone(), Some(&rev)).await;
    assert_eq!(r.status, want, "{method} {path} {body:?}: {}", r.body);
    r.body
}

fn file(d: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(d.join("project.json")).unwrap()).unwrap()
}

fn tag_names(d: &Path) -> Vec<String> {
    file(d)["channels"][0]["devices"][0]["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

fn audit_lines(d: &Path) -> Vec<Value> {
    std::fs::read_to_string(d.join("audit.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test]
async fn groups_are_listed_read_and_created_with_the_rules_of_config_writes() {
    let (d, a) = setup("crud");
    let path = format!("{DEV}/groups");
    let list = get(&a, &path).await;
    assert_eq!(list["total"], 3);
    let paths: Vec<&str> = list["groups"].as_array().unwrap().iter().map(|g| g["path"].as_str().unwrap()).collect();
    assert_eq!(paths, ["Pump", "Pump.Motor", "Valve"]);
    assert_eq!(
        list["groups"][0],
        json!({"path": "Pump", "name": "Pump", "parent": "", "explicit": false, "tags": 2, "total_tags": 3, "groups": 1})
    );
    let rev = list["revision"].as_str().unwrap().to_string();
    // the list takes the collection parameters
    let sorted = get(&a, &format!("{path}?sort=total_tags&order=desc&limit=1")).await;
    assert_eq!((sorted["groups"][0]["path"].clone(), sorted["total"].clone()), (json!("Pump"), json!(3)));
    assert_eq!(get(&a, &format!("{path}?q=motor")).await["total"], 1);
    assert_eq!(
        call(&a, "GET", &format!("{path}?sort=nope"), "view", None, None).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    // one group, with the revision as its ETag
    let one = call(&a, "GET", &format!("{path}/Pump.Motor"), "view", None, None).await;
    assert_eq!(one.status, StatusCode::OK);
    assert_eq!(one.body["group"]["parent"], "Pump");
    assert_eq!(one.etag.as_deref(), Some(format!("\"{rev}\"").as_str()));
    assert_eq!(call(&a, "GET", &format!("{path}/Nope"), "view", None, None).await.status, StatusCode::NOT_FOUND);
    assert_eq!(
        call(&a, "GET", "/api/v1/devices/Plant A/Nope/groups", "view", None, None).await.status,
        StatusCode::NOT_FOUND
    );

    // roles and the revision
    let new = json!({"name": "Spare", "parent": "Pump", "description": "for pump 2"});
    for token in ["ope", "view"] {
        assert_eq!(call(&a, "POST", &path, token, Some(new.clone()), Some(&rev)).await.status, StatusCode::FORBIDDEN);
        let one = format!("{path}/Pump");
        assert_eq!(
            call(&a, "PATCH", &one, token, Some(json!({"name": "P"})), Some(&rev)).await.status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(call(&a, "DELETE", &one, token, None, Some(&rev)).await.status, StatusCode::FORBIDDEN);
    }
    assert_eq!(call(&a, "POST", &path, "adm", Some(new.clone()), None).await.status, StatusCode::PRECONDITION_REQUIRED);
    assert_eq!(
        call(&a, "POST", &path, "adm", Some(new.clone()), Some("0000")).await.status,
        StatusCode::PRECONDITION_FAILED
    );
    assert_eq!(tag_names(&d).len(), 5);
    assert!(audit_lines(&d).iter().all(|l| !l["action"].as_str().unwrap_or("").starts_with("group.")));

    let made = call(&a, "POST", &path, "adm", Some(new.clone()), Some(&rev)).await;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    assert_eq!(
        (made.body["action"].clone(), made.body["target"].clone()),
        (json!("group.create"), json!("Plant A/PLC1#Pump.Spare"))
    );
    assert_eq!(made.body["data"]["group"]["description"], "for pump 2");
    assert_eq!(made.etag.as_deref(), Some(format!("\"{}\"", made.body["revision"].as_str().unwrap()).as_str()));
    // the empty group is in the list, in the device and in the file
    assert_eq!(get(&a, &path).await["total"], 4);
    assert_eq!(get(&a, DEV).await["device"]["groups"], json!([{"path": "Pump.Spare", "description": "for pump 2"}]));
    assert_eq!(
        file(&d)["channels"][0]["devices"][0]["groups"],
        json!([{"path": "Pump.Spare", "description": "for pump 2"}])
    );
    // what is refused, and how
    change(&a, "POST", &path, Some(new), StatusCode::CONFLICT).await;
    change(&a, "POST", &path, Some(json!({"path": "LEVEL"})), StatusCode::CONFLICT).await;
    let bad = change(&a, "POST", &path, Some(json!({"path": "_System"})), StatusCode::UNPROCESSABLE_ENTITY).await;
    assert_eq!(bad["detail"][0]["loc"], json!(["path"]));
    change(&a, "POST", &path, Some(json!({"path": "A", "enabled": false})), StatusCode::UNPROCESSABLE_ENTITY).await;
    let r = call(&a, "POST", &path, "adm", None, Some(&rev)).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "a body that is not JSON");
    // a group itself takes no POST and no PUT; the collection takes no PATCH
    assert_eq!(
        call(&a, "POST", &format!("{path}/Pump"), "adm", Some(json!({})), Some(&rev)).await.status,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        call(&a, "PUT", &format!("{path}/Pump"), "adm", Some(json!({})), Some(&rev)).await.status,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        call(&a, "PATCH", &path, "adm", Some(json!({})), Some(&rev)).await.status,
        StatusCode::METHOD_NOT_ALLOWED
    );

    // the description: PATCH sets and clears it
    let o = change(&a, "PATCH", &format!("{path}/Valve"), Some(json!({"description": "inlet"})), StatusCode::OK).await;
    assert_eq!((o["action"].clone(), o["data"]["group"]["explicit"].clone()), (json!("group.update"), json!(true)));
    assert_eq!(get(&a, &format!("{path}/Valve")).await["group"]["description"], "inlet");
    change(&a, "PATCH", &format!("{path}/Valve"), Some(json!({"description": null})), StatusCode::OK).await;
    assert!(get(&a, &format!("{path}/Valve")).await["group"].get("description").is_none());
    let actions: Vec<String> = audit_lines(&d)
        .iter()
        .map(|l| {
            format!(
                "{} {} {}",
                l["who"].as_str().unwrap(),
                l["action"].as_str().unwrap(),
                l["target"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(
        actions,
        [
            "boss group.create Plant A/PLC1#Pump.Spare",
            "boss group.update Plant A/PLC1#Valve",
            "boss group.update Plant A/PLC1#Valve"
        ]
    );
    std::fs::remove_dir_all(&d).unwrap();
}

#[tokio::test]
async fn a_rename_takes_the_tags_and_what_names_them_along_in_one_change() {
    let (d, a) = setup("rename");
    let before = get(&a, "/api/v1/project/status").await["revision"].as_str().unwrap().to_string();
    let o = change(&a, "PATCH", &format!("{DEV}/groups/Pump"), Some(json!({"name": "P101"})), StatusCode::OK).await;
    assert_eq!((o["action"].clone(), o["target"].clone()), (json!("group.rename"), json!("Plant A/PLC1#Pump")));
    assert_ne!(o["revision"].as_str().unwrap(), before);
    assert_eq!(o["data"]["tags_renamed"], 3);
    assert_eq!(o["data"]["group"]["path"], "P101");
    assert_eq!(tag_names(&d), ["LEVEL", "P101.Speed", "P101.Run", "P101.Motor.Temp", "Valve.Open"]);
    // the tags keep everything but their name
    let dev = get(&a, DEV).await["device"].clone();
    assert_eq!(dev["tags"][1]["description"], "rpm");
    assert_eq!(dev["tags"][1]["address"], "2");
    // the alarm, the derived tag, the stream and the wide log group follow
    let f = file(&d);
    assert_eq!(f["alarms"][0]["tag"], "Plant A/PLC1/P101.Run");
    assert_eq!(f["derived"][0]["inputs"]["a"], "Plant A/PLC1/P101.Speed");
    assert_eq!(f["streams"][0]["select"]["include"], json!(["Plant A/PLC1/P101.*", "group:Plant A/PLC1/P101"]));
    assert_eq!(f["streams"][1]["select"]["include"], json!(["Plant A/**"]));
    assert_eq!(f["log_groups"][0]["select"]["include"], json!(["Plant A/PLC1/P101.Speed"]));
    assert_eq!(f["log_groups"][0]["columns"], json!({"Plant A/PLC1/P101.Speed": "speed"}));
    let updated = o["data"]["references_updated"].as_array().unwrap();
    assert_eq!(updated.len(), 6, "{updated:?}");
    assert!(updated.contains(&json!({"kind": "alarm", "id": "pump-run", "field": "tag",
                                     "from": "Plant A/PLC1/Pump.Run", "to": "Plant A/PLC1/P101.Run"})));
    // one audit entry for all of it
    let lines = audit_lines(&d);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!((lines[0]["action"].clone(), lines[0]["via"].clone()), (json!("group.rename"), json!("api")));
    // the project still loads, with nothing dangling
    let loaded = opencap_core::config::load_config(&d).unwrap();
    assert!(loaded.warnings.iter().all(|w| !w.contains("pump-run")), "{:?}", loaded.warnings);

    // a move below a group a stream selects, by `parent`: it goes through, and the answer says the stream now sends
    // the tag
    let o = change(&a, "PATCH", &format!("{DEV}/groups/Valve"), Some(json!({"parent": "P101"})), StatusCode::OK).await;
    assert!(tag_names(&d).contains(&"P101.Valve.Open".to_string()));
    let warnings = o["warnings"].to_string();
    assert!(warnings.contains("stream exact now also selects 1 tag(s) of the group"), "{warnings}");
    // out again, the stream would lose the tag without a word: refused until the stream's select is changed
    let r = change(
        &a,
        "PATCH",
        &format!("{DEV}/groups/P101.Valve"),
        Some(json!({"path": "Valves.Inlet"})),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(r["detail"][0]["loc"], json!(["streams", "exact", "select"]));
    assert!(tag_names(&d).contains(&"P101.Valve.Open".to_string()));
    // an empty group and the group in it move by the whole path
    change(
        &a,
        "POST",
        &format!("{DEV}/groups"),
        Some(json!({"path": "Spare.One", "description": "kept"})),
        StatusCode::CREATED,
    )
    .await;
    let o = change(&a, "PATCH", &format!("{DEV}/groups/Spare"), Some(json!({"path": "Valves.Spare"})), StatusCode::OK)
        .await;
    assert_eq!(o["data"]["tags_renamed"], 0);
    assert_eq!(get(&a, &format!("{DEV}/groups/Valves.Spare.One")).await["group"]["description"], "kept");
    // refused: onto an existing group, onto a tag, into itself
    let one = format!("{DEV}/groups/P101");
    change(&a, "PATCH", &one, Some(json!({"name": "Valves"})), StatusCode::CONFLICT).await;
    change(&a, "PATCH", &one, Some(json!({"name": "LEVEL"})), StatusCode::CONFLICT).await;
    change(&a, "PATCH", &one, Some(json!({"parent": "P101.Motor"})), StatusCode::UNPROCESSABLE_ENTITY).await;
    change(&a, "PATCH", &format!("{DEV}/groups/Nope"), Some(json!({"name": "X"})), StatusCode::NOT_FOUND).await;
    std::fs::remove_dir_all(&d).unwrap();
}

#[tokio::test]
async fn a_rename_that_would_change_a_selection_or_touch_a_grant_is_refused_with_the_list() {
    let (d, a) = setup("refuse");
    // a stream that reaches the pump's tags through a pattern the new name would not match, and a write grant put in
    // the file by hand (no route of the API makes one)
    let mut f = file(&d);
    f["streams"][1]["select"]["include"] = json!(["Plant A/PLC1/Pum*.*"]);
    {
        let dev = &mut f["channels"][0]["devices"][0];
        dev["driver"] = json!("modbus_tcp");
        dev["port"] = json!(502);
        dev["writes"] = json!({"enabled": true, "identity": {"vendor": "ACME", "serial": "1234"}});
        for (i, t) in dev["tags"].as_array_mut().unwrap().iter_mut().enumerate() {
            t["address"] = json!(if t["dtype"] == "bool" { format!("00010{i}") } else { format!("4001{i}0") });
        }
        dev["tags"][4]["write"] =
            json!({"roles": ["operator"], "interfaces": ["rest"], "confirm": "single", "max_per_minute": 6});
    }
    std::fs::write(d.join("project.json"), serde_json::to_string_pretty(&f).unwrap()).unwrap();
    opencap_core::config::load_config(&d).expect("the project with a grant loads");
    let text = std::fs::read(d.join("project.json")).unwrap();

    let r =
        change(&a, "PATCH", &format!("{DEV}/groups/Pump"), Some(json!({"name": "P101"})), StatusCode::CONFLICT).await;
    assert!(r["message"].as_str().unwrap().contains("cannot be renamed"), "{r}");
    assert_eq!(r["detail"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(r["detail"][0]["loc"], json!(["streams", "wide", "select"]));
    assert_eq!(r["detail"][0]["type"], "selection");
    assert!(r["detail"][0]["msg"].as_str().unwrap().contains("would stop selecting 3 tag(s)"), "{r}");

    let r =
        change(&a, "PATCH", &format!("{DEV}/groups/Valve"), Some(json!({"name": "V1"})), StatusCode::CONFLICT).await;
    assert_eq!(r["detail"][0]["loc"], json!(["tags", "Valve.Open", "write"]));
    assert_eq!(r["detail"][0]["type"], "write_grant");
    // nothing was written and nothing audited
    assert_eq!(std::fs::read(d.join("project.json")).unwrap(), text);
    assert!(audit_lines(&d).is_empty());
    // the description of the group with the granted tag can be set: the grant is not touched
    change(&a, "PATCH", &format!("{DEV}/groups/Valve"), Some(json!({"description": "inlet"})), StatusCode::OK).await;
    let grant = file(&d)["channels"][0]["devices"][0]["tags"][4]["write"].clone();
    assert_eq!((grant["roles"].clone(), grant["confirm"].clone()), (json!(["operator"]), json!("single")));
    std::fs::remove_dir_all(&d).unwrap();
}

#[tokio::test]
async fn a_delete_needs_the_choice_and_nothing_that_names_the_group() {
    let (d, a) = setup("delete");
    let valve = format!("{DEV}/groups/Valve");
    // not empty: 409 until the caller says the tags go too
    let r = change(&a, "DELETE", &valve, None, StatusCode::CONFLICT).await;
    assert!(r["detail"].as_str().unwrap().contains("is not empty (1 tag(s), 0 group(s))"), "{r}");
    change(&a, "DELETE", &format!("{valve}?recursive=false"), None, StatusCode::CONFLICT).await;
    change(&a, "DELETE", &format!("{valve}?recursive=maybe"), None, StatusCode::UNPROCESSABLE_ENTITY).await;
    // the pump is named by an alarm, a derived tag, a stream and a log group: refused with each of them
    let r = change(&a, "DELETE", &format!("{DEV}/groups/Pump?recursive=true"), None, StatusCode::CONFLICT).await;
    let locs: Vec<String> = r["detail"].as_array().unwrap().iter().map(|e| e["loc"].to_string()).collect();
    assert_eq!(
        locs,
        [
            r#"["alarms","pump-run","tag"]"#,
            r#"["derived","d1","inputs.a"]"#,
            r#"["streams","exact","select.include[0]"]"#,
            r#"["streams","exact","select.include[1]"]"#,
            r#"["log_groups","pumps","columns.Plant A/PLC1/Pump.Speed"]"#,
            r#"["log_groups","pumps","select.include[0]"]"#,
        ]
    );
    assert_eq!(tag_names(&d).len(), 5);
    // `Plant A/**` reaches the valve's tag without naming it: that does not stand in the way
    let o = change(&a, "DELETE", &format!("{valve}?recursive=true"), None, StatusCode::OK).await;
    assert_eq!(o["action"], "group.delete");
    assert_eq!(o["data"]["deleted"], json!({"path": "Valve", "tags": 1, "groups": 0, "write_grants": 0}));
    assert_eq!(tag_names(&d), ["LEVEL", "Pump.Speed", "Pump.Run", "Pump.Motor.Temp"]);
    assert_eq!(get(&a, &format!("{DEV}/groups")).await["total"], 2);
    // an empty group goes without the choice
    change(&a, "POST", &format!("{DEV}/groups"), Some(json!({"path": "Spare"})), StatusCode::CREATED).await;
    change(&a, "DELETE", &format!("{DEV}/groups/Spare"), None, StatusCode::OK).await;
    change(&a, "DELETE", &format!("{DEV}/groups/Spare"), None, StatusCode::NOT_FOUND).await;
    assert!(file(&d)["channels"][0]["devices"][0].get("groups").is_none());
    std::fs::remove_dir_all(&d).unwrap();
}

#[tokio::test]
async fn a_group_route_is_not_mistaken_for_another_route_of_the_device() {
    let (d, a) = setup("routes");
    let groups = format!("{DEV}/groups");
    // groups named like the device's own suffixes
    for name in ["values", "tags", "status", "plan", "browse", "identity"] {
        change(&a, "POST", &groups, Some(json!({"path": name})), StatusCode::CREATED).await;
        let one = get(&a, &format!("{groups}/{name}")).await;
        assert_eq!(one["group"]["path"], name, "{one}");
    }
    change(&a, "POST", &groups, Some(json!({"path": "tags.values"})), StatusCode::CREATED).await;
    assert_eq!(get(&a, &format!("{groups}/tags.values")).await["group"]["parent"], "tags");
    change(
        &a,
        "PATCH",
        &format!("{groups}/values"),
        Some(json!({"description": "not the values route"})),
        StatusCode::OK,
    )
    .await;
    change(&a, "DELETE", &format!("{groups}/tags"), None, StatusCode::CONFLICT).await;
    change(&a, "DELETE", &format!("{groups}/tags?recursive=true"), None, StatusCode::OK).await;
    // the device's own routes are what they were
    assert_eq!(get(&a, &format!("{DEV}/values")).await["LEVEL"]["value"], 1);
    assert_eq!(get(&a, &format!("{DEV}/tags")).await["total"], 5);
    assert_eq!(get(&a, &format!("{DEV}/tags/Pump.Speed")).await["tag"]["address"], "2");
    // a device that is itself named `groups` is a device, with tags and groups of its own
    let other = "/api/v1/devices/Plant A/groups";
    assert_eq!(get(&a, other).await["device"]["host"], "192.0.2.2");
    assert_eq!(get(&a, &format!("{other}/tags")).await["total"], 1);
    assert_eq!(get(&a, &format!("{other}/groups")).await["total"], 0);
    change(&a, "POST", &format!("{other}/groups"), Some(json!({"path": "groups"})), StatusCode::CREATED).await;
    assert_eq!(get(&a, &format!("{other}/groups/groups")).await["group"]["explicit"], true);
    std::fs::remove_dir_all(&d).unwrap();
}

#[tokio::test]
async fn a_device_put_or_patch_carries_its_group_objects() {
    let (d, a) = setup("device");
    change(
        &a,
        "POST",
        &format!("{DEV}/groups"),
        Some(json!({"path": "Spare", "description": "s"})),
        StatusCode::CREATED,
    )
    .await;
    // a merge patch of another field leaves them alone
    change(&a, "PATCH", DEV, Some(json!({"scan_ms": 2000})), StatusCode::OK).await;
    assert_eq!(get(&a, DEV).await["device"]["groups"], json!([{"path": "Spare", "description": "s"}]));
    // a patch can set the list; what the project file refuses is refused here too
    change(&a, "PATCH", DEV, Some(json!({"groups": [{"path": "Spare"}, {"path": "More"}]})), StatusCode::OK).await;
    assert_eq!(get(&a, &format!("{DEV}/groups")).await["total"], 5);
    let r =
        change(&a, "PATCH", DEV, Some(json!({"groups": [{"path": "LEVEL"}]})), StatusCode::UNPROCESSABLE_ENTITY).await;
    assert!(r.to_string().contains("both a tag and a tag group"), "{r}");
    // a tag cannot be created or renamed onto a group object, or below... a tag is not a group
    let r = change(
        &a,
        "POST",
        &format!("{DEV}/tags"),
        Some(json!({"name": "More", "address": "9", "dtype": "bool"})),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert!(r.to_string().contains("both a tag and a tag group"), "{r}");
    // a tag made inside an empty group is in it
    change(
        &a,
        "POST",
        &format!("{DEV}/tags"),
        Some(json!({"name": "More.Flow", "address": "9", "dtype": "float32"})),
        StatusCode::CREATED,
    )
    .await;
    let more = get(&a, &format!("{DEV}/groups/More")).await;
    assert_eq!((more["group"]["tags"].clone(), more["group"]["explicit"].clone()), (json!(1), json!(true)));
    std::fs::remove_dir_all(&d).unwrap();
}
