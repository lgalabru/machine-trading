# The dev image (bench/image/Dockerfile, target dev): the grader, the chain
# snapshots, a Rust toolchain, the bot SDK at /opt/mtx/sdk with its
# dependencies compiled, and a built starter bot at /app/bot. `just release`
# pins it to the release's image.
FROM ghcr.io/solana-foundation/machine-trading:0.18.2@sha256:83cc2abfeb6f01ff3d87b4a1a47c2a461287f61c1992eea7b86eff9bc0bc90b8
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
