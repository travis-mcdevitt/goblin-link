//! Receive-only assistant video with two-way Opus, following Linux SDK 535b32d.
//! Signaling and device access belong to the caller. Never log packet or offer contents.
mod join;
mod path;
mod playout;
pub use playout::Playout;
pub mod video;
mod wire;

pub use join::{Answer, Offer};
use opus::{Application, Channels, Decoder, Encoder};
use std::net::IpAddr;
use tokio::time::{timeout, Duration, Instant};
use webrtc_srtp::context::Context;

pub struct Endpoint {
    host: String,
    port: u16,
    vip: u32,
}
impl Endpoint {
    pub fn new(host: &str, port: u16, vip: &str) -> Option<Self> {
        if host.is_empty() || host.len() > 253 || port == 0 {
            return None;
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            if !allowed(ip) {
                return None;
            }
        } else if !host.contains('.')
            || host.to_ascii_lowercase().ends_with(".local")
            || host.split('.').any(|l| {
                l.is_empty()
                    || l.len() > 63
                    || l.starts_with('-')
                    || l.ends_with('-')
                    || !l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            || !host
                .rsplit('.')
                .next()?
                .bytes()
                .any(|b| b.is_ascii_alphabetic())
        {
            return None;
        }
        Some(Self {
            host: host.into(),
            port,
            vip: match vip {
                "META_AI" => 2,
                "HATCH" => 8,
                _ => return None,
            },
        })
    }
}

fn allowed(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, c, _] = v.octets();
            !matches!(a, 0 | 10 | 127 | 224..=255)
                && !matches!(
                    (a, b),
                    (100, 64..=127) | (169, 254) | (172, 16..=31) | (192, 168) | (198, 18..=19)
                )
                && !matches!(
                    (a, b, c),
                    (192, 0, 0 | 2) | (192, 88, 99) | (198, 51, 100) | (203, 0, 113)
                )
        }
        IpAddr::V6(v) => {
            let [a, b, ..] = v.segments();
            (0x2000..=0x3fff).contains(&a)
                && a != 0x2002
                && a != 0x3fff
                && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
        }
    }
}

pub enum Event {
    Audio(Vec<i16>),
    Video(video::Unit),
    Skip,
}
pub struct Media {
    path: path::Path,
    tx: Context,
    rx: Context,
    encoder: Encoder,
    decoder: Decoder,
    seq: u16,
    ts: u32,
    latest: Option<u16>,
    video: video::Assembler,
    pli: Option<Instant>,
    heard: Instant,
}

impl Media {
    pub async fn connect(offer: Offer, answer: Answer) -> Option<Self> {
        let path = timeout(Duration::from_secs(10), path::Path::connect(&offer, answer))
            .await
            .ok()??;
        let mut media = Self {
            path,
            tx: wire::context(&offer.key)?,
            rx: wire::context(&offer.key)?,
            encoder: Encoder::new(24000, Channels::Mono, Application::Voip).ok()?,
            decoder: Decoder::new(24000, Channels::Mono).ok()?,
            seq: rand::random(),
            ts: rand::random(),
            latest: None,
            video: video::Assembler::default(),
            pli: None,
            heard: Instant::now(),
        };
        media.request_keyframe().await?;
        Some(media)
    }
    pub async fn request_keyframe(&mut self) -> Option<()> {
        if self
            .pli
            .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
        {
            return Some(());
        }
        self.pli = Some(Instant::now());
        let packet = self
            .tx
            .encrypt_rtcp(&[0x81, 206, 0, 2, 0, 0, 0, 101, 0, 0, 0, 201])
            .ok()?;
        self.path.send(&packet).await
    }
    /// Drive at 20 ms, including silence. The Opus RTP clock is always 48 kHz.
    pub async fn send_audio(
        &mut self,
        samples: &[i16; 480],
        owned: impl Fn() -> bool,
    ) -> Option<()> {
        if self.heard.elapsed() >= Duration::from_secs(10) {
            return None;
        }
        self.path.maintain().await?;
        let mut b = [0u8; 1400];
        b[..2].copy_from_slice(&[128, 111]);
        b[2..4].copy_from_slice(&self.seq.to_be_bytes());
        b[4..8].copy_from_slice(&self.ts.to_be_bytes());
        b[11] = 100;
        let n = self.encoder.encode(samples, &mut b[12..]).ok()?;
        self.seq = self.seq.wrapping_add(1);
        self.ts = self.ts.wrapping_add(960);
        let packet = self.tx.encrypt_rtp(b.get(..12 + n)?).ok()?;
        // Maintenance can await a socket. Check the session again immediately before sending.
        if !owned() {
            return None;
        }
        self.path.send(&packet).await
    }

    /// Cancellation safe while waiting for the next datagram. Only receive here:
    /// keep feedback sends on the timer so a cancelled TCP write cannot split a frame.
    pub async fn receive(&mut self) -> Option<Event> {
        let data = self.path.recv().await?;
        if stun::message::is_message(&data) {
            self.path.verify(&data);
            return Some(Event::Skip);
        }
        Some(self.packet(&data).unwrap_or(Event::Skip))
    }
    pub fn needs_keyframe(&self) -> bool {
        self.video.needs_key()
    }
    fn packet(&mut self, data: &[u8]) -> Option<Event> {
        if data.len() < 23 || data[0] >> 6 != 2 || (192..=223).contains(&data[1]) {
            return None;
        }
        let ssrc = u32::from_be_bytes(data[8..12].try_into().ok()?);
        let pt = data[1] & 127;
        // Both directions share a master key. Never accept reflected client streams.
        if !matches!((ssrc, pt), (200, 111) | (201, 127)) {
            return None;
        }
        let mut start = 12 + 4 * usize::from(data[0] & 15);
        if data[0] & 16 != 0 {
            let n = u16::from_be_bytes(data.get(start + 2..start + 4)?.try_into().ok()?);
            start += 4 + 4 * usize::from(n);
        }
        if start + 10 >= data.len() {
            return None;
        }
        let plain = self.rx.decrypt_rtp(data).ok()?;
        let end = if data[0] & 32 != 0 {
            plain.len().checked_sub(usize::from(*plain.last()?))?
        } else {
            plain.len()
        };
        let payload = plain.get(start..end)?;
        let seq = u16::from_be_bytes([data[2], data[3]]);
        if pt == 111 {
            if self
                .latest
                .is_some_and(|prev| seq.wrapping_sub(prev) >= 0x8000)
                || payload.is_empty()
            {
                return None;
            }
            let mut samples = vec![0; 2880];
            let n = self.decoder.decode(payload, &mut samples, false).ok()?;
            self.latest = Some(seq);
            samples.truncate(n);
            self.heard = Instant::now();
            Some(Event::Audio(samples))
        } else {
            let ts = u32::from_be_bytes(data[4..8].try_into().ok()?);
            let frame = self.video.push(seq, ts, data[1] & 128 != 0, payload)?;
            self.heard = Instant::now();
            Some(Event::Video(frame))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn endpoints_fail_closed() {
        for host in [
            "",
            "localhost",
            "name.local",
            "10.0.0.1",
            "127.0.0.1",
            "::1",
            "::ffff:127.0.0.1",
            "169.254.1.1",
            "224.0.0.1",
            "172.16.0.1",
            "192.168.0.1",
            "file:///bad",
            "bad:80",
            "100.64.0.1",
            "fe80::1",
            "fc00::1",
            "0.0.0.0",
        ] {
            assert!(Endpoint::new(host, 1234, "HATCH").is_none(), "{host}");
        }
        assert!(Endpoint::new("media.example", 0, "HATCH").is_none());
        assert!(Endpoint::new("media.example", 1, "unknown").is_none());
        assert!(Endpoint::new("media.example", 1, "META_AI").is_some());
    }
    #[tokio::test]
    #[ignore = "needs the pinned SDK and FFmpeg under target/live-sim"]
    async fn sdk_peer() {
        use std::io::{BufRead, BufReader, Write};
        use std::process::{Command, Stdio};
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/live-sim");
        for kind in ["udp", "tcp", "both", "timing", "turns"] {
            let mut peer = Command::new("python3")
                .args(["-B", "../../tools/sim-live-video.py", kind])
                .env("PYTHONPATH", "packages:linux/src:linux/tests")
                .env("LD_LIBRARY_PATH", &dir)
                .current_dir(&dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut lines = BufReader::new(peer.stdout.take().unwrap()).lines();
            let port = lines.next().unwrap().unwrap().parse().unwrap();
            let ep = Endpoint {
                host: "127.0.0.1".into(),
                port,
                vip: 8,
            };
            let offer = Offer::new(ep, Some("thread")).unwrap();
            writeln!(peer.stdin.take().unwrap(), "{}", offer.payload_b64()).unwrap();
            let answer = offer.answer(&lines.next().unwrap().unwrap()).unwrap();
            let mut m = Media::connect(offer, answer)
                .await
                .expect("authenticated path");
            let mut audio = 0;
            let mut video = 0;
            let paced = kind == "timing";
            let conversation = kind == "turns";
            let mut replies = [0; 3];
            let mut n = 0;
            let mut tick = tokio::time::interval(Duration::from_millis(20));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut first = None;
            let mut playout = 0;
            let mut underruns = 0;
            let mut picture_bytes = 0;
            let mut pending = Playout::default();
            while n < if conversation {
                360
            } else if paced {
                500
            } else {
                10
            } {
                tokio::select! {
                    _=tick.tick()=>{
                        let samples = if conversation && n % 120 >= 40 {
                            [0; 480]
                        } else {
                            std::array::from_fn(|i| ((i as f32/8.).sin()*9000.) as i16)
                        };
                        m.send_audio(&samples,||true).await.unwrap();
                        if !paced && !conversation {m.request_keyframe().await.unwrap();}
                        if paced {
                            let out=pending.tick();
                            if !out.is_empty() {
                                first.get_or_insert(n);
                                assert_eq!(out.len(),960);
                                playout+=1;
                            }else if first.is_some(){
                                eprintln!("empty playout at tick {n}");
                                underruns+=1;
                            }
                        }
                        n+=1;
                    }
                    ev=m.receive()=>match ev.expect("connected"){
                        Event::Audio(pcm)=>{
                            assert_eq!(pcm.len(),480);
                            if conversation && pcm.iter().any(|x|x.unsigned_abs()>1000) {
                                replies[n / 120] += 1;
                            }
                            if pcm.iter().any(|x|*x!=0){audio+=1;pending.push(pcm);}
                        }
                        Event::Video(unit)=>{if video==0{assert!(unit.idr)}video+=1;picture_bytes+=unit.bytes.len();}
                        Event::Skip=>{}
                    }
                }
            }
            assert!(m.send_audio(&[0; 480], || false).await.is_none());
            assert!(peer.wait().unwrap().success(), "{kind}");
            assert!(audio > 0 && video > 0, "{kind}");
            if conversation {
                eprintln!("SDK peer reply frames by turn: {replies:?}, pictures: {video}");
                assert!(replies.iter().all(|n| (33..=38).contains(n)));
                assert_eq!(video, 180);
            }
            if paced {
                eprintln!("{playout} simulated playout ticks, {underruns} underruns, {video} pictures, {} bit/s",picture_bytes*8/5);
                eprintln!("First audio at tick {first:?}");
                assert!(first.is_some_and(|tick| tick <= 6));
                assert_eq!(underruns, 0);
                assert_eq!(video, 125);
            }
        }
    }
}
