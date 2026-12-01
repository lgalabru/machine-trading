//! Human interaction vocabulary. Responses record intent, never execution authority.
use serde::{Deserialize, Serialize};

/// Small enough for control-plane messages and a human-readable screen.
pub const TEXT_BYTES_MAX: usize = 4096;
/// A decision must fit on one screen without an unbounded form.
pub const CHOICES_MAX: usize = 8;
/// Last millisecond of year 9999, exactly representable in browser timestamps.
const EXPIRES_MS_MAX: u64 = 253_402_300_799_999;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub id: String,
    pub title: String,
    pub body: String,
    pub severity: Severity,
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Information,
    Warning,
    Critical,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Kind {
    Notification,
    Alert,
    Task,
    /// Resolved by verified system evidence, never by a human acknowledgement.
    Requirement,
    Decision {
        choices: Vec<String>,
        expires_ms: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "response", rename_all = "snake_case", deny_unknown_fields)]
pub enum Response {
    Acknowledge,
    Complete,
    Answer { choice: String },
    Decline,
    Cancel,
}

impl Message {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.id.is_empty() || self.id.len() > 96 {
            return Err("inbox id must contain 1..96 ASCII identifier bytes");
        }
        if !self
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        {
            return Err("inbox id contains invalid characters");
        }
        text(&self.title, 160)?;
        text(&self.body, TEXT_BYTES_MAX)?;
        if let Kind::Decision {
            choices,
            expires_ms,
        } = &self.kind
        {
            if choices.is_empty()
                || choices.len() > CHOICES_MAX
                || *expires_ms == 0
                || *expires_ms > EXPIRES_MS_MAX
            {
                return Err("decision requires 1..8 choices and an expiry");
            }
            for (index, choice) in choices.iter().enumerate() {
                text(choice, 160)?;
                if choices[..index].contains(choice) {
                    return Err("decision choices must be distinct");
                }
            }
        }
        Ok(())
    }

    pub fn expired(&self, now_ms: u64) -> bool {
        matches!(&self.kind, Kind::Decision { expires_ms, .. } if now_ms >= *expires_ms)
    }

    /// Validate again at the durable write boundary, using the host's clock.
    pub fn check_response(&self, response: &Response, now_ms: u64) -> Result<(), &'static str> {
        self.validate()?;
        if self.expired(now_ms) {
            return Err("decision expired; publish a new request");
        }
        let allowed = match (&self.kind, response) {
            (Kind::Requirement, _) => false,
            (_, Response::Cancel) => true,
            (Kind::Notification | Kind::Alert, Response::Acknowledge) => true,
            (Kind::Task, Response::Complete | Response::Decline) => true,
            (Kind::Decision { choices, .. }, Response::Answer { choice }) => {
                choices.contains(choice)
            }
            (Kind::Decision { .. }, Response::Decline) => true,
            _ => false,
        };
        if allowed {
            Ok(())
        } else {
            Err("response does not match this request")
        }
    }
}

fn text(value: &str, bytes_max: usize) -> Result<(), &'static str> {
    assert!(bytes_max > 0);
    if value.trim().is_empty()
        || value.len() > bytes_max
        || value
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err("inbox text is empty, oversized or contains NUL");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision() -> Message {
        Message {
            id: "test:1".into(),
            title: "Proceed?".into(),
            body: "Review the proposal.".into(),
            severity: Severity::Warning,
            kind: Kind::Decision {
                choices: vec!["Yes".into(), "No".into()],
                expires_ms: 100,
            },
        }
    }

    #[test]
    fn decisions_require_matching_choices_before_expiry() {
        let message = decision();
        let answer = Response::Answer {
            choice: "Yes".into(),
        };
        assert!(message.check_response(&answer, 99).is_ok());
        assert!(message.check_response(&answer, 100).is_err());
        assert!(message.check_response(&Response::Acknowledge, 99).is_err());
        assert!(
            message
                .check_response(
                    &Response::Answer {
                        choice: "Other".into()
                    },
                    99
                )
                .is_err()
        );
        assert!(message.check_response(&Response::Decline, 99).is_ok());
    }

    #[test]
    fn a_person_cannot_claim_a_system_requirement_is_satisfied() {
        let mut message = decision();
        message.kind = Kind::Requirement;
        for response in [
            Response::Complete,
            Response::Acknowledge,
            Response::Cancel,
            Response::Decline,
        ] {
            assert!(message.check_response(&response, 1).is_err());
        }
    }

    #[test]
    fn publication_bounds_and_duplicate_choices() {
        let mut message = decision();
        message.id = "../bad".into();
        assert!(message.validate().is_err());
        message.id = "a".repeat(96);
        assert!(message.validate().is_ok());
        message.body = "a".repeat(TEXT_BYTES_MAX + 1);
        assert!(message.validate().is_err());
        message.body = "context".into();
        message.kind = Kind::Decision {
            choices: vec!["Yes".into(); 2],
            expires_ms: 100,
        };
        assert!(message.validate().is_err());
    }
}
