# ADR 0029: Gate production benchmarks on worker canaries

Status: accepted (2026-12-04)

## Context

The 17.0.0 run found setup, accounting and verifier resource failures after paid
work had started. Unit tests did not exercise adapter wiring or effective
container resources. Manual process patches did not survive restart. See the
[post-mortem](../RESEARCH.md#benchmark-1700-post-mortem-2026-12-04).

## Decision

We require a no-inference canary on every production worker before admitting an
0.18.0 or newer benchmark. It exercises actual adapter installation, oracle
grading and checkpoint replay against the pinned task images. Its receipt binds
the source commit, images, capacity and resource profile. We configure verifier
resources and private checkpoint mounts before startup. Verifiers receive
64 GiB and eight CPUs; agent sandboxes receive 16 GiB. See [DESIGN](../DESIGN.md#production-benchmark-worker-admission).

## Consequences

Cold workers pay the cost of a real grading canary before a benchmark. A changed
commit or profile invalidates readiness. In exchange, missing tooling, unusable
images, absent checkpoints and profile mismatches stop before paid attempts.
The canary does not establish provider billing completeness or a publisher's
future availability. Those require durable accounting and resumable publication.
