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


async def exercise(tmp):
    control, keys = tmp / "active", tmp / "keys"
    os.mkfifo(keys)
    ready = asyncio.Event()
    sent = []
    streams = asyncio.Queue()
    history = [message(1, "A small map"), message(2, "A second choice")]

    async def fake(reader, writer):
        try:
            while line := await reader.readline():
                msg = json.loads(line)
                method = msg["method"]
                result = EXAMPLES.get(method, {}).get("result", {})
                if method == "requests.list":
                    result = {"items": []}
                if method == "chat.history":
                    result = dict(messages=history, complete=True)
                reply = dict(id=msg["id"], ok=True, result=result)
                if method in ("chat.send", "requests.decide") or method.startswith("voice."):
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

                async def reply(button, expected):
                    count = len(sent)
                    await press(button)
                    await press("up")
                    await press("a")
                    await press("a")
                    assert len(sent) == count
                    await press("a", "start", "start")
                    assert len(sent) == count + 1 and sent[-1][0] == "chat.send", sent
                    text = sent[-1][1]
                    assert text["chat"] == "main" and text["text"].startswith(f"“{expected}” ")
                    assert not text.get("request")

                async def resend(button):
                    count = len(sent)
                    await press(button)
                    await press("a", "a", "a")
                    assert len(sent) == count
                    await press("start", "start")
                    assert len(sent) == count + 1 and sent[-1] == sent[-2], sent

                await reply("up", "A small map")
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
                EXAMPLES["profile.list"]["result"]["profiles"][0]["agent"] = "hermes"
                (await streams.get()).close()
                await asyncio.wait_for(streams.get(), 6)
                await asyncio.sleep(.6)
                await press("start")
                assert len(sent) == 3
                await reply("l2", "A new map")
                await resend("up")
                assert len(sent) == 5 and all(m == "chat.send" for m, _ in sent)
                print("quit", file=fifo)
                assert await asyncio.wait_for(app.wait(), 3) == 0
                print("SDL Muse and Hermes reply, refused/uncertain resend, cancel, double taps and reconnect passed")
        finally:
            if app.returncode is None:
                app.kill()
                await app.wait()


async def main():
    with tempfile.TemporaryDirectory() as folder:
        await asyncio.wait_for(exercise(Path(folder)), 45)


if __name__ == "__main__":
    asyncio.run(main())
