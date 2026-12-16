mod av;
use super::*;
use std::sync::Mutex;

struct Fake<'a> {
    case: &'a str,
    calls: Mutex<Vec<String>>,
    tx: mpsc::Sender<CallCmd>,
}
impl Signal for Fake<'_> {
    async fn request(&self, route: &str, body: Option<Value>) -> Option<Value> {
        self.calls.lock().unwrap().push(route.into());
        match route {
            ENDPOINT => {
                assert!(body.is_none());
                if self.case == "denied" {
                    return None;
                }
                Some(
                    json!({"ok":true,"result":{"host":"media.example","port":4444,"vip_type":"HATCH"}}),
                )
            }
            JOIN => {
                let body = body.unwrap();
                assert_eq!(body["call_media_type"], "video");
                assert_eq!(body["proactive_greeting_enabled"], false);
                assert!(body.get("device_class").is_none());
                assert_eq!(body["thread_id"], "test");
                assert_eq!(body["device_id"], "local");
                assert!(body["payload_b64"].is_string());
                match self.case {
                    "cancel" => {
                        self.tx.send(CallCmd::End).await.unwrap();
                        std::future::pending().await
                    }
                    "timeout" => std::future::pending().await,
                    "malformed" => Some(json!({"ok":true,"result":{}})),
                    _ => Some(json!({"ok":true,"result":{"payload_b64":"simulated"}})),
                }
            }
            END => {
                let body = body.unwrap();
                assert!(body["call_id"].is_string());
                assert_eq!(body["thread_id"], "test");
                Some(json!({"ok":true,"result":{"ok":self.case!="ambiguous"}}))
            }
            _ => panic!("unexpected route"),
        }
    }
}

#[tokio::test]
async fn cleanup_is_once_and_fallback_requires_ack() {
    for case in [
        "decoder",
        "denied",
        "cancel",
        "timeout",
        "malformed",
        "ice",
        "ambiguous",
        "success",
    ] {
        let (tx, mut rx) = mpsc::channel(4);
        let signal = Fake {
            case,
            calls: Mutex::new(vec![]),
            tx,
        };
        let call = Call {
            signal: &signal,
            device: "local",
            thread: Some("test"),
            valid: &|| true,
            limit: Duration::from_millis(100),
        };
        let outcome = call
            .drive(
                &mut rx,
                false,
                async { (case != "decoder").then_some(()) },
                |(), _, _, _| async { (case == "success").then(|| "local_end".to_string()) },
            )
            .await;
        let calls = signal.calls.lock().unwrap();
        match case {
            "decoder" => assert!(calls.is_empty()),
            "denied" => assert_eq!(*calls, [ENDPOINT]),
            _ => assert_eq!(*calls, [ENDPOINT, JOIN, END]),
        }
        assert_eq!(
            outcome.is_some(),
            matches!(case, "ambiguous" | "cancel" | "success"),
            "{case}"
        );
    }
}

#[test]
fn capture_keeps_unsent_halves_in_order_and_bounds_delay() {
    let mut pcm = VecDeque::new();
    let block = |v: i16| {
        [
            v.to_le_bytes().repeat(480),
            (v + 1).to_le_bytes().repeat(480),
        ]
        .concat()
    };
    queue_capture(&mut pcm, &block(1));
    assert_eq!(mic_frame(&mut pcm, false), [1; 480]);
    for n in [3, 5, 7] {
        queue_capture(&mut pcm, &block(n));
    }
    for n in 2..=8 {
        assert_eq!(mic_frame(&mut pcm, false), [n; 480]);
    }
    assert_eq!(mic_frame(&mut pcm, false), [0; 480]);
    for n in [1, 3, 5, 7, 9] {
        queue_capture(&mut pcm, &block(n));
    }
    assert_eq!(pcm.len(), MAX_CAPTURE);
    assert_eq!(mic_frame(&mut pcm, false), [3; 480]);
    assert_eq!(mic_frame(&mut pcm, true), [0; 480]);
    assert!(pcm.is_empty());
    assert_eq!(mic_frame(&mut pcm, false), [0; 480]);
}

#[test]
fn continuous_quiet_playout_does_not_extend_the_echo_gate() {
    let mut audio = Audio::default();
    let start = Instant::now();
    // Keep the two-frame playout reserve full. Use a synthetic voiced
    // waveform, then uninterrupted nonzero packets with occasional peaks.
    let voice = (0..480)
        .map(|i| ((i as f32 * 0.06).sin() * 5000.) as i16)
        .collect::<Vec<_>>();
    let quiet = |i| match i % 3 {
        0 => vec![45; 480],
        1 => vec![300; 480], // exactly at the RMS threshold
        _ => {
            let mut noise = vec![100; 480];
            noise[100] = -5000; // a peak alone is not audible speech
            noise
        }
    };
    for i in 0..2 {
        audio.push(quiet(i), start);
    }
    for i in 0..120 {
        let now = start + i * TICK;
        let incoming = if (8..18).contains(&i) || i == 78 {
            voice.clone()
        } else {
            quiet(i)
        };
        audio.push(incoming, now);
        let played = audio.next(now);
        assert_eq!(played.len(), 960);
        // Speech reaches the speaker two ticks after arrival. Each final
        // voiced frame covers its own 20 ms plus the 300 ms echo tail.
        let voiced = (10..20).contains(&i) || i == 80;
        assert_eq!(pcm_rms(&played) > AUDIBLE_RMS, voiced);
        let gated = (10..35).contains(&i) || (80..96).contains(&i);
        assert_eq!(audio.speaking(now), gated, "tick {i}");
        if i == 19 || i == 80 {
            assert!(audio.speaking(now + Duration::from_millis(319)));
            assert!(!audio.speaking(now + Duration::from_millis(320)));
        }
    }
}

#[test]
fn silence_barge_and_playout_are_bounded() {
    let mut audio = Audio::default();
    let now = Instant::now();
    for _ in 0..32 {
        audio.push(vec![2000; 480], now);
    }
    assert_eq!(audio.pending.queued_samples(), 9600);
    assert_eq!(audio.next(now).len(), 960);
    assert!(audio.speaking(now));
    let mut pcm = VecDeque::from(vec![1; 960]);
    assert_eq!(mic_frame(&mut pcm, true), [0; 480]);
    assert_eq!(mic_frame(&mut pcm, false), [0; 480]);
    pcm.extend([123i16; 480]);
    assert_eq!(mic_frame(&mut pcm, false), [123; 480]);
    audio.barge(now);
    assert!(!audio.speaking(now));
    assert!(audio.next(now).is_empty());
    audio.push(vec![1000; 480], now + TICK);
    assert!(audio.pending.queued_samples() == 0);
    audio.push(vec![1000; 480], now + TICK + SETTLE);
    assert_eq!(audio.pending.queued_samples(), 480);
    audio.barge(now);
    for n in 1..150 {
        audio.push(vec![2000; 480], now + n * TICK);
    }
    assert!(audio.pending.queued_samples() == 0);
    audio.push(vec![2000; 480], now + 150 * TICK);
    assert_eq!(audio.pending.queued_samples(), 480);
}

#[test]
fn a_replaced_or_deleted_pairing_ends_direct_media() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("binding");
    std::fs::write(&path, []).unwrap();
    let original = Binding::at(path.clone()).unwrap();
    assert!(original.current());
    let replacement = d.path().join("new");
    std::fs::write(&replacement, []).unwrap();
    std::fs::rename(replacement, &path).unwrap();
    assert!(!original.current());
    let next = Binding::at(path.clone()).unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(!next.current());
}

#[tokio::test]
async fn slow_display_is_bounded_and_disconnect_does_not_block() {
    use muse_rtc::video::{Unit, MAX_UNIT};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixStream,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("video.sock");
    let (result, mut stream) = tokio::join!(Relay::open(&path), async {
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let mut s = UnixStream::connect(&path).await.unwrap();
        s.write_u8(b'R').await.unwrap();
        s
    });
    let mut r = result.unwrap();
    assert!(r.needs_key());
    let unit = |idr, n| Unit {
        bytes: vec![7; n],
        idr,
    };
    r.push(unit(false, 2));
    r.push(unit(true, 4));
    assert_eq!(stream.read_u32().await.unwrap(), 4);
    assert_eq!(stream.read_u32().await.unwrap(), 0x07070707);
    // Feedback for a buffered picture can cross a reset. A new keyframe
    // must be accepted and acknowledged before we report live again.
    stream.write_all(b"KL").await.unwrap();
    timeout(Duration::from_secs(1), async {
        while !r.needs_key() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!r.live(), "old picture revived a reset stream");
    r.push(unit(true, 4));
    assert_eq!(stream.read_u32().await.unwrap(), 4);
    assert_eq!(stream.read_u32().await.unwrap(), 0x07070707);
    assert!(!r.live());
    stream.write_u8(b'L').await.unwrap();
    timeout(Duration::from_secs(1), async {
        while !r.live() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    for _ in 0..3 {
        r.push(unit(true, MAX_UNIT));
    }
    assert!(r.needs_key());
    drop(stream);
    tokio::task::yield_now().await;
    assert!(!r.live());
}

#[tokio::test]
async fn dial_can_be_muted_or_cancelled_before_noise_is_ready() {
    let (tx, mut rx) = mpsc::channel(2);
    tx.send(CallCmd::Mute(true)).await.unwrap();
    let (_, muted) = dial(std::future::ready(()), &mut rx).await.unwrap();
    assert!(muted);
    tx.send(CallCmd::End).await.unwrap();
    assert!(timeout(
        Duration::from_millis(100),
        dial(std::future::pending::<()>(), &mut rx)
    )
    .await
    .unwrap()
    .is_none());
}

struct SyntheticPeer {
    events: mpsc::Receiver<Event>,
    sent: mpsc::Sender<bool>,
}
impl Duplex for SyntheticPeer {
    async fn receive(&mut self) -> Option<Event> {
        self.events.recv().await
    }
    async fn send(
        &mut self,
        samples: &[i16; 480],
        valid: &(dyn Fn() -> bool + Sync),
    ) -> Option<()> {
        assert!(valid());
        self.sent.try_send(samples.iter().any(|s| *s != 0)).unwrap();
        Some(())
    }
    fn needs_keyframe(&self) -> bool {
        false
    }
    async fn request_keyframe(&mut self) -> Option<()> {
        Some(())
    }
}

struct Observe;
impl CallObserver for Observe {
    fn phase(&self, _: Phase, _: bool, _: f64) {}
    fn caption(&self, _: bool, _: &str, _: bool) {
        panic!("direct calls have no captions")
    }
}

fn recording_speaker(output: &std::path::Path) -> Output {
    use std::process::{Command, Stdio};
    let target = output.to_owned();
    Output(Some(Speaker::with_spawn(move || {
        let sink = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&target)
            .ok()?;
        Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(sink)
            .spawn()
            .ok()
    })))
}

#[tokio::test]
async fn stalled_then_closed_display_keeps_both_audio_directions_and_controls() {
    exercise_audio(false).await;
}

#[tokio::test]
async fn recorder_eof_after_reply_ends_media_and_cleans_up_once() {
    exercise_audio(true).await;
}

async fn exercise_audio(recorder_eof: bool) {
    use tokio::{io::AsyncWriteExt, net::UnixStream};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("video.sock");
    let (result, display) = tokio::join!(Relay::open(&path), async {
        let mut viewer = UnixStream::connect(&path).await.unwrap();
        viewer.write_u8(b'R').await.unwrap();
        viewer
    });
    let relay = result.unwrap();
    let output = dir.path().join("pcm");
    let speaker = recording_speaker(&output);
    let (tx, mut cmds) = mpsc::channel(4);
    let signal = Fake {
        case: "success",
        calls: Mutex::new(vec![]),
        tx: tx.clone(),
    };
    let call = Call {
        signal: &signal,
        device: "local",
        thread: Some("test"),
        valid: &|| true,
        limit: Duration::from_secs(1),
    };
    let (mic_tx, mic) = mpsc::channel(CAPTURE_BLOCKS);
    let (sent, mut outgoing) = mpsc::channel(32);
    let (inbound, events) = mpsc::channel(32);
    let peer = SyntheticPeer { events, sent };
    let session = call.drive(
        &mut cmds,
        false,
        async { Some(relay) },
        |relay, _, _, control| async move {
            Some(pump(peer, relay, control, mic, speaker, &Observe, &|| true).await)
        },
    );
    let controls = async {
        let capture = |sample: i16| {
            mic_tx
                .try_send(sample.to_le_bytes().repeat(super::super::FRAME_SAMPLES))
                .unwrap();
        };
        // The display is connected and never reads. Fill its entire byte budget.
        for _ in 0..6 {
            inbound
                .send(Event::Video(muse_rtc::video::Unit {
                    bytes: vec![1; muse_rtc::video::MAX_UNIT],
                    idr: true,
                }))
                .await
                .unwrap();
        }
        assert_eq!(outgoing.recv().await, Some(false));
        capture(5000);
        assert_eq!(outgoing.recv().await, Some(true));
        tx.send(CallCmd::Mute(true)).await.unwrap();
        for _ in 0..3 {
            assert_eq!(outgoing.recv().await, Some(false));
        }
        drop(display);
        // The recorder finished a burst while muted, before the next tick.
        // Nothing from it can survive unmute, even if it filled the channel.
        for _ in 0..CAPTURE_BLOCKS {
            capture(7000);
        }
        tx.send(CallCmd::Mute(false)).await.unwrap();
        assert_eq!(outgoing.recv().await, Some(false));
        assert_eq!(outgoing.recv().await, Some(false));
        capture(5000);
        assert_eq!(outgoing.recv().await, Some(true));
        for _ in 0..20 {
            inbound.send(Event::Audio(vec![5000; 480])).await.unwrap();
        }
        while !output.metadata().is_ok_and(|m| m.len() >= 960) {
            assert_eq!(outgoing.recv().await, Some(false));
        }
        // Discard queued speaker echo on interrupt, too.
        for _ in 0..CAPTURE_BLOCKS {
            capture(8000);
        }
        let barge = Instant::now();
        tx.send(CallCmd::BargeIn).await.unwrap();
        assert_eq!(outgoing.recv().await, Some(false));
        capture(5000);
        capture(5000);
        assert_eq!(outgoing.recv().await, Some(true));
        assert!(barge.elapsed() < Duration::from_millis(100));
        let after = output.metadata().unwrap().len();
        for _ in 0..3 {
            assert_eq!(outgoing.recv().await, Some(true));
        }
        assert_eq!(after, output.metadata().unwrap().len());
        let end = Instant::now();
        if recorder_eof {
            // EOF closes the capture channel while the peer is still up.
            drop(mic_tx);
        } else {
            tx.send(CallCmd::End).await.unwrap();
        }
        end
    };
    let (reason, end) = timeout(Duration::from_secs(3), async {
        tokio::join!(session, controls)
    })
    .await
    .unwrap();
    let expected = if recorder_eof {
        "Microphone stopped"
    } else {
        "local_end"
    };
    assert_eq!(reason.as_deref(), Some(expected));
    assert!(outgoing.is_closed());
    assert!(end.elapsed() < Duration::from_secs(1));
    assert_eq!(*signal.calls.lock().unwrap(), [ENDPOINT, JOIN, END]);
}
