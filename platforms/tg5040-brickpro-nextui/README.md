# tg5040-brickpro-nextui

TrimUI Brick Pro running NextUI (`PLATFORM=tg5040`, `DEVICE=brickpro`). **Not qualified:** this file was written
from NextUI's source (`workspace/tg5040/platform/platform.h` and `platform.c`) and from the
TrimUI Brick's platform file. Nobody has run Goblin Link on this device.

Where it differs from the Brick is noted in `platform.toml`. The hooks are copies of the
Brick's and are equally untried here.

If you have one, see "Testing on a device nobody has tried" in `CONTRIBUTING.md` and the
qualification issue for this device. The app writes `GoblinLink/device-report.txt` on the SD
card the first time it starts on an unqualified device; that file is what we need most.

## Brick Pro preflight (#2)

- [ ] Record the pak and NextUI versions. Open **Tools → Goblin Link**.
      Check for a full 1024×768 picture and readable edges on pairing and chat.
- [ ] Check the report for `PLATFORM=tg5040 DEVICE=brickpro`. An existing
      report is kept. Check its model and remove private details before sharing.
      If absent, record that and the launcher environment if known.
- [ ] Try the D-pad, face buttons, shoulders, triggers, Select, Start and Menu
      against the hints. Check both volume keys. Record unexpected actions
      from stick clicks (9/10) or Home (15).
- [ ] In an authorized Muse session, check discovery, pairing, a typed reply,
      L4 (11) hold and release for a voice note, playback and R4 (12) for
      a two-way call and hang-up. Check vibration, sleep/wake and the model
      named by `handheld.about`. Note visible light zones beside the report's
      lights section. Stop at the first failure and record expected and actual results.

Desktop tests distinguish the full “Trimui Brick Pro” string from “Trimui Brick”
and check the profile's F1/F2 mapping. The 1024×768 goldens compare simulated
screens. Physical button numbers, display fit and peripherals still need a tester.
