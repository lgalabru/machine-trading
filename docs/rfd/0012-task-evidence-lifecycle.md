# RFD 0012: Derive task maturity from revision-bound evidence

State: discussion
Authors: Ludovic Galabru · Started: 2026-12-01

## Problem

Task authoring checks files, while users need to know what a task's score
says about a strategy operating on a real market. Neither a complete folder
nor one profitable mainnet run establishes that connection.

PumpSwap exposed missing protocol support, teaching material and deployment
evidence. We need a process that makes those absences visible and cannot
promote a task by editing a status string.

## Sketch

Keep three independent facts:

| Dimension | Proposed states | Evidence needed to advance |
| --- | --- | --- |
| Task maturity | Proposed, Implemented, Evaluated | Complete support contract and fork tests, then calibrated v2 evaluation and adversarial review |
| Strategy operation | Unverified, ForkVerified, MainnetVerified, Stable | Exact strategy's round trip and recovery tests, then authorized mainnet operation, then reviewed sustained operation |
| Evidence validity | Current, Stale, Revoked | Matching revisions, observation policy and no unresolved invalidating incident |

Publication should require an evaluated task. Mainnet evidence should remain
an independent claim until the owner decides whether to require it for
publication. A task can evaluate several strategies with different operating
histories. A deployed reference does not confer deployment status on them.

Bind an evidence bundle to the task fingerprint, generator, scoring rules,
reference and informed artifacts, fixture/program hashes, runtime version,
mandate and evaluation configuration. Changes invalidate affected evidence.
Keep older evidence as history, never silently relabel it for a new revision.

Model closed categories with enums. Use a verifier trait only at the evidence
boundary: local benchmark reports and private operator stores can implement
the same interface. It returns a validated, immutable evidence bundle or a
typed failure such as missing artifact, revision mismatch, stale observation
or failed check. A pure assessor derives maturity; it exposes no `set_stage`.
Keep validated bundle constructors private to verification code. Deserialization
produces untrusted claims, never a validated bundle.

Verification must check report contents and artifact digests, not merely paths
or signatures. Signatures authenticate an issuer, not the truth of a claim.
Define bounded reads, artifact counts, timeouts and trusted issuers before
implementing storage or remote providers. Do not introduce a trait for each
check when an exhaustive enum and a pure function suffice.

Mainnet end to end means setup, admission, send, confirmation, accounting,
exit or retained-inventory handling, and recovery under explicit authorization.
Agree capital, duration, stop conditions and the evidence policy privately
before spending. Stable needs a declared window and sample size, monitored
failures and recovery, cost reconciliation and an expiry rule. A trade count
or positive PnL alone is insufficient.

mtx stores public benchmark artifacts and the evidence schema. Operator
strategies, wallet identities, allocations and deployment evidence stay in the
private repository. An operator-side tool may join private evidence to a public
task fingerprint. Public absence means unknown, not failure. Publishing any
sanitized attestation requires a separate decision about what it discloses.

## Open questions

- Must publication require mainnet evidence? The owner decides; meanwhile
  keep publication and deployment distinct and make no mainnet requirement.
- What makes Stable meaningful for each strategy class? Declare a review
  policy before collecting evidence; compare regime and failure coverage.
- Which revisions invalidate which claims? Start conservatively with exact
  identity; relax only when compatibility tests justify equivalence.
- How does a verifier establish report provenance? Prototype against the
  existing release fingerprints and reports before designing signatures.
- How are manual reviews recorded and revoked? Design a typed review record
  with reviewer, policy version, artifact identity and decision history.

## Risks

A badge can hide uncertainty or imply profitability. A linear lifecycle can
make a deployed but weak benchmark look better than a strong offline one.
Public attestations can disclose private activity. Excessive typestate can
move runtime evidence checks into elaborate APIs without making them true.

## What we learned

### 2026-12-01

The skill mixed hindsight, reference-ratio and v2 scoring instructions.
The authoring tool used strings for a closed set of steps and had no guide
or mandate review requirement. This change uses enums and exhaustive guides,
adds manual coverage reviews and unifies new-task instructions on v2.
It does not yet implement an evidence store, verifier or maturity assessor.

The [process reference](../../skills/trading-task-design/references/task-process.md)
defines the complete deliverable matrix. [RFD 0011](0011-bounded-pumpswap-execution.md)
remains the forcing case, with execution and evaluation still unproved.
