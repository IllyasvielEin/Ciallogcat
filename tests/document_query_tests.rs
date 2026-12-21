//! GUI loader and CLI must agree on document boundaries and identities.
#[path = "support/native_fixture.rs"]
mod fixture;
use ciallogcat::document::{MAX_RECORD_BYTES, load};
use fixture::*;
use serde_json::{Value, json};
use std::{fs, sync::atomic::AtomicBool};

fn compare(bytes: &[u8], valid: bool) {
    let s = Sandbox::new();
    let path = s.path("input");
    fs::write(&path, bytes).unwrap();
    let doc = load(bytes, 128 << 20, &AtomicBool::new(false));
    assert_eq!(doc.is_ok(), valid, "core loader");
    for cmd in ["query", "crashes", "index"] {
        let out = s.run(&[cmd, "--file", path.to_str().unwrap()]);
        assert_eq!(out.code == 0, valid, "{cmd}: {}", out.stderr);
        if !valid {
            assert_eq!(out.error()["error"]["code"], "invalid_source");
        }
    }
}
#[test]
fn malformed_envelopes_and_mixed_identities_are_rejected() {
    let valid = archive(&[row(3, "x", None), row(9, "y", None)], true);
    let lines: Vec<Value> = String::from_utf8(valid.clone())
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    compare(&valid, true);
    compare(&valid[..valid.len() - 1], true);
    for (i, pointer, v) in [
        (0, "/schema_version", json!(1)),
        (0, "/source/transport_format", json!("other")),
        (1, "/type", json!("unparsed")),
        (1, "/schema_version", json!(1)),
        (1, "/seq", json!(5)),
        (1, "/provenance/session_id", json!(header().artifact_id)),
        (1, "/provenance/segment", json!(2)),
        (1, "/level", json!("X")),
        (2, "/pid", Value::Null),
        (2, "/provenance/observed_unix_ms", json!(-1)),
        (3, "/artifact_id", json!(header().session_id)),
        (3, "/record_count", json!(1)),
        (3, "/last_seq", json!(10)),
        (3, "/finalized", json!(false)),
        (3, "/scope/kind", json!("filtered")),
        (3, "/capture/completeness", json!("complete")),
    ] {
        let mut bad = lines.clone();
        *bad[i].pointer_mut(pointer).unwrap() = v;
        compare(&bad.iter().flat_map(line).collect::<Vec<_>>(), false);
    }
    for bad in [
        vec![],
        b"{}\n".to_vec(),
        archive(&[], false),
        archive(&[row(1, "x", None)], false),
        [valid, b"{}\n".to_vec()].concat(),
    ] {
        compare(&bad, false);
    }
    compare(&archive(&[], true), true);
}
#[test]
fn large_fields_and_exact_line_limit_apply_to_every_envelope() {
    let good = archive(&[row(1, "value", None)], true);
    let mut lines: Vec<_> = good
        .split_inclusive(|&b| b == b'\n')
        .map(Vec::from)
        .collect();
    for i in 0..3 {
        let original = lines[i].clone();
        let n = MAX_RECORD_BYTES as usize;
        lines[i].pop();
        lines[i].resize(n - 1, b' ');
        lines[i].push(b'\n');
        compare(&lines.concat(), true);
        lines[i].insert(0, b' ');
        compare(&lines.concat(), false);
        lines[i] = original;
    }
}
#[test]
fn filtered_scope_may_be_sparse_but_cannot_invent_history() {
    let good = archive(&[row(2, "x", None), row(7, "y", None)], true);
    let mut lines: Vec<Value> = String::from_utf8(good)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    lines[3]["scope"] = json!({"kind":"filtered","filter":{"query":"x|y"},"source_first_seq":1,"source_last_seq":20,"source_record_count":16});
    compare(&lines.iter().flat_map(line).collect::<Vec<_>>(), true);
    lines[3]["scope"]["source_first_seq"] = json!(3);
    compare(&lines.iter().flat_map(line).collect::<Vec<_>>(), false);
}
