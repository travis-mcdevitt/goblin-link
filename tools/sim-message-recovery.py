"""Native SDL keyboard/controller path with a disposable local IPC peer only."""
import asyncio
import json
import os
from pathlib import Path
import tempfile

ROOT = Path(__file__).resolve().parents[1]
EXAMPLES = json.loads((ROOT / "docs/ipc-examples.json").read_text())["methods"]


def message(row, text):
    return dict(id=str(row), chat="main", role="assistant", text=text,
                at=0, state="done", origin="gadget")


async def exercise(tmp, audio):
    control, keys = tmp / "active", tmp / "keys"
    os.mkfifo(keys)
    ready = asyncio.Event()
    sent = []
    takes = []
    stages = iter([False, True, True, True])
    pairing = "muse-" + "1" * 32
    EXAMPLES["profile.list"]["result"]["profiles"][0].update(agent="muse", pairing_ref=pairing)
    discarded = []
    streams = asyncio.Queue()
    refreshing = asyncio.Event()
    resume = asyncio.Event()
    resume.set()
    history = [message(1, "A small map"), message(2, "A second choice")]

    async def fake(reader, writer):
        try:
            while line := await reader.readline():
                msg = json.loads(line)
                method = msg["method"]
                result = EXAMPLES.get(method, {}).get("result", {})
                if method == "daemon.status" and not resume.is_set():
                    refreshing.set()
                    await resume.wait()
                if method == "requests.list":
                    result = {"items": []}
                if method == "chat.history":
                    result = dict(messages=history, complete=True)
                reply = dict(id=msg["id"], ok=True, result=result)
                if method in ("voice.ptt_start", "voice.reply_start"):
                    assert not msg["params"].get("request")
                    if method == "voice.reply_start":
                        assert msg["params"] == {"chat": "main", "expected_pairing": pairing}
                        mode = "reply"
                    else:
                        mode = msg["params"]["mode"]
                    note = f"n-{len(takes)}"
                    reply["result"] = {"note": note, "max_seconds": 60}
                    takes.append([mode, None])
                elif method == "voice.ptt_stop":
                    assert msg["params"]["note"] == note
                    cancel = msg["params"].get("cancel", False)
                    if takes[-1][1] is not None:
                        assert cancel
                        discarded.append(note)
                    else:
                        takes[-1][1] = cancel
                    if cancel:
                        reply["result"] = {}
                    elif mode == "note":
                        reply["result"] = {"turn": "quick-note"}
                    elif next(stages):
                        await asyncio.sleep(.65)
                        reply["result"] = {"staged": note}
                    else:
                        reply = dict(id=msg["id"], ok=False, error=dict(code="unavailable", message="Fixture"))
                elif method == "voice.reply_send":
                    sent.append((method, msg["params"]))
                    reply["result"] = {"turn": "combined"}
                elif method in ("chat.send", "requests.decide") or method.startswith("voice."):
                    sent.append((method, msg["params"]))
                    error = "not_connected" if len(sent) == 1 else "uncertain"
                    reply = dict(id=msg["id"], ok=False, error=dict(code=error, message="Fixture"))
                writer.write(json.dumps(reply).encode() + b"\n")
                await writer.drain()
                if method == "profile.list":
                    await streams.put(writer)
                    ready.set()
        except ConnectionError:
            pass
        finally:
            writer.close()

    async with await asyncio.start_unix_server(fake, control):
        env = dict(os.environ, SDL_VIDEODRIVER="dummy", SDL_RENDER_DRIVER="software",
                   SDL_AUDIODRIVER="dummy", GOBLIN_UI_INPUT_FIFO=str(keys),
                   LD_LIBRARY_PATH=str(ROOT / "target/live-sim/sdl"))
        app = await asyncio.create_subprocess_exec(
            str(ROOT / "target/debug/goblin-ui"), "--live", "--socket", str(control),
            "--size", "1024x768", env=env, cwd=ROOT)
        try:
            await asyncio.wait_for(ready.wait(), 5)
            await asyncio.sleep(.6)
            with open(keys, "w", buffering=1) as fifo:
                async def press(*buttons):
                    print("\n".join(buttons), file=fifo)
                    await asyncio.sleep(.45)
                    assert app.returncode is None

                async def hold(cancel=False):
                    await press("r1-down")
                    await asyncio.sleep(.25)
                    if cancel:
                        await press("b")
                    await press("r1-up")

                await press("r1")
                await hold()
                assert takes == [["note", True], ["note", False]], takes

                async def reply(button, expected):
                    count = len(sent)
                    await press(button)
                    await press("up")
                    await press("a")
                    await press("a")
                    assert len(sent) == count
                    await press("start")  # No quote-only send.
                    assert len(sent) == count
                    if audio:
                        await press("r1")  # A short tap cannot send a note.
                        assert takes[-1] == ["reply", True], takes
                    await press("x", "a", "b")
                    before = len(takes)
                    refreshing.clear()
                    resume.clear()
                    event = dict(seq=4412, event="link.state", data=dict(state="online", since=1760000000000))
                    peer.write(json.dumps(event).encode() + b"\n")
                    await peer.drain()
                    await asyncio.wait_for(refreshing.wait(), 3)
                    await press("start", "r1")
                    resume.set()
                    await asyncio.sleep(.6)
                    assert len(takes) == before and len(sent) == count, (takes, sent)
                    if audio:
                        await hold(cancel=True)
                        await hold()  # Staging fails, typed text must survive.
                        await hold()
                        await press("b")  # Discard the late result.
                        await hold()
                        await asyncio.sleep(.75)
                        await press("b")  # Remove a ready attachment, keep text.
                        assert len(discarded) == 2, discarded
                        await hold()
                        await press("start")  # Still awaiting staging.
                        assert len(sent) == count, sent
                        await asyncio.sleep(.6)
                        await press("x", "a", "b")  # Edit after attaching.
                        assert takes[2:] == [["reply", True]] * 2 + [["reply", False]] * 4, takes
                    elif expected == "A new map":  # Hermes cannot combine text and audio.
                        await hold()
                        assert len(takes) == 2, takes
                    assert len(sent) == count, sent
                    await press("start", "start")
                    assert len(sent) == count + 1, sent
                    method, params = sent[-1]
                    assert method == ("voice.reply_send" if audio else "chat.send"), sent
                    expected_body = f"“{expected}”\n" + ("qq" if audio else "q")
                    assert params["chat"] == "main" and params["text"] == expected_body, params
                    assert not params.get("request")
                    if audio:
                        assert params["note"] == "n-7" and params["expected_pairing"] == pairing

                async def resend(button):
                    count = len(sent)
                    await press(button)
                    await press("a", "a", "a")
                    assert len(sent) == count
                    await press("start", "start")
                    assert len(sent) == count + 1 and sent[-1] == sent[-2], sent

                peer = await streams.get()
                await reply("up", "A small map")
                if audio:
                    print("quit", file=fifo)
                    assert await asyncio.wait_for(app.wait(), 3) == 0
                    print("SDL voice attachment, discard, edit, and one combined Muse send passed")
                    return
                await resend("l2")  # Refused.
                await press("up")
                await press("a")
                await press("b")   # Cancel while delivery is unknown.
                assert len(sent) == 2
                await press("b")
                await resend("up")  # Explicitly accept a possible duplicate.
                await press("l2")
                await press("a")
                # A replacement recipient cannot inherit the open Resend menu.
                history[:] = [message(7, "A new map"), message(8, "Another choice")]
                EXAMPLES["profile.list"]["result"]["profiles"][0].update(agent="hermes", pairing_ref="hermes-" + "2" * 32)
                peer.close()
                peer = await asyncio.wait_for(streams.get(), 6)
                await asyncio.sleep(.6)
                await press("start")
                assert len(sent) == 3
                await reply("l2", "A new map")
                await resend("up")
                assert len(sent) == 5 and all(m == "chat.send" for m, _ in sent)
                print("quit", file=fifo)
                assert await asyncio.wait_for(app.wait(), 3) == 0
                print("SDL ordinary R1, Muse and Hermes text replies, refused/uncertain resend, cancel, double taps and reconnect passed")
        finally:
            if app.returncode is None:
                app.kill()
                await app.wait()


async def main():
    for audio in (True, False):
        with tempfile.TemporaryDirectory() as folder:
            await asyncio.wait_for(exercise(Path(folder), audio), 60)


if __name__ == "__main__":
    asyncio.run(main())
