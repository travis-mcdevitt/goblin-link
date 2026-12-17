use super::{
    annex::{inspect, Size},
    decoder::PROBE,
    *,
};
use std::{os::unix::fs::PermissionsExt, path::Path};
#[path = "../../../../tools/live_video_pattern.rs"]
mod pattern;
use pattern::{generate, FFMPEG};

impl Frame {
    pub(crate) fn synthetic_picture() -> Arc<Self> {
        let mut picture = Frame {
            w: 2,
            h: 2,
            yuv: vec![140, 140, 140, 140, 96, 164],
            matte: None,
        };
        picture.matte = matte::Matte::default().update(&picture);
        Arc::new(picture)
    }
}

#[test]
fn buffered_pictures_cannot_override_source_loss() {
    let (tx, view) = watch::channel(View::Starting);
    let mut receiver = Receiver {
        _stop: oneshot::channel().0,
        view,
        shown: View::Starting,
        source_lost: false,
    };
    let picture = || View::Live(Frame::synthetic_picture());
    tx.send_replace(picture());
    assert!(receiver.changed() && receiver.frame().is_some());
    receiver.observe(Some(VideoState::Unavailable));
    assert!(receiver.unavailable() && receiver.frame().is_none());
    tx.send_replace(picture());
    assert!(receiver.changed());
    receiver.observe(None);
    assert!(receiver.frame().is_none());
    receiver.observe(Some(VideoState::Live));
    assert!(receiver.frame().is_some());
    tx.send_replace(View::Unavailable);
    assert!(receiver.changed());
    receiver.observe(Some(VideoState::Live));
    assert!(receiver.frame().is_none());
}

#[test]
fn annex_bounds() {
    let info = inspect(PROBE).unwrap();
    assert!(info.idr);
    assert_eq!(info.size, Some(Size(448, 768)));
    for n in 0..PROBE.len() {
        let _ = inspect(&PROBE[..n]);
    }
    assert!(inspect(&[0, 0, 1, 0x67, 66, 0, 0, 0, 0, 0, 0, 0]).is_none());
    assert!(inspect(&[0, 0, 1, 0x65, 1].repeat(257)).is_none());
    assert!(inspect(&[0, 0, 1, 0x65, 1].repeat(256)).is_some());
    assert!(inspect(&[0, 0, 1, 0x65, 1, 0, 0, 1, 0x41, 1]).is_none());
}

async fn start(
    decoder: Decoder,
) -> (
    UnixStream,
    watch::Receiver<View>,
    tokio::task::JoinHandle<io::Result<()>>,
) {
    let (mut sender, socket) = UnixStream::pair().unwrap();
    let (tx, rx) = watch::channel(View::Starting);
    let handle = tokio::spawn(async move { display(socket, decoder, &tx).await });
    assert_eq!(sender.read_u8().await.unwrap(), b'R');
    (sender, rx, handle)
}
async fn send(sender: &mut UnixStream, unit: &[u8]) {
    sender.write_u32(unit.len() as u32).await.unwrap();
    sender.write_all(unit).await.unwrap();
}
fn fixture(script: &str) -> (tempfile::TempDir, Decoder) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("decoder");
    std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    (dir, Decoder { path, modern: true })
}

#[tokio::test]
async fn no_decoder_or_invalid_framing() {
    assert!(Decoder::check(Path::new("/missing-decoder"))
        .await
        .is_none());
    let (_dir, decoder) = fixture("printf garbage");
    assert!(Decoder::check(&decoder.path).await.is_none());
    for len in [0, MAX_UNIT as u32 + 1] {
        let (mut sender, _, worker) = start(decoder.clone()).await;
        sender.write_u32(len).await.unwrap();
        assert_eq!(
            worker.await.unwrap().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}

#[tokio::test]
async fn crash_and_garbage_retry_once_then_stop() {
    for script in ["exit 1", "printf 'garbage\\n'"] {
        let (_dir, decoder) = fixture(script);
        let (mut sender, view, worker) = start(decoder).await;
        send(&mut sender, PROBE).await;
        assert_eq!(
            timeout(Duration::from_millis(250), sender.read_u8())
                .await
                .unwrap()
                .unwrap(),
            b'K'
        );
        assert!(matches!(*view.borrow(), View::Unavailable));
        send(&mut sender, PROBE).await;
        timeout(Duration::from_millis(250), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn blocked_child_is_stopped_and_cancellation_does_not_wait() {
    let (_dir, decoder) = fixture("exec sleep 20");
    let (mut sender, view, worker) = start(decoder).await;
    for _ in 0..15 {
        send(&mut sender, PROBE).await;
        sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        timeout(Duration::from_millis(1800), sender.read_u8())
            .await
            .unwrap()
            .unwrap(),
        b'K'
    );
    assert!(matches!(*view.borrow(), View::Unavailable));
    send(&mut sender, PROBE).await;
    sleep(Duration::from_millis(25)).await;
    worker.abort();
    assert!(timeout(Duration::from_millis(100), worker)
        .await
        .unwrap()
        .unwrap_err()
        .is_cancelled());
}

#[tokio::test]
async fn fresh_keyframe_confirms_recovery_without_restarting_decoder() {
    // Simulate one decoder that returns one picture per complete probe.
    let (_dir, decoder) = fixture(&format!(
        "printf 'YUV4MPEG2 W448 H768 C420\\n'\n\
         for n in 1 2; do\n\
           head -c {} >/dev/null\n\
           printf 'FRAME\\n'\n\
           head -c 516096 /dev/zero\n\
         done\nexec sleep 10",
        PROBE.len()
    ));
    let (mut sender, _view, worker) = start(decoder).await;
    for _ in 0..2 {
        send(&mut sender, PROBE).await;
        let ack = timeout(Duration::from_millis(750), sender.read_u8()).await;
        assert_eq!(
            ack.expect("missing keyframe acknowledgement").unwrap(),
            b'L'
        );
    }
    drop(sender);
    assert!(worker.await.unwrap().is_err());
}

#[tokio::test]
async fn late_picture_does_not_extend_the_two_second_input_gap() {
    // A buffered picture can surface well after the last complete input.
    let (_dir, decoder) = fixture(
        "sleep 0.35\nprintf 'YUV4MPEG2 W448 H768 C420\\nFRAME\\n'\nhead -c 516096 /dev/zero\nexec sleep 10",
    );
    let (mut sender, view, worker) = start(decoder).await;
    let sent = Instant::now();
    send(&mut sender, PROBE).await;
    // A partial length must neither restart the timer nor block the fallback.
    sender.write_u8(0).await.unwrap();
    assert_eq!(
        timeout(Duration::from_secs(1), sender.read_u8())
            .await
            .unwrap()
            .unwrap(),
        b'L'
    );
    assert!(matches!(*view.borrow(), View::Live(_)));
    let key = tokio::time::timeout_at(sent + Duration::from_secs(2), sender.read_u8()).await;
    assert_eq!(key.expect("missed avatar deadline").unwrap(), b'K');
    assert!(matches!(*view.borrow(), View::Unavailable));
    assert!(sent.elapsed() <= Duration::from_secs(2));
    drop(sender);
    assert!(worker.await.unwrap().is_err());
}

#[tokio::test]
#[ignore = "requires the synthetic simulator FFmpeg"]
async fn real_decode_gap_and_resize() {
    let decoder = Decoder::check(Path::new(FFMPEG)).await.unwrap();
    assert!(Decoder {
        modern: false,
        ..decoder.clone()
    }
    .start(Size(448, 768))
    .unwrap()
    .probe()
    .await
    .is_some());
    for bad in ["800x480", "768x528"] {
        assert!(inspect(&generate(bad, "1").await[0]).is_none());
    }
    let (mut sender, mut view, worker) = start(decoder).await;
    for _ in 0..4 {
        send(&mut sender, PROBE).await;
    }
    let last_sent = Instant::now();
    send(&mut sender, PROBE).await;
    assert_eq!(timeout(GAP, sender.read_u8()).await.unwrap().unwrap(), b'L');
    let View::Live(frame) = view.borrow().clone() else {
        panic!("no frame")
    };
    assert_eq!(frame.size(), (448, 768));
    let rgb = frame.rgb();
    assert!(rgb[0] > 245);
    assert_eq!(frame.matte.unwrap(), rgb[..3]);
    // Repeated probes may each acknowledge another decoded keyframe.
    // The original input deadline still covers all of them.
    loop {
        let ack = tokio::time::timeout_at(last_sent + Duration::from_secs(2), sender.read_u8())
            .await
            .unwrap()
            .unwrap();
        if ack == b'K' {
            break;
        }
        assert_eq!(ack, b'L');
    }
    assert!(matches!(*view.borrow_and_update(), View::Unavailable));
    for size in ["320x240", "448x768"] {
        for unit in generate(size, "8").await {
            send(&mut sender, &unit).await;
        }
        assert_eq!(timeout(GAP, sender.read_u8()).await.unwrap().unwrap(), b'L');
        let View::Live(frame) = view.borrow_and_update().clone() else {
            panic!("no frame")
        };
        assert_eq!(format!("{}x{}", frame.w, frame.h), size);
    }
    drop(sender);
    assert!(timeout(Duration::from_millis(250), worker)
        .await
        .unwrap()
        .unwrap()
        .is_err());
}

#[tokio::test]
#[ignore = "60 s paced software decode with the synthetic simulator FFmpeg"]
async fn paced_decode() {
    use std::{cell::RefCell, collections::VecDeque};
    let decoder = Decoder::check(Path::new(FFMPEG)).await.unwrap();
    const N: usize = 1500;
    let units = generate("448x768", "1500").await;
    assert_eq!(units.len(), N);
    let (mut sender, mut view, worker) = start(decoder).await;
    let times = RefCell::new(VecDeque::new());
    let mut delays = Vec::new();
    let started = Instant::now();
    let push = async {
        for (i, unit) in units.iter().enumerate() {
            sleep_until(started + Duration::from_millis(i as u64 * 40)).await;
            times.borrow_mut().push_back(Instant::now());
            send(&mut sender, unit).await;
        }
        // Advance the Annex B parser past the final slice.
        sleep_until(started + Duration::from_secs(60)).await;
        send(&mut sender, PROBE).await;
    };
    let drain = async {
        while delays.len() < N {
            if !matches!(
                timeout(Duration::from_millis(500), view.changed()).await,
                Ok(Ok(()))
            ) {
                break;
            }
            assert!(matches!(*view.borrow_and_update(), View::Live(_)));
            delays.push(
                times
                    .borrow_mut()
                    .pop_front()
                    .unwrap()
                    .elapsed()
                    .as_micros(),
            );
        }
    };
    tokio::join!(push, drain);
    worker.abort();
    delays.sort_unstable();
    let p95 = delays[delays.len() * 95 / 100];
    eprintln!(
        "{} frames, {} bit/s, p95 {p95} us",
        delays.len(),
        units.iter().map(Vec::len).sum::<usize>() * 8 / 60
    );
    assert!(delays.len() >= 1485);
    assert!(p95 <= 120_000);
}

// Run alone in the throwaway container. Include FFmpeg as well as the UI worker.
fn rss_kib() -> u64 {
    use std::collections::HashSet;
    let parent = std::process::id();
    let mut children = HashSet::new();
    // The test and its Tokio runtime run on a harness thread. Linux lists a
    // child under the task that spawned it, not necessarily the process leader.
    for task in std::fs::read_dir("/proc/self/task").unwrap() {
        let file = task.unwrap().path().join("children");
        if let Ok(list) = std::fs::read_to_string(file) {
            children.extend(list.split_whitespace().map(|s| s.parse::<u32>().unwrap()));
        }
    }
    assert_eq!(children.len(), 1, "expected one running FFmpeg child");
    let child = *children.iter().next().unwrap();
    let executable = std::fs::read_link(format!("/proc/{child}/exe")).unwrap();
    assert_eq!(executable.file_name().unwrap(), "ffmpeg");
    [parent, child]
        .into_iter()
        .map(|pid| {
            let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
            let rss = status.lines().find(|s| s.starts_with("VmRSS:")).unwrap();
            rss.split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u64>()
                .unwrap()
        })
        .sum()
}

#[tokio::test]
#[ignore = "10 minute memory check, explicit isolated invocation only"]
async fn decoder_soak() {
    let decoder = Decoder::check(Path::new(FFMPEG)).await.unwrap();
    let units = generate("448x768", "125").await;
    let (mut sender, mut view, worker) = start(decoder).await;
    let mut baseline = 0;
    let mut peak = 0;
    let mut frames = 0;
    let start = Instant::now();
    for i in 0..15251 {
        sleep_until(start + Duration::from_millis(i as u64 * 40)).await;
        // The real relay reads acknowledgments throughout the call. Leaving
        // them queued here would eventually block the simulated display.
        let mut feedback = [0; 64];
        match sender.try_read(&mut feedback) {
            Ok(n) => assert!(n > 0 && feedback[..n].iter().all(|&b| b == b'L')),
            Err(e) => assert_eq!(e.kind(), io::ErrorKind::WouldBlock),
        }
        send(&mut sender, &units[i % units.len()]).await;
        if view.has_changed().unwrap() {
            assert!(matches!(*view.borrow_and_update(), View::Live(_)));
            frames += 1;
        }
        if i >= 250 && i % 250 == 0 {
            let rss = rss_kib();
            if i == 250 {
                baseline = rss
            }
            peak = peak.max(rss);
            if (i - 250) % 1500 == 0 {
                eprintln!(
                    "{} s after warmup, {rss} KiB RSS, {frames} pictures",
                    (i - 250) / 25
                );
            }
        }
    }
    worker.abort();
    eprintln!("Combined peak RSS growth {} KiB", peak - baseline);
    assert!(peak - baseline < 5120);
    assert!(frames >= 15098);
}

#[test]
#[ignore = "requires the synthetic simulator, desktop SDL and a live-video UI build"]
fn sdl_smoke() {
    assert!(std::process::Command::new("python3")
        .env(
            "EXPECTED_NOTES_COMMIT",
            option_env!("GOBLIN_TEST_NOTES_COMMIT").unwrap_or_default()
        )
        .args(["-B", "../../tools/sim-live-display.py"])
        .status()
        .unwrap()
        .success());
}

#[test]
#[cfg(target_os = "linux")]
fn decoder_is_reaped_when_the_call_runtime_exits() {
    // The display has its own current-thread runtime. After hang-up there
    // may never be another child or another poll to collect this one.
    let (_dir, decoder) = fixture(r#"echo $$ > "$0.pid"; exec sleep 20"#);
    let marker = decoder.path.with_extension("pid");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let pid = rt.block_on(async {
        let _stream = decoder.start(Size(448, 768)).unwrap();
        timeout(Duration::from_secs(1), async {
            loop {
                if let Some(pid) = std::fs::read_to_string(&marker)
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                {
                    assert!(Path::new("/proc").join(pid.to_string()).exists());
                    return pid;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap()
    });
    drop(rt);
    let child = Path::new("/proc").join(pid.to_string());
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    while child.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!child.exists(), "decoder still present after runtime exit");
}
