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

/// The one file that receives notifications (D-500): it may name a trap and an InformRequest, because it receives them and
/// answers an authenticated inform with a Response. Every other file is held to the old rule.
const RECEIVER: &str = "trap.rs";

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
            // the receiver names what it receives; everything that could build or send a request stays forbidden in it
            let receives = name == RECEIVER && ["InformRequest", "MSG_INFORM", "Trap"].contains(&forbidden);
            assert!(receives || !text.contains(forbidden), "{name} names `{forbidden}`: the SNMP driver is read-only");
        }
    }
}

/// D-500: the driver may send exactly one datagram that is not a GET, GETNEXT or GETBULK, the Response to an authenticated
/// InformRequest, and only `trap.rs` can send it. The test counts what could put a datagram on a socket.
#[test]
fn the_only_datagram_the_receiver_sends_is_the_response_to_an_inform() {
    let senders = ["send_to(", ".send(", "send_vectored(", "try_send"];
    for (name, src) in sources() {
        let text = code(&src);
        let count: usize = senders.iter().map(|s| text.matches(s).count()).sum();
        if name == RECEIVER {
            assert_eq!(count, 1, "{name}: exactly one place may send");
            // it sits in `acknowledge`, which takes bytes that `response_to_inform` made and is called from one place
            let at = text.find("send_to(").expect("send_to");
            let before = &text[..at];
            assert!(
                before.rfind("fn acknowledge").is_some_and(|f| !before[f..].contains("\nfn ")),
                "the send is not in acknowledge"
            );
            assert_eq!(text.matches("acknowledge(").count(), 2, "acknowledge is defined once and called once");
            // the PDU types the receiver names: the four it receives, the Response it answers with, nothing else
            for pdu in ["0xa0", "0xa1", "0xa3", "0xa5", "0xa8"] {
                assert!(
                    !text.contains(pdu),
                    "{name} names the PDU type {pdu}: it may name only 0xa2, 0xa4, 0xa6 and 0xa7"
                );
            }
            // the Response is made in one place, from the received bytes, by changing the PDU type of an inform
            assert_eq!(text.matches("PDU_RESPONSE").count(), 2, "the Response PDU type is defined and used once");
            assert!(text.contains("out[n.pdu_at] = PDU_RESPONSE"));
        } else {
            assert_eq!(count, 0, "{name} sends a datagram: only {RECEIVER} may, and only the response to an inform");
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
