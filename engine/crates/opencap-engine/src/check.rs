//! `check`: validate config, print the block plan and estimated cycle time per site.
//! Same output as Python's `opencap check` (src/opencap/core/check.py), line for line.

use std::collections::BTreeMap;
use std::path::Path;

use opencap_core::config::{load_config, ConfigError};
use opencap_core::driver::DriverFactory;
use opencap_core::pyfmt::{py_fixed, py_percent0};
use opencap_core::registry::{device_plan_json, DevicePlan, Registry};
use serde_json::{json, Value};

const MAX_WARNINGS_SHOWN: usize = 15;

fn fmt_rates(dp: &DevicePlan) -> String {
    let parts: Vec<String> = dp
        .groups
        .iter()
        .map(|g| if g.rate_ms % 1000 == 0 { format!("{}s", g.rate_ms / 1000) } else { format!("{}ms", g.rate_ms) })
        .collect();
    if parts.is_empty() {
        "-".into()
    } else {
        parts.join(",")
    }
}

fn trunc(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Returns the process exit code: 0 = config valid, 1 = config invalid. Lines go to `out`,
/// errors to `err`.
pub fn run_check(
    config_dir: &Path,
    site: Option<&str>,
    verbose: bool,
    factory: &DriverFactory,
    out: &mut dyn FnMut(String),
    err: &mut dyn FnMut(String),
) -> i32 {
    let loaded = match load_config(config_dir) {
        Ok(l) => l,
        Err(ConfigError::NotFound(e)) => {
            err(format!("config error: {e}"));
            return 1;
        }
        Err(ConfigError::Invalid(e)) => {
            err(format!("config invalid:\n{e}"));
            return 1;
        }
    };
    let mut channels = loaded.channels.clone();
    if let Some(site) = site {
        channels.retain(|c| c.name == site);
        if channels.is_empty() {
            err(format!("no channel named {}", opencap_core::pyfmt::py_repr_str(site)));
            return 1;
        }
    }
    let rtt = loaded.poller.check.est_rtt_ms;
    let registry = Registry::build(&channels, factory);

    let header = format!(
        "{:<44} {:<13} {:>5} {:>4} {:<9} {:>4} {:>4} {:>8} {:>6}",
        "SITE / DEVICE", "DRIVER", "TAGS", "BAD", "RATES", "BLK", "REQ", "CYCLE", "LOAD"
    );
    out(header.clone());
    out("-".repeat(header.chars().count()));

    let mut overloaded: Vec<String> = Vec::new();
    for channel in &channels {
        let mut site_req = 0usize;
        let mut site_load = 0.0f64;
        if !channel.enabled {
            out(format!("{}  (channel disabled)", channel.name));
            continue;
        }
        out(channel.name.clone());
        for device in &channel.devices {
            let dp = &registry.plans[&device.id];
            let label = format!("  {}{}", device.name, if device.enabled { "" } else { " (disabled)" });
            if let Some(e) = &dp.error {
                out(format!("{:<44} {:<13} {:>5}  -- no plan: {e}", label, device.driver, device.tags.len()));
                continue;
            }
            let load = dp.est_load(rtt);
            if device.enabled {
                site_req += dp.wire_requests();
                site_load += load;
            }
            out(format!(
                "{:<44} {:<13} {:>5} {:>4} {:<9} {:>4} {:>4} {:>6}ms {:>6}",
                trunc(&label, 44),
                device.driver,
                dp.enabled_tags(),
                dp.invalid().len(),
                fmt_rates(dp),
                dp.blocks(),
                dp.wire_requests(),
                py_fixed(dp.est_cycle_ms(rtt), 0),
                py_percent0(load)
            ));
            if verbose {
                for g in &dp.groups {
                    for block in &g.plan.blocks {
                        out(format!("      [{}ms] {}  <- {}", g.rate_ms, block.describe(), block.tags().join(", ")));
                    }
                }
                for (name, reason) in dp.invalid() {
                    out(format!("      bad_config {name}: {reason}"));
                }
            }
        }
        if channel.devices.len() > 1 {
            out(format!(
                "{:<44} {:<13} {:>5} {:>4} {:<9} {:>4} {:>4} {:>6}ms {:>6}",
                "  = site total",
                "",
                "",
                "",
                "",
                "",
                site_req,
                py_fixed(site_req as f64 * rtt, 0),
                py_percent0(site_load)
            ));
        }
        if site_load > 1.0 {
            overloaded.push(channel.name.clone());
        }
    }

    let plans: Vec<&DevicePlan> = registry.plans.values().map(|p| p.as_ref()).collect();
    let mut by_driver: BTreeMap<&str, usize> = BTreeMap::new();
    let mut planned: BTreeMap<&str, usize> = BTreeMap::new();
    for dp in &plans {
        *by_driver.entry(dp.device.driver.as_str()).or_default() += 1;
        if dp.ok() {
            *planned.entry(dp.device.driver.as_str()).or_default() += 1;
        }
    }
    out(String::new());
    out(format!(
        "channels: {}   devices: {}   excluded at import: {}",
        channels.len(),
        plans.len(),
        loaded.excluded.len()
    ));
    out(format!("assumed round trip per request: {} ms (poller.yaml check.est_rtt_ms)", py_fixed(rtt, 0)));
    for (driver, n) in &by_driver {
        out(format!(
            "  {:<13} devices {:>3}   with block plan {:>3}",
            driver,
            n,
            planned.get(driver).copied().unwrap_or(0)
        ));
    }
    out(format!(
        "blocks: {}   wire requests per full pass: {}   bad_config tags: {}",
        plans.iter().map(|dp| dp.blocks()).sum::<usize>(),
        plans.iter().map(|dp| dp.wire_requests()).sum::<usize>(),
        plans.iter().map(|dp| dp.invalid().len()).sum::<usize>()
    ));
    if !overloaded.is_empty() {
        out(format!("OVERLOAD (estimated load > 100%, cycles will overrun): {}", overloaded.join(", ")));
    }
    if !loaded.warnings.is_empty() {
        out(format!("\n{} config warning(s):", loaded.warnings.len()));
        for w in loaded.warnings.iter().take(MAX_WARNINGS_SHOWN) {
            out(format!("  - {w}"));
        }
        if loaded.warnings.len() > MAX_WARNINGS_SHOWN {
            out(format!("  … {} more", loaded.warnings.len() - MAX_WARNINGS_SHOWN));
        }
    }
    0
}

/// `GET /api/v1/project/validate`: the `check` numbers as JSON (Python `plan_report`/`check_report`).
/// A config that does not load answers `{"ok": false, "error", "errors"}`.
pub fn check_report(config_dir: &Path, site: Option<&str>, verbose: bool, factory: &DriverFactory) -> Value {
    let loaded = match load_config(config_dir) {
        Ok(l) => l,
        Err(ConfigError::NotFound(e)) => return json!({"ok": false, "error": e, "errors": [e]}),
        Err(ConfigError::Invalid(e)) => {
            let errors: Vec<&str> = e.lines().filter(|l| !l.trim().is_empty()).collect();
            return json!({"ok": false, "error": "config invalid", "errors": errors});
        }
    };
    let mut channels = loaded.channels.clone();
    if let Some(site) = site {
        channels.retain(|c| c.name == site);
        if channels.is_empty() {
            let e = format!("no channel named {}", opencap_core::pyfmt::py_repr_str(site));
            return json!({"ok": false, "error": e, "errors": [e]});
        }
    }
    let rtt = loaded.poller.check.est_rtt_ms;
    let registry = Registry::build(&channels, factory);
    let round = |v: f64, d: i32| {
        let k = 10f64.powi(d);
        (v * k).round() / k
    };
    let mut errors: Vec<String> = Vec::new();
    let mut overloaded: Vec<String> = Vec::new();
    let mut out_channels = Vec::new();
    for ch in &channels {
        let (mut req, mut load) = (0usize, 0.0f64);
        let mut devices = Vec::new();
        for dev in &ch.devices {
            let dp = &registry.plans[&dev.id];
            if let Some(e) = &dp.error {
                errors.push(format!("{}: {e}", dev.id));
            }
            let mut j = device_plan_json(dp, rtt);
            if !verbose {
                if let Some(o) = j.as_object_mut() {
                    o.remove("block_plan");
                    o.remove("invalid");
                }
            }
            devices.push(j);
            if dp.ok() && dev.enabled {
                req += dp.wire_requests();
                load += dp.est_load(rtt);
            }
        }
        let over = ch.enabled && load > 1.0;
        if over {
            overloaded.push(ch.name.clone());
        }
        out_channels.push(json!({"name": ch.name, "enabled": ch.enabled, "devices": devices, "wire_requests": req,
            "est_cycle_ms": round(req as f64 * rtt, 1), "load": round(load, 4), "overloaded": over}));
    }
    let plans: Vec<&DevicePlan> = registry.plans.values().map(|p| p.as_ref()).collect();
    let mut by_driver: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for dp in &plans {
        let e = by_driver.entry(dp.device.driver.as_str()).or_default();
        e.0 += 1;
        if dp.ok() {
            e.1 += 1;
        }
    }
    let by_driver: serde_json::Map<String, Value> =
        by_driver.into_iter().map(|(d, (n, p))| (d.to_string(), json!({"devices": n, "planned": p}))).collect();
    json!({
        "ok": errors.is_empty(), "errors": errors, "rtt_ms": rtt, "site": site, "channels": out_channels,
        "totals": {"channels": channels.len(), "devices": plans.len(), "excluded_at_import": loaded.excluded.len(),
            "blocks": plans.iter().map(|d| d.blocks()).sum::<usize>(),
            "wire_requests": plans.iter().map(|d| d.wire_requests()).sum::<usize>(),
            "bad_config": plans.iter().map(|d| d.invalid().len()).sum::<usize>(), "by_driver": by_driver},
        "overloaded": overloaded, "warnings": loaded.warnings,
    })
}

#[cfg(test)]
mod report_tests {
    use super::*;

    #[test]
    fn a_missing_or_unknown_site_is_reported_as_not_ok() {
        let dir = std::env::temp_dir().join(format!("opencap-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let factory = opencap_drivers::default_factory();
        let r = check_report(&dir, None, false, &factory);
        assert_eq!(r["ok"], false, "{r}");
        std::fs::write(dir.join("poller.yaml"), "instance: t\n").unwrap();
        std::fs::write(
            dir.join("devices.json"),
            r#"{"version":1,"channels":[{"name":"A","devices":[{"id":"A/S","channel":"A","name":"S","driver":"simulator","host":"192.0.2.1","port":502,"tags":[{"name":"T","address":"1","dtype":"int16"}]}]}]}"#,
        )
        .unwrap();
        let ok = check_report(&dir, None, false, &factory);
        assert_eq!((ok["ok"].clone(), ok["totals"]["devices"].clone()), (json!(true), json!(1)), "{ok}");
        assert!(ok["channels"][0]["devices"][0].get("block_plan").is_none());
        let verbose = check_report(&dir, None, true, &factory);
        assert!(verbose["channels"][0]["devices"][0].get("block_plan").is_some());
        let bad = check_report(&dir, Some("Nope"), false, &factory);
        assert_eq!((bad["ok"].clone(), bad["error"].clone()), (json!(false), json!("no channel named 'Nope'")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
