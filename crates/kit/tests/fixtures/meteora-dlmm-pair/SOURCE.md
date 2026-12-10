# A Meteora DLMM pair's accounts at one slot

`accounts.json.gz` holds, from one `getMultipleAccounts` on a mainnet node
(its context slot is in the file), a busy DLMM pair and everything a quote
through it reads: the seven bin arrays around its active bin, its bitmap
extension, the clock and both mints, each with its owner, as base64.
