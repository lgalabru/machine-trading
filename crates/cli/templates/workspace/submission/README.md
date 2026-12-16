# Submission

How this workspace's strategies' competitive sends try to land: a geyser
plugin with mtx's runtime inside and one inclusion policy of your own,
`submission`, in `src/lib.rs`. It starts as mtx's own policy.

Before each send that carries a bundle delivery is signed, the runtime asks
the policy for a plan: skip it, send it plain, or tip it in one auction
(Jito, Harmonic, or priority fee). mtx holds every plan to the strategy's
delivery: only the auctions it enters, a tip within each one's bounds and
share of the profit, never one that breaks the profit floor. A plan outside
them skips the send. Once each send is decided, the policy is told how it
landed and who wrote its accounts before it.

## Use it

1. Choose it in a strategy's delivery: `"inclusion": "submission"` in its
   `pools.bundle` or `pools.reactive.bundle`.
2. Build the plugin: `cargo build --release`. The plugin interface in
   `Cargo.toml` must be your validator's (`agave-4-4`, or `agave-4-3` for
   surfpool).
3. Point the validator's plugin file at it: `"libpath":
   "<this directory>/target/release/libsubmission.so"` (`.dylib` on macOS).
   Its `extensions` object is handed to `register` unread, for your
   policy's settings.

Design and bounds: `docs/rfd/0013-inclusion-policies.md` and ADR 0003's
"Inclusion policies" in mtx's repository.
