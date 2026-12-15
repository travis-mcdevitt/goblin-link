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
