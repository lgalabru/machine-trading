# Meteora DLMM swap fixtures

`swaps.json.gz` holds 107 mainnet DLMM swaps from 2026-12-10, each with the
pair's accounts read just before it: the pair, both mints and the bin arrays
its path spans, as base64 with owners.

How a case was made: a busy pair's accounts were read in one
`getMultipleAccounts` at slot S, then the first successful transaction that
wrote the pair in a slot after S (ordered by `transactionIndex`) was fetched.
A case was kept only when that transaction made exactly one DLMM instruction
on the pair, a `swap` or `swap2`, so nothing else moved the pair between the
read and the swap. Its `Swap2Evt` gives what the program did: start and end
bins, amounts, LP, protocol and host fees. A case whose read active bin
isn't the event's start bin (another write landed in between) is dropped
when packing; one was. The swap's `blockTime` is the time its fees were
computed at.

Eleven cases are refused, not quoted, and counted as such: three whose mint
charges a Token-2022 transfer fee or calls a hook (their mints were read a
few minutes after the swap), two whose pair collects fees in another mode,
and six crossing bins with limit orders in progress (from an earlier batch
of the same procedure, mints read later). Pair, bin and swap data are public
mainnet state; no wallet's history was used.
