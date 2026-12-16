"""Offline #204 assessment. No service, device, audio input, or saved recordings."""
import asyncio
import audioop
import io
import math
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import time
import wave

ROOT = Path(__file__).resolve().parents[1] / "target/wake-sim"
SPEECH = ROOT / "speech"
ARM = ROOT / "arm"
sys.path[:0] = [str(ROOT / "linux/src"), str(ROOT / "packages")]
os.environ["MUSE_WAKEWORD_LIBRARY"] = str(ROOT / "libmuse_wakeword.so")

from musegadget.wakeword import WakeWordDetector
from musegadget.wakeword_input import WakeWordInput


def phrase(text, voice, rate):
    data = subprocess.check_output(
        [SPEECH / "espeak-ng", f"--path={SPEECH}", "-v", voice, "-s", str(rate),
         "--stdout", text], timeout=5, env=dict(os.environ, LD_LIBRARY_PATH=str(SPEECH)))
    with wave.open(io.BytesIO(data)) as f:
        assert f.getnchannels() == 1 and f.getsampwidth() == 2
        pcm = audioop.ratecv(f.readframes(22050 * 5), 2, 1, f.getframerate(), 16000, None)[0]
    return bytes(16000) + pcm + bytes(32000)


def detect(detector, pcm):
    detector.reset()
    return sum(detector.feed(pcm[i:i+640]) for i in range(0, len(pcm), 640))


async def cancellation(detector, sample=None):
    opened, closed = asyncio.Event(), asyncio.Event()

    async def source():
        try:
            if sample is None:
                yield bytes(1920)
            else:
                audio = audioop.ratecv(sample, 2, 1, 16000, 24000, None)[0]
                for i in range(0, len(audio), 1920):
                    yield audio[i:i+1920]
            opened.set()
            await asyncio.Event().wait()
        finally:
            closed.set()

    stream = WakeWordInput(source(), detector)
    task = asyncio.create_task(stream.wait())
    await asyncio.wait_for(opened.wait(), 1)
    if sample is not None:
        assert await asyncio.wait_for(task, 1)
        assert stream.backlog_bytes >= stream.preroll_bytes > 0
    started = time.monotonic()
    if sample is None:
        task.cancel()
        try:
            await task
        except asyncio.CancelledError:
            pass
        assert task.cancelled()
    await stream.aclose()
    elapsed = time.monotonic() - started
    assert closed.is_set() and stream.backlog_bytes == 0
    assert [frame async for frame in stream] == []
    assert elapsed < .25
    return elapsed


def arm_check(pcm, positive):
    # Only the SDK's command-line file reader needs a temporary input.
    with tempfile.TemporaryDirectory() as d:
        path = Path(d) / "sample.raw"
        path.write_bytes(pcm)
        out = subprocess.check_output(
            [ARM / "qemu-aarch64-static", "-L", ARM, ARM / "ww-run", "--chunk", "320", path],
            text=True, timeout=15)
        assert "inferences " in out and ("wake " in out) == positive, out


def run():
    with WakeWordDetector() as detector:
        tone = b"".join(struct.pack("<h", round(3000 * math.sin(i * math.tau * 440 / 16000)))
                        for i in range(16000))
        for sample in (bytes(64000), tone * 2, phrase("open the menu", "en-us", 150)):
            assert not detect(detector, sample)
        positives = []
        for voice in ("en-us", "en-gb", "en-sc"):
            for rate in (135, 160, 185):
                sample = phrase("Hey Muse", voice, rate)
                if detect(detector, sample):
                    positives.append(sample)
        print(f"Synthetic phrase detected in {len(positives)}/9 samples", flush=True)
        assert len(positives) == 9, "synthetic reference detection changed"
        arm_check(positives[0], True)
        arm_check(tone * 2, False)
        assert detect(detector, positives[0])
        cancels = [asyncio.run(cancellation(detector)) for _ in range(10)]
        print(f"10 waiting-source cancellations, max {max(cancels)*1000:.2f} ms")
        active = asyncio.run(cancellation(detector, positives[0]))
        print(f"Post-detection close and backlog discard, {active*1000:.2f} ms")
        detector.reset()
        resampler = detector.resampler()
        try:
            # One minute of 24 kHz synthetic sound through the normal tap.
            chunk = b"".join(struct.pack("<h", round(3000 * math.sin(i * math.tau * 400 / 24000)))
                             for i in range(960))
            start = time.process_time()
            for _ in range(1500):
                assert not detector.feed(resampler.feed(chunk))
            seconds = time.process_time() - start
            print(f"60 s input, {seconds:.3f} CPU s, {100*seconds/60:.2f}% of one host core")
        finally:
            resampler.close()
    try:
        detector.feed(bytes(640))
    except RuntimeError:
        return
    raise AssertionError("closed detector accepted audio")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run with assertions enabled")
    run()
