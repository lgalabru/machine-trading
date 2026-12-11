//! Swaps an external router builds: the runtime asks a router for the
//! route between two mints, assembles the transaction from the
//! instructions it returns, and sends it through the same risk admission
//! as every other send (`docs/adr/0003-strategy-lifecycle.md`, *External
//! router swaps*).
//!
//! Who may route, which mints, how much and with what slippage is the
//! operator's configuration ([`RouterConfig`]), not the caller's: a
//! command can only ask for what its strategy's [`RouterPolicy`] allows.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The most mints one policy lists: a policy is a short allowlist, not a
/// token universe.
pub const POLICY_MINTS_MAX: usize = 32;
/// Slippage above 3% is a route the runtime refuses to build: a quote that
/// stale isn't a quote.
pub const SLIPPAGE_BPS_MAX: u16 = 300;
/// Jupiter's public endpoint, with no key: about 60 requests a minute.
pub const DEFAULT_URL: &str = "https://lite-api.jup.ag/swap/v1";

/// `control.router`: the router's endpoint and each strategy's policy.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RouterConfig {
    /// The router's base URL; `/quote` and `/swap-instructions` are under it.
    #[serde(default = "default_url")]
    pub url: String,
    /// Each strategy allowed to route, by name.
    pub strategies: BTreeMap<String, RouterPolicy>,
}

fn default_url() -> String {
    DEFAULT_URL.into()
}

/// What one strategy may route.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RouterPolicy {
    /// The mints a swap may pay or receive, in base58. Both sides of a
    /// swap must be listed.
    pub mints: Vec<String>,
    /// The most a swap may pay of each mint, in its atoms. A mint without
    /// an entry can be received but never paid.
    pub input_atoms_max: BTreeMap<String, u64>,
    /// The most slippage a swap may ask for, in basis points.
    pub slippage_bps_max: u16,
    /// Token-2022 behaviours a mint may have that are otherwise refused,
    /// listed per mint: the operator accepting that issuer's powers for
    /// this strategy only. Empty refuses them all.
    #[serde(default)]
    pub accept_mint_extensions: BTreeMap<String, Vec<MintExtension>>,
}

/// A Token-2022 behaviour that makes a mint risky to hold but leaves its
/// transfers working, so an operator may accept it. Behaviours that stop
/// transfers (a hook program, non-transferable, paused, frozen by default)
/// are never acceptable and have no variant.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum MintExtension {
    /// An authority can move or burn any holder's tokens.
    PermanentDelegate,
    /// Balances may move confidentially.
    ConfidentialTransfers,
}

impl RouterPolicy {
    /// Whether the policy is well formed: bounded, and no mint paid or
    /// excused that it doesn't list.
    pub fn validate(&self) -> Result<(), String> {
        if self.mints.is_empty() || self.mints.len() > POLICY_MINTS_MAX {
            return Err(format!(
                "router policy lists {} mints: 1 to {POLICY_MINTS_MAX}",
                self.mints.len()
            ));
        }
        if self.slippage_bps_max == 0 || self.slippage_bps_max > SLIPPAGE_BPS_MAX {
            return Err(format!(
                "router slippage_bps_max {}: 1 to {SLIPPAGE_BPS_MAX}",
                self.slippage_bps_max
            ));
        }
        for mint in self
            .input_atoms_max
            .keys()
            .chain(self.accept_mint_extensions.keys())
        {
            if !self.mints.contains(mint) {
                return Err(format!("router policy names mint {mint} it doesn't list"));
            }
        }
        if self.input_atoms_max.values().any(|&max| max == 0) {
            return Err("router input_atoms_max of 0: leave the mint out instead".into());
        }
        Ok(())
    }

    /// Whether `swap` is one this policy allows, before any request.
    pub fn admits(&self, swap: &RouterSwap) -> Result<(), String> {
        if swap.input_mint == swap.output_mint {
            return Err("a router swap pays and receives the same mint".into());
        }
        for mint in [&swap.input_mint, &swap.output_mint] {
            if !self.mints.contains(mint) {
                return Err(format!("mint {mint} isn't in the strategy's router policy"));
            }
        }
        let max = self
            .input_atoms_max
            .get(&swap.input_mint)
            .ok_or_else(|| format!("the policy never pays {}", swap.input_mint))?;
        if swap.amount_in == 0 || swap.amount_in > *max {
            return Err(format!(
                "router swap pays {} atoms: 1 to {max}",
                swap.amount_in
            ));
        }
        if swap.slippage_bps == 0 || swap.slippage_bps > self.slippage_bps_max {
            return Err(format!(
                "router swap slippage {} bps: 1 to {}",
                swap.slippage_bps, self.slippage_bps_max
            ));
        }
        Ok(())
    }

    /// The risky behaviours `mint` may have under this policy.
    pub fn accepted(&self, mint: &str) -> &[MintExtension] {
        self.accept_mint_extensions
            .get(mint)
            .map_or(&[], Vec::as_slice)
    }
}

/// `router_swap`: pay `amount_in` of `input_mint` for `output_mint`
/// through the configured router, as `strategy`, signed by `keypair`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RouterSwap {
    pub strategy: String,
    /// The signer's keypair file; its key must be a wallet in the risk
    /// configuration, scoped to `strategy`.
    pub keypair: std::path::PathBuf,
    pub input_mint: String,
    pub output_mint: String,
    pub amount_in: u64,
    pub slippage_bps: u16,
    /// The least the caller accepts, in the output's atoms: the route's own
    /// minimum must be at least this, or the swap is refused before it's
    /// sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_out: Option<u64>,
}

/// What a router swap sent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RouterSent {
    pub signature: String,
    /// The route's quoted output and the minimum the transaction enforces.
    pub quoted_out: u64,
    pub min_out: u64,
    /// The venues the route went through, as the router names them.
    pub venues: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> RouterPolicy {
        RouterPolicy {
            mints: vec!["A".into(), "B".into()],
            input_atoms_max: BTreeMap::from([("A".into(), 1_000)]),
            slippage_bps_max: 50,
            accept_mint_extensions: BTreeMap::from([(
                "B".into(),
                vec![MintExtension::PermanentDelegate],
            )]),
        }
    }

    fn swap(input: &str, output: &str, amount: u64, slippage: u16) -> RouterSwap {
        RouterSwap {
            strategy: "s".into(),
            keypair: "k.json".into(),
            input_mint: input.into(),
            output_mint: output.into(),
            amount_in: amount,
            slippage_bps: slippage,
            min_out: None,
        }
    }

    #[test]
    fn a_policy_admits_only_what_it_lists_within_its_bounds() {
        let policy = policy();
        assert_eq!(policy.validate(), Ok(()));
        assert_eq!(policy.admits(&swap("A", "B", 1_000, 50)), Ok(()));
        assert!(policy.admits(&swap("A", "B", 1_001, 50)).is_err());
        assert!(policy.admits(&swap("A", "B", 0, 50)).is_err());
        assert!(policy.admits(&swap("A", "B", 10, 51)).is_err());
        // B is never paid, and C isn't listed.
        assert!(policy.admits(&swap("B", "A", 10, 10)).is_err());
        assert!(policy.admits(&swap("A", "C", 10, 10)).is_err());
        assert!(policy.admits(&swap("A", "A", 10, 10)).is_err());
        assert_eq!(policy.accepted("B"), &[MintExtension::PermanentDelegate]);
        assert!(policy.accepted("A").is_empty());
    }

    #[test]
    fn a_policy_must_list_every_mint_it_names() {
        let mut bad = policy();
        bad.accept_mint_extensions.insert("C".into(), vec![]);
        assert!(bad.validate().is_err());
        let mut bad = policy();
        bad.slippage_bps_max = SLIPPAGE_BPS_MAX + 1;
        assert!(bad.validate().is_err());
        let mut bad = policy();
        bad.input_atoms_max.insert("A".into(), 0);
        assert!(bad.validate().is_err());
    }

    #[test]
    fn a_router_swap_reads_as_a_control_command() {
        let command: crate::control::Command = serde_json::from_value(serde_json::json!({
            "command": "router_swap", "strategy": "s", "keypair": "k.json",
            "input_mint": "A", "output_mint": "B", "amount_in": 10, "slippage_bps": 20
        }))
        .unwrap();
        assert_eq!(command.kind().as_str(), "router_swap");
        assert!(
            matches!(command, crate::control::Command::RouterSwap(swap) if swap.min_out.is_none())
        );
    }
}
