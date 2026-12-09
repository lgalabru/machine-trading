# Forecast fixture

Copied unchanged from Surfpool (Apache-2.0) at revision
`4e93f14406e4b75c1dfd07581722717a53d04d13`, the revision the workspace pins,
from `crates/core/src/scenarios/protocols/jupiter/forecast/tests/`:

| File | What it holds |
| --- | --- |
| `fixture.json` | The issuer's recorded create, update and resolve instructions, and the SHA-256 of each snapshot account's data |
| `fixture.snapshot.json.gz` | The issuer program and its accounts, in `surfnet_exportSnapshot` form |
| `venue.fixture.json` | The SHA-256 of the venue snapshot's account data |
| `venue.snapshot.json.gz` | The prediction venue program, its treasury and their accounts |

`mtx prediction run` loads them into an in-process surfnet
(`crates/grader/src/forecast.rs`). Update them together with the Surfpool
pin, and re-run `cargo test -p mtx-grader forecast`.
