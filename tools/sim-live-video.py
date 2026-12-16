"""SDK media peer for the native client. Only synthetic signals and loopback sockets."""
import asyncio
import base64
import math
import re
import struct
import subprocess
import sys
import time

from musegadget.rtc import stun
from musegadget.rtc.opus import OpusEncoder
from musegadget.rtc.rtp import build_rtp, is_rtcp
from rtc_fake_edge import FakeEdge, join_response, offer_fields


def picture():
    data = subprocess.check_output([
        "./ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=red:size=448x768",
        "-frames:v", "1", "-c:v", "libx264", "-threads", "1", "-profile:v", "baseline",
        "-tune", "zerolatency", "-x264-params", "slice-max-size=900", "-f", "h264", "pipe:1",
    ], timeout=5)
    return [n for n in re.split(b"\x00\x00\x00?\x01", data) if n]


def sample():
    stream = subprocess.check_output([
        "./ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=448x768:rate=25",
        "-frames:v", "25", "-c:v", "libx264", "-threads", "1", "-preset", "veryfast",
        "-profile:v", "baseline", "-tune", "zerolatency", "-b:v", "1M", "-maxrate", "1M",
        "-bufsize", "1M", "-x264-params", "aud=1:slice-max-size=900", "-f", "h264", "pipe:1",
    ], timeout=10)
    frames = []
    for nal in re.split(b"\x00\x00\x00?\x01", stream):
        if nal:
            if nal[0] & 31 == 9:
                frames.append([])
            frames[-1].append(nal)
    assert len(frames) == 25
    return frames


def jitter(times):
    values = sorted(abs(b - a - .020) for a, b in zip(times, times[1:]))
    return values[len(values) * 99 // 100] * 1000


class Edge(FakeEdge):
    def __init__(self, kind):
        super().__init__(udp=kind != "tcp", tcp=kind != "udp")
        self.paced = kind == "timing"
        self.conversation = kind == "turns"
        self.voiced = self.quiet = self.replies = self.remaining = 0
        self.arrivals = []
        self.sequence = 0
        if self.paced or self.conversation:
            # Charge SDK imports to peer setup, before either measurement window.
            from musegadget.voice_call import pcm_rms
            assert pcm_rms(bytes(1920)) == 0
            self.frames = sample()
            self.encoder = OpusEncoder()
            self.tone = b"".join(struct.pack("<h", int(math.sin(i / 18) * 8000)) for i in range(960))
        else:
            self.nals = picture()
        self.types = set()
        self.streams = set()
        self.nominee = set()
        self.bad = False
        self._sent = True  # Wait for nomination instead of sending on the first probe.

    def _handle(self, data, send, kind):
        try:
            if stun.is_stun(data):
                if struct.pack("!HH", stun.USE_CANDIDATE, 0) in data:
                    self.nominee.add(kind)
                    if not self.media_sent.is_set():
                        self._sent = False
            elif is_rtcp(data):
                assert struct.unpack_from("!I", data, 4)[0] == 101
            else:
                self.types.add(data[1] & 127)
                self.streams.add(struct.unpack_from("!I", data, 8)[0])
            before = self.received_audio
            loud = self.loud_frames_received
            super()._handle(data, send, kind)
            if (self.paced or self.conversation) and self.received_audio > before:
                self.arrivals.append(time.monotonic())
                pcm = self.tone
                if self.conversation:
                    # Synthetic endpointing on SDK-decoded microphone audio.
                    # Reply only after speech followed by 200 ms of quiet.
                    if self.loud_frames_received > loud:
                        self.voiced += 1
                        self.quiet = 0
                    else:
                        self.quiet += 1
                    if self.quiet == 10 and self.voiced >= 35:
                        self.voiced = 0
                        self.replies += 1
                        self.remaining = 35
                    if self.remaining:
                        self.remaining -= 1
                    else:
                        pcm = bytes(1920)
                opus = self.encoder.encode(pcm)
                send(self.srtp.protect_rtp(build_rtp(111, before, before * 960, 200, opus)))
                # Same peer, path and clock. Add video for the second five seconds.
                start = 0 if self.conversation else 250
                if before >= start and before % 2 == 0:
                    frame = (before - start) // 2
                    nals = self.frames[frame % 25]
                    for i, nal in enumerate(nals):
                        packet = build_rtp(127, self.sequence, frame * 3600, 201, nal,
                                           marker=i == len(nals) - 1)
                        send(self.srtp.protect_rtp(packet))
                        self.sequence += 1
        except Exception:
            self.bad = True
            raise

    def _media(self):
        if self.paced or self.conversation:
            return
        for i, nal in enumerate(self.nals):
            yield self.srtp.protect_rtp(build_rtp(127, i, 0, 201, nal, marker=i == len(self.nals)-1))
        enc = OpusEncoder()
        pcm = b"".join(struct.pack("<h", int(math.sin(i / 18) * 8000)) for i in range(960))
        for i in range(5):
            yield self.srtp.protect_rtp(build_rtp(111, i, i*960, 200, enc.encode(pcm)))
        enc.close()


async def run(kind):
    edge = Edge(kind)
    print(await edge.start(), flush=True)
    offer = offer_fields(base64.b64decode(input()))
    assert offer["join"][11] == 1 and offer["join"][12] == 2
    edge.configure(offer, "server")
    print(base64.b64encode(join_response(offer, "server")).decode(), flush=True)
    goal = 360 if edge.conversation else 500 if edge.paced else 10
    for _ in range(1800):
        await asyncio.sleep(.01)
        if edge.received_audio >= goal:
            break
    assert not edge.bad and edge.loud_frames_received and edge.received_audio == goal
    if edge.conversation:
        edge.encoder.close()
        assert edge.replies == 3 and not edge.remaining
        assert len(edge.checks) >= 3
    if edge.paced:
        edge.encoder.close()
        baseline = jitter(edge.arrivals[:250])
        video = jitter(edge.arrivals[250:])
        print(f"Opus p99 absolute interval error {baseline:.3f} to {video:.3f} ms", file=sys.stderr)
        assert video - baseline <= 10
        assert len(edge.checks) >= 4
    assert edge.types == {111} and edge.streams == {100} and edge.plis == 1
    assert len(edge.nominee) == 1 and (kind in ("both", "timing", "turns") or kind in edge.nominee)
    assert len(edge.checks) >= 2
    edge.close()


asyncio.run(run(sys.argv[1]))
