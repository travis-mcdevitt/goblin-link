#!/bin/sh
# Use the staged SDL libraries in target/live-sim/sdl (docs/live-video.md).
set -eu
cd "$(dirname "$0")/.."
cargo build --locked -p goblin-ui
export GOBLIN_TEST_IMAGE="${GOBLIN_TEST_IMAGE:-python:3.12-slim}"
tools/test-in-container.sh --locked -p goblin-ui --lib -- \
    --ignored --exact app::messages::tests::native_message_recovery --nocapture
