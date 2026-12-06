# Strategy interface 0.3.0 compatibility fixture

`starter-v3.wasm.gz` is the public `bots/starter` component built at
`f34d056363770f9926a91613e64ec5ab5ec49b32` with Rust 1.97.1:

```sh
cargo build -p mtx-bot-starter --release --lib --target wasm32-wasip2
```

The release build strips debug information and remaps absolute source paths
to `/workspace`. The gzip header uses timestamp zero. No wallet or production
configuration is included. The starter logs its input and emits no orders.
The runtime test loads this frozen component through the current host, so a
change to the current WIT cannot silently invalidate the compatibility test.

Decompressed SHA-256: `f90226c8b9bb2d2d1acd9a6f61a06bbc95ee18e06477e76353f0bf83fb5c6c56`.
