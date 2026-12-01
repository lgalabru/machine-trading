# ADR 0008: Recover delivery with bounded identical signed transactions

Status: accepted (2026-11-30)

## Context

The pinned TPU client acknowledges queue admission. A worker can subsequently
lose the packet during a stream error without resending it. The prior wrapper
only retried through RPC when enqueue itself failed. See
[the source review](../RESEARCH.md#mtx-tpu-delivery-2026-11-30).

## Decision

We retain the original signed transaction under bounded permits and recover
delivery below the fee reservation boundary. Operators supply attempt, cadence,
deadline and fallback bounds. Retries never refresh the hash or signature.
The [design](../DESIGN.md#transaction-delivery-recovery) separates admission,
processed observation, confirmation and unresolved outcomes.

## Consequences

Recovery costs bounded packet memory and additional RPC observation and validity
reads. It can recover asynchronous loss without creating another economic order.
Processed observations stop retransmission even if their fork later disappears;
that conservative tradeoff avoids unnecessary sends but can leave an unresolved
order. Deadlines and invalid hashes do not prove that prior execution did not
occur. Fee reservations therefore remain until finalized reconciliation.

We reuse leader preconnection instead of building another scheduler. We do not
infer fee policy or Jito eligibility from validator labels. Synthetic recovery
tests establish controller behavior, not production landing probability.
