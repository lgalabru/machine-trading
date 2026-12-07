# Strategy interface 0.4.0 compatibility fixture

`starter-v4.wasm.gz` is the public `bots/starter` component built
from the tree just before `mtx:strategy@0.5.0` (the last revision on 0.4.0)
with Rust 1.97.1:

```sh
RUSTFLAGS="--remap-path-prefix=$(pwd)=/workspace --remap-path-prefix=$HOME/.cargo=/cargo --remap-path-prefix=$HOME/.rustup=/rustup" \
  cargo build -p mtx-bot-starter --release --lib --target wasm32-wasip2
gzip -9 -n -c target/wasm32-wasip2/release/mtx_bot_starter.wasm > starter-v4.wasm.gz
```

Absolute source paths are remapped, and the gzip header carries no name or
timestamp. No wallet or production configuration is included. The starter
logs its input and emits no orders. The runtime test loads this frozen
component through the current host, on a market with a predicted trigger
and pending intents, so a change to the current WIT cannot silently
invalidate 0.4.0 components.

Decompressed SHA-256: `0ac84b3a7380960bf6ce00533849e792b03cd95d8b94ba265064f29992418406`.
