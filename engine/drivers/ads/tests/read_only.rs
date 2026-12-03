//! The read-only guard (ADR-0008, ADR-0020, D-381). ADS has Write, WriteControl, ReadWrite (also used for symbol handles
//! and the sum commands) and device notifications; this driver must never send them. Three layers:
//!
//! 1. the codec can encode only commands 1 (ReadDeviceInfo), 2 (Read) and 4 (ReadState): the `Request` enum, the command
//!    ids and the frames it produces are checked;
//! 2. no source file names a write, a ReadWrite, a notification, a symbol handle or a sum command, and the one place
//!    that writes to the socket is in `conn.rs`, once;
//! 3. the engine and driver tests count at the simulator and the independent peer what arrived (`tests/sim.rs`,
//!    `tests/peer.rs`, the engine's `ads_e2e.rs`): a command other than 1, 2 and 4 fails them.

use std::path::Path;

use opencap_driver_ads::codec::{self, AmsAddr, NetId, Request};

fn sources() -> Vec<(String, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).expect("src") {
        let path = entry.expect("entry").path();
        if path.extension().is_some_and(|e| e == "rs") {
            out.push((
                path.file_name().unwrap().to_string_lossy().into_owned(),
                std::fs::read_to_string(&path).unwrap(),
            ));
        }
    }
    assert!(out.len() >= 8, "the driver's sources were not found");
    out
}

/// The code of a source file: comments and strings blanked, so that prose about Write does not trip the guard and a
/// forbidden call hidden in a string is not mistaken for text. Everything from `#[cfg(test)]` on is dropped: the unit
/// tests may name what the driver must not do.
fn code(src: &str) -> String {
    let src = src.split("#[cfg(test)]").next().unwrap_or(src);
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'/') => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '"' => {
                out.push('"');
                while let Some(n) = chars.next() {
                    match n {
                        '\\' => {
                            chars.next();
                        }
                        '"' => break,
                        _ => {}
                    }
                }
                out.push('"');
            }
            c => out.push(c),
        }
    }
    out
}

const FORBIDDEN: [&str; 21] = [
    "ReadWrite",
    "READ_WRITE",
    "WriteControl",
    "WRITE_CONTROL",
    "WriteCtrl",
    "AddNotification",
    "AddDeviceNotification",
    "DeleteNotification",
    "DeleteDeviceNotification",
    "NOTIFICATION",
    "Request::Write",
    "HNDBYNAME",
    "VALBYHND",
    "RELEASEHND",
    "SUMUP",
    "0xF003",
    "0xF005",
    "0xF006",
    "0xF080",
    ".write(",
    "write_vectored",
];

#[test]
fn no_source_names_a_write() {
    for (name, src) in sources() {
        let text = code(&src);
        for forbidden in FORBIDDEN {
            assert!(!text.contains(forbidden), "{name} names `{forbidden}`: the ADS driver is read-only");
        }
        // the sum commands are 0xF080 to 0xF086
        for n in 0xF081..=0xF086u32 {
            assert!(!text.to_ascii_lowercase().contains(&format!("0x{n:x}")), "{name} names the sum command {n:#x}");
        }
    }
}

#[test]
fn the_socket_is_written_only_from_conn_rs_and_only_once() {
    let mut found = Vec::new();
    for (name, src) in sources() {
        let n = code(&src).matches("write_all(").count();
        if n > 0 {
            found.push((name, n));
        }
    }
    assert_eq!(found, [("conn.rs".to_string(), 1)], "only conn.rs sends bytes, in one place");
    // and what it sends is an encoded request
    let (_, conn) = sources().into_iter().find(|(n, _)| n == "conn.rs").unwrap();
    assert!(code(&conn).contains("write_all(&frame)") && code(&conn).contains("encode_request("));
    for (name, src) in sources() {
        if name != "conn.rs" {
            let c = code(&src);
            assert!(!c.contains("TcpStream"), "{name} uses a socket directly");
        }
    }
}

#[test]
fn the_request_enum_has_three_reads() {
    let (_, codec_src) = sources().into_iter().find(|(n, _)| n == "codec.rs").unwrap();
    let text = code(&codec_src);
    let start = text.find("pub enum Request {").expect("the Request enum");
    let body = &text[start..];
    let body = &body[..body.find("\n}").expect("end of the enum")];
    let variants: Vec<String> = body
        .lines()
        .skip(1)
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.trim_end_matches(',').split(['{', ' ']).next().unwrap().to_string())
        .collect();
    assert_eq!(
        variants,
        ["ReadDeviceInfo", "Read", "ReadState"],
        "a request that is not a read was added to codec::Request"
    );
    // the command ids
    let at = text.find("pub fn command_id").expect("command_id");
    let ids = &text[at..at + text[at..].find("\n    }").expect("end of the function")];
    let numbers: Vec<u16> = ids
        .lines()
        .filter(|l| l.contains("=>"))
        .map(|l| l.split("=>").nth(1).unwrap().trim().trim_end_matches(',').parse().expect("a number"))
        .collect();
    assert_eq!(numbers, [1, 2, 4]);
}

fn addr(port: u16) -> AmsAddr {
    AmsAddr { net_id: NetId([10, 0, 0, 1, 1, 1]), port }
}

#[test]
fn every_frame_the_encoder_makes_is_command_1_2_or_4() {
    let mut requests = vec![Request::ReadDeviceInfo, Request::ReadState];
    let mut x = 0x1234_5678u32;
    for _ in 0..2000 {
        // a small deterministic generator: any group, offset and length
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let (group, offset, length) = (x, x.rotate_left(11), x.rotate_left(22));
        requests.push(Request::Read { group, offset, length });
    }
    for edge in [0, 1, 0xF003, 0xF005, 0xF006, 0xF080, 0xF081, u32::MAX] {
        requests.push(Request::Read { group: edge, offset: edge, length: edge });
    }
    for r in requests {
        let frame = codec::encode_request(addr(851), addr(32905), 1, &r);
        let command = u16::from_le_bytes([frame[22], frame[23]]);
        assert!([1, 2, 4].contains(&command), "{r:?} was encoded as command {command}");
        assert_eq!(command, r.command_id());
        let data_len = u32::from_le_bytes([frame[26], frame[27], frame[28], frame[29]]) as usize;
        assert_eq!(frame.len(), 38 + data_len);
        assert_eq!(data_len, if matches!(r, Request::Read { .. }) { 12 } else { 0 });
    }
}

#[test]
fn the_guard_sees_a_write() {
    // the scanner itself: a forbidden word is found in code and ignored in a comment, in a string and in unit tests
    assert!(code("let c = Command::WriteControl;").contains("WriteControl"));
    assert!(!code("// WriteControl\nlet a = 1;").contains("WriteControl"));
    assert!(!code(r#"let s = "ReadWrite";"#).contains("ReadWrite"));
    assert!(!code("fn a() {}\n#[cfg(test)]\nmod t { fn b() { ReadWrite } }").contains("ReadWrite"));
    assert!(code("s.write_all(&x)").contains("write_all("));
}
