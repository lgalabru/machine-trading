# A PumpSwap pool's accounts at one slot

`accounts.json.gz` holds, from one `getMultipleAccounts` on the public
mainnet RPC (its context slot is in the file), a SOL-quoted PumpSwap pool
Pump's migration created (`4K6h1sd7…`, coin-creator fee on) and everything
a quote through it reads: the program's global config, the Pump Fees
schedule for PumpSwap, both mints and both vaults, each with its owner, as
base64.
