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

Some cases are refused, not quoted, and counted as such by the test: pairs
whose mint has an extension a swap can't honour (a permanent delegate,
confidential transfers, a hook), pairs that collect fees in another mode,
and swaps crossing bins with limit orders in progress.

`token-2022.json.gz` holds swaps on pairs with a Token-2022 transfer-fee
mint, made the same way with the mints read in the same batch, except that a
pair's read is held until the first transaction after it lands rather than
for a fixed wait (these pairs trade rarely). The pairs came from the DLMM
program's recent transactions whose token balances name a Token-2022 mint
charging a fee. The fee each swap paid is the mint's config at the epoch of
its slot (mainnet epochs are 432,000 slots).

Pair, bin and swap data are public mainnet state; no wallet's history was
used.
