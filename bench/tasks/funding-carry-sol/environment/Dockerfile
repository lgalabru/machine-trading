# The dev image (bench/image/Dockerfile, target dev): the grader, the chain
# snapshots, a Rust toolchain, the bot SDK at /opt/mtx/sdk with its
# dependencies compiled, and a built starter bot at /app/bot. `just release`
# pins it to the release's image.
FROM ghcr.io/solana-foundation/machine-trading:17.0.0@sha256:a7cb599ada59da025357330a1a01f70027e18c81b82ff2782090e6df268c7ab5
ENV MTX_SNAPSHOT=/opt/mtx/snapshots/phoenix-perps-2026-11-13
# The task's name, before anything is copied in: the tasks' Dockerfiles are
# otherwise identical, and BuildKit building two at once has put one task's
# files into the other's image (2026-11-11). test.sh checks it.
ENV MTX_TASK=funding-carry-sol
# mtx-practice grades practice with the verifier's scoring (tests/test.sh),
# written by `mtx task sync`.
ENV MTX_PRACTICE_SCORING="--scoring headline --scoring-sessions"
COPY practice/ /opt/mtx/practice/
WORKDIR /app
