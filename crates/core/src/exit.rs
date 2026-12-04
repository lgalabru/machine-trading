//! Deterministic management of existing inventory. No default policy or buying.
//! Hosts persist state before sending and settle only independently verified
//! finalized receipts. A decision is not signing authority or a guaranteed fill.
use serde::{Deserialize, Serialize};
/// A small ladder is auditable and keeps policy evaluation bounded.
pub const TARGETS_MAX: usize = 4;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub gain_bps: u32,
    pub sell_bps: u16,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub initial_quantity: u64,
    pub cost_basis_quote: u64,
    pub loss_bps: u16,
    pub targets: Vec<Target>,
    pub trailing_bps: u16,
    pub quote_age_ms_max: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    LossLimit,
    ProfitTarget { index: u8 },
    TrailingExit,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub quantity: u64,
    pub reason: Reason,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Hold,
    Pending,
    Closed,
    Exit(Intent),
}
/// Net proceeds for selling exactly the entire remaining quantity, including
/// route fees, slippage floor and a conservative quote-denominated network cost.
#[derive(Debug, Clone, Copy)]
pub struct Valuation {
    pub quantity: u64,
    pub net_quote: u64,
    pub observed_ms: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    remaining: u64,
    realized_quote: u64,
    costs_quote: u64,
    high_quote: u64,
    high_quantity: u64,
    observed_ms: u64,
    settlement_sequence: u64,
    completed: u8,
    pending: Option<Intent>,
}
impl Policy {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.initial_quantity == 0
            || self.cost_basis_quote == 0
            || !(1..10_000).contains(&self.loss_bps)
            || !(1..10_000).contains(&self.trailing_bps)
            || self.quote_age_ms_max == 0
            || self.quote_age_ms_max > 1000
            || self.targets.is_empty()
            || self.targets.len() > TARGETS_MAX
        {
            return Err("exit policy bounds");
        }
        let mut previous = 0;
        let mut sold = 0u32;
        for target in &self.targets {
            if target.gain_bps <= previous || target.gain_bps > 1_000_000 || target.sell_bps == 0 {
                return Err("exit target bounds");
            }
            previous = target.gain_bps;
            sold += u32::from(target.sell_bps);
            if u128::from(self.initial_quantity) * u128::from(target.sell_bps) / 10_000 == 0 {
                return Err("exit target rounds to zero");
            }
        }
        if sold >= 10_000 {
            return Err("exit targets must retain a remainder");
        }
        assert!(self.targets.len() <= TARGETS_MAX);
        assert!(sold < 10_000);
        Ok(())
    }
}
impl State {
    pub fn new(policy: &Policy) -> Result<Self, &'static str> {
        policy.validate()?;
        Ok(Self {
            remaining: policy.initial_quantity,
            realized_quote: 0,
            costs_quote: 0,
            high_quote: 0,
            high_quantity: 0,
            observed_ms: 0,
            settlement_sequence: 0,
            completed: 0,
            pending: None,
        })
    }
    pub fn remaining(&self) -> u64 {
        self.remaining
    }
    pub fn realized_quote(&self) -> u64 {
        self.realized_quote
    }
    pub fn validate(&self, policy: &Policy) -> Result<(), &'static str> {
        policy.validate()?;
        if self.remaining > policy.initial_quantity
            || self.completed >> policy.targets.len() != 0
            || (self.high_quote > 0 && self.high_quantity == 0)
        {
            return Err("exit state bounds");
        }
        let mut sold = 0u64;
        for (index, target) in policy.targets.iter().enumerate() {
            if self.completed & (1 << index) != 0 {
                let quantity = (u128::from(policy.initial_quantity) * u128::from(target.sell_bps)
                    / 10_000) as u64;
                sold = sold
                    .checked_add(quantity)
                    .ok_or("exit sold quantity overflow")?;
            }
        }
        if self.remaining != 0 && policy.initial_quantity.checked_sub(sold) != Some(self.remaining)
        {
            return Err("exit inventory disagrees with completed targets");
        }
        if self.high_quantity > policy.initial_quantity {
            return Err("exit high-water quantity exceeds initial inventory");
        }
        if let Some(intent) = self.pending {
            self.validate_intent(policy, intent)?;
        }
        Ok(())
    }
    /// Failed or refused arithmetic never changes the durable high-water mark.
    pub fn evaluate(
        &mut self,
        policy: &Policy,
        value: Valuation,
        now_ms: u64,
    ) -> Result<Decision, &'static str> {
        let mut next = self.clone();
        let decision = next.evaluate_inner(policy, value, now_ms)?;
        *self = next;
        Ok(decision)
    }
    /// Updates the high-water mark but never marks a target filled on a decision.
    fn evaluate_inner(
        &mut self,
        policy: &Policy,
        value: Valuation,
        now_ms: u64,
    ) -> Result<Decision, &'static str> {
        self.validate(policy)?;
        if self.pending.is_some() {
            return Ok(Decision::Pending);
        }
        if self.remaining == 0 {
            return Ok(Decision::Closed);
        }
        if value.quantity != self.remaining
            || value.observed_ms < self.observed_ms
            || now_ms
                .checked_sub(value.observed_ms)
                .ok_or("future exit quote")?
                > policy.quote_age_ms_max
        {
            return Err("stale or mismatched exit valuation");
        }
        let exceeds = u128::from(value.net_quote) * u128::from(self.high_quantity)
            > u128::from(self.high_quote) * u128::from(value.quantity);
        if self.high_quantity == 0 || exceeds {
            self.high_quote = value.net_quote;
            self.high_quantity = value.quantity;
        }
        self.observed_ms = value.observed_ms;
        let total = (u128::from(self.realized_quote) + u128::from(value.net_quote))
            .saturating_sub(u128::from(self.costs_quote));
        if total * 10_000
            <= u128::from(policy.cost_basis_quote) * u128::from(10_000 - policy.loss_bps)
        {
            return Ok(self.exit(Reason::LossLimit, self.remaining));
        }
        if self.completed != 0
            && product(value.net_quote, self.high_quantity, 10_000)?
                <= product(
                    self.high_quote,
                    value.quantity,
                    u32::from(10_000 - policy.trailing_bps),
                )?
        {
            return Ok(self.exit(Reason::TrailingExit, self.remaining));
        }
        for (index, target) in policy.targets.iter().enumerate() {
            if self.completed & (1 << index) != 0 {
                continue;
            }
            if product(value.net_quote, policy.initial_quantity, 10_000)?
                >= product(
                    policy.cost_basis_quote,
                    value.quantity,
                    10_000 + target.gain_bps,
                )?
            {
                let quantity = u64::try_from(
                    u128::from(policy.initial_quantity) * u128::from(target.sell_bps) / 10_000,
                )
                .map_err(|_| "exit quantity overflow")?
                .min(self.remaining);
                return Ok(self.exit(Reason::ProfitTarget { index: index as u8 }, quantity));
            }
        }
        Ok(Decision::Hold)
    }
    /// Persist this reservation before a send. Unknown outcomes keep it pending.
    pub fn reserve(
        &mut self,
        policy: &Policy,
        value: Valuation,
        now_ms: u64,
    ) -> Result<Decision, &'static str> {
        let decision = self.evaluate(policy, value, now_ms)?;
        if let Decision::Exit(intent) = decision {
            self.validate_intent(policy, intent)?;
            self.pending = Some(intent);
            assert_eq!(self.pending, Some(intent));
        }
        Ok(decision)
    }
    /// Sequence comes from the durable receipt ledger. Failed finalized sends
    /// release the intent but never consume tokens or complete profit targets.
    pub fn settle(
        &mut self,
        policy: &Policy,
        sequence: u64,
        succeeded: bool,
        net_quote: u64,
        failed_cost_quote: u64,
    ) -> Result<(), &'static str> {
        self.validate(policy)?;
        if sequence <= self.settlement_sequence {
            return Err("duplicate or reordered exit receipt");
        }
        let intent = self.pending.ok_or("no pending exit receipt")?;
        if succeeded && failed_cost_quote != 0 {
            return Err("successful receipt already includes its costs in net proceeds");
        }
        let costs = self
            .costs_quote
            .checked_add(failed_cost_quote)
            .ok_or("exit cost overflow")?;
        if succeeded {
            let realized = self
                .realized_quote
                .checked_add(net_quote)
                .ok_or("exit proceeds overflow")?;
            let remaining = self
                .remaining
                .checked_sub(intent.quantity)
                .ok_or("exit inventory underflow")?;
            if let Reason::ProfitTarget { index } = intent.reason {
                self.completed |= 1 << index;
            }
            self.realized_quote = realized;
            self.remaining = remaining;
        } else if net_quote != 0 {
            return Err("failed exit has proceeds");
        }
        self.costs_quote = costs;
        self.settlement_sequence = sequence;
        self.pending = None;
        assert!(self.remaining <= policy.initial_quantity);
        assert!(self.pending.is_none());
        Ok(())
    }
    fn validate_intent(&self, policy: &Policy, intent: Intent) -> Result<(), &'static str> {
        if intent.quantity == 0 || intent.quantity > self.remaining {
            return Err("exit intent quantity");
        }
        match intent.reason {
            Reason::ProfitTarget { index } => {
                let target = policy
                    .targets
                    .get(usize::from(index))
                    .ok_or("exit target index")?;
                let quantity = (u128::from(policy.initial_quantity) * u128::from(target.sell_bps)
                    / 10_000) as u64;
                if self.completed & (1 << index) != 0
                    || intent.quantity != quantity.min(self.remaining)
                {
                    return Err("exit target already filled or wrong quantity");
                }
            }
            Reason::LossLimit | Reason::TrailingExit => {
                if intent.quantity != self.remaining {
                    return Err("protective exit must cover remaining inventory");
                }
            }
        }
        Ok(())
    }
    fn exit(&self, reason: Reason, quantity: u64) -> Decision {
        assert!(quantity > 0 && quantity <= self.remaining);
        Decision::Exit(Intent { quantity, reason })
    }
}
fn product(a: u64, b: u64, bps: u32) -> Result<u128, &'static str> {
    u128::from(a)
        .checked_mul(u128::from(b))
        .and_then(|v| v.checked_mul(u128::from(bps)))
        .ok_or("exit valuation overflow")
}
#[cfg(test)]
mod tests {
    use super::*;
    fn policy() -> Policy {
        Policy {
            initial_quantity: 900,
            cost_basis_quote: 600,
            loss_bps: 1500,
            targets: vec![
                Target {
                    gain_bps: 3000,
                    sell_bps: 2500,
                },
                Target {
                    gain_bps: 6000,
                    sell_bps: 2500,
                },
            ],
            trailing_bps: 1800,
            quote_age_ms_max: 1000,
        }
    }
    fn value(quantity: u64, net_quote: u64, observed_ms: u64) -> Valuation {
        Valuation {
            quantity,
            net_quote,
            observed_ms,
        }
    }
    #[test]
    fn receipts_not_decisions_advance_targets() {
        let p = policy();
        let mut s = State::new(&p).unwrap();
        let Decision::Exit(intent) = s.evaluate(&p, value(900, 780, 1), 1).unwrap() else {
            panic!("profit");
        };
        assert_eq!(intent.quantity, 225);
        s.reserve(&p, value(900, 780, 1), 1).unwrap();
        let restored: State = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(s, restored);
        assert_eq!(
            s.evaluate(&p, value(900, 900, 2), 2).unwrap(),
            Decision::Pending
        );
        s.settle(&p, 1, false, 0, 1).unwrap();
        assert_eq!(s.remaining(), 900);
        s.reserve(&p, value(900, 780, 1), 1).unwrap();
        s.settle(&p, 2, true, 195, 0).unwrap();
        assert_eq!(s.remaining(), 675);
        assert_eq!(s.realized_quote(), 195);
        assert!(s.settle(&p, 2, true, 195, 0).is_err());
        assert_eq!(
            s.evaluate(&p, value(675, 585, 3), 3).unwrap(),
            Decision::Hold
        );
        assert!(matches!(
            s.evaluate(&p, value(675, 470, 4), 4).unwrap(),
            Decision::Exit(Intent {
                reason: Reason::TrailingExit,
                ..
            })
        ));
    }
    #[test]
    fn loss_and_unavailable_valuations_are_distinct() {
        let p = policy();
        let mut s = State::new(&p).unwrap();
        assert!(s.evaluate(&p, value(899, 600, 1), 1).is_err());
        assert!(s.evaluate(&p, value(900, 600, 10), 9).is_err());
        assert!(s.evaluate(&p, value(900, 600, 1), 1002).is_err());
        assert_eq!(
            s.evaluate(&p, value(900, 510, 2), 2).unwrap(),
            Decision::Exit(Intent {
                quantity: 900,
                reason: Reason::LossLimit
            })
        );
        assert!(s.evaluate(&p, value(900, 600, 1), 2).is_err());
    }
}

#[cfg(test)]
mod failure_tests {
    use super::*;
    fn policy() -> Policy {
        Policy {
            initial_quantity: 900,
            cost_basis_quote: 600,
            loss_bps: 1500,
            targets: vec![Target {
                gain_bps: 3000,
                sell_bps: 2500,
            }],
            trailing_bps: 1800,
            quote_age_ms_max: 1000,
        }
    }
    #[test]
    fn failed_receipt_costs_can_trigger_a_loss_exit() {
        let policy = policy();
        let mut state = State::new(&policy).unwrap();
        let value = Valuation {
            quantity: 900,
            net_quote: 780,
            observed_ms: 1,
        };
        assert!(matches!(
            state.reserve(&policy, value, 1).unwrap(),
            Decision::Exit(_)
        ));
        let pending = state.clone();
        assert!(state.settle(&policy, 1, false, 1, 1).is_err());
        assert_eq!(state, pending);
        state.settle(&policy, 1, false, 0, 5).unwrap();
        assert_eq!(state.remaining(), 900);
        assert!(matches!(
            state
                .evaluate(
                    &policy,
                    Valuation {
                        net_quote: 515,
                        observed_ms: 2,
                        ..value
                    },
                    2
                )
                .unwrap(),
            Decision::Exit(Intent {
                reason: Reason::LossLimit,
                ..
            })
        ));
    }
    #[test]
    fn unavailable_or_overflowing_quotes_do_not_change_state() {
        let mut policy = policy();
        policy.initial_quantity = u64::MAX;
        policy.cost_basis_quote = u64::MAX;
        let mut state = State::new(&policy).unwrap();
        let before = state.clone();
        assert!(
            state
                .evaluate(
                    &policy,
                    Valuation {
                        quantity: u64::MAX,
                        net_quote: u64::MAX,
                        observed_ms: 1
                    },
                    1
                )
                .is_err()
        );
        assert_eq!(state, before);
        state.remaining -= 1;
        assert!(state.validate(&policy).is_err());
    }
    #[test]
    fn policy_bounds_reject_zero_sized_or_exhaustive_ladders() {
        let mut policy = policy();
        policy.targets[0].sell_bps = 10_000;
        assert!(policy.validate().is_err());
        policy.targets[0].sell_bps = 1;
        assert!(policy.validate().is_err());
        policy.targets[0].sell_bps = 2500;
        policy.targets.push(policy.targets[0].clone());
        assert!(policy.validate().is_err());
    }
}
