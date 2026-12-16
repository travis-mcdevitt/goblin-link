//! Run only the SDK's synthetic call and audio harnesses. No Bluetooth access.
use std::process::Command;

fn run(program: &str, args: &[&str]) -> String {
    let output = Command::new(format!("../../target/ble-sim/{program}"))
        .args(args)
        .output()
        .expect("see docs/ble-audio.md for SDK build instructions");
    let log = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{log}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    log.into_owned()
}

#[test]
#[ignore = "requires the pinned SDK harnesses under target/ble-sim"]
fn ble_assessment() {
    let calls = run("calls", &[]);
    println!("{calls}");
    assert!(calls.contains("failures 0"));
    let play = run("play", &[]);
    let feed = play
        .lines()
        .find(|line| line.starts_with("live feed:"))
        .expect("live feed summary");
    println!("{feed}");
    assert!(feed.contains("252 streams, 0 failed"));
    assert!(feed.contains("0 underruns, never past the depth"));
    assert!(play.contains("Opus: 50 packets decoded"));
    assert!(play.contains("PASS mg_play"));
    let flush = run("play", &["resync"]);
    println!("{flush}");
    for codec in ["SBC 16", "PCM 8", "LC3 16", "LC3 24", "Opus 16"] {
        assert!(flush.contains(&format!(
            "flush resync {codec} kHz: next reply bit-identical"
        )));
    }
    assert!(flush.lines().any(|line| line
        .starts_with("flush past the queue (live depth 100 ms): 2 flushes")
        && line.contains("queued 0")));
    assert!(flush.contains("PASS mg_play resync"));
}
