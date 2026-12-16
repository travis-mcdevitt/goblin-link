//! Offline SDK qualification only. No daemon, device, or audio capture.
#[test]
#[ignore = "requires pinned SDK and synthetic speech tools under target/wake-sim"]
fn wake_assessment() {
    let status = std::process::Command::new("python3")
        .args(["-B", "../../tools/sim-wake.py"])
        .status()
        .expect("start the offline detector checks");
    assert!(status.success());
}
