"""SDK media peer for the native client. Only synthetic signals and loopback sockets."""
import asyncio
import base64
import math
import re
import struct
import subprocess
import sys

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


class Edge(FakeEdge):
    def __init__(self, kind):
        super().__init__(udp=kind != "tcp", tcp=kind != "udp")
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
            super()._handle(data, send, kind)
        except Exception:
            self.bad = True
            raise

    def _media(self):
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
    for _ in range(500):
        await asyncio.sleep(.01)
        if edge.received_audio >= 10:
            break
    assert not edge.bad and edge.loud_frames_received and edge.received_audio >= 10
    assert edge.types == {111} and edge.streams == {100} and edge.plis == 1
    assert len(edge.nominee) == 1 and (kind == "both" or kind in edge.nominee)
    assert len(edge.checks) >= 2
    edge.close()


asyncio.run(run(sys.argv[1]))
