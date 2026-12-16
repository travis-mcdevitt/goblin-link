//! Drive the native UI and daemon pump together. Only the peer, IPC data,
//! microphone and final speaker sink are synthetic.
use super::*;
use goblin_ipc::{
    server::{ClientInfo, EventBus, Handler, Server},
    types::{CallState, IpcError, VoiceCallEvent},
    Method,
};
use std::{io::Write, path::Path, process::Stdio, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::Notify,
    time::sleep,
};

struct Fixture {
    examples: Value,
    bus: Arc<EventBus>,
    ready: Notify,
    start: Notify,
    commands: mpsc::Sender<CallCmd>,
    states: Mutex<Vec<(VideoState, Instant)>>,
}

impl Handler for Fixture {
    async fn handle(&self, _: ClientInfo, method: Method) -> Result<Value, IpcError> {
        let name = method.name();
        let cmd = match method {
            Method::Hello(_) => {
                let mut hello = self.examples["methods"]["hello"]["result"].clone();
                hello["run_id"] = json!(self.bus.run_id());
                return Ok(hello);
            }
            Method::RequestsList(_) => return Ok(json!({"items":[]})),
            Method::SettingsGet(_) => {
                self.ready.notify_one();
                return Ok(json!({"values":{"voice.live_video":true}}));
            }
            Method::VoiceCallStart(params) => {
                assert_eq!(
                    params.video,
                    Some(true),
                    "build the live-video UI with tools/test-live-call.sh"
                );
                self.start.notify_one();
                None
            }
            Method::VoiceCallMute(params) => Some(CallCmd::Mute(params.muted)),
            Method::VoiceBargeIn(_) => Some(CallCmd::BargeIn),
            Method::VoiceCallEnd(_) => Some(CallCmd::End),
            _ => None,
        };
        if let Some(cmd) = cmd {
            self.commands.send(cmd).await.unwrap();
        }
        Ok(self.examples["methods"][name]["result"].clone())
    }
}

impl CallObserver for Fixture {
    fn video(&self, state: VideoState) {
        let mut states = self.states.lock().unwrap();
        if states.last().map(|s| s.0) != Some(state) {
            states.push((state, Instant::now()));
        }
    }
    fn phase(&self, phase: Phase, muted: bool, seconds: f64) {
        let state = match phase {
            Phase::Speaking => CallState::Speaking,
            Phase::Listening => CallState::Listening,
            _ => panic!("unexpected media phase"),
        };
        self.bus
            .publish(&goblin_ipc::Event::VoiceCall(VoiceCallEvent {
                state,
                muted,
                seconds,
                reason: None,
                video: self.states.lock().unwrap().last().map(|s| s.0),
            }))
            .unwrap();
    }
}

#[path = "../../../../../../tools/live_video_pattern.rs"]
mod pattern;

#[tokio::test]
#[ignore = "requires the live-video UI, SDL and FFmpeg under target/live-sim"]
async fn native_call() {
    let _ = env_logger::Builder::new()
        .filter_module("goblind::call::rtc", log::LevelFilter::Info)
        .is_test(true)
        .try_init();
    timeout(Duration::from_secs(30), exercise())
        .await
        .expect("native call timed out");
}

async fn exercise() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let target = Path::new("../../target").canonicalize().unwrap();
    let sim = target.join("live-sim");
    // Repeat one second starting at an IDR so the gap ends on a keyframe.
    let frames = pattern::generate("448x768", "25").await;
    assert_eq!(frames.len(), 25);
    let keys = root.join("keys");
    assert!(Command::new("mkfifo")
        .arg(&keys)
        .status()
        .await
        .unwrap()
        .success());
    // Opening both ends keeps the test from blocking if the UI fails to start.
    let mut input = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&keys)
        .unwrap();
    let socket = root.join("active");
    let (tx, mut cmds) = mpsc::channel(4);
    let fixture = Arc::new(Fixture {
        examples: goblin_ipc::examples::generate(),
        bus: Arc::new(EventBus::new("synthetic")),
        ready: Notify::new(),
        start: Notify::new(),
        commands: tx.clone(),
        states: Mutex::new(Vec::new()),
    });
    let server = Server::bind(
        &socket,
        fixture.clone(),
        fixture.bus.clone(),
        Default::default(),
    )
    .unwrap();
    let (stop, shutdown) = tokio::sync::oneshot::channel();
    let serving = tokio::spawn(server.run(async {
        let _ = shutdown.await;
    }));
    let mut app = Command::new(target.join("debug/goblin-ui"))
        .args(["--live", "--size", "1024x768", "--socket"])
        .arg(&socket)
        .env("GOBLIN_UI_STATS", "1")
        .env("GOBLIN_UI_INPUT_FIFO", &keys)
        .env("SDL_VIDEODRIVER", "dummy")
        .env("SDL_RENDER_DRIVER", "software")
        .env("SDL_AUDIODRIVER", "dummy")
        .env("LD_LIBRARY_PATH", sim.join("sdl"))
        .env("PATH", &sim)
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    // Observe the first completed SDL presentation without the texture.
    // Timestamp the notification as it arrives, not when the call exits.
    let stderr = app.stderr.take().unwrap();
    let stats = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut cleared = None;
        let mut log = String::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            if line == "stats: video cleared" {
                cleared.get_or_insert_with(Instant::now);
            }
            log.push_str(&line);
            log.push('\n');
        }
        (cleared, log)
    });
    tokio::select! {
        _ = fixture.ready.notified() => {}
        result = app.wait() => panic!("UI exited during startup: {result:?}"),
    }
    sleep(Duration::from_millis(600)).await;
    writeln!(input, "f2").unwrap();
    fixture.start.notified().await;
    let call_id = fixture.examples["methods"]["voice.call_start"]["result"]["call"]
        .as_str()
        .unwrap();
    let video = goblin_ipc::paths::video_path(root, call_id).unwrap();
    let sink = root.join("speaker.pcm");
    let speaker = recording_speaker(&sink);
    let signal = Fake {
        case: "success",
        calls: Mutex::new(vec![]),
        tx,
    };
    let call = Call {
        signal: &signal,
        device: "local",
        thread: Some("test"),
        valid: &|| true,
        limit: Duration::from_secs(1),
    };
    let (mic_tx, mic) = mpsc::channel(CAPTURE_BLOCKS);
    let (sent, outgoing) = mpsc::channel(8);
    let (inbound, events) = mpsc::channel(8);
    let peer = SyntheticPeer { events, sent };
    let observer = &*fixture;
    let session = call.drive(
        &mut cmds,
        false,
        async { Relay::open(&video).await.ok() },
        |relay, _, _, control| async move {
            Some(pump(peer, relay, control, mic, speaker, observer, &|| true).await)
        },
    );
    let controls = drive_controls(&mut input, &sink, &frames, inbound, outgoing, mic_tx);
    let (reason, (end, last_sent)) = tokio::join!(session, controls);
    assert_eq!(reason.as_deref(), Some("local_end"));
    println!("F2 to media stop: {:?}", end.elapsed());
    assert!(end.elapsed() < Duration::from_secs(1));
    assert!(!video.exists());
    assert_eq!(*signal.calls.lock().unwrap(), [ENDPOINT, JOIN, END]);
    use VideoState::*;
    let states = fixture.states.lock().unwrap().clone();
    assert_eq!(
        states.iter().map(|s| s.0).collect::<Vec<_>>(),
        [Starting, Live, Unavailable, Live]
    );
    writeln!(input, "quit").unwrap();
    let output = timeout(Duration::from_secs(1), app.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    stop.send(()).unwrap();
    serving.await.unwrap().unwrap();
    let (cleared, log) = stats.await.unwrap();
    let daemon = states[2].1.checked_duration_since(last_sent).unwrap();
    let display = cleared
        .expect("no video fallback")
        .checked_duration_since(last_sent)
        .unwrap();
    println!("Last video input to daemon fallback {daemon:?}, SDL clear {display:?}");
    for elapsed in [daemon, display] {
        assert!(
            elapsed <= Duration::from_secs(2),
            "late fallback: {elapsed:?}"
        );
    }
    assert!(output.status.success(), "{log}");
    let uploads: Vec<_> = log
        .lines()
        .filter(|l| l.starts_with("stats: video copies "))
        .map(|l| {
            l.split_once(" uploads ")
                .unwrap()
                .1
                .parse::<usize>()
                .unwrap()
        })
        .collect();
    println!("Distinct uploads per five seconds: {uploads:?}");
    // Allow startup in the first window. The second is uninterrupted video.
    assert!(
        uploads.get(1).is_some_and(|n| (100..=130).contains(n)),
        "{log}"
    );
    // Require a fresh batch after the missing-video window, even if that
    // window contributed no copies to the log.
    assert!(uploads.iter().skip(2).any(|n| *n >= 70), "{log}");
}

fn jitter(samples: &mut [Duration]) -> Duration {
    samples.sort_unstable();
    samples[(samples.len() * 99).div_ceil(100) - 1]
}

async fn drive_controls(
    input: &mut std::fs::File,
    sink: &Path,
    frames: &[Vec<u8>],
    inbound: mpsc::Sender<Event>,
    mut outgoing: mpsc::Receiver<bool>,
    capture: mpsc::Sender<Vec<u8>>,
) -> (Instant, Instant) {
    let mut last = Instant::now();
    let mut last_sent = None;
    let mut playing = Vec::new();
    let mut gap = Vec::new();
    let mut tick = 0;
    let mut interrupted = None;
    let mut bytes_at_gap = 0;
    let mut after_flush = None;
    let mut followups = [0; 2];
    let (mut voiced, mut quiet) = (0, 0);
    let mut responses = Vec::new();
    let mut reply_until = 0;
    let voice: Vec<_> = (0..960)
        .flat_map(|i| (((i as f32 * 0.05).sin() * 7000.0) as i16).to_le_bytes())
        .collect();
    while let Some(audible) = outgoing.recv().await {
        let now = Instant::now();
        let interval = now.duration_since(last);
        let error = interval.max(TICK) - interval.min(TICK);
        last = now;
        match tick {
            250..500 => playing.push(error),
            500..750 => gap.push(error),
            _ => {}
        }
        // The same 20 ms clock drives the audio and 25 fps peer fixture.
        if tick & 1 == 0 && !(500..750).contains(&tick) {
            if tick < 500 {
                last_sent = Some(Instant::now());
            }
            let i = (tick / 2) % frames.len();
            inbound
                .send(Event::Video(muse_rtc::video::Unit {
                    bytes: frames[i].clone(),
                    idr: i == 0,
                }))
                .await
                .unwrap();
        }
        // Exercise mute first. Then the peer must actually hear a phrase
        // and 200 ms of quiet before it will answer. No clock-only replies.
        if tick >= 76 && responses.len() < 3 {
            if audible {
                voiced += 1;
                quiet = 0;
            } else {
                quiet += 1;
            }
            if quiet == 10 && std::mem::take(&mut voiced) >= 35 {
                responses.push(tick);
                reply_until = if responses.len() == 3 {
                    usize::MAX
                } else {
                    tick + 48
                };
            }
        }
        // The first turn has regular 40 ms reads. Model a recorder delivering
        // three complete reads together after playback starts. Speech at
        // the mic during a reply represents speaker echo and must be gated.
        let replying = tick < reply_until;
        // The second follow-up starts on the first recorder burst after
        // the 320 ms echo gate and the discard of pre-transition samples.
        let talking = matches!(tick, 0..=113 | 210..=245 | 324..=359);
        let blocks = if (126..750).contains(&tick) { 3 } else { 1 };
        // An open but starved capture pipe after the first reply is
        // distinct from EOF. The send clock must keep running in silence.
        let starved = (174..210).contains(&tick);
        if !starved && tick % (2 * blocks) == 0 {
            for _ in 0..blocks {
                let block = if talking || replying {
                    voice.clone()
                } else {
                    vec![0; 1920]
                };
                capture.try_send(block).unwrap();
            }
        }
        // Quiet packets continue between the three assistant replies.
        let level = if replying {
            5000 + responses.len() as i16 * 500
        } else {
            45
        };
        inbound.send(Event::Audio(vec![level; 480])).await.unwrap();
        match tick {
            20..=39 | 76..=114 => assert!(audible),
            40 | 65 => writeln!(input, "f1").unwrap(),
            48..=64 | 115..=123 | 135..=210 | 267..=324 | 381..=499 => assert!(!audible),
            211..=246 => followups[0] += usize::from(audible),
            325..=360 => followups[1] += usize::from(audible),
            247..=257 | 361..=371 => assert!(!audible),
            372 => {
                println!("Follow-up speech delivered (20 ms frames out of 36 each): {followups:?}");
                assert_eq!(followups, [36, 36]);
                assert_eq!(responses, [124, 256, 370]);
                println!("Speech-triggered replies at ticks {responses:?}");
            }
            500 => {
                let played = std::fs::read(sink).unwrap();
                bytes_at_gap = played.len() as u64;
                for level in [5500i16, 6000, 6500] {
                    let count = played
                        .chunks_exact(2)
                        .filter(|sample| *sample == level.to_le_bytes())
                        .count();
                    assert!(
                        count >= 40 * 480,
                        "missing reply at speaker: {level}, {count}"
                    );
                }
            }
            749 => {
                let bytes = sink.metadata().unwrap().len() - bytes_at_gap;
                assert!(bytes >= 247 * 960, "speaker stalled during gap: {bytes}");
                println!("Speaker frames during video gap: {}", bytes / 960);
            }
            980 => {
                assert!(!audible);
                interrupted = Some(Instant::now());
                writeln!(input, "b").unwrap();
            }
            981..=1014 if audible && after_flush.is_none() => {
                let latency = interrupted.unwrap().elapsed();
                println!("B to synthetic microphone reopen: {latency:?}");
                assert!(latency < Duration::from_millis(100));
                after_flush = Some(sink.metadata().unwrap().len());
            }
            1015 => {
                assert!(audible);
                assert_eq!(after_flush, Some(sink.metadata().unwrap().len()));
                let (video, audio) = (jitter(&mut playing), jitter(&mut gap));
                println!(
                    "Microphone tick p99 deviation with video {video:?}, during gap {audio:?}"
                );
                assert!(video <= audio + Duration::from_millis(10));
                let end = Instant::now();
                writeln!(input, "f2").unwrap();
                // Keep both ends of the peer alive until the UI's hang-up
                // reaches the pump. Dropping inbound would simulate link loss.
                while outgoing.recv().await.is_some() {}
                return (end, last_sent.unwrap());
            }
            _ => {}
        }
        tick += 1;
    }
    panic!("call ended early at tick {tick}");
}
