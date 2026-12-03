# The runtime image (bench/image/Dockerfile, target runtime): the grader and
# the snapshots, without the agent's toolchain. Harbor copies the agent's
# /app/bot in.
FROM ghcr.io/solana-foundation/machine-trading:17.0.0-runtime@sha256:fabb82746fcec7ae04ef62e6e83254aa8322db21e35aea93f5ae04ea1cfe440e
ENV MTX_SNAPSHOT=/opt/mtx/snapshots/phoenix-cbrs-2026-11-25
# The task's name, before anything is copied in: the tasks' Dockerfiles are
# otherwise identical, and BuildKit building two at once has put one task's
# files into the other's image (2026-11-11). test.sh checks it.
ENV MTX_TASK=market-making-cbrs
COPY . /tests/
# Bots run as mtx-bot* and must not read the scenarios they're graded on.
RUN chown -R root:root /tests && chmod -R go-rwx /tests
WORKDIR /tests
