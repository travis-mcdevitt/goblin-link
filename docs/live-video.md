# Experimental Muse Live video

Stable packages exclude the direct media transport. Development prereleases
can include experimental video with explicit owner review of the network path
on the PR and approval in the protected release environment. Leave video out
of stable builds until live interoperability and handheld performance are verified.

Video is off by default. Enabling it lets the media server selected by Muse
see your public IP address. It receives microphone audio, never camera video.
Follow-up speech may be missed. Captions and spoken hang-up are unavailable
on this path. Use the end-call button to hang up.

The daemon and UI must both be built with `live-video`. The profile switch
`voice.live_video` defaults to off. The UI requests video only on a Muse call
with that switch on. A profile change clears the viewer and its cached opt-in.
The daemon checks the profile, request, registered Muse link and decoder
readiness before requesting an endpoint. It never advertises a new command.

## Media boundary

The reference is the [Linux SDK at 535b32d](https://github.com/facebookincubator/muse-gadget-sdk/tree/535b32d7413153dcb908ea2166b5a609c5c6951b/linux/src/musegadget).
See `video_call.py` for admission and cleanup, `rtc/join.py` for track
selection, and `rtc/media.py` for connectivity checks and media direction.
The authenticated voice session carries signaling. The selected media peer
sees the caller's network address. See [SECURITY.md](../SECURITY.md).

* JOIN fields 11 and 12 select assistant audio and assistant video. There
  is no local camera, capture device for video or outgoing video encoder.
* The daemon sends only Opus on SSRC 100 and keyframe feedback from 101.
  It accepts Opus on 200 and H.264 on 201. The Opus clock advances by 960
  per 20 ms. The microphone and speaker use 480 samples at 24 kHz.
  The recorder supplies 40 ms blocks, sometimes several together. The
  send loop holds up to 160 ms in order, drops the oldest excess and
  clears pending samples during mute and assistant playback. The transition
  tick discards queued reads on unmute, interruption and expiry of the echo
  tail, so audio already buffered while gated cannot start another turn.
* The normal audio call remains available before JOIN. After any attempted
  JOIN a fallback requires an acknowledged end-call. A muted or cancelled
  attempt never redials. Losing the media path during a call ends it.
* Direct calls have no captions, turn events, server cancellation or
  spoken-goodbye detection. Interrupt flushes local playback, reopens the
  microphone and suppresses the current reply until 300 ms of quiet or 3 s.
* The display runs independently of audio. Closing the last control client
  ends capture. Losing only the video stream leaves the call running.

The private [IPC relay](ipc.md) limits each picture to 256 KiB and 256 NALs.
The sender holds at most eight queued pictures and a 512 KiB byte budget
including the active write. The viewer reads one unit at a time, with a
deadline on decoder writes. It keeps only the latest decoded frame for
presentation. When call controls repaint over the same picture, SDL reuses
the texture. The UI keeps a weak reference to identify the uploaded frame.
It drops the texture when the picture is hidden. A new stream needs an IDR with SPS. The current decoder accepts
progressive Baseline 4:2:0, at most 768 pixels along either coded edge and
393,216 coded pixels. Resizing needs a fresh IDR. A gap restores the avatar
and requests a keyframe. A stuck or failed decoder gets one restart.

The picture keeps its aspect ratio. For the surrounding matte, the decoder
samples 16 points just inside each side. At least 24 of the 32 must agree
with the median colour. Busy edges retain the previous matte or the theme
background if none was found. A change must persist for three frames before
the matte eases toward it. The UI uses its normal page clear and restores
the theme whenever the picture is hidden.

The two-second deadline starts at the last complete video unit. Both the
daemon and viewer expire video after 1.75 s, leaving 250 ms for the audio
tick, relay, UI polling and presentation. The viewer watches input and
decoded output separately. A buffered picture cannot extend an input gap,
and fresh input cannot mask a stalled decoder. If the daemon reports loss
first, the UI hides queued pictures until the daemon reports live video
again. The simulator checks the
daemon state and the first SDL presentation without the old texture against
the original two-second limit. A completed SDL call does not measure when
pixels become visible on a physical panel.

## Reproduce without a device

Use the repository CI toolchain and CMake. The media crate declares Rust
1.88. The target is AArch64 GNU/Linux with glibc 2.28. Use a separate Cargo
target per checkout. Run test binaries only through the container runner.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked --workspace --all-targets --features goblind/live-video,goblin-ui/live-video -- -D warnings
tools/test-in-container.sh --locked --workspace
tools/test-in-container.sh --locked --workspace --features goblind/live-video,goblin-ui/live-video
python3 tools/third_party_licenses.py --check
```

The optional interop tests use disposable inputs under `target/live-sim/`.
Keep them outside the package and out of version control.

* Put the pinned SDK's `linux/src` and `linux/tests` there under `linux/`.
  Put Python 3.12 packages in `packages/`. The reference run used
  cryptography 44.0.0, websockets 16.0, pytest 8.4.2 and imageio-ffmpeg
  0.6.0, with their dependencies.
* Supply an executable `ffmpeg` with libx264, H.264 decoding and Y4M output
  and a host-architecture `libopus.so.0` in that directory for the SDK peer.
  The reference run used static FFmpeg 7.0.2. The Rust daemon links Opus
  statically. The app probes its own FFmpeg with a solid red synthetic
  448 by 768 keyframe, trying both passthrough flag spellings.
* For the desktop smoke test supply the SDL2 runtime and its dependencies in
  `sdl/` beneath that directory if absent from the image. Build the debug UI
  before testing. The test uses dummy SDL drivers, a temporary Unix socket,
  the normal UI input FIFO, and the repository's synthetic IPC examples.

```sh
tools/test-live-call.sh
export GOBLIN_TEST_IMAGE=python:3.12-slim
tools/test-in-container.sh --locked -p muse-rtc -- --include-ignored --nocapture
tools/test-in-container.sh --locked -p goblin-ui --features live-video --lib -- --ignored --nocapture real_decode_gap_and_resize
tools/test-in-container.sh --locked -p goblin-ui --features live-video --lib -- --ignored --nocapture paced_decode
tools/test-in-container.sh --locked -p goblin-ui --features live-video --lib -- --ignored --exact live_video::tests::decoder_soak --nocapture
```

The last command is the only invocation with a 660 s timeout. All other
invocations retain the normal 300 s limit. Run timing tests individually.
The SDK peer compares five seconds of microphone packet intervals without
video to five seconds with video and checks the Rust playout queue. The
60 s decoder test measures relay submission to decoded frame availability.
The soak samples the test process and its verified FFmpeg child every ten
seconds after warm-up. These are separate measurements. They do not establish
end-to-end latency, audio driver underruns, firmware compatibility, sustained
display rate or power use on a handheld.

## Microphone diagnostics

Only playback above RMS 300 extends echo suppression. The last such frame
covers 20 ms of sound and a 300 ms tail. Continuous quieter packets do not
renew the deadline. On reopening, the pump discards the transition batch
and accepts fresh reads from the next tick. Mute still takes precedence.

The daemon writes one local `RTC mic` summary at info level when the
direct media pump stops, including on local hang-up. It contains counts
only, without samples, measured levels, identifiers or a turn timeline.

* `reads` counts 40 ms blocks taken from the recorder channel. `sent`
  counts successful 20 ms audio sends, including silence.
* `muted` and `echo` count sends during each condition and may overlap.
  `echo_ends` counts exits from echo suppression, including interruption.
  `starved` counts sends with an open gate and no queued capture samples.
* `signal` counts sends that met the existing microphone activity check.
  `signal_after_echo` counts those after the first exit from suppression.
  Activity can include background noise. A successful send does not
  establish receipt, speech recognition or a completed provider turn.

## Native call simulation

Run `tools/test-live-call.sh` after staging FFmpeg and SDL as above. It
builds the matching UI every time because the ordinary workspace build can
replace it. Both checks run through the container runner. They need no
account, audio hardware, handheld or SDK checkout.

The first check covers the default setting, explicit video and a pending
approval. It also redraws the controls over at most ten pictures and checks
that the copy count exceeds the number of uploads. The second runs the
native UI at 1024 × 768 against the IPC server
with fixture replies. The real daemon call loop, speaker worker, private
video socket, FFmpeg and SDL run together. A synthetic peer exchanges PCM
at 20 ms intervals and sends a moving 448 × 768 H.264 pattern at 25 fps.
Each reply requires speech followed by 200 ms of quiet. The test verifies
all three replies at the speaker sink. After the first reply, capture pauses
for 720 ms without closing. Two follow-up phrases then arrive in bursts of
three 40 ms recorder blocks. The second starts with the first fresh burst
after the echo gate releases. The test checks all 36 packets of each phrase,
including while near-silent incoming packets continue. Separate tests
cover the precise gate deadline and closing the recorder with the peer
still up, which must end the call with exactly one cleanup.
The peer pauses pictures for five seconds and resumes with an IDR. The
test checks muted silence, resumed microphone input, speaker progress during
the gap, loss and recovery of the live state, interruption, hang-up, cleanup
and UI exit. It sends keys through the UI input FIFO.

With `GOBLIN_UI_STATS` enabled, `video copies` counts successful SDL copies,
including redraws. `uploads` counts those that needed new pixels. Expect
100 to 130 uploads in the uninterrupted five-second sample and more fresh
pictures after recovery. The test compares the p99 absolute deviation
from a 20 ms send interval during five seconds of video and five seconds
without new pictures. The allowed increase is 10 ms. It also checks
interruption to microphone reopening under 100 ms and hang-up under one
second. The fake peer bypasses the live network and codecs for audio.
The separate SDK interop test covers encrypted media and Opus. Its
synthetic peer replies three times, each time only after decoding speech
followed by 200 ms of quiet. This does not measure provider turn detection.

## Brick decoder measurement

A TrimUI Brick running Linux 4.9.191 and stock FFmpeg 6.1 passed the
single-frame probe. The warm probe took about 50 ms. With synthetic
Constrained Baseline input at 448 × 768 and approximately 1 Mbit/s, a
paced minute produced all 1,500 frames. FFmpeg used 23.2 CPU seconds
and reported 15,000 KiB peak RSS. The output went to a byte counter.
This measured only decoding. The handheld still needs a full display,
audio, sustained thermal and power check before enabling the feature.

## Proposed Brick check, pending separate approval

Keep the production feature off. The Office fixture is container-only.
Before a hardware session, review a separate foreground adapter using the
same synthetic peer, generated microphone samples, isolated IPC and real
low-volume playback. Require a free display, a private executable RAM
directory, usable thermal and frequency counters, and a way to return to
the previous foreground. Do not run the installer, boot hook or normal
launcher. They can write to persistent storage. Use no pairing, account,
network, camera or microphone. Leave the mixer and CPU governor unchanged.

1. Verify the approved binaries and fixture by checksum. Give the adapter
   a 0700 scratch directory and the UI a private socket and input FIFO.
   Start with video off. Record 60 s idle and 60 s audio-only.
2. Enable video only in the fixture and run 448 × 768 at 25 fps and about
   1 Mbit/s for ten minutes. Sample aggregate CPU, RSS, thermal zones,
   clock rate, cooling state and available power counters every ten seconds.
   Require at least 20 fresh pictures presented per second in steady
   five-second windows, zero playback underruns, at most 10 ms extra p99
   audio tick error, total CPU at most 60% and no throttling. Verify visible
   motion separately from SDL upload counts. End the run on a thermal
   warning, throttling, unsafe sound or unresponsive controls.
3. In a short follow-up, mute and unmute with F1. Withhold only pictures for
   five seconds. Verify visible avatar fallback within two seconds, continuous
   audio and recovery at the next IDR. Check B to microphone reopening under
   100 ms and F2 to media stop under one second. Use a hard session deadline
   and record only aggregate measurements.
4. On every exit hang up, quit and reap only the adapter's children. Verify
   the private sockets and playback handles closed. Remove only the verified
   scratch directory, restore the foreground and confirm sound and controls.
   Missing measurements leave that hardware gate open.
