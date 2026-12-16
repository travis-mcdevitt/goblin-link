# tg5040-smartpro-nextui

TrimUI Smart Pro running NextUI (`PLATFORM=tg5040`, `DEVICE=smartpro`). **Not qualified:** this file was written
from NextUI's source (`workspace/tg5040/platform/platform.h` and `platform.c`) and from the
TrimUI Brick's platform file. Nobody has run Goblin Link on this device.

Where it differs from the Brick is noted in `platform.toml`. The hooks are copies of the
Brick's and are equally untried here.

If you have one, see "Testing on a device nobody has tried" in `CONTRIBUTING.md` and the
qualification issue for this device. The app writes `GoblinLink/device-report.txt` on the SD
card the first time it starts on an unqualified device; that file is what we need most.

## Smart Pro preflight (#3)

- [ ] Record the pak and NextUI versions. Open **Tools → Goblin Link**.
      Check pairing, chat and settings at 1280×720 for stretching, clipped
      hints and unreadable edges.
- [ ] Check the report for `PLATFORM=tg5040 DEVICE=smartpro`. An existing
      report is kept. Verify its model and remove private details before sharing.
      If absent, record that and the launcher environment if known.
- [ ] Try the D-pad, face buttons, shoulders, triggers, Select, Start and Menu
      against the hints. Check system volume up (128) and down (129).
      Record any stick-click actions.
- [ ] In an authorized Muse session, check discovery, pairing and a typed reply.
      In chat with the keyboard closed, hold R1 and release to send a voice
      note. Check playback. F1 and F2 are unbound. Record the F2 call hint
      as unreachable and suggest a comfortable unused control for calls.
- [ ] Check vibration, sleep/wake and the model named by `handheld.about`.
      Note any ring lights or video output observed. Stop at the first failure
      and record expected and actual results.

Desktop tests check the missing F1/F2 bindings and voice-note button handling.
The golden suite covers 1024×768 and 640×480. A 1280×720 screenshot can
check the layout, but physical controls, audio and display fit remain unverified.
