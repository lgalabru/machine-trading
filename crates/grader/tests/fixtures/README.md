# Actual propAMM router replay

`propamm-router.json.gz` contains public protocol accounts captured at bank slot
478022567 and Jupiter Swap V2 build responses for one synthetic signer. It
contains no operator wallet, position, strategy or deployment configuration.
The signer is derived from the test-only seed `[42; 32]`. Its system and token
accounts are created locally; none of its on-chain accounts are included.

The four templates use `https://api.jup.ag/swap/v2/build` with explicit BisonFi
or HumidiFi selection, `wrapAndUnwrapSol=false`, and `slippageBps=0`. Buy input
is 1,000,000 USDC base units; sell input is 10,000,000 WSOL base units. The
captured HumidiFi templates use schema 9. Their authorization windows are
historical and are never valid as current live templates.

Protocol accounts, their executable ProgramData accounts, Clock and
LastRestartSlot come from one bounded `getMultipleAccounts` response.
Each account carries a SHA-256 digest checked before replay. The gzip header
uses a zero timestamp. ELF hashes below exclude the 45-byte upgradeable-loader
ProgramData header.

| Program | ELF SHA-256 |
| --- | --- |
| `TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA` | `8190d3f7ceb6cb7a7a8d8924bff89f9f611e15ce1f806f2b6237f3311a98f697` |
| `JUP6LkbZbjS1jKKwapdHNy74zcZ3tLUZoi5QNyVTaV4` | `8dc677fecd01ec65c5e4c85c42851a92e262dd83eab9df4705a93411a46310e9` |
| `BiSoNHVpsVZW2F7rx2eQ59yQwKxzU5NvBcmKshCSUypi` | `4902281604aae57bb0c8a249e39dd0187c7b88fdf1a1819c99b78ff224cb8396` |
| `9H6tua7jkLhdm3w8BvgpTn5LZNU7g4ZynDmCiNN3q6Rp` | `433bdfe7e9b6dea7ea4ea263f9dad7735cf75a6af7c05fde5bed0e9e402d3f62` |

Run `cargo test -p mtx-grader --test propamm_router` offline. It loads the real
Jupiter, SPL Token and venue programs into LiteSVM with signature verification.
No router shim, blacklist removal or authorization bypass is used. Clock is
restored from the capture. The profitable synthetic case changes only BisonFi's
fair price by 20%. The no-op case additionally ages its publication by one
million slots, well beyond observed maker tolerances.

These tests establish settlement behavior for the pinned binaries and layouts,
not current deployment approval. A live host still needs fresh market evidence,
approved auxiliary bindings, current templates, exact simulation, fee and
inventory admission, and finalized receipt reconciliation. API responses are
untrusted instruction candidates; their setup and cleanup instructions are not
accepted by the builder.
