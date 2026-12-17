"""Run from the ignored SDL smoke test in the isolated container, without a real daemon."""
import asyncio
import json
import os
import re
from pathlib import Path
import struct
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
SIM = ROOT / "target/live-sim"
EXAMPLES = json.loads((ROOT / "docs/ipc-examples.json").read_text())["methods"]
PICTURE = (ROOT / "crates/goblin-ui/src/probe.h264").read_bytes()


async def exercise(directory, enabled, approval=False, held=False):
    control = directory / "active"
    frames = directory / ".video-c-1.sock"
    keys = directory / "keys"
    os.mkfifo(keys)
    pressed = asyncio.Queue()
    ready = asyncio.Event()
    live = asyncio.Event()
    backlog = enabled and not (held or approval)
    cleared = asyncio.Event()
    failed = asyncio.get_running_loop().create_future()

    async def ipc(reader, writer):
        try:
            while line := await reader.readline():
                msg = json.loads(line)
                method = msg["method"]
                reply = EXAMPLES.get(method, {}).get("result", {})
                if method == "requests.list" and not approval:
                    reply = {"items": []}
                if method == "settings.get":
                    reply = {"values": {"voice.live_video": enabled}}
                assert method not in ("chat.send", "requests.decide")
                if method.startswith("voice."):
                    await pressed.put((method, msg["params"]))
                writer.write(json.dumps({"id": msg["id"], "ok": True, "result": reply}).encode() + b"\n")
                await writer.drain()
                if method == "voice.call_start":
                    # Repaint the controls repeatedly between sparse frames. A
                    # fresh texture upload for each redraw must fail this case.
                    for i in range(13 if held else 1):
                        if i:
                            await asyncio.sleep(.2)
                        state = "listening" if i % 2 else "speaking"
                        data = {"state": state, "muted": False, "seconds": 1.0 + i * .2}
                        event = {"seq": 4412 + i, "event": "voice.call", "data": data}
                        writer.write(json.dumps(event).encode() + b"\n")
                        await writer.drain()
                    if backlog:
                        # Keep delivering pictures while the source reports loss.
                        # Waiting for local decoder silence would miss this case.
                        await live.wait()
                        await asyncio.sleep(.5)
                        for seq, video_state in [(4413, "unavailable"), (4414, "live")]:
                            data = dict(state="speaking", muted=False, seconds=2, video=video_state)
                            event = {"seq": seq, "event": "voice.call", "data": data}
                            writer.write(json.dumps(event).encode() + b"\n")
                            await writer.drain()
                            if video_state == "unavailable":
                                await cleared.wait()
                if method == "settings.get":
                    ready.set()
        except (ConnectionError, BrokenPipeError):
            pass
        finally:
            writer.close()

    async def video(reader, writer):
        try:
            assert enabled, "video connected without opt-in"
            assert await reader.readexactly(1) == b"R"
            for i in range(10 if held else 160):
                writer.write(struct.pack(">I", len(PICTURE)) + PICTURE)
                await writer.drain()
                if i == 4:
                    assert await reader.readexactly(1) == b"L"
                    live.set()
                await asyncio.sleep(1 if held and i >= 4 else .04)
        except ConnectionError:
            pass
        finally:
            writer.close()

    async def checked(callback, reader, writer):
        try:
            await callback(reader, writer)
        except Exception as exc:
            if not failed.done():
                failed.set_exception(exc)

    async with (
        await asyncio.start_unix_server(lambda r, w: asyncio.create_task(checked(ipc, r, w)), control),
        await asyncio.start_unix_server(lambda r, w: asyncio.create_task(checked(video, r, w)), frames),
    ):
        env = dict(os.environ, GOBLIN_UI_STATS="1", SDL_VIDEODRIVER="dummy", SDL_RENDER_DRIVER="software",
                   SDL_AUDIODRIVER="dummy", GOBLIN_UI_INPUT_FIFO=str(keys),
                   LD_LIBRARY_PATH=str(SIM / "sdl"), PATH=f"{SIM}:/usr/bin:/bin")
        app = await asyncio.create_subprocess_exec(
            str(ROOT / "target/debug/goblin-ui"), "--live", "--socket", str(control),
            "--size", "1024x768", env=env, cwd=ROOT, stderr=asyncio.subprocess.PIPE)
        try:
            await asyncio.wait_for(ready.wait(), 5)
            await asyncio.sleep(.6)
            with open(keys, "w", buffering=1) as keys_out:
                print("f2", file=keys_out)
                method, params = await asyncio.wait_for(pressed.get(), 2)
                assert method == "voice.call_start" and params.get("video") is (True if enabled else None)
                prefix = b""
                if enabled:
                    await asyncio.wait_for(live.wait(), 4)
                    if backlog:
                        prefix = await asyncio.wait_for(app.stderr.readuntil(b"stats: video cleared\n"), 2)
                        cleared.set()
                        print("Source loss cleared queued pictures before input stopped")
                    await asyncio.sleep(4.5)
                await asyncio.sleep(.6)
                for key, expected in [("f1", "voice.call_mute"), ("b", "voice.barge_in"), ("f2", "voice.call_end")]:
                    started = time.monotonic()
                    print(key, file=keys_out)
                    method, params = await asyncio.wait_for(pressed.get(), 1)
                    assert method == expected, method
                    if key == "f1":
                        assert params["muted"] is True
                    print(f"video {enabled} {key} to IPC {(time.monotonic() - started)*1000:.1f} ms")
                print("quit", file=keys_out)
                assert await asyncio.wait_for(app.wait(), 1) == 0
                stats = (prefix + await app.stderr.read()).decode()
                if enabled:
                    copies = re.search(r"stats: video copies ([0-9]+) uploads ([0-9]+)", stats)
                    if approval:
                        assert not copies, stats
                        print("Pending approval remained above video")
                    elif held:
                        assert copies and 1 <= int(copies[2]) <= 10 < int(copies[1]), stats
                        print("Held picture", copies[0])
                    else:
                        assert copies and 60 <= int(copies[2]) <= min(160, int(copies[1])), stats
                        print(copies[0])
                if failed.done():
                    failed.result()
        finally:
            if app.returncode is None:
                app.kill()
                await app.wait()
                print((await app.stderr.read()).decode())


async def upgrade(directory, switch=None, agent="muse"):
    """Exercise the native composer against an isolated, synthetic daemon."""
    control, keys = directory / 'active', directory / 'keys'
    marker = directory / 'last-update'
    marker.write_text('v0.0.1\n')
    os.mkfifo(keys)
    ready = asyncio.Event()
    sent = asyncio.Queue()
    streams = asyncio.Queue()
    key = agent + '-' + '1' * 32
    name = 'Pip' if agent == 'muse' else 'Nori'

    async def ipc(reader, writer):
        try:
            while line := await reader.readline():
                msg = json.loads(line)
                method = msg['method']
                reply = EXAMPLES.get(method, {}).get('result', {})
                if method == 'profile.list':
                    reply = dict(active='dev', profiles=[dict(name='dev', paired=True,
                                 has_sdk_token=True, agent=agent, pairing_ref=key,
                                 profile_ref="profile-" + "1" * 32)])
                if method == 'daemon.status':
                    reply = dict(reply, agent={'name': name})
                if method == 'requests.list':
                    reply = {'items': []}
                if method in ('chat.send', 'requests.decide') or method.startswith('voice.'):
                    await sent.put((method, msg['params']))
                response = dict(id=msg['id'], ok=True, result=reply)
                if method == 'chat.send':
                    response = dict(id=msg['id'], ok=False, error=dict(code='rejected', message='Fixture'))
                writer.write(json.dumps(response).encode() + b'\n')
                await writer.drain()
                if method == 'profile.list':
                    await streams.put(writer)
                    ready.set()
        except ConnectionError:
            pass
        finally:
            writer.close()

    async with await asyncio.start_unix_server(ipc, control):
        env = dict(os.environ, SDL_VIDEODRIVER='dummy', SDL_RENDER_DRIVER='software',
                   SDL_AUDIODRIVER='dummy', GOBLIN_UI_INPUT_FIFO=str(keys),
                   GOBLIN_UPDATE_DIR=str(directory), LD_LIBRARY_PATH=str(SIM / 'sdl'))
        app = await asyncio.create_subprocess_exec(
            str(ROOT / 'target/debug/goblin-ui'), '--live', '--socket', str(control),
            '--size', '1024x768', env=env, cwd=ROOT)
        try:
            await asyncio.wait_for(ready.wait(), 5)
            await asyncio.sleep(.6)
            with open(keys, 'w', buffering=1) as fifo:
                assert marker.read_text().strip() == 'v0.0.1' and sent.empty()
                print('down\nup\na', file=fifo)
                await asyncio.sleep(.6)
                pak = json.loads((ROOT / 'pak.json').read_text())
                tag = pak['version']
                assert marker.read_text().strip() == tag and sent.empty()
                if switch:
                    print('x', file=fifo)  # edit the suggested text
                    writer = await asyncio.wait_for(streams.get(), 1)
                    if switch == 'event':
                        event = dict(seq=4412, event='daemon.profile_changed', data={'profile': 'work'})
                        writer.write(json.dumps(event).encode() + b'\n')
                        await writer.drain()
                    else:
                        # Even a replacement daemon advertising the same profile
                        # name must not inherit a draft from the old connection.
                        writer.close()
                        await asyncio.wait_for(streams.get(), 5)
                    await asyncio.sleep(.5)
                    print('start', file=fifo)
                    await asyncio.sleep(.4)
                    print('quit', file=fifo)
                    assert await asyncio.wait_for(app.wait(), 2) == 0 and sent.empty()
                    print('No stale update sent after', switch)
                    return
                print('start', file=fifo)
                method, params = await asyncio.wait_for(sent.get(), 2)
                assert method == 'chat.send' and params['chat'] == 'main'
                sha = os.environ.get('EXPECTED_NOTES_COMMIT')
                base = 'https://github.com/travis-mcdevitt/goblin-link'
                url = f'{base}/blob/{sha}/RELEASE-NOTES.txt' if sha else f'{base}/releases/tag/{tag}'
                print('Expected draft link', url, flush=True)
                sections = {part.splitlines()[0]: part.splitlines()[1]
                            for part in pak['changelog'][tag].split('\n\n')}
                summary = f"{sections['Device']} {sections[agent.title()]}"
                assert params['text'] == (
                    f'Hi {name}, I updated Goblin Link to {tag}. {summary} '
                    f'Please read the release notes for our setup: {url}')
                assert params['expected_pairing'] == key
                assert not params.get('request')
                # A refused guarded draft must not have a plain Resend shortcut.
                for button in ('up', 'a', 'start'):
                    await asyncio.sleep(.45)
                    print(button, file=fifo)
                await asyncio.sleep(.45)
                print('quit', file=fifo)
                assert await asyncio.wait_for(app.wait(), 2) == 0 and sent.empty()
                print(agent, 'update drafted locally. Only Start sent one message.')
        finally:
            if app.returncode is None:
                app.kill()
                await app.wait()


async def main():
    for switch in [None, 'event', 'reconnect']:
        with tempfile.TemporaryDirectory() as tmp:
            await upgrade(Path(tmp), switch)
    with tempfile.TemporaryDirectory() as tmp:
        await upgrade(Path(tmp), agent='hermes')
    for enabled, approval in [(False, False), (True, False), (True, True)]:
        with tempfile.TemporaryDirectory() as tmp:
            await exercise(Path(tmp), enabled, approval)
    with tempfile.TemporaryDirectory() as tmp:
        await exercise(Path(tmp), True, held=True)


if __name__ == "__main__":
    asyncio.run(main())
