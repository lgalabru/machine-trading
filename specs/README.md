# Machine Trading Protocol

Specifications for letting agents trade on someone else's behalf, starting
with the **mandate**: what an agent may trade, and the limits it must stay
within.

Start with [positions, markets and strategies](concepts.md) to distinguish
what an account holds, where it acts, and why it trades.

New to trading, or to one of these positions? The [guides](guides) teach
positions and strategies from scratch, with interactive figures, and
show how to write a bot.

A mandate constrains what an agent does, never why. It holds no strategy,
signals or triggers: strategies are code, and agents write code well. What a
principal needs from an agent is a boundary they can state up front and check
afterwards, the way an investment mandate bounds a fund manager and a loss
limit bounds a desk trader.

For contributors, the [architecture map](../docs/README.md) explains ownership
and verification. Exact host contracts are grouped by
[benchmark](contracts/benchmark.md), [live risk](contracts/live-risk.md),
[live execution](contracts/live-execution.md) and [prediction](contracts/prediction.md).
[Operational references](reference/development.md) cover development and running
the system; [methodology](reference/methodology.md) explains benchmark claims.

## Layout

The layering follows the [Machine Payments Protocol](https://paymentauth.org/),
which separates abstract payment intents from the methods that implement them
on each rail:

| Layer | What it defines | Specs |
| --- | --- | --- |
| Core | The mandate document, its rules, and how they are enforced | [`mandate.md`](mandate.md) |
| Positions | Assets, claims and obligations, their valuation and limits | [`positions/`](positions) |
| Markets | Interaction mechanisms and the positions their actions change | [`markets/`](markets) |
| Venues | How each venue's accounts are measured against a mandate | [`venues/`](venues) |
| Guides | Guides that teach instruments, strategies and writing a bot to people, with interactive figures. Not normative | [`guides/`](guides) |

Examples live in [`examples/`](examples). Every example is checked against
the reference implementation by `cargo test`.

The specs and the guides are published at
[lgalabru.github.io/machine-trading](https://lgalabru.github.io/machine-trading/).

## Status

| Spec | Version | Status |
| --- | --- | --- |
| [Mandate](mandate.md) | v0.4.0, reads earlier versions | Draft |
| [Perpetual](positions/perp.md) | v0.1.0 | Draft |
| [Spot](positions/spot.md) | v0.1.0 | Draft |
| [Lending balances](positions/lending.md) | v0.1.0 | Draft |
| [AMM pools](markets/amm.md) | v0.1.0 | Draft |
| [Liquidity positions](positions/liquidity.md) | proposed | Not implemented |
| [Lending reserves](markets/lending.md) | v0.1.0 | Draft |
| [Stake pool](markets/stake-pool.md) | v0.1.0 | Draft, proposed (not yet agreed) |
| [Phoenix](venues/phoenix.md) | v0.1.0 | Draft |
| [OpenBook](venues/openbook.md) | v0.1.0 | Draft |
| [Kamino](venues/kamino.md) | v0.2.0 | Draft |
| [Orca](venues/orca.md) | v0.1.0 | Draft |
| [Raydium](venues/raydium.md) | v0.1.0 | Draft |
| [PumpSwap](venues/pump.md) | proposed v0.1.0 | Proposed, no execution adapter |

| [Meteora DAMM v2](venues/meteora.md) | v0.1.0 | Draft |

The specs are versioned with semantic versioning, and are drafts while their
major version is 0; the mandate's [changelog](mandate.md#changelog) lists
what each version added. v0.1.0 specifies perpetuals, spot and money
markets, on one venue or several; v0.2.0 adds limits on notional and
reduce-only taking; v0.3.0 adds pools, atomic routes through them and
flash borrows (wildcard pool allowances, an inventory limit after each
transaction, `max_flash_borrow` and a cap on transaction costs). The reference implementation is `mtx_core::mandate`,
which bots read and the grader audits with. It reads the part the benchmark's tasks use today:
perpetual and spot order books, lending reserves and AMM pools, on one venue or
several, with position bounds, sides, limit prices, a drawdown limit,
v0.2.0's limits and v0.3.0's.
It rejects the rest, a money market's `min_health` among it, and the
benchmark's grader enforces less than it reads; see the mandate's
[implementation status](mandate.md#implementation-status).

These specs live in this repository until a second venue or a consumer
outside the benchmark needs them.
