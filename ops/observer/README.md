# Finalized account observer

Run `python3 ops/observer/accounts.py --config CONFIG --output ARCHIVE.jsonl`.
The configuration has exactly four fields: `rpc_url`, `accounts`,
`interval_seconds` and `samples_max`. Supply 1–100 unique account addresses,
an interval of 30–3600 seconds and 1–10080 samples. Keep operator addresses
and endpoint credentials in private configuration outside this repository.

The collector only calls `getMultipleAccounts` at finalized commitment. It has
no signing or transaction submission path. One request is made per interval,
with a ten-second deadline and no application retry. Missing accounts remain
null. Failed observations become explicit unavailable records, never zero
balances. SIGTERM stops after the bounded in-flight request.

The archive is mode 0600, exclusively locked, append-only and capped at 128 MiB.
Each record is synchronized to disk. Resume requires the same account ordering
and interval. A truncated tail or full archive stops collection; it never drops
old evidence. Output omits endpoint URLs and exception text. A new invocation
has its own sample-count bound; the archive byte limit still applies on resume.

These are raw account observations, not candles, trades, executable quotes or
verified external volume. They do not establish a strategy's history readiness,
token health or execution authority. A separate validated adapter must interpret
the snapshots and distinguish gaps, repeated slots and pool configuration changes.

Run `python3 -m unittest discover -s ops/observer -p 'test_*.py'` for deterministic
tests of read-only requests, bounds, archive locking/recovery and error redaction.

## Finalized pool transactions

`transactions.py --config <private.json> --output <private.jsonl>` starts a
prospective DAMM v2 observation window. Configuration fields are `rpc_url`,
`pool`, `excluded_signers`, `interval_seconds`, and `samples_max`. Bounds match
the account worker. No credentials or configured identities are built into MTX.

Each poll reads at most two pages of 1,000 finalized signatures. This bounds
outage recovery to 2,000 signatures and amortizes signature lookup requests. It retrieves
exact finalized transactions, verifies slot and signature identity, decodes
program-owned `EvtSwap2` CPI events, and archives both events and raw evidence.
Amounts are decimal strings in raw token units. Operator-signed transactions
are tagged for exclusion, never discarded from audit evidence. Maximum poll
work is 45 seconds plus one ten-second in-flight request.

The baseline marks the start of observation, not a completed historical scan.
A checkpoint follows each durable receipt, oldest first, after verifying the
complete signature range back to the prior cursor. Requests are paced to one
per second. A deadline or provider failure preserves this contiguous prefix
instead of repeatedly downloading it. Successful idle polls append a `poll`
record without advancing the cursor. This proves a lookup succeeded, not that
the provider itself is fresh. A failed receipt retains the last completed prefix's
cursor; consumers must deduplicate by signature and event index. Missing
history or an excessive backlog emits unavailable evidence and does not skip
forward. Storage errors are fatal. Archives share the account observer's
128 MiB cap, private permissions, exclusive lock and fsync policy.

### Segments

A live transaction archive at or past 64 MiB is sealed between polls as a
read-only, numbered segment beside it (`<archive>.000001`, `.000002`, …, at
most 1,024). A sealed segment never changes, so a consumer can cache its
parse keyed by its SHA-256 and reread only the live file. The fresh live archive starts with the same manifest and a
`continuation` record: the sealed segment's name, size and SHA-256, the
receipt cursor and slot it ended on, its last receipt's block time, the
baseline time and the coverage it proved. An address scan still open at the
seal is written again after the continuation, so collection resumes it
exactly. A seal is crash-safe: the segment is a hard link made first, and
the fresh archive replaces the live path atomically; an interrupted seal is
finished on the next start. A full chain refuses to grow.

`segments.records(archive)` reads the chain in order: one manifest, every
record, each continuation checked against the segment it names (size,
digest, final cursor). A missing or altered segment is refused. With
`since_ms`, reading starts at the newest segment whose continuation proves
coverage at or before that time; that first continuation is trusted as
written and the rest are verified.

These records are not OHLCV bars or USDC-valued volume. A consumer must verify
mint identity and units, provide a coherent quote-currency conversion, reject
coverage gaps and construct completed bars before using them for signals.

Run all checks with `python3 -m unittest discover -s ops/observer`.

Repeated failures back off from one minute to at most five minutes, while
preserving any longer configured interval. A successful full poll resets the
backoff. HTTP failures record only their numeric status, never response bodies
or endpoint credentials. Backoff is not readiness: gaps remain unavailable.

### Durable backlog discovery

Pagination persists a frozen newest-to-oldest signature scan, two pages per poll,
up to 50,000 signatures. Discovery records do not advance verified coverage.
Only after the saved receipt cursor is reached are transactions read oldest first.
Every receipt checkpoint removes one pending signature. Restart resumes discovery
or receipt collection without dropping the backlog. Missing cursors, oversized
scans and unavailable receipts fail closed. Existing archive manifests remain valid.

Transaction observers accept optional `rpc_interval_ms`, from 200 through 10000.
The default is 1000 ms. Authenticated providers may use 200 ms, at most five
serial requests per second, with the same throttling backoff. It is not part of
the archive identity because it changes transport pacing, not observed facts.
Archives are streamed and capped at 1 GiB, sufficient for a bounded 50,000-item
catch-up at roughly 20 KiB per receipt. Full archives stop instead of dropping
old evidence or resetting coverage.

A new scan captures `getSlot(finalized)` and `getBlockTime` before address
discovery. Its watermark is persisted with `scan_begin`. Only `scan_end` may
publish a matching `coverage` record. Idle finalized intervals are therefore
distinct from missing transactions or a successful provider heartbeat.

### Historical initialization

For a **new** transaction archive, set optional `history_start_ms` in the private
observer configuration to an absolute past Unix timestamp in milliseconds.
Discovery resumes across polls and restarts, fetching at most two 1,000-signature
pages per poll and at most 50 pages in total. Existing RPC pacing, response-size
limits and poll deadlines also apply. The manifest binds the requested start;
changing it requires a separate archive.

`history_page` records are discovery checkpoints, not coverage. A historical
`baseline` is only the starting cursor. The usual receipt pipeline must still
validate all later transactions before claiming coverage. Missing timestamps,
pruned history and discovery capacity exhaustion fail closed. This option does
not retrieve historical account states or reconstruct missing conversion prices.
