# Meteora DAMM v2 transfer-fee swap fixtures

`swaps.json.gz` holds 48 mainnet DAMM v2 swaps from 2026-12-10 (slots
479,921,864 to 479,932,192) on pools with a Token-2022 mint charging a
transfer fee, each with the pool's accounts read just before it: the pool,
both mints, both vaults and the clock, as base64 with owners, read in one
`getMultipleAccounts`.

How a case was made: a pool's accounts were read at slot S and held until a
successful transaction wrote the pool in a slot after S; the first such
transaction (ordered by `transactionIndex`) was fetched. A case was kept
only when that transaction made exactly one DAMM v2 instruction on the
pool, a `swap` or `swap2`, with one `EvtSwap2`, so nothing else moved the
pool between the read and the swap. The event gives the trader's amount, what
reached the pool after the input's transfer fee, what left the vault, and
what the trader received after the output's fee. The swap's slot and
`blockTime` are when its fees and transfer-fee epoch were computed.

The pools came from the program's recent transactions whose token balances
name a Token-2022 mint charging a fee; some charge only at one side, and a
few mints' fees are zero. Pool, mint and swap data are public mainnet state;
no wallet's history was used.
