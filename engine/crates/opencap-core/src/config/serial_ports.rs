//! `overrides.yaml` `serial_ports`: the mapping of a KEPServerEX COM port to the place the serial line is
//! reached now (the port of `parse_port_mapping` and the loader step `_resolve_serial` of the Python engine).
//!
//! ```yaml
//! serial_ports:
//!   COM112: 192.0.2.50:4001            # raw TCP gateway (same as tcp://192.0.2.50:4001)
//!   COM7: rfc2217://192.0.2.51:4002    # RFC 2217 COM-port server
//!   COM3: /dev/ttyUSB0                 # local serial port on the opencap host
//! ```

use std::sync::OnceLock;

use regex::Regex;

use crate::pyfmt::py_repr_str;

/// Python `int()` on a decimal string: surrounding spaces, an optional sign, single `_` between digits.
fn py_int(text: &str) -> Option<i64> {
    let t = text.trim();
    let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
    let ok = !digits.is_empty()
        && !digits.starts_with('_')
        && !digits.ends_with('_')
        && !digits.contains("__")
        && digits.chars().all(|c| c.is_ascii_digit() || c == '_');
    if !ok {
        return None;
    }
    let cleaned: String = t.chars().filter(|c| *c != '_').collect();
    cleaned.parse().ok()
}

fn host_port(text: &str, original: &str) -> Result<(String, i64), String> {
    let o = py_repr_str(original);
    let Some((host, port_text)) = text.rsplit_once(':') else {
        return Err(format!("serial port mapping {o}: a network address needs a port (host:port)"));
    };
    let host = host.trim().trim_matches(['[', ']']).to_string();
    if host.is_empty() {
        return Err(format!("serial port mapping {o}: empty host"));
    }
    let Some(port) = py_int(port_text) else {
        return Err(format!("serial port mapping {o}: port {} is not a number", py_repr_str(port_text)));
    };
    if !(1..=65535).contains(&port) {
        return Err(format!("serial port mapping {o}: port {port} out of range 1..65535"));
    }
    Ok((host, port))
}

/// A mapping value -> (transport, host or device path, port): `192.0.2.50:4001` and `tcp://…` are `tcp`,
/// `rfc2217://host:port` is `rfc2217`, `/dev/ttyUSB0`, `COM3` and `serial:///dev/ttyS1` are `serial` (port 0).
pub fn parse_port_mapping(original: &str) -> Result<(&'static str, String, i64), String> {
    static SCHEME: OnceLock<Regex> = OnceLock::new();
    static COM: OnceLock<Regex> = OnceLock::new();
    let o = py_repr_str(original);
    let text = original.trim();
    if text.is_empty() {
        return Err(format!("serial port mapping {o}: empty"));
    }
    let scheme = SCHEME.get_or_init(|| Regex::new(r"(?i)^(?P<scheme>[a-z0-9]+)://(?P<rest>.*)$").expect("pattern"));
    if let Some(m) = scheme.captures(text) {
        let (scheme, rest) = (m["scheme"].to_lowercase(), m["rest"].trim());
        return match scheme.as_str() {
            "tcp" | "rfc2217" => {
                let (host, port) = host_port(rest, original)?;
                Ok((if scheme == "tcp" { "tcp" } else { "rfc2217" }, host, port))
            }
            "serial" => {
                if rest.is_empty() {
                    Err(format!("serial port mapping {o}: empty device path"))
                } else {
                    Ok(("serial", rest.to_string(), 0))
                }
            }
            other => Err(format!(
                "serial port mapping {o}: unknown scheme {} (use tcp://, rfc2217://, serial:// or a bare host:port / device path)",
                py_repr_str(other)
            )),
        };
    }
    let com = COM.get_or_init(|| Regex::new(r"(?i)^COM\d+$").expect("pattern"));
    if text.starts_with('/') || com.is_match(text) || text.starts_with("\\\\.\\") {
        return Ok(("serial", text.to_string(), 0));
    }
    let (host, port) = host_port(text, original)?;
    Ok(("tcp", host, port))
}

/// The mapping for a COM port name, case-insensitive: the key as written and its target.
pub fn find_mapping<'a>(
    ports: &'a indexmap::IndexMap<String, String>,
    com: Option<&str>,
) -> Option<(&'a str, &'a str)> {
    let wanted = com.map(|c| c.trim().to_uppercase()).filter(|c| !c.is_empty())?;
    ports.iter().find(|(k, _)| k.trim().to_uppercase() == wanted).map(|(k, v)| (k.as_str(), v.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_python_vectors_hold() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tests/conformance/serial_ports/port_mapping.json");
        let doc: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let cases = doc["cases"].as_array().unwrap();
        assert!(cases.len() > 20);
        for c in cases {
            let input = c["input"].as_str().unwrap();
            match parse_port_mapping(input) {
                Ok((t, h, p)) => assert_eq!(c["ok"], serde_json::json!([t, h, p]), "{input:?}"),
                Err(e) => assert_eq!(c["error"].as_str(), Some(e.as_str()), "{input:?}"),
            }
        }
    }

    #[test]
    fn ports_are_found_without_case() {
        let mut ports = indexmap::IndexMap::new();
        ports.insert("com112".to_string(), "192.0.2.50:4001".to_string());
        assert_eq!(find_mapping(&ports, Some(" COM112 ")), Some(("com112", "192.0.2.50:4001")));
        assert_eq!(find_mapping(&ports, Some("COM7")), None);
        assert_eq!(find_mapping(&ports, None), None);
        assert_eq!(find_mapping(&ports, Some("")), None);
    }
}
