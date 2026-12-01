# Wallet funding preflight

`mtx wallet check` reads funding without a keypair or a control socket.
It never signs, sends, creates accounts, wraps SOL or enables a strategy.

```sh
mtx wallet check --rpc-url http://127.0.0.1:8899 --owner <public-key> \
  --native-reserve-lamports <fee-and-tip-reserve> \
  --token <mint>:<required-atoms> --token <destination-mint>:0
```

Requirements are explicit integers. There is no default allocation or
estimated profit. Up to 24 distinct classic SPL Token mints are accepted.
Token-2022 is refused until extension sizes and semantics are supported.

The kit API is `mtx_kit::chain::funding::inspect`, available with just the
`chain` feature and no strategy runner. It fetches the owner,
mints and exact ATAs in one confirmed account snapshot. RPC data slices
are limited to 166 bytes per account. The snapshot records its slot.
Two rent quotes cover the system account and classic token accounts.
The whole operation times out after ten seconds. No owner scans occur.

The native requirement is the rent-exempt system-account floor plus the
requested operating reserve and rent for missing ATAs. Each token has its
own available amount, required amount and shortfall. An existing frozen,
uninitialized or incorrectly owned account is refused, not counted as
spendable. Mint, owner and account layout are checked. WSOL additionally
checks its native reserve and lamport backing; unsynchronized lamports
are reported separately and do not count as spendable tokens.

The JSON report records `slot`, `owner`, `funding` and `tokens`.
`funding` is `sufficient` only when every requested balance is covered.
`native` includes `available_lamports`, `reserve_lamports`,
`account_rent_lamports`, `creation_rent_lamports`, `required_lamports` and
`shortfall_lamports`. Token rows include `mint`, `account`, `decimals`,
`exists`, `available_atoms`, `required_atoms`, `shortfall_atoms` and
`unsynced_native_lamports`. All arithmetic is checked. Overflow is an error.

Exit status is 0 for sufficient funding, 2 for a funding shortfall, and a
nonzero error for invalid input or unavailable evidence. A shortfall still
prints the full JSON report. Funding sufficiency is not live readiness,
transaction simulation, a fee quote for an exact plan, or confirmation.
Balances can change after the snapshot. The pool shadow guard remains.

## Validation

`just kit-chain-check` checks the minimal chain feature and the chain unit
tests. The default and all-feature builds also check the preflight. The
native strategy-session RPC import requires its runner; direct funding
reads use `RpcChainClient` independently of that process transport.
