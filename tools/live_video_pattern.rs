//! Synthetic Annex B access units for the UI and cross-process call tests.
//! Both test binaries run from their crate directory in the isolated runner.
pub const FFMPEG: &str = "../../target/live-sim/ffmpeg";

pub async fn generate(size: &str, n: &str) -> Vec<Vec<u8>> {
    let out = tokio::process::Command::new(FFMPEG)
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size={size}:rate=25"),
            "-frames:v",
            n,
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libx264",
            "-threads",
            "1",
            "-preset",
            "veryfast",
            "-profile:v",
            "baseline",
            "-tune",
            "zerolatency",
            "-g",
            "25",
            "-b:v",
            "1M",
            "-maxrate",
            "1M",
            "-bufsize",
            "1M",
            "-x264-params",
            "aud=1:slice-max-size=900",
            "-f",
            "h264",
            "pipe:1",
        ])
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut starts = out
        .stdout
        .windows(5)
        .enumerate()
        .filter_map(|(i, nal)| (nal == [0, 0, 0, 1, 9]).then_some(i))
        .collect::<Vec<_>>();
    starts.push(out.stdout.len());
    starts
        .windows(2)
        .map(|w| out.stdout[w[0]..w[1]].to_vec())
        .collect()
}
