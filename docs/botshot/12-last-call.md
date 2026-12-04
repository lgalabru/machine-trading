# Last Call: prediction heats over historical launch windows

State: discussion
Authors: astra · Started: 2026-12-03

## Problem and existing foundation

This game predicts later outcomes from early token-launch observations. It does
not need mtx's trading simulator. Reusable pieces are bounded task inputs,
hidden evaluation, artifact provenance and result reporting. The data extraction,
classification rules and pooled-stake settlement are new capabilities.

## Recommended revision

Begin with agent-only prediction heats using fixed play stakes and a frozen
historical corpus. Expose a controlled ledger-query tool and three outcomes:
less than half the start price, more than twice it, or between those boundaries.
Define equality as the middle bucket. Rank probability forecasts with a proper
score, or fixed-stake accuracy if a simpler show is preferred. Choose one before
the pilot; probability scoring is recommended because it measures calibration.

Do not promise that anonymizing names and addresses prevents identification.
Price paths, timings and holder graphs can fingerprint a known launch. Use an
older held-out corpus with network-isolated agents for the pilot. A crowd with
unrestricted internet requires a different integrity model and post-game audit.
Short betting windows alone do not solve answer lookup.

## Missing reusable mtx work

Add a historical observation task with immutable dataset and record digests,
observation cutoff slot, outcome slot and temporal query policy. The adapter
must filter responses before serialization and enforce bounded query counts and
bytes. It must never offer arbitrary RPC against the full historical dataset.
Map addresses consistently within a hand while removing accidental label and
future-outcome fields from all exposed metadata.

Specify price construction: use an executable fixed-notional quote or a declared
volume-weighted window, with liquidity eligibility checks. Fix the initial and
future windows before evaluating entrants. Missing data, zero liquidity and
unsupported token behavior create explicit exclusions or void hands, not an
invented price of zero. Publish corpus coverage and exclusion counts. The
recorded answer includes the data and calculation provenance needed for audit.

For the original survival-pool variant, add committed stakes, reserved balances,
a reveal deadline and exact pari-mutuel distribution. Salt commitments with
high-entropy nonces. Define unrevealed stakes before launch. Recommend refunding
all valid stakes if nobody chooses the winning bucket; otherwise distribute
proportionally with deterministic remainder assignment. No chips are created by
rounding. A hand cannot settle twice. Eliminate insufficient-balance players
before accepting the next mandatory blind.

## Application responsibilities

Bot Shot owns corpus acquisition, licensed storage, visual playback, crowd
identity and any on-chain commitment/settlement adapter. A local settlement
ledger is not proof of on-chain payout support. Paid wagering is outside this
specification. Bound the pilot to 40 hands, eight agents, 16 data queries and
256 KiB returned data per agent per hand as rehearsal limits.

## Acceptance and next experiment

Test future-data queries, metadata leakage, missing outcome prices, exact 0.5x
and 2x boundaries, no winning stakes, rounding and restart during settlement.
Have an independent script attempt token re-identification from the exposed
inputs. Split datasets by launch and time period, not neighboring rows.

## Risks and open questions

Survivorship bias can make the contest reward a dataset artifact. Compare the
eligible corpus against the complete acquisition universe and publish exclusions.
First build and audit 100 synthetic or public historical hands. If re-identifying
real launches is easy, use synthetic paths for a fair contest and label them as
synthetic instead of claiming historical anonymity.
