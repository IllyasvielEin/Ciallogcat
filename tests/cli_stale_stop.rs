//! The CLI only ever requests cooperative shutdown, even if given our own PID.
#[path = "support/native_fixture.rs"]
mod fixture;
use fixture::*;
use serde_json::{Value, json};
use std::{
    fs,
    time::{Duration, Instant},
};

fn stale(s: &Sandbox) -> Value {
    let mut info = s.publish(&[row(9, "ready", None)], false);
    info["updated_unix_ms"] = 0.into();
    s.status(&info);
    info
}

#[test]
fn stale_stop_times_out_and_only_leaves_a_cooperative_request() {
    let s = Sandbox::new();
    let info = stale(&s);
    let status = s.ok(&["status", "--session-dir", s.dir()]);
    assert_eq!(status["state"], "unknown");
    assert_eq!(status["stale"], true);
    let o = s.run(&["stop", "--session-dir", s.dir(), "--wait-secs=1"]);
    assert_eq!(o.code, 6);
    assert_eq!(o.error()["error"]["code"], "timeout");
    assert!(s.path("stop").is_file());
    assert!(!s.path("management-closure.json").exists());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(s.path("status.json")).unwrap()).unwrap(),
        info
    );
}

#[test]
fn worker_can_acknowledge_during_force_and_real_completion_wins() {
    let s = Sandbox::new();
    stale(&s);
    let status = std::thread::scope(|scope| {
        let stop =
            scope.spawn(|| s.ok(&["stop", "--session-dir", s.dir(), "--wait-secs=2", "--force"]));
        let until = Instant::now() + Duration::from_secs(1);
        while !s.path("stop").is_file() {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        }
        s.publish(&[row(9, "ready", None)], true);
        stop.join().unwrap()
    });
    assert_eq!(status["state"], "completed");
    assert!(!s.path("management-closure.json").exists());
    assert_eq!(status, s.ok(&["stop", "--session-dir", s.dir(), "--force"]));
}

#[test]
fn concurrent_force_is_first_writer_wins_and_never_invents_a_footer() {
    let s = Sandbox::new();
    let info = stale(&s);
    let force = || s.ok(&["stop", "--session-dir", s.dir(), "--force", "--wait-secs=1"]);
    let closed = std::thread::scope(|scope| {
        let other = scope.spawn(force);
        let closed = force();
        assert_eq!(closed, other.join().unwrap());
        closed
    });
    assert_eq!(closed["state"], "abandoned");
    assert_eq!(closed["worker_exit_confirmed"], false);
    assert_eq!(closed["visible_end"], info["visible_end"]);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(s.path("status.json")).unwrap()).unwrap(),
        info
    );
    s.publish(&[row(9, "ready", None), row(13, "late", None)], true);
    assert_eq!(force(), closed);
    let page = s.ok(&["query", "--session-dir", s.dir()]);
    assert_eq!(seqs(&page), [9]);
    assert_eq!(page["artifact_finalized"], false);
    assert_eq!(
        s.fail(&["get", "--session-dir", s.dir(), "--seq=13"]),
        "record_not_found"
    );
    let path = s.path("management-closure.json");
    let mut corrupt = closed.clone();
    corrupt["visible_end"]["seq"] = json!(99);
    fs::write(&path, line(&corrupt)).unwrap();
    assert_eq!(
        s.fail(&["query", "--session-dir", s.dir()]),
        "invalid_source"
    );
    fs::write(&path, "{").unwrap();
    assert_eq!(
        s.fail(&["status", "--session-dir", s.dir()]),
        "invalid_session"
    );
}

#[test]
fn inconsistent_status_and_partial_records_are_errors() {
    let s = Sandbox::new();
    let mut info = stale(&s);
    info["visible_end"]["offset"] = 1.into();
    s.status(&info);
    assert_eq!(
        s.fail(&["query", "--session-dir", s.dir()]),
        "invalid_session"
    );
    let mut info = stale(&s);
    let len = info["bytes"].as_u64().unwrap();
    for n in [len - 1, len + 1] {
        info["visible_end"]["offset"] = n.into();
        info["bytes"] = n.into();
        s.status(&info);
        assert_eq!(
            s.fail(&["query", "--session-dir", s.dir()]),
            "invalid_source"
        );
    }
    fs::write(s.path("status.json"), vec![b'x'; 131073]).unwrap();
    assert_eq!(
        s.fail(&["status", "--session-dir", s.dir()]),
        "invalid_session"
    );
}
