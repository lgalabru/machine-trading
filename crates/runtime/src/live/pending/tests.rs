use mtx_core::pending::{BookOrder, OrderAction, PendingSpec, Swap, SwapDirection};

use super::*;

const PROGRAM: Address = [7; 32];

/// Decodes any instruction of [`PROGRAM`] as a book order on its first
/// account, labelled `label`.
struct Orders {
    label: &'static str,
    programs: Vec<Address>,
}

impl Orders {
    fn new(label: &'static str) -> Self {
        Self {
            label,
            programs: vec![PROGRAM],
        }
    }
}

impl PendingDecoder for Orders {
    fn label(&self) -> &str {
        self.label
    }

    fn programs(&self) -> &[Address] {
        &self.programs
    }

    fn decode(&self, keys: &[Address], instruction: &CompiledInstruction) -> Option<Intent> {
        let market = *keys.get(usize::from(*instruction.accounts.first()?))?;
        Some(Intent::BookOrder(BookOrder {
            venue: PROGRAM,
            market,
            side: Side::Buy,
            price_ticks: Some(u64::from(self.label.len() as u32)),
            size_lots: 1,
            action: OrderAction::Place,
        }))
    }
}

struct Labelled(&'static str);

impl WakeFilter for Labelled {
    fn label(&self) -> &str {
        self.0
    }

    fn wakes(&self, _: &WakeSpec, _: &Pending) -> bool {
        true
    }
}

/// A predictor that names whatever transaction it is told to.
struct Inventing {
    signature: [u8; 64],
    base: f64,
}

impl Predictor for Inventing {
    fn label(&self) -> &str {
        "inventing"
    }

    fn predict(&self, _: &Observed<'_>, pending: &[Pending]) -> Option<Prediction> {
        Some(Prediction {
            slot: pending.first()?.slot,
            signature: self.signature,
            market: MarketRef {
                venue: "orca".into(),
                kind: mtx_core::mandate::MarketKind::Amm,
                symbol: "x".into(),
            },
            side: Side::Buy,
            base: self.base,
            move_bps: 1.0,
        })
    }
}

fn transaction(slot: u64, mark: u8, programs: &[Address], market: Address) -> DeshredTransaction {
    let mut keys = vec![market];
    keys.extend_from_slice(programs);
    DeshredTransaction {
        slot,
        signature: [mark; 64],
        instructions: (0..programs.len())
            .map(|at| CompiledInstruction {
                program: u8::try_from(at + 1).unwrap(),
                accounts: vec![0],
                data: vec![1],
            })
            .collect(),
        account_keys: keys,
        shreds: None,
        stamps: None,
    }
}

#[test]
fn the_runtime_refuses_operator_extensions_past_their_bounds() {
    let mut decoders = PendingExtensions::default();
    for _ in 0..=OPERATOR_DECODERS_MAX {
        decoders.decoders.push(Arc::new(Orders::new("orders")));
    }
    assert!(Registry::new(decoders).is_err());
    let mut filters = PendingExtensions::default();
    for _ in 0..=OPERATOR_WAKE_FILTERS_MAX {
        filters.wake_filters.push(Arc::new(Labelled("f")));
    }
    assert!(Registry::new(filters).is_err());
    let mut predictors = PendingExtensions::default();
    for _ in 0..=OPERATOR_PREDICTORS_MAX {
        predictors.predictors.push(Arc::new(Inventing {
            signature: [0; 64],
            base: 0.0,
        }));
    }
    assert!(Registry::new(predictors).is_err());
    // At the bound is fine.
    let mut at_most = PendingExtensions::default();
    for _ in 0..OPERATOR_DECODERS_MAX {
        at_most.decoders.push(Arc::new(Orders::new("orders")));
    }
    assert_eq!(
        Registry::new(at_most).map(|r| r.counts().0).ok(),
        Some(OPERATOR_DECODERS_MAX + defaults::decoders().len())
    );
}

#[test]
fn a_decoder_claims_one_to_a_few_programs_and_a_label() {
    let mut none = PendingExtensions::default();
    none.decoders.push(Arc::new(Orders {
        label: "none",
        programs: Vec::new(),
    }));
    assert!(Registry::new(none).is_err());
    let mut many = PendingExtensions::default();
    many.decoders.push(Arc::new(Orders {
        label: "many",
        programs: vec![PROGRAM; DECODER_PROGRAMS_MAX + 1],
    }));
    assert!(Registry::new(many).is_err());
    let mut unnamed = PendingExtensions::default();
    unnamed.decoders.push(Arc::new(Orders::new("")));
    assert!(Registry::new(unnamed).is_err());
}

#[test]
fn wake_filters_are_chosen_by_a_unique_label() {
    let mut twice = PendingExtensions::default();
    twice.wake_filters.push(Arc::new(Labelled("mine")));
    twice.wake_filters.push(Arc::new(Labelled("mine")));
    assert!(Registry::new(twice).is_err());
    // mtx's own label is taken too.
    let mut shadowing = PendingExtensions::default();
    shadowing.wake_filters.push(Arc::new(Labelled("declared")));
    assert!(Registry::new(shadowing).is_err());
    let mut one = PendingExtensions::default();
    one.wake_filters.push(Arc::new(Labelled("mine")));
    let registry = Registry::new(one).unwrap();
    assert_eq!(registry.filter(Some("mine")).unwrap().label(), "mine");
    assert_eq!(registry.filter(None).unwrap().label(), "declared");
    assert!(registry.filter(Some("theirs")).is_err());
}

#[test]
fn an_operator_decoder_is_asked_before_mtx_and_the_first_claim_wins() {
    let market = [3; 32];
    let whirlpool = mtx_kit::protocols::orca::whirlpool::PROGRAM_ID.to_bytes();
    let mut operator = PendingExtensions::default();
    operator.decoders.push(Arc::new(Orders {
        label: "first",
        programs: vec![PROGRAM, whirlpool],
    }));
    operator.decoders.push(Arc::new(Orders::new("second")));
    let registry = Registry::new(operator).unwrap();
    let pending = registry.decode(&[transaction(5, 1, &[PROGRAM, whirlpool], market)]);
    assert_eq!(
        pending.len(),
        2,
        "the operator's decoder took the Whirlpool too"
    );
    for (at, pending) in pending.iter().enumerate() {
        assert_eq!((pending.slot, pending.signature), (5, [1; 64]));
        assert_eq!(usize::from(pending.instruction), at);
        let Intent::BookOrder(order) = pending.intent else {
            panic!("a book order");
        };
        assert_eq!(order.price_ticks, Some(5), "decoded by `first`");
    }
    // mtx's own decoder knows nothing of the operator's program.
    let plain = Registry::default().decode(&[transaction(5, 1, &[PROGRAM], market)]);
    assert!(plain.is_empty());
}

#[test]
fn decoding_stops_at_its_limit() {
    let mut operator = PendingExtensions::default();
    operator.decoders.push(Arc::new(Orders::new("orders")));
    let registry = Registry::new(operator).unwrap();
    let transaction = transaction(1, 1, &[PROGRAM; 4], [3; 32]);
    let mut out = Vec::new();
    assert!(!registry.decode_into(&transaction, &mut out, 3));
    assert_eq!(out.len(), 3);
    let flood: Vec<_> = (0..PENDING_INTENTS_PER_READ_MAX / 4 + 1)
        .map(|_| transaction.clone())
        .collect();
    assert_eq!(registry.decode(&flood).len(), PENDING_INTENTS_PER_READ_MAX);
}

#[test]
fn a_prediction_naming_a_transaction_it_was_not_given_is_dropped() {
    let pending = vec![Pending {
        slot: 9,
        signature: [1; 64],
        instruction: 0,
        intent: Intent::Swap(Swap {
            venue: PROGRAM,
            pool: [2; 32],
            direction: SwapDirection::BaseIn,
            amount: 1,
            limit: 0,
            exact_in: true,
            price_limit: 0,
        }),
    }];
    let observed = Observed::Pools(PoolsView {
        pools: &[],
        states: &[],
        mids: &[],
        trigger_bps: 1.0,
    });
    let with = |signature, base| {
        let mut operator = PendingExtensions::default();
        operator
            .predictors
            .push(Arc::new(Inventing { signature, base }));
        Registry::new(operator).unwrap()
    };
    assert_eq!(with([2; 64], 1.0).predict(&observed, &pending), None);
    assert_eq!(with([1; 64], f64::NAN).predict(&observed, &pending), None);
    assert_eq!(with([1; 64], -1.0).predict(&observed, &pending), None);
    let kept = with([1; 64], 1.0).predict(&observed, &pending).unwrap();
    // The only thing a prediction becomes is a trigger marked predicted.
    let trigger = kept.into_trigger();
    assert!(trigger.predicted);
    assert_eq!(
        trigger.signature,
        solana_transaction::Signature::from([1; 64]).to_string()
    );
}

#[test]
fn mtx_wakes_on_a_declared_kind_touching_a_declared_account() {
    let pool = solana_pubkey::Pubkey::new_unique();
    let spec = WakeSpec::parse(&PendingSpec {
        wake_on: vec![IntentKind::Swap],
        accounts: vec![pool.to_string()],
        filter: None,
    })
    .unwrap();
    let swap = |into: Address| Pending {
        slot: 1,
        signature: [1; 64],
        instruction: 0,
        intent: Intent::Swap(Swap {
            venue: PROGRAM,
            pool: into,
            direction: SwapDirection::QuoteIn,
            amount: 1,
            limit: 0,
            exact_in: true,
            price_limit: 0,
        }),
    };
    assert!(DeclaredIntents.wakes(&spec, &swap(pool.to_bytes())));
    assert!(!DeclaredIntents.wakes(&spec, &swap([9; 32])));
    let order = Pending {
        intent: Intent::BookOrder(BookOrder {
            venue: PROGRAM,
            market: pool.to_bytes(),
            side: Side::Sell,
            price_ticks: None,
            size_lots: 0,
            action: OrderAction::CancelAll,
        }),
        ..swap(pool.to_bytes())
    };
    assert!(!DeclaredIntents.wakes(&spec, &order), "not a declared kind");
    let bad = PendingSpec {
        wake_on: vec![IntentKind::Swap],
        accounts: vec!["not an address".into()],
        filter: None,
    };
    assert!(WakeSpec::parse(&bad).is_err());
}
