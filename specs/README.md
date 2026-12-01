# Machine Trading Protocol

Specifications for letting agents trade on someone else's behalf, starting
with the **mandate**: what an agent may trade, and the limits it must stay
within.

New to trading, or to one of these instruments? The [guides](guides/) teach
each instrument and strategy from scratch, with interactive figures, and
show how to write a bot.

A mandate constrains what an agent does, never why. It holds no strategy,
signals or triggers: strategies are code, and agents write code well. What a
principal needs from an agent is a boundary they can state up front and check
afterwards, the way an investment mandate bounds a fund manager and a loss
limit bounds a desk trader.

## Layout

The layering follows the [Machine Payments Protocol](https://paymentauth.org/),
which separates abstract payment intents from the methods that implement them
on each rail:

| Layer | What it defines | Specs |
| --- | --- | --- |
| Core | The mandate document, its rules, and how they are enforced | [`mandate.md`](mandate.md) |
| Instruments | What a position is for each kind of instrument, and how its limits apply | [`instruments/`](instruments/) |
| Venues | How each venue's accounts are measured against a mandate | [`venues/`](venues/) |
| Guides | Guides that teach instruments, strategies and writing a bot to people, with interactive figures. Not normative | [`guides/`](guides/) |

Examples live in [`examples/`](examples/). Every example is checked against
the reference implementation by `cargo test`.

The specs and the guides are published at
[lgalabru.github.io/machine-trading](https://lgalabru.github.io/machine-trading/).

## Status

| Spec | Version | Status |
| --- | --- | --- |
| [Mandate](mandate.md) | v0.3.0 (reads v0.1.0 and v0.2.0) | Draft |
| [Perpetual](instruments/perp.md) | v0.1.0 | Draft |
| [Spot](instruments/spot.md) | v0.1.0 | Draft |
| [Money market](instruments/money-market.md) | v0.1.0 | Draft |
| [Pool](instruments/amm.md) | v0.1.0 | Draft |
| [Stake pool](instruments/stake-pool.md) | v0.1.0 | Draft, proposed (not yet agreed) |
| [Phoenix](venues/phoenix.md) | v0.1.0 | Draft |
| [OpenBook](venues/openbook.md) | v0.1.0 | Draft |
| [Kamino](venues/kamino.md) | v0.2.0 | Draft |
| [Orca](venues/orca.md) | v0.1.0 | Draft |
| [Raydium](venues/raydium.md) | v0.1.0 | Draft |
| [PumpSwap](venues/pump.md) | proposed v0.1.0 | Proposed, no execution adapter |

The specs are versioned with semantic versioning, and are drafts while their
major version is 0; the mandate's [changelog](mandate.md#changelog) lists
what each version added. v0.1.0 specifies perpetuals, spot and money
markets, on one venue or several; v0.2.0 adds limits on notional and
reduce-only taking; v0.3.0 adds pools, atomic routes through them and
flash borrows (wildcard pool allowances, an inventory limit after each
transaction, `max_flash_borrow` and a cap on transaction costs). The reference implementation is `mtx_core::mandate`,
which bots read and the grader audits with. It reads the part the benchmark's tasks use today:
perpetual, spot, money-market and pool instruments, on one venue or
several, with position bounds, sides, limit prices, a drawdown limit,
v0.2.0's limits and v0.3.0's.
It rejects the rest, a money market's `min_health` among it, and the
benchmark's grader enforces less than it reads; see the mandate's
[implementation status](mandate.md#implementation-status).

These specs live in this repository until a second venue or a consumer
outside the benchmark needs them.
