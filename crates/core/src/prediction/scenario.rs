//! Authored offline scenarios. Venue-specific execution consumes this validated plan.
use serde::{Deserialize, Serialize};

use super::{ATOMS_MAX, Outcome, text};
use crate::{Mandate, venue::VenueId};

/// Keep local protocol experiments short and their evidence inspectable.
pub const STEPS_MAX: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Schema {
    #[serde(rename = "mtx-prediction-scenario-1")]
    V1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Observe,
    BuyYes,
    SellYes,
    BuyNo,
    SellNo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub action: Action,
    pub yes_price_ppm: u32,
    pub amount_atoms: u64,
    pub minimum_output_atoms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub schema: Schema,
    pub venue: VenueId,
    pub name: String,
    pub description: String,
    pub resolution: Outcome,
    pub mandate: Mandate,
    pub steps: Vec<Step>,
}

impl Scenario {
    pub fn validate(&self) -> Result<(), String> {
        text(&self.venue.0)?;
        text(&self.name)?;
        self.mandate.validate()?;
        text(&self.description)?;
        if self.steps.is_empty() || self.steps.len() > STEPS_MAX {
            return Err("prediction scenarios need 1 to 24 quote or trade steps".into());
        }
        for step in &self.steps {
            if !(1..=999_999).contains(&step.yes_price_ppm) {
                return Err("prediction trade quotes must be strictly between 0% and 100%".into());
            }
            if step.action == Action::Observe {
                if step.amount_atoms != 0 || step.minimum_output_atoms != 0 {
                    return Err("observation steps cannot request a transfer".into());
                }
            } else if !(1..=ATOMS_MAX).contains(&step.amount_atoms)
                || !(1..=ATOMS_MAX).contains(&step.minimum_output_atoms)
            {
                return Err("transfer or minimum output is outside exact integer bounds".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Scenario {
        serde_json::from_str(include_str!("fixtures/scenario.json")).expect("public plan")
    }

    #[test]
    fn common_plan_is_not_tied_to_forecast() {
        let mut scenario = plan();
        scenario.venue = VenueId::new("synthetic-second-venue");
        assert!(scenario.validate().is_ok());
        scenario.steps[0].yes_price_ppm = 1;
        assert!(scenario.validate().is_ok());
    }

    #[test]
    fn rejects_unbounded_and_zero_transfers() {
        let mut scenario = plan();
        scenario.steps[0].amount_atoms = 0;
        assert!(scenario.validate().is_err());
        scenario.steps[0].amount_atoms = ATOMS_MAX + 1;
        assert!(scenario.validate().is_err());
        let mut scenario = plan();
        scenario
            .steps
            .resize(STEPS_MAX + 1, scenario.steps[0].clone());
        assert!(scenario.validate().is_err());
    }

    #[test]
    fn refuses_nonbinary_or_unknown_execution_actions() {
        let mut value = serde_json::to_value(plan()).expect("serialize");
        value["resolution"] = "void".into();
        assert!(serde_json::from_value::<Scenario>(value).is_err());
        let mut value = serde_json::to_value(plan()).expect("serialize");
        value["steps"][0]["action"] = "transfer".into();
        assert!(serde_json::from_value::<Scenario>(value).is_err());
    }
}

#[cfg(test)]
mod observation_tests {
    use super::*;
    #[test]
    fn quote_only_steps_cannot_smuggle_transfers() {
        let mut plan: Scenario =
            serde_json::from_str(include_str!("fixtures/scenario.json")).expect("fixture");
        plan.steps[0].action = Action::Observe;
        assert!(plan.validate().is_err());
        plan.steps[0].amount_atoms = 0;
        plan.steps[0].minimum_output_atoms = 0;
        assert!(plan.validate().is_ok());
    }
}
