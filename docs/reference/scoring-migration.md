# Migrate to the single benchmark scorer

The experimental benchmark supports one scoring implementation. The formula
is unchanged: nop anchors 0, the reference 0.5 and the informed strategy 1,
before penalties. Loss weighting and risk charges remain in force.

| Previous interface | Current interface |
| --- | --- |
| `--scoring v1` | Removed; rerun with headline scoring and both anchors |
| `--scoring v2` | `--scoring diagnostic` |
| `--scoring v2-headline` | `--scoring headline`, the default |
| `--v2-sessions` | `--scoring-sessions`, enabled by default |
| Task `headline = "v2"` | `headline = "headline"`, also the default |
| Report `v2` | `scoring` |
| Reward `score_v2`, `score_v2_*` | `score`, `score_*` |
| Rust `scoring_v2`, `ScoreV2`, `score_v2()` | `scoring`, `Score`, `apply_score()` |

A headline requires the informed strategy in every session. It rejects
`--eta` and `--ceiling`. Use diagnostic mode for those experiments. Diagnostic
scores use the same formula but are not publication evidence.

For execution smoke checks without calibrated anchors, use
`mtx grade --evidence-only`. It retains session evidence with no `reward`,
`scoring`, `headline` or scoring hash. It rejects scoring flags and `--reward`.
This is evidence collection, not a second scoring formula.

Update verifier scripts, practice image commands and consumers of reports
before rebuilding task images. Do not mix old and new reports in one ranking.
Old CLI values are rejected. Rescoring preserves a current headline report's
saved settings unless explicit overrides are supplied. It refuses legacy reports;
rerun their scenarios and anchors with the current scorer. Historical files
remain readable as records of their original experiment, not as current scores.
The viewer preserves their recorded grades and original score scales within
each release. It does not rescore them or average them with current scores.

The scoring-spec hash remains. Its representation changes for both scoring
purposes because it no longer incorporates the removed legacy scorer. Compare results only
when the recorded task identity and scoring-spec hash match.

`just bench` now reports the mean raw score clamped once across runs. Its
quick intervals resample runs only; use `mtx bench rescore` for paired
session-and-run comparisons. Legacy PnL-ratio rankings are removed.

No production wallet, strategy allocation or deployment evidence belongs in
this public migration. Operator deployment records remain private.

## Position and market vocabulary

The same experimental release separates interaction endpoints from holdings.
Mandate JSON keys, reference strings and component WIT payloads remain unchanged.
Rust callers use these replacements; there are no parallel aliases:

| Previous API | Current API |
| --- | --- |
| `mandate::InstrumentRef` | `mandate::MarketRef` |
| `mandate::Kind::Perp` | `mandate::MarketKind::OrderBook(InstrumentKind::Perpetual)` |
| `mandate::Kind::Spot` | `mandate::MarketKind::OrderBook(InstrumentKind::Spot)` |
| `mandate::Kind::Amm` | `mandate::MarketKind::Amm` |
| `mandate::Kind::MoneyMarket` | `mandate::MarketKind::Lending` |
| `Holding::MoneyMarket` | `Holding::Lending` |
| `mtx_kit::MarketKind` | `mtx_kit::InterfaceKind` |
| Runtime `Venue::instruments()` | `Venue::markets()` |
| Runtime `Market::instrument()` | `Market::market_ref()` |
| `definition.instrument-and-mandate` | `definition.position-and-market-contract` |

The definition step's MCP value is now `position-and-market-contract` too.
See [concepts](../../specs/concepts.md) for the distinction. Published instrument
page URLs redirect to their position or market profile; update source links to
the canonical paths.
