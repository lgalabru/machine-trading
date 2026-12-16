//! Tipped, revert-protected bundles for round trips.
//!
//! A round trip that races other searchers lands and fails for its fee when
//! it loses. Sent as a one-transaction bundle to a block engine, it lands
//! whole or not at all, and only a bundle that lands pays its tip. Two
//! engines, built differently:
//!
//! - **Jito's**, for a Jito leader, and a BAM leader when the runtime holds
//!   a whitelisted block-engine key ([`Ingress::takes_jito_bundles`]): the
//!   tip is a transfer to a Jito tip account, the transaction's last
//!   instruction.
//! - **Harmonic's**, for a Harmonic leader when the delivery opts in
//!   ([`BundleDelivery::harmonic`], [`Ingress::takes_harmonic_bundles`]):
//!   Harmonic's auction values what goes to the validator, so the tip is
//!   the priority fee (`SubmissionContext::priority_tip_lamports`), with no
//!   transfer.
//!
//! Which auction a candidate enters, and what it offers there, is planned
//! by the strategy's inclusion policy ([`super::inclusion`]) and admitted
//! against its delivery's bounds ([`mtx_core::inclusion::admit`]); mtx's
//! own prefers the leader producing the newest slot over the next, and
//! skips or sends untipped where neither takes bundles, as
//! [`BundleDelivery::otherwise`] says. A tipped transaction goes over its
//! engine's route alone, every attempt: a plain copy would land and fail,
//! or pay the tip outside the auction.

use mtx_core::{
    delivery::Transport,
    inclusion::{Admitted, Candidate, Market, Sent},
    leader::{Ingress, LeaderContext},
    roundtrip::{BundleDelivery, Tip},
    tip::{Auction, TipMarket},
};
use solana_pubkey::{Pubkey, pubkey};
use solana_transaction::{AccountMeta, Instruction, versioned::VersionedTransaction};

/// Jito's eight tip accounts on mainnet: the tip-payment program's PDAs
/// (`T1pyyaTNZsKv2WcRAB8oVnk93mLJw2XzjtVYqCsaHqt`, seeds `TIP_ACCOUNT_0` to
/// `TIP_ACCOUNT_7`), as `getTipAccounts` lists them
/// (`docs.jito.wtf/lowlatencytxnsend/#gettipaccounts`). A test derives them.
pub const TIP_ACCOUNTS: [Pubkey; 8] = [
    pubkey!("96gYZGLnJYVFmbjzopPSU6QiEV5fGqZNyN9nmNhvrZU5"),
    pubkey!("HFqU5x63VTqvQss8hp11i4wVV8bD44PvwucfZ2bU7gRe"),
    pubkey!("Cw8CFyM9FkoMi7K7Crf6HNQqf4uEMzpKw6QNghXLvLkY"),
    pubkey!("ADaUMid9yfUytqMBgopwjb2DTLSokTSzL1zt6iGPaS49"),
    pubkey!("DfXygSm4jCyNCybVYYK6DwvWqjKee8pbDmJGcLWNDXjh"),
    pubkey!("ADuUkR4vqLUMWXxW9gh6D6L8pMSawimctcNZ5pGwDcEt"),
    pubkey!("DttWaMuVvTiduZRnguLF7jNxTgiMBZ1hyAumKUiL2KRL"),
    pubkey!("3AVi9Tg9Uo68tJfuvoKvqKNWKkC5wPdSSdeBnizKZ6jT"),
];

/// The system program, which owns plain lamport transfers.
const SYSTEM_PROGRAM: Pubkey = pubkey!("11111111111111111111111111111111");
/// The system program's `Transfer`: tag 2, then the lamports.
const TRANSFER_TAG: [u8; 4] = 2_u32.to_le_bytes();
const TRANSFER_DATA_BYTES: usize = 12;

/// How a candidate round trip travels, decided before it is signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Tip `tip` to `account`, and send over [`Transport::JitoBundle`] only.
    Bundle { tip: Tip, account: Pubkey },
    /// Pay `tip` as priority fee, and send over
    /// [`Transport::HarmonicBundle`] only.
    HarmonicBundle { tip: Tip },
    /// No tip; the strategy's usual routes.
    Plain,
    /// Pay `tip` as priority fee over the strategy's usual routes, with the
    /// exit's minimum return raised by it.
    Priority { tip: Tip },
}

impl Decision {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Bundle { .. } => "bundle",
            Self::HarmonicBundle { .. } => "harmonic_bundle",
            Self::Plain => "plain",
            Self::Priority { .. } => "priority",
        }
    }

    /// The tip it pays, if it tips.
    pub fn tip(&self) -> Option<Tip> {
        match self {
            Self::Bundle { tip, .. } | Self::HarmonicBundle { tip } | Self::Priority { tip } => {
                Some(*tip)
            }
            Self::Plain => None,
        }
    }

    /// The only route this transaction may take, if one is forced.
    pub fn only_route(&self) -> Option<Transport> {
        match self {
            Self::Bundle { .. } => Some(Transport::JitoBundle),
            Self::HarmonicBundle { .. } => Some(Transport::HarmonicBundle),
            Self::Plain | Self::Priority { .. } => None,
        }
    }
}

/// The blockhash `decision`'s transaction is signed on: `delivery`'s own
/// for a bundle when it names one, else `plain`, the strategy's.
pub fn blockhash(
    decision: &Decision,
    delivery: &BundleDelivery,
    plain: mtx_core::blockhash::BlockhashLifetime,
) -> mtx_core::blockhash::BlockhashLifetime {
    match decision {
        Decision::Bundle { .. } | Decision::HarmonicBundle { .. } => {
            delivery.blockhash.unwrap_or(plain)
        }
        Decision::Plain | Decision::Priority { .. } => plain,
    }
}

/// The leaders a bundle could land with: the one producing the newest slot
/// the feed saw, and the next slot's. A bundle that misses the first may
/// still land in the second; past that the quote is stale and the bundle
/// reverts, which costs nothing.
pub fn reachable(context: Option<&LeaderContext>) -> [Option<Ingress>; 2] {
    let Some(context) = context else {
        return [None, None];
    };
    let slot = context.feed_slot;
    [
        context.ingress_at(slot),
        slot.checked_add(1)
            .and_then(|next| context.ingress_at(next)),
    ]
}

/// What the market shows a candidate now: the leaders in reach, whether
/// our Jito bundles reach BAM leaders, Jito's tip floor, and `tip`'s rival
/// bid and compute limit.
pub fn market(bundles: &super::roundtrip::Bundles, tip: TipMarket) -> Market {
    let context = (bundles.leaders)();
    Market {
        slot: context.as_ref().map_or(0, |context| context.feed_slot),
        leaders: reachable(context.as_ref()),
        jito_authenticated: bundles.jito_authenticated,
        tip: TipMarket {
            floor: (bundles.tip_floor)(),
            ..tip
        },
    }
}

/// Plan `candidate`'s delivery, and admit the plan against its delivery:
/// how it travels, and what its send carries so its fate reaches the
/// policy. The plan is `requested`, the strategy's own when its sheet asked
/// for one ([`mtx_core::inclusion::requested`]), else the delivery's
/// inclusion policy's. A Jito tip goes to the tip account the slot picks.
/// Refused, with the reason, when the plan skips or the delivery refuses it.
pub fn plan(
    bundles: &super::roundtrip::Bundles,
    candidate: &Candidate,
    market: &Market,
    requested: Option<mtx_core::inclusion::Plan>,
) -> Result<(Decision, Sent), &'static str> {
    let proposed = match requested {
        Some(plan) => plan,
        None => bundles
            .inclusion
            .policy
            .plan(&bundles.delivery, candidate, market),
    };
    let admitted = mtx_core::inclusion::admit(&bundles.delivery, candidate, market, proposed)?;
    let decision = match admitted {
        Admitted::Plain => Decision::Plain,
        Admitted::Tipped {
            auction: Auction::Jito,
            tip,
        } => Decision::Bundle {
            tip,
            account: TIP_ACCOUNTS[usize::try_from(market.slot % 8).expect("below eight")],
        },
        Admitted::Tipped {
            auction: Auction::Harmonic,
            tip,
        } => Decision::HarmonicBundle { tip },
        Admitted::Tipped {
            auction: Auction::Priority,
            tip,
        } => Decision::Priority { tip },
    };
    let sent = Sent {
        policy: requested.is_none().then_some(bundles.inclusion.index),
        origin: candidate.origin,
        admitted,
        slot: market.slot,
    };
    Ok((decision, sent))
}

/// The tip's instruction: a transfer from `payer` to a tip account.
pub fn tip_instruction(payer: Pubkey, account: Pubkey, lamports: u64) -> Instruction {
    assert!(
        TIP_ACCOUNTS.contains(&account),
        "a tip goes to a Jito tip account"
    );
    assert!(lamports > 0, "a tip pays something");
    let mut data = Vec::with_capacity(TRANSFER_DATA_BYTES);
    data.extend_from_slice(&TRANSFER_TAG);
    data.extend_from_slice(&lamports.to_le_bytes());
    assert_eq!(data.len(), TRANSFER_DATA_BYTES);
    Instruction {
        program_id: SYSTEM_PROGRAM,
        accounts: vec![
            AccountMeta::new(payer, true),
            AccountMeta::new(account, false),
        ],
        data,
    }
}

/// The tip `transaction` declares: the lamports of its one transfer from the
/// fee payer to a Jito tip account, 0 without one. Refused: two tips, a tip
/// not from the payer, or a system transfer to an account named only
/// through a lookup table, which this reader can't tell from a tip.
pub fn declared_tip(transaction: &VersionedTransaction) -> Result<u64, &'static str> {
    let message = &transaction.message;
    let keys = message.static_account_keys();
    let mut tip = None;
    for instruction in message.instructions() {
        let Some(program) = keys.get(usize::from(instruction.program_id_index)) else {
            return Err("unresolved instruction program");
        };
        let is_transfer = *program == SYSTEM_PROGRAM
            && instruction.data.len() == TRANSFER_DATA_BYTES
            && instruction.data[..4] == TRANSFER_TAG;
        if !is_transfer {
            continue;
        }
        let [from, to] = instruction.accounts[..] else {
            return Err("malformed system transfer");
        };
        let Some(destination) = keys.get(usize::from(to)) else {
            return Err("a system transfer through a lookup table");
        };
        if !TIP_ACCOUNTS.contains(destination) {
            continue;
        }
        if from != 0 {
            return Err("a tip not paid by the fee payer");
        }
        if tip.is_some() {
            return Err("two tips in one transaction");
        }
        let lamports = u64::from_le_bytes(instruction.data[4..].try_into().expect("12 bytes"));
        if lamports > mtx_core::tip::TIP_LAMPORTS_MAX {
            return Err("tip above its ceiling");
        }
        tip = Some(lamports);
    }
    Ok(tip.unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use mtx_core::{
        leader::{Client, ClientObservation, LeaderWindow},
        roundtrip::NonBundleLeader,
    };
    use solana_transaction::{Message, Transaction};

    use super::*;

    fn context(feed_slot: u64, clients: [(u64, u64, Client); 2]) -> LeaderContext {
        LeaderContext {
            schedule_observed_ms: 1,
            feed_slot,
            leaders: clients
                .iter()
                .map(|(first_slot, last_slot, client)| LeaderWindow {
                    first_slot: *first_slot,
                    last_slot: *last_slot,
                    identity: "synthetic".into(),
                    client: Some(ClientObservation {
                        client: *client,
                        reported_client: None,
                        version: None,
                        feature_set: None,
                        observed_ms: 1,
                    }),
                })
                .collect(),
        }
    }

    fn policy() -> mtx_core::tip::TipPolicy {
        mtx_core::tip::TipPolicy {
            strategy: mtx_core::tip::TipStrategy::ShareOfProfit { bps: 5_000 },
            lamports_min: 1_000,
            lamports_max: 100_000,
            profit_bps_max: 10_000,
            past_cap: mtx_core::tip::PastCap::Cap,
        }
    }

    const PRIORITY: fn() -> NonBundleLeader = || NonBundleLeader::Priority(policy());

    fn bundle(otherwise: NonBundleLeader) -> BundleDelivery {
        BundleDelivery {
            jito: Some(policy()),
            harmonic: None,
            otherwise,
            blockhash: None,
            inclusion: None,
        }
    }

    fn bundles(
        delivery: BundleDelivery,
        context: Option<LeaderContext>,
        jito_authenticated: bool,
    ) -> super::super::roundtrip::Bundles {
        let inclusion = super::super::inclusion::Policies::default()
            .choose(delivery.inclusion.as_deref())
            .expect("mtx's policy");
        super::super::roundtrip::Bundles {
            delivery,
            leaders: std::sync::Arc::new(move || context.clone()),
            jito_authenticated,
            tip_floor: std::sync::Arc::new(|| None),
            inclusion,
        }
    }

    /// A WSOL round trip clearing its 10,000 floor by 100,000 lamports:
    /// half of it is the tip.
    fn candidate(surplus_units: u64) -> Candidate {
        Candidate {
            origin: mtx_core::inclusion::Origin::RoundTrip,
            surplus_units,
            profit_units_min: 10_000,
            native_price_units_max: 1_000_000_000,
        }
    }

    fn decide(
        delivery: BundleDelivery,
        context: Option<LeaderContext>,
        jito_authenticated: bool,
    ) -> Result<Decision, &'static str> {
        decide_on(delivery, context, jito_authenticated, 110_000)
    }

    fn decide_on(
        delivery: BundleDelivery,
        context: Option<LeaderContext>,
        jito_authenticated: bool,
        surplus_units: u64,
    ) -> Result<Decision, &'static str> {
        let bundles = bundles(delivery, context, jito_authenticated);
        let market = market(&bundles, TipMarket::default());
        let (decision, sent) = plan(&bundles, &candidate(surplus_units), &market, None)?;
        assert_eq!(sent.policy, Some(0), "mtx's policy");
        assert_eq!(
            sent.admitted.tip_lamports(),
            decision.tip().map_or(0, |tip| tip.lamports)
        );
        Ok(decision)
    }

    fn with_harmonic(otherwise: NonBundleLeader) -> BundleDelivery {
        BundleDelivery {
            harmonic: Some(policy()),
            ..bundle(otherwise)
        }
    }

    #[test]
    fn a_bundle_signs_on_its_own_blockhash_and_a_plain_send_on_the_strategy_s() {
        use mtx_core::blockhash::BlockhashLifetime;
        let plain = BlockhashLifetime::ExpiresWithin { blocks: 2 };
        let long = BlockhashLifetime::ExpiresWithin { blocks: 20 };
        let delivery = BundleDelivery {
            blockhash: Some(long),
            ..bundle(NonBundleLeader::Plain)
        };
        let bundled = Decision::Bundle {
            tip: TIP,
            account: TIP_ACCOUNTS[0],
        };
        assert_eq!(blockhash(&bundled, &delivery, plain), long);
        assert_eq!(
            blockhash(&Decision::HarmonicBundle { tip: TIP }, &delivery, plain),
            long
        );
        for unbundled in [Decision::Plain, Decision::Priority { tip: TIP }] {
            assert_eq!(
                blockhash(&unbundled, &delivery, plain),
                plain,
                "{unbundled:?}"
            );
        }
        // Unset, a bundle keeps the strategy's.
        assert_eq!(
            blockhash(&bundled, &bundle(NonBundleLeader::Plain), plain),
            plain
        );
        // Validated like the strategy's own.
        let short = BundleDelivery {
            blockhash: Some(BlockhashLifetime::ExpiresWithin { blocks: 1 }),
            ..bundle(NonBundleLeader::Plain)
        };
        assert!(short.validate().is_err());
        assert!(delivery.validate().is_ok());
    }

    /// Half of the 100,000 lamports above the floor.
    const TIP: Tip = Tip {
        lamports: 50_000,
        settlement_units: 50_000,
    };

    const SKIPPED: Result<Decision, &str> = Err("no leader in reach takes bundles");

    #[test]
    fn tip_accounts_are_the_tip_payment_program_s_pdas() {
        let program = pubkey!("T1pyyaTNZsKv2WcRAB8oVnk93mLJw2XzjtVYqCsaHqt");
        for (index, account) in TIP_ACCOUNTS.iter().enumerate() {
            let seed = format!("TIP_ACCOUNT_{index}");
            let (derived, _) = Pubkey::find_program_address(&[seed.as_bytes()], &program);
            assert_eq!(derived, *account, "{seed}");
        }
    }

    #[test]
    fn a_jito_leader_gets_a_tipped_bundle_only() {
        let now = context(10, [(8, 11, Client::JitoLabs), (12, 15, Client::Agave)]);
        let decision = decide(bundle(NonBundleLeader::Plain), Some(now), false).unwrap();
        assert_eq!(
            decision,
            Decision::Bundle {
                tip: TIP,
                account: TIP_ACCOUNTS[2]
            }
        );
        assert_eq!(decision.only_route(), Some(Transport::JitoBundle));
        // The next slot's leader is enough: the bundle may land with it.
        let next = context(
            11,
            [(8, 11, Client::HarmonicAgave), (12, 15, Client::JitoLabs)],
        );
        assert!(matches!(
            decide(bundle(NonBundleLeader::Skip), Some(next), false),
            Ok(Decision::Bundle { .. })
        ));
    }

    #[test]
    fn other_leaders_get_no_tip_skip_or_plain_as_configured() {
        for client in [
            Client::AgaveBam,
            Client::HarmonicAgave,
            Client::Agave,
            Client::Unknown,
        ] {
            let leaders = context(10, [(8, 11, client), (12, 15, client)]);
            assert_eq!(
                decide(bundle(NonBundleLeader::Skip), Some(leaders.clone()), false),
                SKIPPED
            );
            let plain = decide(bundle(NonBundleLeader::Plain), Some(leaders), false).unwrap();
            assert_eq!(plain, Decision::Plain);
            assert_eq!(plain.only_route(), None);
        }
    }

    #[test]
    fn a_bam_leader_takes_a_jito_bundle_only_with_a_block_engine_key() {
        let leaders = context(10, [(8, 11, Client::AgaveBam), (12, 15, Client::Agave)]);
        let skip = bundle(NonBundleLeader::Skip);
        assert_eq!(decide(skip.clone(), Some(leaders.clone()), false), SKIPPED);
        assert!(matches!(
            decide(skip, Some(leaders), true),
            Ok(Decision::Bundle { .. })
        ));
    }

    #[test]
    fn a_harmonic_leader_gets_a_harmonic_bundle_only_when_opted_in() {
        let leaders = context(
            10,
            [(8, 11, Client::HarmonicAgave), (12, 15, Client::Agave)],
        );
        let decision = decide(
            with_harmonic(NonBundleLeader::Plain),
            Some(leaders.clone()),
            false,
        )
        .unwrap();
        assert_eq!(decision, Decision::HarmonicBundle { tip: TIP });
        assert_eq!(decision.only_route(), Some(Transport::HarmonicBundle));
        assert_eq!(decision.tip(), Some(TIP));
        // Not opted in: Harmonic is a leader that takes no bundle.
        assert_eq!(
            decide(bundle(NonBundleLeader::Skip), Some(leaders), false),
            SKIPPED
        );
    }

    #[test]
    fn the_newest_slot_s_leader_decides_before_the_next() {
        let delivery = with_harmonic(NonBundleLeader::Skip);
        let harmonic_then_jito = context(
            11,
            [(8, 11, Client::HarmonicAgave), (12, 15, Client::JitoLabs)],
        );
        assert_eq!(
            decide(delivery.clone(), Some(harmonic_then_jito), false),
            Ok(Decision::HarmonicBundle { tip: TIP })
        );
        let jito_then_harmonic = context(
            11,
            [(8, 11, Client::JitoLabs), (12, 15, Client::HarmonicAgave)],
        );
        assert!(matches!(
            decide(delivery.clone(), Some(jito_then_harmonic), false),
            Ok(Decision::Bundle { .. })
        ));
        // BAM now, Harmonic next: the Harmonic bundle may land next slot.
        let bam_then_harmonic = context(
            11,
            [(8, 11, Client::AgaveBam), (12, 15, Client::HarmonicAgave)],
        );
        assert_eq!(
            decide(delivery, Some(bam_then_harmonic), false),
            Ok(Decision::HarmonicBundle { tip: TIP })
        );
    }

    #[test]
    fn an_unknown_schedule_is_not_a_bundle_leader() {
        assert_eq!(reachable(None), [None, None]);
        let far = context(30, [(8, 11, Client::JitoLabs), (12, 15, Client::JitoLabs)]);
        assert_eq!(reachable(Some(&far)), [None, None]);
        assert_eq!(
            decide(bundle(NonBundleLeader::Skip), Some(far), false),
            SKIPPED
        );
        assert_eq!(decide(bundle(NonBundleLeader::Skip), None, false), SKIPPED);
    }

    #[test]
    fn a_tip_that_breaks_the_floor_refuses_the_candidate() {
        let jito = context(10, [(8, 11, Client::JitoLabs), (12, 15, Client::Agave)]);
        // 500 lamports above the floor: half is under Jito's least tip.
        assert!(decide_on(bundle(NonBundleLeader::Plain), Some(jito), false, 10_500).is_err());
    }

    /// An operator's policy that always offers `lamports` to Jito.
    struct Eager {
        lamports: u64,
    }

    impl super::super::inclusion::InclusionPolicy for Eager {
        fn label(&self) -> &str {
            "eager"
        }

        fn plan(&self, _: &BundleDelivery, _: &Candidate, _: &Market) -> mtx_core::inclusion::Plan {
            mtx_core::inclusion::Plan::Tip {
                auction: Auction::Jito,
                lamports: self.lamports,
            }
        }
    }

    #[test]
    fn an_operator_policy_plans_within_the_delivery_s_bounds() {
        let policies = super::super::inclusion::Policies::new(vec![std::sync::Arc::new(Eager {
            lamports: 80_000,
        })])
        .expect("one operator policy");
        let jito = context(10, [(8, 11, Client::JitoLabs), (12, 15, Client::Agave)]);
        let planned = |delivery: BundleDelivery, surplus_units| {
            let mut bundles = bundles(delivery, Some(jito.clone()), false);
            bundles.inclusion = policies.choose(Some("eager")).expect("registered");
            let market = market(&bundles, TipMarket::default());
            plan(&bundles, &candidate(surplus_units), &market, None)
        };
        let (decision, sent) = planned(bundle(NonBundleLeader::Skip), 110_000).expect("admitted");
        assert_eq!(decision.tip().map(|tip| tip.lamports), Some(80_000));
        assert_eq!(sent.policy, Some(1));
        // Past the policy's 100,000 lamports, or its share of the profit.
        let tight = BundleDelivery {
            jito: Some(mtx_core::tip::TipPolicy {
                lamports_max: 79_999,
                ..policy()
            }),
            ..bundle(NonBundleLeader::Skip)
        };
        assert!(planned(tight, 110_000).is_err());
        assert!(planned(bundle(NonBundleLeader::Skip), 89_999).is_err());
        // Jito, which the next leader doesn't run either.
        let mut bundles = bundles(
            bundle(NonBundleLeader::Plain),
            Some(context(
                10,
                [(8, 11, Client::Agave), (12, 15, Client::Agave)],
            )),
            false,
        );
        bundles.inclusion = policies.choose(Some("eager")).expect("registered");
        let market = market(&bundles, TipMarket::default());
        assert_eq!(
            plan(&bundles, &candidate(110_000), &market, None),
            Err("no leader in reach runs this auction")
        );
    }

    #[test]
    fn a_strategy_s_own_request_replaces_the_policy_and_is_held_to_the_same_bounds() {
        let jito = context(10, [(8, 11, Client::JitoLabs), (12, 15, Client::Agave)]);
        let bundles = bundles(bundle(NonBundleLeader::Skip), Some(jito), false);
        let market = market(&bundles, TipMarket::default());
        let asked = |lamports| {
            plan(
                &bundles,
                &candidate(110_000),
                &market,
                mtx_core::inclusion::requested(Some(lamports), None, 0),
            )
        };
        let (decision, sent) = asked(70_000).expect("within bounds");
        assert_eq!(decision.tip().map(|tip| tip.lamports), Some(70_000));
        assert_eq!(sent.policy, None, "its own: no policy learns from it");
        // The delivery's 100,000 lamports at most.
        assert!(asked(100_001).is_err());
        // A priority fee where the delivery sends nothing untipped but bundles.
        assert_eq!(
            plan(
                &bundles,
                &candidate(110_000),
                &market,
                mtx_core::inclusion::requested(None, Some(150_000), 100_000),
            ),
            Err("the delivery doesn't enter this auction")
        );
    }

    fn transaction(instructions: &[Instruction], payer: Pubkey) -> VersionedTransaction {
        VersionedTransaction::from(Transaction::new_unsigned(Message::new(
            instructions,
            Some(&payer),
        )))
    }

    #[test]
    fn a_declared_tip_is_one_transfer_from_the_payer_to_a_tip_account() {
        let payer = Pubkey::new_unique();
        let swap = Instruction {
            program_id: Pubkey::new_unique(),
            accounts: vec![],
            data: vec![1],
        };
        assert_eq!(
            declared_tip(&transaction(std::slice::from_ref(&swap), payer)),
            Ok(0)
        );
        let tip = tip_instruction(payer, TIP_ACCOUNTS[3], 7_000);
        assert_eq!(
            tip,
            solana_system_interface::instruction::transfer(&payer, &TIP_ACCOUNTS[3], 7_000),
            "the system program's own transfer"
        );
        assert_eq!(
            declared_tip(&transaction(&[swap.clone(), tip.clone()], payer)),
            Ok(7_000)
        );
        let other =
            solana_system_interface::instruction::transfer(&payer, &Pubkey::new_unique(), 9);
        assert_eq!(
            declared_tip(&transaction(&[other, tip.clone()], payer)),
            Ok(7_000),
            "a transfer elsewhere is not a tip"
        );
        assert!(declared_tip(&transaction(&[tip.clone(), tip], payer)).is_err());
        let stranger = Pubkey::new_unique();
        let foreign =
            solana_system_interface::instruction::transfer(&stranger, &TIP_ACCOUNTS[0], 5);
        assert!(declared_tip(&transaction(&[foreign], payer)).is_err());
        let huge = tip_instruction(payer, TIP_ACCOUNTS[0], mtx_core::tip::TIP_LAMPORTS_MAX + 1);
        assert!(declared_tip(&transaction(&[huge], payer)).is_err());
    }

    #[test]
    fn a_priority_desk_tips_through_priority_fee_where_no_leader_takes_bundles() {
        let native = context(10, [(8, 11, Client::Agave), (12, 15, Client::Agave)]);
        let decision = decide(bundle(PRIORITY()), Some(native.clone()), false).unwrap();
        assert_eq!(decision, Decision::Priority { tip: TIP });
        assert_eq!(decision.label(), "priority");
        assert_eq!(decision.tip(), Some(TIP));
        assert_eq!(decision.only_route(), None, "the usual routes");
        // A tip that leaves too little profit refuses the candidate.
        assert!(decide_on(bundle(PRIORITY()), Some(native), false, 10_000).is_err());
        // A Jito leader still takes the revert-protected bundle.
        let jito = context(10, [(8, 11, Client::JitoLabs), (12, 15, Client::Agave)]);
        let bundled = decide(bundle(PRIORITY()), Some(jito), false).unwrap();
        assert!(matches!(bundled, Decision::Bundle { .. }));
    }
}
