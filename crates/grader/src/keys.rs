//! The keypairs a grade's sessions run with: the bot's own, and the grader's
//! takers and maker.
//!
//! Each is derived from a secret only the grader holds and the session's
//! name, so the same grade signs the same transactions every run: same
//! signatures, same accounts, same work for a bot that reads them (see
//! [`crate::replay`]). Nobody without the secret can derive them, so a bot,
//! which knows its own key and every public value, can't sign as the
//! grader's traders. The secret is never written anywhere: not to reports,
//! logs or files.
//!
//! A drawn hidden set derives the secret from the batch's eval seed, so
//! every grade of a batch, on any machine, uses the same keys. A grade of
//! scenario files has no seed: it draws a fresh secret, so its runs
//! (`mtx grade --replay`) agree with each other, not with another grade.

use sha2::{Digest, Sha256};
use solana_keypair::Keypair;

/// Domain separation: these hashes are keys, and nothing else derived from
/// the eval seed (the draw, the reported hash) can be one of them.
const SECRET_DOMAIN: &[u8] = b"mtx-grader/session-keys/v1/secret";
const KEY_DOMAIN: &[u8] = b"mtx-grader/session-keys/v1/key";
const SEED_DOMAIN: &[u8] = b"mtx-grader/session-keys/v1/seed";

/// The secret a grade's session keys come from.
#[derive(Clone)]
pub struct SessionKeys {
    secret: [u8; 32],
    /// The bot's strategy seeds come from the secret too (see
    /// [`SessionKeys::salt_strategy_seeds`]).
    salted: bool,
}

impl std::fmt::Debug for SessionKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionKeys(..)")
    }
}

impl SessionKeys {
    /// Keys for a drawn hidden set, from the batch's secret (`MTX_EVAL_SEED`).
    pub fn from_eval_seed(seed: &[u8]) -> Self {
        Self {
            secret: digest(&[SECRET_DOMAIN, seed]),
            salted: false,
        }
    }

    /// Keys from a fresh secret: for a grade with no eval seed.
    pub fn random() -> Self {
        // Two v4 UUIDs: 244 bits from the OS's randomness.
        let (a, b) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        Self {
            secret: digest(&[SECRET_DOMAIN, a.as_bytes(), b.as_bytes()]),
            salted: false,
        }
    }

    /// Salt the seed each of the bot's sessions hands its strategy with
    /// the grade's secret (every drawn grade, and scoring's session
    /// rules). Unsalted, a session's
    /// seed is a hash of its scenario's name, the same in every grade, so a
    /// bot could tell which session it is in; salted, nothing without the
    /// secret maps one to the other. The reference's seeds stay as they are,
    /// as calibrated.
    pub fn salt_strategy_seeds(mut self) -> Self {
        self.salted = true;
        self
    }

    /// One session's keys. `session` names it among the grade's sessions
    /// (its role and scenario), so no two share a key.
    pub fn session(&self, session: &str) -> SessionKeyring<'_> {
        SessionKeyring {
            keys: self,
            session: session.to_string(),
            world: session.to_string(),
            salted: false,
        }
    }

    /// The keys of one side of the grade: `bot` or `reference`.
    pub fn role(&self, role: &'static str) -> RoleKeys<'_> {
        RoleKeys { keys: self, role }
    }
}

/// One side of a grade's sessions: see [`SessionKeys::role`].
#[derive(Clone, Copy)]
pub struct RoleKeys<'a> {
    keys: &'a SessionKeys,
    role: &'static str,
}

impl<'a> RoleKeys<'a> {
    /// Domain-separated identity only; never persist the private session keys.
    pub(crate) fn checkpoint_identity(self) -> String {
        let salted = [u8::from(self.keys.salted)];
        let hash = digest(&[
            b"mtx-grader/checkpoint/v1",
            &self.keys.secret,
            self.role.as_bytes(),
            &salted,
        ]);
        hash.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// Own the same key derivation inputs while a worker outlives this borrow.
    pub(crate) fn owned(self) -> OwnedRoleKeys {
        OwnedRoleKeys {
            keys: self.keys.clone(),
            role: self.role,
        }
    }

    /// The keys of the `index`th session, on `scenario`. Its keypairs are
    /// the role's own, but the world's randomness (see
    /// [`SessionKeyring::seed`]) is the scenario's, whichever role plays it:
    /// the reference, the informed bot, the bot that does nothing and the
    /// bot meet the same actors drawing the same flow, so a strategy makes
    /// the same as any of them as it does as the bot.
    pub fn session(&self, index: usize, scenario: &str) -> SessionKeyring<'a> {
        SessionKeyring {
            salted: self.keys.salted && self.role == "bot",
            world: format!("world/{scenario}"),
            ..self
                .keys
                .session(&format!("{}/{index}/{scenario}", self.role))
        }
    }
}

pub(crate) struct OwnedRoleKeys {
    keys: SessionKeys,
    role: &'static str,
}

impl OwnedRoleKeys {
    pub(crate) fn session(&self, index: usize, scenario: &str) -> SessionKeyring<'_> {
        self.keys.role(self.role).session(index, scenario)
    }
}

/// One session's keys: see [`SessionKeys::session`].
pub struct SessionKeyring<'a> {
    keys: &'a SessionKeys,
    session: String,
    /// What the session's randomness is derived from: the scenario's name
    /// for a grade's sessions, the same for every role that plays it.
    world: String,
    salted: bool,
}

impl SessionKeyring<'_> {
    /// The keypair for `role` (`bot`, `taker`, `competitor`), the `index`th
    /// of its kind.
    pub fn keypair(&self, role: &str, index: u32) -> Keypair {
        keypair(self.keys, &self.session, role, index)
    }

    /// The seed of `role`'s randomness, the `index`th of its kind: the
    /// grader's actors draw from it, so a session replays the same draws,
    /// and every role's session of a scenario draws the same (see
    /// [`RoleKeys::session`]). No key derives from it, and it is never
    /// written anywhere.
    pub fn seed(&self, role: &str, index: u32) -> [u8; 32] {
        derive(SEED_DOMAIN, self.keys, &self.world, role, index)
    }

    /// The seed the strategy gets for its randomness, in `scenario`: the
    /// scenario's [`mtx_core::turns::scenario_seed`], or salted with the
    /// grade's secret (see [`SessionKeys::salt_strategy_seeds`]).
    pub fn strategy_seed(&self, scenario: &str) -> u64 {
        if !self.salted {
            return mtx_core::turns::scenario_seed(scenario);
        }
        let seed = self.seed("strategy", 0);
        u64::from_le_bytes(seed[..8].try_into().expect("8 of 32 bytes"))
    }

    /// The session's fresh signers for raw sends, which outlive this
    /// borrow: see [`FreshKeys`].
    pub fn fresh(&self) -> FreshKeys {
        FreshKeys {
            keys: self.keys.clone(),
            session: self.session.clone(),
        }
    }
}

/// The keypairs a session's raw sends are signed with besides the bot's
/// (`crate::raw`): the `n`th fresh signer of the `id`th raw send of step
/// `step` is the session's keypair for role `fresh/{step}/{id}`, index `n`.
/// They come from the grader's secret, never from anything a strategy
/// sees, so no strategy can know one before the grader hands out its
/// address, or ever sign as one.
#[derive(Clone)]
pub struct FreshKeys {
    keys: SessionKeys,
    session: String,
}

impl std::fmt::Debug for FreshKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FreshKeys(..)")
    }
}

impl FreshKeys {
    pub fn keypair(&self, step: u64, id: u32, n: u8) -> Keypair {
        keypair(
            &self.keys,
            &self.session,
            &format!("fresh/{step}/{id}"),
            u32::from(n),
        )
    }
}

fn keypair(keys: &SessionKeys, session: &str, role: &str, index: u32) -> Keypair {
    Keypair::new_from_array(derive(KEY_DOMAIN, keys, session, role, index))
}

fn derive(domain: &[u8], keys: &SessionKeys, session: &str, role: &str, index: u32) -> [u8; 32] {
    let field = |bytes: &[u8]| {
        let mut framed = (bytes.len() as u64).to_le_bytes().to_vec();
        framed.extend_from_slice(bytes);
        framed
    };
    digest(&[
        domain,
        &keys.secret,
        &field(session.as_bytes()),
        &field(role.as_bytes()),
        &index.to_le_bytes(),
    ])
}

fn digest(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part);
    }
    hash.finalize().into()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    #[test]
    fn owned_roles_preserve_every_key_and_strategy_seed() {
        let keys = super::SessionKeys::from_eval_seed(b"synthetic-worker-parity-seed")
            .salt_strategy_seeds();
        for role in ["bot", "reference", "informed", "nop"] {
            let borrowed = keys.role(role);
            let owned = borrowed.owned();
            for index in 0..3 {
                let a = borrowed.session(index, "scenario");
                let b = owned.session(index, "scenario");
                assert_eq!(
                    a.keypair("taker", 1).to_bytes(),
                    b.keypair("taker", 1).to_bytes()
                );
                assert_eq!(a.seed("flow", 2), b.seed("flow", 2));
                assert_eq!(a.strategy_seed("scenario"), b.strategy_seed("scenario"));
            }
        }
    }

    use solana_signer::Signer;

    use super::*;

    #[test]
    fn a_salted_strategy_seed_hides_the_session_and_replays() {
        let secret = b"a batch secret of at least 32 chars";
        let plain = SessionKeys::from_eval_seed(secret);
        // Legacy unsalted identity: the scenario hash.
        assert_eq!(
            plain
                .role("bot")
                .session(3, "hidden-3")
                .strategy_seed("hidden-3"),
            mtx_core::turns::scenario_seed("hidden-3")
        );
        let salted = SessionKeys::from_eval_seed(secret).salt_strategy_seeds();
        let bot = |keys: &SessionKeys, i: usize| {
            let name = format!("hidden-{i}");
            keys.role("bot").session(i, &name).strategy_seed(&name)
        };
        assert_ne!(bot(&salted, 3), mtx_core::turns::scenario_seed("hidden-3"));
        // The same grade replays the same seeds; another secret doesn't.
        let again = SessionKeys::from_eval_seed(secret).salt_strategy_seeds();
        assert_eq!(bot(&salted, 3), bot(&again, 3));
        let other = SessionKeys::from_eval_seed(b"another batch secret, 32 chars long")
            .salt_strategy_seeds();
        assert_ne!(bot(&salted, 3), bot(&other, 3));
        let seeds: HashSet<u64> = (0..72).map(|i| bot(&salted, i)).collect();
        assert_eq!(seeds.len(), 72);
        // The reference keeps its calibrated seeds.
        assert_eq!(
            salted
                .role("reference")
                .session(3, "hidden-3")
                .strategy_seed("hidden-3"),
            mtx_core::turns::scenario_seed("hidden-3")
        );
    }

    /// The reference, the informed bot, the do-nothing bot and the bot
    /// play one scenario against the same actors: their sessions' seeds
    /// agree, wherever the scenario sits in each role's list, while their
    /// keypairs stay their own.
    #[test]
    fn every_role_draws_the_same_world() {
        let keys = SessionKeys::from_eval_seed(b"a batch secret of at least 32 chars")
            .salt_strategy_seeds();
        let bot = keys.role("bot").session(3, "hidden-4");
        for other in [
            keys.role("reference").session(3, "hidden-4"),
            keys.role("informed").session(3, "hidden-4"),
            keys.role("nop").session(0, "hidden-4"),
        ] {
            for (role, n) in [
                ("noise", 0),
                ("informed", 2),
                ("decoy", 1),
                ("competitor", 0),
            ] {
                assert_eq!(bot.seed(role, n), other.seed(role, n), "{role} {n}");
            }
            assert_eq!(bot.seed("onboarding", 0), other.seed("onboarding", 0));
            assert_ne!(
                bot.keypair("bot", 0).pubkey(),
                other.keypair("bot", 0).pubkey()
            );
        }
        // Another scenario, or another batch, draws another world.
        assert_ne!(
            bot.seed("noise", 0),
            keys.role("bot").session(3, "hidden-5").seed("noise", 0)
        );
        assert_ne!(
            bot.seed("noise", 0),
            SessionKeys::from_eval_seed(b"another batch secret, 32 chars long")
                .role("bot")
                .session(3, "hidden-4")
                .seed("noise", 0)
        );
    }

    #[test]
    fn keys_replay_and_never_repeat() {
        let keys = SessionKeys::from_eval_seed(b"a batch secret of at least 32 chars");
        let again = SessionKeys::from_eval_seed(b"a batch secret of at least 32 chars");
        let bot = keys.session("bot/0/crash-1").keypair("bot", 0);
        assert_eq!(
            bot.pubkey(),
            again.session("bot/0/crash-1").keypair("bot", 0).pubkey()
        );
        let others = [
            keys.session("bot/0/crash-1").keypair("taker", 0),
            keys.session("bot/0/crash-1").keypair("bot", 1),
            keys.session("bot/1/crash-1").keypair("bot", 0),
            keys.session("reference/0/crash-1").keypair("bot", 0),
            SessionKeys::from_eval_seed(b"another batch secret, 32 chars long")
                .session("bot/0/crash-1")
                .keypair("bot", 0),
        ];
        for other in &others {
            assert_ne!(bot.pubkey(), other.pubkey());
        }
        // A seed is no key, and replays like one.
        let ring = keys.session("bot/0/crash-1");
        assert_eq!(
            ring.seed("noise", 0),
            again.session("bot/0/crash-1").seed("noise", 0)
        );
        assert_ne!(ring.seed("noise", 0), ring.seed("noise", 1));
        assert_ne!(&ring.seed("bot", 0), bot.secret_bytes());
        // Fields are framed: moving a byte between them changes the key.
        assert_ne!(
            keys.session("ab").keypair("c", 0).pubkey(),
            keys.session("a").keypair("bc", 0).pubkey()
        );
    }

    #[test]
    fn fresh_signers_are_the_sessions_and_never_another_key() {
        let keys = SessionKeys::from_eval_seed(b"a batch secret of at least 32 chars");
        let keyring = keys.session("bot/0/crash-1");
        let fresh = keyring.fresh();
        assert_eq!(format!("{fresh:?}"), "FreshKeys(..)");
        assert_eq!(
            fresh.keypair(3, 1, 2).pubkey(),
            keyring.keypair("fresh/3/1", 2).pubkey()
        );
        let mut seen = vec![keyring.keypair("bot", 0).pubkey()];
        for (step, id, n) in [(3, 1, 2), (3, 1, 0), (3, 0, 2), (4, 1, 2), (31, 1, 2)] {
            let key = fresh.keypair(step, id, n).pubkey();
            assert!(!seen.contains(&key));
            seen.push(key);
        }
        // Not another session's, and nothing the scenario's name gives away.
        assert_ne!(
            fresh.keypair(3, 1, 2).pubkey(),
            keys.session("bot/1/crash-1")
                .fresh()
                .keypair(3, 1, 2)
                .pubkey()
        );
    }

    #[test]
    fn the_secret_never_prints() {
        let keys = SessionKeys::from_eval_seed(b"a batch secret of at least 32 chars");
        assert_eq!(format!("{keys:?}"), "SessionKeys(..)");
        assert_ne!(
            SessionKeys::random()
                .session("s")
                .keypair("bot", 0)
                .pubkey(),
            SessionKeys::random()
                .session("s")
                .keypair("bot", 0)
                .pubkey()
        );
    }

    /// After a grade of a drawn set, none of its session keys' secrets is
    /// anywhere in what the grade wrote: its report, details or logs, nor
    /// any of the fresh signers its raw sends could have had (the first
    /// [`RAW_IDS`] sends of every step). Run with the grade's
    /// `MTX_EVAL_SEED` and `MTX_TEST_GRADE_DIR` (searched recursively, `.gz`
    /// files unpacked); `report.json` there names the sessions.
    #[test]
    #[ignore = "needs a finished grade: MTX_TEST_GRADE_DIR and its MTX_EVAL_SEED"]
    fn no_session_key_appears_in_a_grades_output() {
        use std::io::Read;
        let dir = std::path::PathBuf::from(std::env::var("MTX_TEST_GRADE_DIR").unwrap());
        let seed = std::env::var("MTX_EVAL_SEED").unwrap();
        let keys = SessionKeys::from_eval_seed(seed.as_bytes());
        let report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("report.json")).unwrap()).unwrap();
        let scenarios: Vec<(String, u64)> = report["scenarios"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["scenario"].as_str().unwrap().to_string(),
                    s["turns"]["steps"].as_u64().unwrap_or(0),
                )
            })
            .collect();
        assert!(!scenarios.is_empty());
        let mut secrets = vec![seed.clone(), hex(&keys.secret)];
        // Fresh signers are too many to search for one by one: every
        // word of the output is looked up among them instead.
        let mut fresh = std::collections::HashSet::new();
        for (index, (scenario, steps)) in scenarios.iter().enumerate() {
            for role in ["bot", "reference"] {
                let keyring = keys.role(role).session(index, scenario);
                let raw = keyring.fresh();
                for step in 0..*steps {
                    for id in 0..RAW_IDS {
                        for n in 0..mtx_kit::raw::MAX_FRESH_SIGNERS {
                            let pair = raw.keypair(step, id, n);
                            fresh.insert(pair.to_base58_string());
                            fresh.insert(hex(pair.secret_bytes()));
                            fresh.insert(hex(&pair.to_bytes()));
                            fresh.insert(format!("{:?}", &pair.to_bytes()[..]).replace(' ', ""));
                            fresh.insert(format!("{:?}", pair.secret_bytes()).replace(' ', ""));
                        }
                    }
                }
                let mut pairs = vec![keyring.keypair("bot", 0), keyring.keypair("competitor", 0)];
                pairs.extend(
                    (0..crate::making::TAKER_ACCOUNTS as u32).map(|i| keyring.keypair("taker", i)),
                );
                for pair in pairs {
                    secrets.push(pair.to_base58_string());
                    secrets.push(hex(pair.secret_bytes()));
                    secrets.push(format!("{:?}", &pair.to_bytes()[..]).replace(' ', ""));
                }
            }
        }
        let mut files = 0;
        let mut stack = vec![dir];
        while let Some(path) = stack.pop() {
            if path.is_dir() {
                stack.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            let mut bytes = std::fs::read(&path).unwrap();
            if path.extension().is_some_and(|e| e == "gz") {
                let mut out = Vec::new();
                flate2::read::GzDecoder::new(&bytes[..])
                    .read_to_end(&mut out)
                    .unwrap();
                bytes = out;
            }
            let text = String::from_utf8_lossy(&bytes).replace([' ', '\n'], "");
            for secret in &secrets {
                assert!(
                    !text.contains(secret.as_str()),
                    "a session key in {}",
                    path.display()
                );
            }
            let words = text
                .split(|c: char| !c.is_ascii_alphanumeric())
                .chain(text.split(|c: char| !(c.is_ascii_digit() || "[],".contains(c))));
            for word in words {
                assert!(
                    !fresh.contains(word),
                    "a fresh signer's key in {}",
                    path.display()
                );
            }
            files += 1;
        }
        assert!(files > 1, "nothing to search");
    }

    /// Raw sends per step the leak check covers.
    const RAW_IDS: u32 = 16;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}
