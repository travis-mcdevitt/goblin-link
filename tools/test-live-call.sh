#!/bin/sh
# Prepare target/live-sim as described in docs/live-video.md. A default
# workspace build can replace the UI, so select the feature here every time.
set -eu
cd "$(dirname "$0")/.."
cargo build --locked -p goblin-ui --features live-video
export GOBLIN_TEST_IMAGE="${GOBLIN_TEST_IMAGE:-python:3.12-slim}"
tools/test-in-container.sh --locked -p goblin-ui --features live-video --lib -- \
    --ignored --exact live_video::tests::sdl_smoke --nocapture
tools/test-in-container.sh --locked -p goblind --features live-video --lib -- \
    --ignored --exact call::rtc::tests::av::native_call --nocapture
