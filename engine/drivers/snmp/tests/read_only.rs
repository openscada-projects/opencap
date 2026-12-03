//! The read-only guard (ADR-0008, ADR-0004 section 5, D-360). `snmp2` has a `set`; this driver must never call it.
//! The driver can reach the session only through `conn.rs`, so the test reads every source file of the crate and fails
//! when one names a write (a SET request, an inform, a trap), and checks that the session methods `conn.rs` calls are
//! the three reads and the v3 engine discovery, nothing else.

use std::path::Path;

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

/// The code of a source file: comments and strings blanked, so that prose about SET does not trip the guard and a
/// forbidden call hidden in a string is not mistaken for text.
fn code(src: &str) -> String {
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

#[test]
fn no_source_names_a_write() {
    for (name, src) in sources() {
        let text = code(&src);
        for forbidden in [
            ".set(",
            "build_set",
            "SetRequest",
            "MSG_SET",
            "InformRequest",
            "MSG_INFORM",
            "Trap",
            "build_trap",
            "build_inform",
        ] {
            assert!(!text.contains(forbidden), "{name} names `{forbidden}`: the SNMP driver is read-only");
        }
    }
}

#[test]
fn the_session_is_only_asked_to_read() {
    let (_, conn) = sources().into_iter().find(|(n, _)| n == "conn.rs").expect("conn.rs");
    let text = code(&conn);
    let mut called: Vec<String> = Vec::new();
    // `session.method(` on the local session (`self.session` is the Option that holds it)
    for (at, _) in text.match_indices("session.") {
        if text[..at].ends_with("self.") {
            continue;
        }
        let method: String =
            text[at + "session.".len()..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        if !called.contains(&method) {
            called.push(method);
        }
    }
    called.sort();
    assert_eq!(called, ["get_many", "getbulk", "getnext", "init"], "conn.rs calls other session methods");
    // and nothing outside conn.rs can reach a session
    for (name, src) in sources() {
        if name != "conn.rs" {
            assert!(!code(&src).contains("AsyncSession"), "{name} uses the session directly");
            assert!(!code(&src).contains("SyncSession"), "{name} uses a session directly");
        }
    }
}

#[test]
fn the_guard_sees_a_write() {
    // the scanner itself: a forbidden call is found in code and ignored in a comment and in a string
    assert!(code("session.set(&x);").contains(".set("));
    assert!(!code("// session.set(&x);\nlet a = 1;").contains(".set("));
    assert!(!code(r#"let s = "x.set(1)";"#).contains(".set("));
}
