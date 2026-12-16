use super::{FRAME_SAMPLES, MAX_WAITING_BYTES, MIC_GAIN_DB, SAMPLE_RATE};
use goblin_platform::Platform;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

/// Microphone frames from `arecord`, one channel, `FRAME_BYTES` each.
pub(super) struct Mic {
    child: Child,
    _gain: Option<goblin_platform::MicGainGuard>,
}

impl Mic {
    pub(super) fn start(platform: &Platform, tx: mpsc::Sender<Vec<u8>>) -> Result<Mic, String> {
        let audio = platform.config().audio.as_ref().ok_or("no audio")?;
        let device = audio
            .capture
            .clone()
            .ok_or("this device has no microphone")?;
        let channels = audio.capture_channels.clamp(1, 2) as usize;
        let use_ch = audio.capture_use;
        let gain = platform.set_mic_gain(MIC_GAIN_DB).ok();
        let mut child = Command::new("arecord")
            .args(["-q", "-D", &device, "-f", "S16_LE", "-t", "raw"])
            .args(["-r", &SAMPLE_RATE.to_string(), "-c", &channels.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("could not start the microphone: {e}"))?;
        let mut out = child.stdout.take().ok_or("no capture pipe")?;
        std::thread::spawn(move || {
            let mut raw = vec![0u8; FRAME_SAMPLES * 2 * channels];
            loop {
                if out.read_exact(&mut raw).is_err() {
                    return;
                }
                let mono = crate::voice::select_channel(&raw, channels, use_ch);
                let bytes: Vec<u8> = mono.iter().flat_map(|s| s.to_le_bytes()).collect();
                // Never block capture: a frame that cannot be queued is dropped.
                if tx.try_send(bytes).is_err() && tx.is_closed() {
                    return;
                }
            }
        });
        Ok(Mic { child, _gain: gain })
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
struct Playback {
    queue: VecDeque<Vec<u8>>,
    bytes: usize,
    generation: u64,
    stopped: bool,
    child: Option<Child>,
}

impl Playback {
    fn flush(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.queue.clear();
        self.bytes = 0;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Raw playback with a bounded queue; a flush bypasses the queue and closes the player.
pub(super) struct Speaker {
    playback: Arc<(Mutex<Playback>, Condvar)>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Speaker {
    pub(super) fn start(platform: &Platform) -> Speaker {
        let pcm = platform
            .config()
            .audio
            .as_ref()
            .and_then(|a| a.playback.clone())
            .unwrap_or_else(|| "default".into());
        Self::with_spawn(move || {
            Command::new("aplay")
                .args(["-q", "-D", &pcm, "-t", "raw", "-f", "S16_LE"])
                .args(["-r", &SAMPLE_RATE.to_string(), "-c", "1"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()
        })
    }

    pub(super) fn with_spawn(spawn: impl Fn() -> Option<Child> + Send + 'static) -> Speaker {
        let playback = Arc::new((Mutex::new(Playback::default()), Condvar::new()));
        let shared = playback.clone();
        let worker = std::thread::spawn(move || {
            let mut sink: Option<std::process::ChildStdin> = None;
            let mut writer_generation = 0;
            loop {
                let (data, generation) = {
                    let (lock, wake) = &*shared;
                    let mut state = lock.lock().unwrap();
                    while state.queue.is_empty() && !state.stopped {
                        state = wake.wait(state).unwrap();
                    }
                    if state.stopped {
                        break;
                    }
                    let Some(data) = state.queue.pop_front() else {
                        continue;
                    };
                    state.bytes = state.bytes.saturating_sub(data.len());
                    if writer_generation != state.generation || state.child.is_none() {
                        sink = None;
                        writer_generation = state.generation;
                    }
                    if sink.is_none() {
                        if let Some(mut child) = spawn() {
                            sink = child.stdin.take();
                            state.child = Some(child);
                            if let Some(input) = &sink {
                                let fd = input.as_raw_fd();
                                // SAFETY: the worker owns this pipe. Nonblocking writes let
                                // it notice a flush even if a player stops reading.
                                let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
                                if flags < 0
                                    || unsafe {
                                        libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK)
                                    } < 0
                                {
                                    sink = None;
                                    state.flush();
                                }
                            }
                        }
                    }
                    (data, state.generation)
                };
                let Some(input) = sink.as_mut() else {
                    continue;
                };
                let mut remaining = data.as_slice();
                while !remaining.is_empty() {
                    {
                        let state = shared.0.lock().unwrap();
                        if state.stopped || state.generation != generation {
                            break;
                        }
                    }
                    match input.write(remaining) {
                        Ok(0) => break,
                        Ok(n) => remaining = &remaining[n..],
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5))
                        }
                        Err(_) => {
                            let mut state = shared.0.lock().unwrap();
                            if state.generation == generation {
                                state.flush();
                            }
                            break;
                        }
                    }
                }
            }
        });
        Speaker {
            playback,
            worker: Some(worker),
        }
    }

    // Direct media already has a paced playout buffer. Do not let a stalled
    // player accumulate a second backlog in front of the device.
    #[cfg(feature = "live-video")]
    pub(super) fn play_live(&self, pcm: Vec<u8>) -> Result<(), String> {
        if !self.playback.0.lock().unwrap().queue.is_empty() {
            self.flush();
        }
        self.play(pcm)
    }

    pub(super) fn play(&self, pcm: Vec<u8>) -> Result<(), String> {
        if pcm.is_empty() {
            return Ok(());
        }
        let mut state = self.playback.0.lock().unwrap();
        if state.queue.len() >= 128 || pcm.len() > MAX_WAITING_BYTES.saturating_sub(state.bytes) {
            return Err("voice playback buffer full".into());
        }
        state.bytes += pcm.len();
        state.queue.push_back(pcm);
        self.playback.1.notify_one();
        Ok(())
    }

    pub(super) fn flush(&self) {
        self.playback.0.lock().unwrap().flush();
    }

    pub(super) fn stop(mut self) {
        {
            let mut state = self.playback.0.lock().unwrap();
            state.stopped = true;
            state.flush();
        }
        self.playback.1.notify_one();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    #[test]
    fn playback_is_bounded_and_flush_interrupts_a_blocked_writer() {
        let speaker = Speaker::with_spawn(|| {
            Command::new("sleep")
                .arg("30")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()
        });
        assert!(speaker.play(vec![0; MAX_WAITING_BYTES + 1]).is_err());
        speaker.play(vec![1; MAX_WAITING_BYTES]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while speaker.playback.0.lock().unwrap().child.is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(speaker.playback.0.lock().unwrap().child.is_some());
        speaker.play(vec![2; MAX_WAITING_BYTES]).unwrap();
        assert!(speaker.play(vec![3]).is_err());
        let started = Instant::now();
        speaker.flush();
        {
            let state = speaker.playback.0.lock().unwrap();
            assert!(state.queue.is_empty() && state.child.is_none());
            assert_eq!(state.bytes, 0);
        }
        speaker.stop();
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
