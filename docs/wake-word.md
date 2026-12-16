# Foreground wake detection assessment (#204)

**Keep push-to-talk.** The [Linux detector](https://github.com/facebookincubator/muse-gadget-sdk/blob/3f2dceccc82274a3e6cea6fa3d7b30aac245abf8/linux/wakeword/README.md)
runs locally on synthetic input. This assessment adds no listener, setting,
model, service, or microphone permission to Goblin Link.

## Evidence and limits

At SDK `3f2dceccc82274a3e6cea6fa3d7b30aac245abf8`, the default detector
caught 9 of 9 eSpeak NG “Hey Muse” clips (US, British and Scottish English,
135, 160 and 185 words/minute). Silence, a 440 Hz tone and “open the menu”
gave zero detections. These short checks catch build regressions. They cannot
estimate accuracy in a room. The [model card](https://github.com/facebookincubator/muse-gadget-sdk/blob/3f2dceccc82274a3e6cea6fa3d7b30aac245abf8/esp32/components/muse_wakeword/models/README.md)
reports 0.38 false wakes/hour on 23.5 hours of real non-wake audio at
default sensitivity. The wake phrases and near misses were synthetic.
It accepted 5.7% of near misses. Real speakers remain unmeasured.

- Feeding 60 seconds of 24 kHz mono PCM through the SDK native resampler
  and detector used 0.170 CPU seconds on x86-64 Linux (0.28% of one core).
  This excludes capture, display and service startup.
- Ten cancellations of a waiting synthetic source closed it in at most
  0.35 ms in one run. Closing after a detection cleared admitted audio and
  left no readable frames in 0.11 ms. These are SDK timings. They do not
  measure input device shutdown or UI event handling.
- The GCC 13 AArch64 build of `libmuse_wakeword.so` was 198,560 bytes
  with embedded weights. Its highest required glibc symbol was 2.27, below
  the [2.28 target](../tools/build-device.sh). It requires the AArch64 loader,
  libc, libm and libstdc++ with CXXABI_1.3.9. The separately built `ww-run`
  utility requires glibc 2.34. Under QEMU with a matching cross runtime it
  detected one synthetic phrase and rejected a tone. This checks instruction
  compatibility only. Verify the actual firmware libraries and power draw
  before considering a package.

## Distribution review

The [SDK license inventory](https://github.com/facebookincubator/muse-gadget-sdk/blob/3f2dceccc82274a3e6cea6fa3d7b30aac245abf8/README.md#L81-L104) lists Apache-2.0
for the project and [training credits](https://github.com/facebookincubator/muse-gadget-sdk/blob/3f2dceccc82274a3e6cea6fa3d7b30aac245abf8/esp32/components/muse_wakeword/models/ATTRIBUTION.md)
for the model (public domain, CC0, CC BY). I found no separate weights
license in the model directory. Confirm the scope of the project license for
the embedded weights and preserve those credits before distributing.
Review the build's pinned archives and bundle the applicable notices,
including ExecuTorch's BSD, Apache, LLVM exception, NCSA and MIT material,
ESP-NN and microfrontend Apache notices and kissfft BSD notices. The Cargo
notice generator alone cannot inventory these components.

## Before enabling anything

Require a visible, explicit opt-in scoped to the foreground voice screen,
off by default. Keep detection and its short pre-roll in memory only. Never
forward waiting audio. The [SDK input](https://github.com/facebookincubator/muse-gadget-sdk/blob/3f2dceccc82274a3e6cea6fa3d7b30aac245abf8/linux/src/musegadget/wakeword_input.py)
can pass a second of pre-roll to a call. Discard that audio and require
explicit confirmation before transmitting any speech in a future trial.
On mute, screen lock, sleep, loss of focus, profile change or exit, revoke
admission first, cancel and close capture, discard all queues and reset the
detector. A late wake or failed close must never start a call. Preserve the
existing talk button even with no detector installed.

Test those transitions at the UI and capture boundary, including concurrent
wake and mute, before any field trial. Measure misses by voice, distance and
background noise, false triggers per hour with TV, music, similar phrases
and speaker feedback, and CPU, battery drain and temperature against idle
and push-to-talk on each handheld. Use consenting speakers and aggregate
counts only.

## Repeat the offline check

Use a clean SDK checkout at the revision above, a disposable x86-64 Linux
build directory, Python 3.12 (`audioop`), and an AArch64 GNU cross toolchain.
The SDK build verifies the three dependency archives. Stage everything
inside the ignored `target/wake-sim` because the runner mounts only this
checkout. Set `SDK` to the absolute checkout path, `ARM_LIB` to the
AArch64 runtime library directory and `SPEECH` to a staging directory
containing the Ubuntu 24.04 `espeak-ng` binary, `espeak-ng-data/` and its
shared libraries together. Use a fresh target directory for each run.

```sh
set -eu
test "$(git -C "$SDK" rev-parse HEAD)" = 3f2dceccc82274a3e6cea6fa3d7b30aac245abf8
D="$PWD/target/wake-sim"
mkdir -p "$D/linux/src" "$D/arm/lib"
bash "$SDK/linux/wakeword/build.sh" --out "$D"
CC=aarch64-linux-gnu-gcc CXX=aarch64-linux-gnu-g++ STRIP=aarch64-linux-gnu-strip \
  bash "$SDK/linux/wakeword/build.sh" --out "$D/arm" --deps "$D/archives" --offline
readelf -V "$D/arm/libmuse_wakeword.so" "$D/arm/ww-run"
cp -R "$SDK/linux/src/musegadget" "$D/linux/src/"
cp -R "$SPEECH" "$D/speech"
cp "$(command -v qemu-aarch64-static)" "$D/arm/"
for lib in ld-linux-aarch64.so.1 libc.so.6 libm.so.6 libstdc++.so.6 libgcc_s.so.1
do
  cp -L "$ARM_LIB/$lib" "$D/arm/lib/"
done
python3.12 -m pip install --target "$D/packages" websockets==16.0 cryptography==44.0.0
GOBLIN_TEST_IMAGE=python:3.12-slim tools/test-in-container.sh --locked \
  -p goblind --test wake_assessment -- --ignored --nocapture
```

The simulator creates synthetic PCM in memory and uses the container's
temporary filesystem for the ARM file reader. It needs no sound device,
account, model download at runtime or network in the test container.
