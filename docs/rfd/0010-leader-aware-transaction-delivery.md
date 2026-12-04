# RFD 0010: Leader-aware transaction delivery

State: discussion
Authors: Ludo · Started: 2026-11-30

## Problem

We want to improve transaction landing probability and latency by understanding
validator ingress, scheduling and leader transitions. We need to separate
transport acceptance, execution and confirmation. A successful send is not
proof that a transaction landed.

The public work covers reusable transport, transaction construction,
confirmation and benchmark tooling. Operator identities, production bidding
policies, learned signals and deployment evidence stay in private repositories.

## Sketch

Study these source snapshots, cloned on 2026-11-30. These are default-branch
snapshots, not claims about deployed validator versions. Checkouts are outside
`mtx`; history uses Git's `blob:none` filter. Submodules are not initialized.

| Client | Repository | Revision | Local directory |
| --- | --- | --- | --- |
| Agave | https://github.com/anza-xyz/agave | `d212e7dd0fe2529c5b75d89e5abe81fc3122ee26` | `../agave-research` |
| Firedancer | https://github.com/firedancer-io/firedancer | `439e17fb7e7f3a3cce897534fd12e34a537c9f2d` | `../firedancer` |
| Jito | https://github.com/jito-foundation/jito-solana | `da94c027341a9ce6ffbb27501f6a05fe3282ef24` | `../jito-solana` |

Record verified findings in `docs/RESEARCH.md`, one section per client, with
revision-pinned source links. Keep hypotheses here until inspected and tested.
No delivery improvement has been measured in this initial inventory.

## Open questions

| Question | How we find out |
| --- | --- |
| Can we preconnect to upcoming leaders and avoid handshakes at slot boundaries? | Trace Agave `tpu-client-next/src/node_address_service/leader_tpu_cache_service.rs`, connection lifecycle and schedule refresh. Compare cold and warm connections across leader transitions. |
| Which ingress limits apply to staked and unstaked senders? | Trace QUIC connection admission, stream quotas and packet queues in each client. Test under controlled contention with synthetic identities. |
| When does sending to the current versus upcoming leader help? | Trace forwarding and packet retention. Sweep send time around leader transitions, with bounded fanout and retries. |
| How do requested compute, fees and writable accounts affect scheduling? | Compare Agave `core/src/banking_stage/qos_service.rs` and its scheduler with Firedancer `src/disco/pack/fd_pack.c`. Test equal workloads with controlled compute limits and account contention. |
| Which Jito paths differ from ordinary TPU delivery? | Trace `core/src/bundle_stage.rs`, `core/src/proxy/block_engine_stage.rs` and BAM integration. Separate validator behavior from external service behavior that these sources cannot establish. |
| Can client identification reliably select delivery behavior? | Identify available version and capability evidence, then test missing, stale and ambiguous metadata. Distinguish Firedancer from hybrid deployments. |
| What already exists in mtx? | Audit transport, retries, confirmation and accounting before proposing new interfaces. Preserve caller-supplied policy and explicit deadlines. |

For every candidate, report prerequisites, source evidence, expected mechanism,
failure modes and a falsifiable experiment. Do not infer a production gain
from source inspection alone.

## Risks

- Client family does not uniquely identify version, configuration or enabled features.
- Leader schedules identify assigned leaders, not guaranteed successful slots.
- More fanout or retries can increase load without improving inclusion.
- Different signed transactions can both execute. Retry experiments must distinguish
  resending identical bytes from rebuilding a transaction.
- Lower inclusion latency can hide higher failure rates or higher total cost.
- Private service admission and auction behavior may not be recoverable from these repos.

Measure inclusion probability before a caller-supplied deadline, successful
execution rate, confirmation latency, fees and tips, bytes sent and attempts.
Control transaction workload, account contention, route and network conditions.
Stratify by verified client version and leader-transition position. Record
unknown client metadata explicitly. Use bounded local experiments before any
separately authorized live benchmark.

## What we learned

### 2026-11-30

All three source snapshots are available locally and their working trees are
clean. The source entry points above exist. This establishes the research
inventory; it does not yet establish client-specific recommendations.

### 2026-11-30: Bounded delivery recovery

[ADR 0008](../adr/0008-bounded-identical-transaction-delivery.md) adopts the
concrete delivery recovery proposal. The controller keeps identical signed bytes,
limits attempts and retained work, checks hash validity before retrying and
separates processed observation from confirmation. Direct TPU clients use
confirmed RPC hashes instead of feed receipt age. Hosted risk keeps its existing
background cache.

The wider RFD remains in discussion. Client-specific fee tuning, route eligibility,
and richer blockhash provenance need separate experiments. No production landing
improvement is claimed from source inspection or a synthetic loss experiment.
