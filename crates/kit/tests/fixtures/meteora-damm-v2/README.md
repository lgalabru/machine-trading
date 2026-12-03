# Synthetic DAMM v2 vectors

Generated with `MeteoraAg/damm-v2` at
`ca5cc75a691520751e0942808a2ec02602ce5380`. No production accounts or
operator data are used. The matrix covers five fee modes, three collection
modes, dynamic fees on/off, both directions and four input sizes.

Copy `generate.rs` to the upstream `rust-sdk/examples/mtx_parity.rs`, run
`cargo run -p rust-sdk --example mtx_parity > quotes.json`, then gzip the
JSON with modification time zero. The fixture contains 240 vectors.

`fork_round_trip` uses Surfpool 1.9.0 and its documented public SOL/USDC
pool. It checks six successful transactions against exact wallet deltas.
The fork is isolated; the test refuses non-loopback URLs.
