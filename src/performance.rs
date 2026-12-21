//! Manual release measurements include layout, filtering and clipboard formatting.
use super::*;
use ui_test_support::*;
#[test]
#[ignore = "manual release measurement"]
fn measure_ui() {
    let mut h = Harness::new(0);
    let message = entry("2026-10-06 Network response 🚀: transferred 513 bytes");
    let count = 200_000;
    for i in 0..count {
        let row = if i % 250 == 0 {
            entry("Read timeout")
        } else {
            message.clone()
        };
        append(&mut h.app, row);
    }
    for query in ["", "timeout", "transferred"] {
        h.app.cfg.filter.query = query.into();
        let t = Instant::now();
        h.app.view.schedule(Duration::ZERO);
        h.settle();
        let filter = t.elapsed();
        let mut samples = Vec::new();
        for _ in 0..80 {
            let t = Instant::now();
            h.frame(vec![]);
            samples.push(t.elapsed());
        }
        samples.sort_unstable();
        println!(
            "{query:?} count {:?} filter+layout {:?} p50 {:?} p95 {:?}",
            h.app.view.matches.len(),
            filter,
            samples[40],
            samples[76]
        );
        assert_eq!(
            h.app.view.matches.len(),
            match query {
                "" => count,
                "timeout" => 800,
                _ => count - 800,
            }
        );
    }
}
#[test]
#[ignore = "manual release measurement"]
fn measure_selection_copy() {
    let mut h = Harness::new(40000);
    h.app.view.select_all();
    let started = Instant::now();
    h.app.copy_rows(&h.ctx, None);
    let scheduled = started.elapsed();
    wait(&h.ctx, &mut h.app, |a| a.view.copy.ready.is_some());
    let prepared = h.app.view.copy.ready.as_deref().unwrap();
    assert_eq!(prepared.lines().count(), 40000);
    println!(
        "schedule {:?} ready {:?} bytes {}",
        scheduled,
        started.elapsed(),
        prepared.len()
    );
}
