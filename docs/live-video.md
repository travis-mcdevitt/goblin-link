# Experimental Muse Live video

This is a simulator build for #203. The ordinary build has no direct call
transport. Leave the feature out of release builds until live interoperability,
handheld performance and owner review of the new network path are complete.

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
presentation. A new stream needs an IDR with SPS. The current decoder accepts
progressive Baseline 4:2:0, at most 768 pixels along either coded edge and
393,216 coded pixels. Resizing needs a fresh IDR. A gap restores the avatar
and requests a keyframe. A stuck or failed decoder gets one restart.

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
cargo build --locked -p goblin-ui --features live-video
export GOBLIN_TEST_IMAGE=python:3.12-slim
tools/test-in-container.sh --locked -p muse-rtc -- --include-ignored --nocapture
tools/test-in-container.sh --locked -p goblin-ui --features live-video --lib -- --ignored --nocapture real_decode_gap_and_resize
tools/test-in-container.sh --locked -p goblin-ui --features live-video --lib -- --ignored --nocapture sdl_smoke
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
