# `mtx bot verify`'s Kani, for a machine without `cargo kani`: built on
# demand by `mtx bot verify --setup`, never in CI. The versions are pinned
# because a concrete-playback test only replays under the Kani that wrote it,
# and Kani 0.68 / CBMC 6.11 is what the kit's proofs were measured with.
FROM rust:1.97-bookworm

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      build-essential pkg-config libssl-dev libudev-dev clang libclang-dev \
 && rm -rf /var/lib/apt/lists/*

RUN cargo install --locked kani-verifier@0.68.0 && cargo kani setup
