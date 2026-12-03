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
