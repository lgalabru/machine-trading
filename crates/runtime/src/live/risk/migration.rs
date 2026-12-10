//! Explicit budget changes preserve every committed cost and replay identity.
use mtx_core::risk::{Budget, RiskEnforcer};

use super::{Authority, Config, Event, State, debug, validate_config};

impl Authority {
    pub fn configure(&mut self, expected_sequence: u64, config: Config) -> Result<(), String> {
        if self.state.sequence != expected_sequence {
            return Err("risk sequence changed; inspect before configuring".into());
        }
        if self.store.is_failed() {
            return Err("risk storage fault".into());
        }
        // Validate the entire successor before emitting the durable event.
        let mut next = self.state.clone();
        next.apply_configuration(config.clone())?;
        self.persist(Event::Configure { config })
    }
}
impl State {
    pub(super) fn apply_configuration(&mut self, config: Config) -> Result<(), String> {
        validate_config(&config)?;
        if !self.portfolio.is_held() || self.portfolio.pending_count() != 0 {
            return Err("fee migration requires a held authority with no pending receipts".into());
        }
        // A migration may add a strategy scope, which owns no records yet,
        // but never drops or renames one, nor touches wallet ownership.
        if config.state != self.config.state
            || !config.wallets.keys().eq(self.config.wallets.keys())
            || !self
                .config
                .strategies
                .keys()
                .all(|name| config.strategies.contains_key(name))
        {
            return Err("fee migration cannot replace ledger identity or scope ownership".into());
        }
        let added: Vec<String> = config
            .strategies
            .keys()
            .filter(|name| !self.strategies.contains_key(*name))
            .cloned()
            .collect();
        if self.strategies.len() + added.len() > super::SCOPES_MAX {
            return Err("fee migration exceeds the scope bound".into());
        }
        // Retained historical exit receipts retain their provenance.
        if self.config.exit_reserve.is_some() && config.exit_reserve.is_none() {
            return Err("fee migration cannot remove exit provenance".into());
        }
        let floor = config
            .exit_reserve
            .map_or(0, |reserve| reserve.fee_lamports);
        check_floor(
            self.portfolio.budget().committed,
            config.portfolio_fee_lamports,
            floor,
        )?;
        for (ledgers, limits) in [
            (&self.wallets, &config.wallets),
            (&self.strategies, &config.strategies),
        ] {
            for (name, ledger) in ledgers {
                check_floor(ledger.budget().committed, limits[name], floor)?;
            }
        }
        self.portfolio
            .reconfigure(config.portfolio_fee_lamports, config.pending_max)
            .map_err(debug)?;
        for name in added {
            let ledger = RiskEnforcer::new(
                Budget {
                    limit: config.strategies[&name],
                    committed: 0,
                },
                config.pending_max,
            )
            .map_err(debug)?;
            self.strategies.insert(name, ledger);
        }
        for (ledgers, limits) in [
            (&mut self.wallets, &config.wallets),
            (&mut self.strategies, &config.strategies),
        ] {
            for (name, ledger) in ledgers {
                ledger
                    .reconfigure(limits[name], config.pending_max)
                    .map_err(debug)?;
            }
        }
        self.config = config;
        self.validate(&self.config)?;
        assert!(self.portfolio.is_held());
        assert_eq!(self.portfolio.pending_count(), 0);
        Ok(())
    }
}
fn check_floor(paid: u64, limit: u64, reserve: u64) -> Result<(), String> {
    // A never-funded scope needs no exit allocation. Settled costs cannot be erased.
    let reserve = if limit == 0 { 0 } else { reserve };
    if paid.checked_add(reserve).ok_or("fee reserve overflow")? > limit {
        return Err("new fee limit does not cover paid costs and exit reserve".into());
    }
    Ok(())
}
