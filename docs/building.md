# Building

## On a PC, to try the interface

You need Rust (1.80 or newer) and SDL2's development files.

```sh
cargo run --release -p goblin-ui            # the app with made-up data, in a window
cargo run --release -p goblin-ui -- --dark
```

Keys: arrows are the D-pad, Enter is A, Backspace is B, `A` is X, `S` is Y, `Q`/`W` are
L1/R1, `E`/`R` are L2/R2, Tab is Select, Space is Start, `M` is Menu, `F`/`G` are F1/F2.
Nothing here talks to Muse.

### Pixel avatar preview

The mock chat accepts a prepared avatar directory in `GOBLIN_DEMO_AVATAR`.
Keep the usual `avatar.png` and `meta.json` (for example, `{"size":176,"fps":10,"clips":{}}`).
To opt in, put a synthetic [v1 pixel pack](https://github.com/facebookincubator/muse-gadget-sdk/blob/5e011153dca517d7f75ac530ab868f083f38880d/protocols/PIXEL_AVATAR.md)
in `avatar.mspix` and add `pixel_source_key` to the local metadata with the expected
32-byte source key in hex. Use the fixture's key, independent of the pack being checked.
These are local preview files. The daemon does not download or install pixel packs.
Missing, mismatched or invalid packs leave the original still and clips in use.

Use the screenshot screens `chat` and `chat@speaking` to compare the poses.
Run `tools/test-in-container.sh --locked -p goblin-ui --lib -- pixel` to exercise the
mock chat and generated fixtures without preparing files.

## For the TrimUI Brick

The Brick's own SDL2 is used at run time, so the build only needs it to link
against. With a Brick connected over `adb`:

```sh
cargo install cargo-zigbuild        # and install zig
mkdir -p sysroot/tg5040/lib
adb pull /usr/trimui/lib/libSDL2-2.0.so.0 sysroot/tg5040/lib/
ln -sf libSDL2-2.0.so.0 sysroot/tg5040/lib/libSDL2.so

tools/build-device.sh --live-video                              # goblin-ui
cargo zigbuild --release --target aarch64-unknown-linux-gnu.2.28 -p goblind -p goblinctl --features goblind/live-video
tools/package-pak.sh                                            # target/pak/Goblin Link.pak
tools/package-pak.sh --install <adb serial>                     # or copy the folder yourself
```

`tools/package-pak.sh --zip` also writes `target/pak/Goblin.Link.pak.zip`, the release
archive in the layout NextUI's Pak Store installs: the pak's contents at the top level, with
`pak.json`.

Without a Brick to copy SDL2 from, `tools/build-device.sh` links against a stand-in made from
SDL2's function names (`tools/make-sdl2-stub.sh`). The app is the same either way: it loads
the handheld's own SDL2 when it runs. CI builds it this way (`tools/ci-build-pak.sh`) for
every pull request and every push to `main`, and keeps the zip with the run for 14 days.

## Releases

The **Release** workflow (`.github/workflows/release.yml`) makes every release. Start it
from `main` under Actions with a full commit SHA and a channel, `dev` or `stable`. It refuses
a commit whose latest CI run did not pass, and every run while the `release` environment has
no required reviewer. It builds the pak as CI does and publishes only after the owner approves
its publish job, which runs in that environment. Each release carries `Goblin.Link.pak.zip`
and `Goblin.Link.pak.zip.sha256`. Use `hermes-plugin/` from the tagged commit. The rules are in `tools/release.py`, tested by
`tools/test-release.py`. The environment guards only this workflow: anyone with write access
can still tag or release by hand, which immutable releases and a tag ruleset for `v*` would
stop.

**dev**, for testers: a commit on `main` with `RELEASE-NOTES.txt`. Its version is `main`'s stable version plus
`-dev.N`, N one more than the highest such tag: `v0.1.1-dev.1`, then `v0.1.1-dev.2`. The
build's own copy of `Cargo.toml` and `pak.json` says that version, so Settings shows it;
nothing is committed. It is a pre-release, never marked latest, so the README's links and
the store do not change.

**stable**:

1. Open a release PR that sets the workspace version in `Cargo.toml` and `Cargo.lock`, the
   same version prefixed with `v` in `pak.json`, and its `changelog` entry there. That entry
   opens the release notes. Set the same version in `hermes-plugin/plugin.yaml` (CI refuses a
   plugin version that differs from the workspace's).
2. When it is reviewed, contains `main`'s latest commit and its CI has passed, run the
   workflow on the PR's head commit with `stable`. It refuses unless `pak.json` names
   `v<Cargo.toml version>`, the version is plain `vX.Y.Z`, above the one `main` names, and
   its tag does not exist yet. The release is tagged at that commit and marked latest.
3. Verify the tag points at the reviewed SHA. Download the public ZIP and its
   checksum, verify the checksum, and compare the packaged manifest and notes
   with the reviewed commit and release page. Only then merge that exact PR
   head. This keeps the store on the previous version until its replacement
   is downloadable.

Both channels check the packaged UI decoder and daemon transport. Calls
remain audio-only until the owner enables **Live video** for the profile.
An update preserves that choice. CI also tests the default audio-only build.
Only a stable release changes the store version on `main`. The
[store comparator](https://github.com/LoveRetro/nextui-pak-store/blob/0c08c47d3a1cd0124675b570f6e8af20b772aa29/state/helpers.go#L345-L369)
ranks a prerelease below the same stable version. It may offer that stable build over a
manual dev install. Our update screen follows Goblin Link's release order instead.

## Update notes

Edit `RELEASE-NOTES.txt` for a dev build. Use plain paragraphs up to 2048 bytes.
Use the plain headings `Device`, `Muse` and `Hermes` on their own lines.
Separate sections with a blank line. Each profile sees the Device section. Each provider's
section appears only for its paired profiles. Start each section with a short
sentence on its own line. The optional draft quotes the first line of Device
and the matching provider, skipping links and lines over 96 bytes.
The dev stamp puts them under the generated tag in the build's copy of `pak.json`.
Stable builds use the matching changelog entry already there. The UI embeds that entry.
The Pak includes it as `WHATS-NEW.txt` with the tag. The publish job checks its digest
against the planned text and uses the file as the GitHub release notes.

For an unpublished test build only, export `GOBLIN_TEST_NOTES_COMMIT=$(git rev-parse HEAD)`
and build a clean archive of that commit after stamping the dev version there.
The draft links to that commit’s `RELEASE-NOTES.txt` in this repository. The link
works once the commit is pushed. Leave the variable unset for releases.

The launcher selects the existing data directory, including the older `musegadget`
location. It keeps one tag in `last-update` outside the Pak. A fresh install records
its version silently. After an upgrade, `update-offers` records which profiles
have read the notes and which pairings have received the option to draft a
message. Profiles added later qualify too. The random `profile-update-id`
follows a rename. The separate `update-id` survives token refreshes and
changes on re-pairing. Reading offline or unpaired leaves the paired offer
available. Unknown agents get general notes only. The editable message
links to the exact GitHub release. Only Start sends it to the verified pairing.
Dismissing or drafting records the highest version seen. Rolling back
doesn't lower it. Versions through v0.1.1 left no marker. For those, only a pre-existing
native UI log suggests a previous launch. We check its presence before opening it, never
its contents. Removing the log can hide an upgrade. Retained data can make a reinstall
look like an upgrade. The launcher leaves profiles and settings in place.

## Tests

```sh
tools/test-in-container.sh              # everything, in Docker
tools/test-in-container.sh -p goblin-ui   # one crate
```

Run them in the container, not directly: a few daemon tests start and kill processes.

## Useful switches

| Switch | What it does |
|---|---|
| `goblin-ui --screenshot <screen> out.png` | Draws one screen to a file, no window |
| `goblin-ui --benchmark` | Times drawing on the CPU |
| `goblin-ui --gpu-bench` | Says what the device's GPU renderer is and times it |
| `GOBLIN_UI_NO_GPU=1` | Draws every frame whole on the CPU |
| `GOBLIN_UI_STATS=1` | Prints frame times every five seconds |
| a file named `debug-input` in the data folder | Logs button events |
