# Prediction contracts

## Prediction replay evidence

`mtx_core::prediction::Replay` is the venue-independent, read-only debugging
contract. Schema `mtx-prediction-replay-1` describes one binary contract,
its issuer, a listing venue, explicit YES/NO spot references, a mandate and
at most 4096 account observations. It is not a live execution capability.
Outcome references use the mint as their symbol. A router never replaces
the issuer or listing identity. All balances use the contract's common
collateral/outcome decimal scale. Adapters with different token scales must
normalize exactly or refuse export.

Frames carry slots, actions, phase, optional quote probability in millionths,
quote slot and integer balances. Readers reject unknown fields, invalid
transitions, nonconserved collateral and values outside exact JSON bounds.
The initial frame is an observation. Subsequent frames record one action each.
The schema covers binary winner-takes-collateral settlement, not void refunds.

The mandate audit covers recorded position ranges and fill sides. Policies
requiring worst-level prices, valuation, transaction costs, deployment or
reduce-only evidence are refused. A compliant result is scoped to the
supplied observations; it neither authenticates the artifact nor grants
permission to send transactions. CLI and Studio readers cap files at 4 MiB.


## Authored prediction scenarios

`mtx-prediction-scenario-1` is an executable offline plan, distinct from
recorded evidence. It selects a supported venue adapter, a synthetic
resolution, a mandate and 1–24 quote or trade steps with YES quote probabilities,
input amounts and minimum outputs. Observe steps require zero amount and
minimum output. The Forecast adapter only operates on
its pinned historical fixture and synthetic accounts. The description is
an experiment label, never a replacement for the issuer's contract rules.

Before sending each trade, the local runner simulates it with the six
account observations required by the replay schema and submits that
candidate trace to MTX's shared mandate auditor. Failure prevents send.
After confirmation it reads and audits actual balances. This is local
fixture admission, not a live Jupiter router or production authority.

Execution freezes its validated input beside the result. Completed evidence
is published atomically without replacing an existing artifact. Studio never
uses a partial result as a finished replay. The local runner permits one
active experiment per process and bounds execution to 30 minutes, with a
256 KiB diagnostic ceiling.
