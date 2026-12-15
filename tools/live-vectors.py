"""Export deterministic, synthetic media vectors from Linux SDK 535b32d7413153dcb908ea2166b5a609c5c6951b."""
import json
from unittest.mock import patch

from musegadget.rtc import join, stun
from musegadget.rtc.rtp import build_pli, build_rtp
from musegadget.rtc.srtp import SrtpSession
from rtc_fake_edge import _success, join_response, offer_fields

key = bytes(range(30))
with patch.object(join, "_ice_token", side_effect=["abcd", "s"*16, "c"*24, "p"*24]), \
     patch.object(join, "_dtls_identity", return_value=("key", "cert", "fingerprint")), \
     patch.object(join.secrets, "token_bytes", return_value=key), \
     patch.object(join.secrets, "randbelow", side_effect=[1, 41]):
    offer = join.build_join(thread_id="thread", edge_host="media.example", edge_port=1234,
                            vip_type=8, video=True)
with patch.object(stun.os, "urandom", return_value=bytes(range(12))):
    request, _ = stun.binding_request("server:abcd", "p"*24, 0x6effffff, 123)
s = SrtpSession(key)
rtp = [build_rtp(111, seq, ts * 960, 100, b"audio") for ts, seq in enumerate([65534, 65535, 0, 1])]
pli = build_pli(101, 201)
print(json.dumps({
    "join": offer.payload.hex(),
    "answer": join_response(offer_fields(offer.payload), "server").hex(),
    "request": request.hex(),
    "success": _success(request, "p"*24).hex(),
    "rtp": [[p.hex(), s.protect_rtp(p).hex()] for p in rtp],
    "rtcp": [pli.hex(), s.protect_rtcp(pli).hex()],
}, indent=2))
