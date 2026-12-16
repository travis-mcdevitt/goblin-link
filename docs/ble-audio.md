# Bluetooth Live audio assessment (#205)

**Keep calls on Wi-Fi and BLE for setup.** At SDK
`d3a8b322a96c455b92a29b43051449f3c6aee52b`, the public Linux implementation
has [setup](https://github.com/facebookincubator/muse-gadget-sdk/blob/d3a8b322a96c455b92a29b43051449f3c6aee52b/linux/src/musegadget/ble_setup.py) but no Live audio
peripheral. Goblin Link's [BlueZ service](../crates/muse-pair/src/ble.rs)
likewise only implements setup. The [Live protocol](https://github.com/facebookincubator/muse-gadget-sdk/blob/d3a8b322a96c455b92a29b43051449f3c6aee52b/protocols/mgcommands.h#L625-L710)
and [ESP32 implementation](https://github.com/facebookincubator/muse-gadget-sdk/blob/d3a8b322a96c455b92a29b43051449f3c6aee52b/esp32/components/muse_gadget_ble/README.md#L620)
establish feasibility on a different stack. No call control, bridging,
pairing, advertising or permission change is included here.

## Transport prerequisites

- The phone is the central and GATT client. The signed-in Muse app owns
  the conversation and must have completed its voice setup and microphone
  permission flow. Neither the [Android](https://github.com/facebookincubator/muse-gadget-sdk/blob/d3a8b322a96c455b92a29b43051449f3c6aee52b/android/musegadgetstest/README.md#L283)
  nor [iOS](https://github.com/facebookincubator/muse-gadget-sdk/blob/d3a8b322a96c455b92a29b43051449f3c6aee52b/ios/musegadgetstest/README.md#L289) SDK test app implements
  Live. I found no public phone version matrix for this Linux use case.
  Confirm app support for this peripheral and codec set before integration.
- The handheld would need the separate Muse Gadgets GATT peripheral, control
  and data subscriptions, status exchange, Live capability `0x85`, existing
  owner verification and negotiated audio formats. A setup connection conveys
  no call authority. Require explicit selection and verified ownership before
  audio. Never silently switch transports, start pairing or resume a lost call.
- A local start asks the phone to connect. Handle connecting, live, failed,
  ended and idle. The ESP32 reference keeps an unanswered start across
  disconnect until answered, cancelled or expired at 30 seconds. The phone
  normally times out its join at 45 seconds. Only while connecting, end
  after 60 seconds without any state update. Repeated connecting resets
  that timer. For Goblin Link, cancel unanswered requests on exit or link
  loss to prevent replay. Drop capture, playback, pending writes and
  credits at disconnect. No automatic redial.
- Use visible push-to-talk. A fresh hold sends speech. Do not advertise
  hands-free. Use one credit-limited reply stream for the call and flush
  queued audio on interruption. A peer without flush needs a drop and restart.

## Audio contract

The [framing rules](https://github.com/facebookincubator/muse-gadget-sdk/blob/d3a8b322a96c455b92a29b43051449f3c6aee52b/protocols/mgcommands.h#L316-L408) distinguish
capture from playback. A Live talk hold uses LC3 when available (default
16 kHz, 32 kbit/s, 10 ms). SBC is the ordinary fallback on builds without
LC3. The wider protocol also defines signed little-endian PCM16 and optional
Opus. Negotiate per direction, frame size, MTU and credit before sending.
Do not assume the phone accepts every SDK codec.

Opus capture is CELT-only mono, 16 kHz, 20 ms, 16 kbit/s CBR, 40 bytes per
notification. Reply writes carry one mono CELT-only packet each, one frame
of 2.5 to 20 ms at the negotiated packet size. This differs from the Opus
RTP transport in #203. The [framing change](https://github.com/facebookincubator/muse-gadget-sdk/pull/635)
does not establish Linux or phone support by itself.

## Repeat the offline assessment

Use a clean, disposable SDK checkout at the revision above. On x86-64 Linux
with Python 3.12 and GCC, the build helper uses the SDK's pinned, SHA-256
checked libopus 1.6.1 archive. Set `MUSE_OPUS_TARBALL` to a local copy to
build offline. The helper only compiles. Run the binaries in the isolated
repository runner.

```sh
python3 -B tools/build-ble-assessment.py "$SDK"
tools/test-in-container.sh --locked -p muse-pair --test ble_assessment -- --ignored --nocapture
tools/test-in-container.sh --locked -p muse-pair
```

The SDK's simulated central exercised 58 checks in the standard LC3 build,
including start, answer, failure, cancellation, disconnect, pending requests,
held playback and capture callbacks. Opus adds a status notification, so
the upstream lifecycle assertions about the last notification apply to the
standard profile only. The separate playback build with Opus enabled passed
252 synthetic streams with zero underruns and every frame played. Mixed
20 and 10 ms packets can exceed nominal depth by up to 5 ms in that fixture.
Two flushes emptied the live queue. After interruption SBC, PCM, LC3 at 16
and 24 kHz, and Opus matched fresh decoders.

The pinned [playback harness](https://github.com/facebookincubator/muse-gadget-sdk/blob/d3a8b322a96c455b92a29b43051449f3c6aee52b/esp32/tests/mg_play_harness.c#L1023-L1062)
also checks two pauses between replies while the stream stays open. With
4 ms left in the speaker queue, the SDK must report silence after
the 300 ms tail and stay clear until the next reply. Both pauses must count
as reply boundaries without adding underruns.

This tests upstream code in memory. It exercises no radio, microphone,
account, proof exchange or actual phone. A Linux implementation would still
need a documented trust and transport contract, tests with a compatible
phone simulator, queue limits under loss and reconnect, and shutdown tests
for every state. Separately qualify real BlueZ peripheral support, negotiated
MTU, sustained throughput, latency, audio routing, power and coexistence
with Wi-Fi on each handheld.
