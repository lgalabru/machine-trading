# RFD 0008: Live pool execution with measured funding and enforced limits

State: discussion
Authors: Ludovic Galabru · Started: 2026-11-30

Current implementation: [live reference](../reference/live.md). This RFD
retains its original proposal and open questions; it is not a readiness report.

## Problem

The runtime can build an atomic route across pools, but hosted pool
strategies run only in shadow. Their wallet is synthetic. The live
enforcer does not yet measure their inventory or transaction costs.
Removing the shadow guard would let a strategy size and audit real
orders against paper balances.

## Sketch

We keep execution infrastructure public and reusable. Strategy selection,
signals, bidding policies, operator identities and capital allocations
belong to the operator, outside this repository.

The path to live pool hosting has four requirements:

1. A read-only funding preflight reports actual native SOL and associated
   token balances, missing account rent and exact integer shortfalls for
   operator-supplied requirements. It neither chooses a stake nor moves
   funds. Native SOL is distinct from WSOL inventory.
2. A live wallet reader supplies actual holdings and reference values to
   the desk. Failed reads prevent a turn. State survives restarts without
   resetting loss or cost limits.
3. The sender preserves one atomic transaction per group and refuses
   unsupported transaction options. Acceptance is distinct from chain
   confirmation. Transaction costs are counted once per signature,
   including failed processed transactions.
4. The enforcer measures holdings, fees and tips against the mandate
   before another order can spend the remaining budget. Unknown outcomes
   reserve their maximum cost until reconciled. No fabricated zero cost.

The existing shadow-only guard remains until the full hosted path is
tested on a local fork. Transport support alone is insufficient.

## Open questions

- Which builder transport should be supported first? Test its atomicity,
  tip semantics and confirmation behavior against the same chain adapter
  contract used by RPC and TPU.
- How do restarts reconcile pending sends and external transfers? Test
  interrupted receipt reads, duplicate events and deposits or withdrawals
  while a strategy is held.
- How is every residual token valued without owner scans? Test explicit
  accounts, program ownership and conservative handling of unpriced assets.

## Risks

An account check is not transaction simulation or proof of a profitable
trade. Fee and tip budgets are operator inputs, not benchmark defaults.
Token-2022 extensions can change account sizes and transfer behavior, so
the first preflight supports classic SPL Token explicitly and refuses
other programs.

## What we learned

- 2026-11-30: Pool instructions create missing ATAs but do not wrap SOL.
  Exact ATA reads avoid account-owner scans on nodes without an index.
  The preflight contract lives in [wallet funding preflight](../CONTRACTS.md#wallet-funding-preflight).
