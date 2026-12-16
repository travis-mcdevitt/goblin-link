//! A second, explicitly requested transport. Audio-only calls never enter here.
mod relay;
use super::{
    iso_ms, pcm_rms, CallCmd, CallObserver, LinkSession, Mic, Phase, Platform, Speaker,
    AUDIBLE_RMS, CLEANUP_TIMEOUT, IDLE_TIMEOUT, OVERALL_TIMEOUT, SETTLE,
};
use goblin_ipc::types::VideoState;
use muse_rtc::{Endpoint, Event, Media, Offer};
use relay::Relay;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    future::Future,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    sync::{mpsc, watch},
    time::{interval, timeout, MissedTickBehavior},
};

const ENDPOINT: &str = "/voice/calls/media-endpoint";
const JOIN: &str = "/voice/calls/join";
const END: &str = "/voice/end-call";
const TICK: Duration = Duration::from_millis(20);
// Recorder periods can deliver several 40 ms reads together. Allow up
// to 160 ms, then drop the oldest samples rather than growing the delay.
const CAPTURE_BLOCKS: usize = 4;
const MAX_CAPTURE: usize = CAPTURE_BLOCKS * super::FRAME_SAMPLES;

/// Observe the pairing file without reading or copying its secrets.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Binding {
    path: PathBuf,
    stamp: (u64, u64, i64, i64),
}
impl Binding {
    pub(crate) fn at(path: PathBuf) -> Option<Self> {
        let m = std::fs::symlink_metadata(&path).ok()?;
        m.is_file().then(|| Self {
            path,
            stamp: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
        })
    }
    pub(crate) fn current(&self) -> bool {
        Self::at(self.path.clone()).as_ref() == Some(self)
    }
}

// The owner can hang up even while WebSocket setup or Noise is pending.
pub(crate) async fn dial<T>(
    connect: impl Future<Output = T>,
    cmds: &mut mpsc::Receiver<CallCmd>,
) -> Option<(T, bool)> {
    tokio::pin!(connect);
    let mut muted = false;
    loop {
        tokio::select! {
            biased;
            cmd=cmds.recv()=>match cmd{
                Some(CallCmd::Mute(on))=>muted=on,
                Some(CallCmd::BargeIn)=>{},
                _=>return None,
            },
            session=&mut connect=>return Some((session,muted)),
        }
    }
}

trait Signal {
    async fn request(&self, route: &str, body: Option<Value>) -> Option<Value>;
}
impl Signal for LinkSession {
    async fn request(&self, route: &str, body: Option<Value>) -> Option<Value> {
        let (status, reply) = match body {
            None => self.request("GET", route, &[], &[]).await.ok()?,
            Some(body) => self
                .request(
                    "POST",
                    route,
                    &serde_json::to_vec(&body).ok()?,
                    &[muse_link::Header::new("Content-Type", "application/json")],
                )
                .await
                .ok()?,
        };
        if !(200..300).contains(&status) {
            return None;
        }
        Some(reply)
    }
}

struct Call<'a, S> {
    signal: &'a S,
    device: &'a str,
    thread: Option<&'a str>,
    valid: &'a (dyn Fn() -> bool + Sync),
    limit: Duration,
}
#[derive(Clone, Copy, Default)]
struct Controls {
    muted: bool,
    interrupt: u64,
}

impl<S: Signal> Call<'_, S> {
    async fn request(&self, route: &str, body: Option<Value>) -> Option<Value> {
        let mut reply = timeout(self.limit, self.signal.request(route, body))
            .await
            .ok()??;
        if reply.get("ok")?.as_bool() != Some(true) || !reply.get("result")?.is_object() {
            return None;
        }
        Some(reply.get_mut("result")?.take())
    }

    // Only None permits one attempt on the original PCM path. Once we might
    // have sent JOIN, this requires an explicit end-call acknowledgement.
    async fn drive<T, F, Fut>(
        &self,
        cmds: &mut mpsc::Receiver<CallCmd>,
        muted: bool,
        preflight: impl Future<Output = Option<T>>,
        connected: F,
    ) -> Option<String>
    where
        F: FnOnce(T, Offer, String, watch::Receiver<Controls>) -> Fut,
        Fut: Future<Output = Option<String>>,
    {
        if !(self.valid)() {
            return Some("pairing_changed".into());
        }
        let call_id = muse_link::random_uuid();
        let start = SystemTime::now();
        let mut sent = false;
        let (control, rx) = watch::channel(Controls {
            muted,
            ..Controls::default()
        });
        let mut monitor = interval(Duration::from_millis(100));
        let outcome = {
            let attempt = async {
                let ready = preflight.await?;
                if !(self.valid)() {
                    return Some("pairing_changed".into());
                }
                let endpoint = self.request(ENDPOINT, None).await?;
                let ep = Endpoint::new(
                    endpoint.get("host")?.as_str()?,
                    u16::try_from(endpoint.get("port")?.as_u64()?).ok()?,
                    endpoint.get("vip_type")?.as_str()?,
                )?;
                let offer = Offer::new(ep, self.thread)?;
                let cosmos = match endpoint.get("enable_media_to_cosmos") {
                    Some(v) => v.as_bool()?,
                    None => false,
                };
                let mut body = json!({"payload_b64":offer.payload_b64(),"call_id":call_id,
                    "device_id":self.device,"call_media_type":"video","proactive_greeting_enabled":false,
                    "enable_media_to_cosmos":cosmos});
                if let Some(t) = self.thread {
                    body["thread_id"] = json!(t);
                }
                if !(self.valid)() {
                    return Some("pairing_changed".into());
                }
                sent = true;
                let answer = self.request(JOIN, Some(body)).await?;
                let payload = answer.get("payload_b64")?.as_str()?;
                if payload.len() > 21848 {
                    return None;
                }
                connected(ready, offer, payload.to_owned(), rx).await
            };
            tokio::pin!(attempt);
            loop {
                tokio::select! {
                    biased;
                    cmd=cmds.recv()=>match cmd{
                        None|Some(CallCmd::End)=>break Some("local_end".into()),
                        Some(CallCmd::Mute(m))=>control.send_modify(|c|c.muted=m),
                        Some(CallCmd::BargeIn)=>control.send_modify(|c|c.interrupt=c.interrupt.wrapping_add(1)),
                    },
                    _=monitor.tick()=>if !(self.valid)(){break Some("pairing_changed".into())},
                    result=&mut attempt=>break result,
                }
            }
        };
        if sent {
            let mut body = json!({"call_id":call_id,"call_started_at":iso_ms(start),
                "call_ended_at":iso_ms(SystemTime::now().max(start+Duration::from_millis(1)))});
            if let Some(t) = self.thread {
                body["thread_id"] = json!(t);
            }
            let ack = self.request(END, Some(body)).await;
            if outcome.is_none() && !ack.is_some_and(|v| v.get("ok") == Some(&Value::Bool(true))) {
                return Some("Video call cleanup unconfirmed".into());
            }
        }
        // Never open a fresh microphone after the owner muted or hung up.
        if outcome.is_none()
            && (control.borrow().muted || !cmds.is_empty() || cmds.is_closed() || !(self.valid)())
        {
            return Some("local_end".into());
        }
        outcome
    }
}

pub(crate) struct Request<'a> {
    pub session: &'a LinkSession,
    pub device: &'a str,
    pub thread: Option<&'a str>,
    pub platform: &'a Platform,
    pub observer: &'a dyn CallObserver,
    pub valid: &'a (dyn Fn() -> bool + Sync),
}
impl Request<'_> {
    pub async fn run(&self, cmds: &mut mpsc::Receiver<CallCmd>, muted: bool) -> Option<String> {
        let path = self.observer.video_path()?;
        self.observer.video(VideoState::Starting);
        self.observer.phase(Phase::Connecting, muted, 0.);
        let call = Call {
            signal: self.session,
            device: self.device,
            thread: self.thread,
            valid: self.valid,
            limit: CLEANUP_TIMEOUT,
        };
        let result = call
            .drive(
                cmds,
                muted,
                async { Relay::open(path).await.ok() },
                |relay, offer, payload, rx| async move {
                    let answer = offer.answer(&payload)?;
                    let media = Media::connect(offer, answer).await?;
                    Some(self.play(media, relay, rx).await)
                },
            )
            .await;
        if result.is_none() {
            self.observer.video(VideoState::Unavailable);
        }
        result
    }

    async fn play(&self, media: Media, relay: Relay, control: watch::Receiver<Controls>) -> String {
        if !(self.valid)() {
            return "pairing_changed".into();
        }
        let (tx, mic) = mpsc::channel(CAPTURE_BLOCKS);
        let Ok(_mic) = Mic::start(self.platform, tx) else {
            return "No microphone".into();
        };
        let speaker = Output(Some(Speaker::start(self.platform)));
        pump(
            media,
            relay,
            control,
            mic,
            speaker,
            self.observer,
            self.valid,
        )
        .await
    }
}

// Keep device and socket setup outside the paced loop so the same loop can
// be exercised with a synthetic microphone, speaker and media peer.
trait Duplex {
    async fn receive(&mut self) -> Option<Event>;
    async fn send(&mut self, samples: &[i16; 480], valid: &(dyn Fn() -> bool + Sync))
        -> Option<()>;
    fn needs_keyframe(&self) -> bool;
    async fn request_keyframe(&mut self) -> Option<()>;
}
impl Duplex for Media {
    async fn receive(&mut self) -> Option<Event> {
        Media::receive(self).await
    }
    async fn send(
        &mut self,
        samples: &[i16; 480],
        valid: &(dyn Fn() -> bool + Sync),
    ) -> Option<()> {
        self.send_audio(samples, valid).await
    }
    fn needs_keyframe(&self) -> bool {
        Media::needs_keyframe(self)
    }
    async fn request_keyframe(&mut self) -> Option<()> {
        Media::request_keyframe(self).await
    }
}

// One local summary even when hang-up cancels the pump mid-await. Keep
// only counters, never samples, levels, identifiers or a timeline.
#[derive(Default)]
struct MicStats {
    reads: u64,
    sent: u64,
    muted: u64,
    echo: u64,
    echo_ends: u64,
    starved: u64,
    signal: u64,
    signal_after_echo: u64,
}

impl Drop for MicStats {
    fn drop(&mut self) {
        log::info!(
            "RTC mic reads={} sent={} muted={} echo={} echo_ends={} starved={} signal={} signal_after_echo={}",
            self.reads, self.sent, self.muted, self.echo, self.echo_ends, self.starved,
            self.signal, self.signal_after_echo
        );
    }
}

async fn pump(
    mut media: impl Duplex,
    mut relay: Relay,
    mut control: watch::Receiver<Controls>,
    mut mic: mpsc::Receiver<Vec<u8>>,
    speaker: Output,
    observer: &dyn CallObserver,
    valid: &(dyn Fn() -> bool + Sync),
) -> String {
    let mut timer = interval(TICK);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let start = Instant::now();
    let mut active = start;
    let mut sent_state = None;
    let mut input = VecDeque::new();
    let mut audio = Audio::default();
    let mut interrupt = 0;
    let mut was_speaking = false;
    let mut stats = MicStats::default();
    let mut last_picture = start;
    loop {
        let packet = tokio::select! {
            biased;
            _=timer.tick()=>None,
            packet=media.receive()=>Some(packet),
        };
        if let Some(event) = packet {
            match event {
                Some(Event::Video(unit)) => {
                    last_picture = Instant::now();
                    relay.push(unit);
                }
                Some(Event::Audio(samples)) => audio.push(samples, Instant::now()),
                Some(Event::Skip) => {}
                None => return "Media disconnected".into(),
            }
            continue;
        }
        let now = Instant::now();
        if start.elapsed() >= OVERALL_TIMEOUT {
            return "overall_timeout".into();
        }
        if active.elapsed() >= IDLE_TIMEOUT {
            return "idle_timeout".into();
        }
        let (controls, changed) = {
            let state = control.borrow_and_update();
            (*state, state.has_changed())
        };
        if interrupt != controls.interrupt {
            interrupt = controls.interrupt;
            audio.barge(now);
            speaker.flush();
        }
        for _ in 0..CAPTURE_BLOCKS {
            let Ok(bytes) = mic.try_recv() else { break };
            stats.reads += 1;
            queue_capture(&mut input, &bytes);
        }
        if mic.is_closed() {
            return "Microphone stopped".into();
        }
        let out = audio.next(now);
        if !out.is_empty() && speaker.play(out).is_err() {
            speaker.flush();
        }
        let speaking = audio.speaking(now);
        // Reads queued before unmute, interrupt or the end of the echo
        // tail may still contain private speech or playback. Drain them
        // as silence. Only fresh capture can start the next turn.
        let gated = controls.muted || changed || speaking || was_speaking;
        let starved = !gated && input.is_empty();
        let samples = mic_frame(&mut input, gated);
        let signal = !gated && samples.iter().any(|s| s.unsigned_abs() > 1000);
        if speaking || signal {
            active = now;
        }
        if media.send(&samples, valid).await.is_none() {
            return "Media disconnected".into();
        }
        stats.sent += 1;
        stats.muted += u64::from(controls.muted);
        stats.echo += u64::from(speaking);
        stats.echo_ends += u64::from(was_speaking && !speaking);
        stats.starved += u64::from(starved);
        stats.signal += u64::from(signal);
        stats.signal_after_echo += u64::from(signal && stats.echo_ends > 0);
        was_speaking = speaking;
        let stale = last_picture.elapsed() >= VideoState::STALE_AFTER;
        if (relay.needs_key() || media.needs_keyframe() || stale)
            && media.request_keyframe().await.is_none()
        {
            return "Media disconnected".into();
        }
        let video = if !stale && relay.live() {
            VideoState::Live
        } else if start.elapsed() < VideoState::STALE_AFTER {
            VideoState::Starting
        } else {
            VideoState::Unavailable
        };
        let phase = if speaking {
            Phase::Speaking
        } else {
            Phase::Listening
        };
        let state = (phase, controls.muted, video, start.elapsed().as_secs());
        if sent_state != Some(state) {
            observer.video(video);
            observer.phase(phase, controls.muted, start.elapsed().as_secs_f64());
            sent_state = Some(state);
        }
    }
}

// Cancellation must also stop a blocked aplay worker.
struct Output(Option<Speaker>);
impl Output {
    fn play(&self, pcm: Vec<u8>) -> Result<(), String> {
        self.0.as_ref().ok_or("no player")?.play_live(pcm)
    }
    fn flush(&self) {
        if let Some(s) = &self.0 {
            s.flush();
        }
    }
}
impl Drop for Output {
    fn drop(&mut self) {
        if let Some(s) = self.0.take() {
            s.stop();
        }
    }
}

fn queue_capture(input: &mut VecDeque<i16>, bytes: &[u8]) {
    // One read spans two RTP packets. An early next read must not erase
    // the second half or any other unsent samples in the same burst.
    let samples = bytes.chunks_exact(2);
    if samples.len() > MAX_CAPTURE {
        return;
    }
    let excess = (input.len() + samples.len()).saturating_sub(MAX_CAPTURE);
    input.drain(..excess);
    input.extend(samples.map(|v| i16::from_le_bytes([v[0], v[1]])));
}

fn mic_frame(input: &mut VecDeque<i16>, gated: bool) -> [i16; 480] {
    if gated {
        input.clear();
        return [0; 480];
    }
    std::array::from_fn(|_| input.pop_front().unwrap_or(0))
}
#[derive(Default)]
struct Audio {
    pending: muse_rtc::Playout,
    drop_until: Option<Instant>,
    quiet_since: Option<Instant>,
    tail: Option<Instant>,
}
impl Audio {
    fn barge(&mut self, now: Instant) {
        self.pending.clear();
        self.drop_until = Some(now + Duration::from_secs(3));
        self.quiet_since = Some(now);
        self.tail = None;
    }
    fn push(&mut self, samples: Vec<i16>, now: Instant) {
        let audible = samples.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>()
            > AUDIBLE_RMS.powi(2) * samples.len() as f64;
        if let Some(until) = self.drop_until {
            if now < until
                && self
                    .quiet_since
                    .is_some_and(|t| now.duration_since(t) < SETTLE)
            {
                if audible {
                    self.quiet_since = Some(now);
                }
                return;
            }
            self.drop_until = None;
        }
        self.pending.push(samples);
    }
    fn next(&mut self, now: Instant) -> Vec<u8> {
        let bytes = self.pending.tick();
        if !bytes.is_empty() && pcm_rms(&bytes) > AUDIBLE_RMS {
            self.tail = Some(now + TICK + SETTLE);
        }
        bytes
    }
    fn speaking(&self, now: Instant) -> bool {
        self.tail.is_some_and(|t| t > now)
    }
}

#[cfg(test)]
mod tests;
