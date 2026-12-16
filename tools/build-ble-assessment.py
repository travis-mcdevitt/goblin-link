"""Compile only. Run the selected upstream simulations via test-in-container.sh."""
from pathlib import Path
import subprocess
import sys

PIN = "3f2dceccc82274a3e6cea6fa3d7b30aac245abf8"
OUT = Path(__file__).resolve().parents[1] / "target/ble-sim"


def build(sdk):
    if subprocess.check_output(["git", "-C", sdk, "rev-parse", "HEAD"], text=True).strip() != PIN:
        raise SystemExit(f"Use a clean SDK checkout at {PIN}")
    subprocess.run(["git", "-C", sdk, "diff", "--quiet", "HEAD"], check=True)
    sys.path.insert(0, str(sdk / "esp32/tests"))
    from test_mg_ble import (MG, PROTOCOLS, ROOT, SEAL_INCS, SEAL_SRCS,
                             codec_build, proof_vectors_header)

    OUT.mkdir(parents=True, exist_ok=True)

    def flags(opus):
        src, defs, inc = codec_build(True, opus=opus)
        video = ROOT / "components/muse_vstream"
        includes = [OUT, ROOT / "tests", MG, MG / "include", video / "include",
                    PROTOCOLS, *inc, *SEAL_INCS]
        cc = ["cc", "-std=c11", "-D_DEFAULT_SOURCE", "-O1", "-ffunction-sections",
              "-fdata-sections", "-Wl,--gc-sections", *[f"-D{x}" for x in defs],
              *[f"-I{x}" for x in includes]]
        common = [MG / "mg_play.c", MG / "mg_resample.c", *src]
        if opus:
            common.append(MG / "mg_opus.c")
        return cc, common, video

    cc, common, _ = flags(True)
    subprocess.run([*cc, ROOT / "tests/mg_play_harness.c", *common, "-lm",
                    "-o", OUT / "play"], check=True)

    # The SDK harness includes this generated header even for the call-only cases.
    proof_vectors_header(OUT)
    entry = OUT / "calls.c"
    entry.write_text("""
#define main upstream_main
#include "mg_proto_harness.c"
#undef main
int main(void) {
    test_live_call_mic();
    test_live_call_held_reply();
    test_live_call();
    printf("Live call checks %d, failures %d\\n", checks, failures);
    return failures != 0 || !checks;
}
""")
    # Upstream runs call lifecycle tests in the standard (non-Opus)
    # profile. Opus adds a feature notification and has its own tests.
    cc, common, video = flags(False)
    modules = ["proto", "linkpol", "session", "ui", "queue", "route", "codec"]
    subprocess.run([*cc, entry, *[MG / f"mg_{name}.c" for name in modules],
                    *common, *SEAL_SRCS, video / "muse_vstream.c",
                    ROOT / "tests/mg_token_proof_ref.c", "-lm", "-o", OUT / "calls"],
                   check=True)


if __name__ == "__main__":
    build(Path(sys.argv[1]).resolve())
