//! Deterministic checks for caller-supplied prices and freshness bounds.
//! No market-data source, position sizing or production threshold is selected.
use super::risk::RiskPolicy;

/// An immutable reference price, in the caller's integer quote units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PriceSnapshot {
    pub price_atoms: u64,
    pub observed_slot: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriceRejection {
    InvalidPrice,
    FutureSnapshot,
    StaleSnapshot,
    OutsideCollar,
}

/// Validate age before arithmetic. Equality at both boundaries is allowed.
/// The collar is symmetric; callers needing asymmetric execution bounds can
/// supply separate policies for buying and selling.
pub fn check_price(
    snapshot: PriceSnapshot,
    now_slot: u64,
    age_slots_max: u64,
    proposed_price_atoms: u64,
    deviation_bps_max: u32,
) -> Result<(), PriceRejection> {
    if snapshot.price_atoms == 0 || proposed_price_atoms == 0 {
        return Err(PriceRejection::InvalidPrice);
    }
    let age = now_slot
        .checked_sub(snapshot.observed_slot)
        .ok_or(PriceRejection::FutureSnapshot)?;
    if age > age_slots_max {
        return Err(PriceRejection::StaleSnapshot);
    }
    // u64 * u32 fits u128. Comparing products avoids rounding a breach away.
    let deviation = u128::from(proposed_price_atoms.abs_diff(snapshot.price_atoms)) * 10_000;
    let allowed = u128::from(snapshot.price_atoms) * u128::from(deviation_bps_max);
    if deviation > allowed {
        return Err(PriceRejection::OutsideCollar);
    }
    assert!(age <= age_slots_max);
    assert!(deviation <= allowed);
    Ok(())
}

/// Compose mandatory and private policy without an override path.
pub struct AllOf<A, B>(pub A, pub B);
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyRejection<A, B> {
    First(A),
    Second(B),
}
impl<C, A: RiskPolicy<C>, B: RiskPolicy<C>> RiskPolicy<C> for AllOf<A, B> {
    type Rejection = PolicyRejection<A::Rejection, B::Rejection>;
    fn assess(&self, context: &C) -> Result<(), Self::Rejection> {
        self.0.assess(context).map_err(PolicyRejection::First)?;
        self.1.assess(context).map_err(PolicyRejection::Second)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_collars_and_age_boundaries() {
        let quote = PriceSnapshot {
            price_atoms: 100,
            observed_slot: 10,
        };
        assert!(check_price(quote, 12, 2, 101, 100).is_ok());
        assert_eq!(
            check_price(quote, 12, 2, 102, 100),
            Err(PriceRejection::OutsideCollar)
        );
        assert_eq!(
            check_price(quote, 13, 2, 100, 100),
            Err(PriceRejection::StaleSnapshot)
        );
        assert_eq!(
            check_price(quote, 9, 2, 100, 100),
            Err(PriceRejection::FutureSnapshot)
        );
        assert_eq!(
            check_price(quote, 10, 2, 0, 100),
            Err(PriceRejection::InvalidPrice)
        );
        let largest = PriceSnapshot {
            price_atoms: u64::MAX,
            observed_slot: 0,
        };
        assert!(check_price(largest, u64::MAX, u64::MAX, u64::MAX, u32::MAX).is_ok());
        assert_eq!(
            check_price(largest, 0, 0, 1, 0),
            Err(PriceRejection::OutsideCollar)
        );
    }
    #[test]
    fn a_second_policy_cannot_override_a_denial() {
        struct Deny;
        impl RiskPolicy<()> for Deny {
            type Rejection = ();
            fn assess(&self, _: &()) -> Result<(), ()> {
                Err(())
            }
        }
        struct Never;
        impl RiskPolicy<()> for Never {
            type Rejection = ();
            fn assess(&self, _: &()) -> Result<(), ()> {
                panic!("first denial short circuits")
            }
        }
        assert_eq!(
            AllOf(Deny, Never).assess(&()),
            Err(PolicyRejection::First(()))
        );
    }
}
