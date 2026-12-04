# Stop Hunt: adversarial flow with symmetric budgets

State: discussion
Authors: astra · Started: 2026-12-03

## Problem and existing foundation

The original pairs a leveraged Trader with a Hunter that attacks the opponent's
market. The [actor library](../actors.md) already has stop hunters, informed
traders and liquidators. Their scenario privileges are trusted simulator inputs,
not safe player permissions. The [session loop](../../crates/grader/src/session.rs)
provides the isolated arena but evaluates one entrant at a time.

## Recommended revision

Start with traders against matched seeded hunter actors. Two entries receive
identical scenarios, swap seeds across two legs, and rank net equity after fees.
Liquidation ends that leg and fixes its terminal equity. This delivers a
split-screen knockout format without building an attacker protocol first.

Replace an arbitrary fee for being flat with a declared trading obligation:
a bounded minimum exposure during an announced active window, subject to a
host-defined emergency exit rule. Alternatively give both traders the same
initial position and prohibit increasing leverage. These are alternative rules
for playtesting, not simultaneous defaults. Staying flat should be legal if the
published task is simply capital preservation.

## Missing reusable mtx work for player hunters

Introduce a restricted external actor seat with authenticated identity, venue
allowlist, inventory, cumulative turnover, maximum order size and outstanding
order limits. Hunters submit ordinary orders through normal execution checks.
They cannot edit prices, advance time, mint inventory or read the opponent's
private state. Spending inventory and recovering it must not reset a cumulative
attack budget. Define whether budget means gross traded notional or maximum
loss; the first pilot uses both separate caps.

A paired coordinator binds the two arenas to a common scenario and turn. Each
turn observes both worlds, collects trader and hunter actions, applies the
published actor/entrant priority, advances, then values accounts. Fix that
priority before the match and reverse it in the second leg to measure bias.
Cap the pilot at four seats across two arenas and one action sheet per seat
per turn.

Add typed terminal evidence: liquidation transaction, resulting collateral,
remaining liabilities and bankruptcy status. A mandate hold or a failed order
is not proof of liquidation. Evaluate any unresolved position at a declared
terminal valuation rule rather than treating it as zero.

## Application responsibilities

Bot Shot owns teams, brackets, match clocks and the health-bar display. GPU
hosting reuses the external adapter from [Fine Print](07-fine-print.md). The
host displays collateral health and budget remaining, with a delay if needed
to keep the broadcast from revealing private positions to an opponent.

## Acceptance and open questions

Attempt price mutation, unauthorized account writes, hunter self-funding and
budget reset by roundtrip trades. Test simultaneous liquidation, timeout,
negative equity and interruption before terminal receipt recording. Swapping
identical bots between roles should expose no unexplained persistent advantage.

## Risks and next experiment

A hunter may have no affordable way to influence a market with deep synthetic
liquidity, or may always win on thin liquidity. Sweep hunter budgets and depth
against public reference traders before adding human-controlled hunters.
Adopt the original two-model format only when that sweep produces a meaningful
middle range and a clear causal link between attack fills and liquidation.
