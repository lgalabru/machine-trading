use mtx_addon_kit::solana::token::TOKEN_PROGRAM_ID;
use solana_pubkey::Pubkey;

use super::*;

const BANK: u64 = 100;
const TIME: u64 = 1_800_000_000;
fn key(byte: u8) -> Pubkey {
    Pubkey::new_from_array([byte; 32])
}
fn put(data: &mut [u8], offset: usize, value: u64) {
    data[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}
fn masked_key(data: &mut [u8], offset: usize, value: Pubkey) {
    let masks = [
        0xfb5c_e87a_ae44_3c38,
        0x04a2_1784_51ba_c3c7,
        0x04a1_1787_51b9_c3c6,
        0x04a0_1786_51b8_c3c5,
    ];
    for (index, mask) in masks.into_iter().enumerate() {
        put(
            data,
            offset + index * 8,
            u64::from_le_bytes(value.as_ref()[index * 8..index * 8 + 8].try_into().unwrap()) ^ mask,
        );
    }
}

struct Fixture {
    program: Pubkey,
    market: Vec<u8>,
    mints: [Vec<u8>; 2],
    vaults: [Vec<u8>; 2],
    clock: Vec<u8>,
    tick: Vec<u8>,
}
impl Fixture {
    fn new(venue: Venue) -> Self {
        let (program, mut market) = match venue {
            Venue::BisonFi => (BISONFI_PROGRAM, vec![0; 2048]),
            Venue::HumidiFi => (HUMIDIFI_PROGRAM, vec![0; 1728]),
        };
        match venue {
            Venue::BisonFi => {
                market[..8].copy_from_slice(b"POOLSTAT");
                put(&mut market, 8, 3);
                put(&mut market, 72, BANK);
                put(&mut market, 88, TIME * 1_000_000_000);
                put(&mut market, 688, BANK - 1);
                for (offset, byte) in [(184, 2), (216, 3), (120, 4), (152, 5)] {
                    market[offset..offset + 32].copy_from_slice(key(byte).as_ref());
                }
            }
            Venue::HumidiFi => {
                market[8..16].copy_from_slice(&[44, 90, 19, 124, 56, 111, 47, 150]);
                put(&mut market, 1720, 8);
                put(&mut market, 608, 2 ^ 0x6e9d_e2b3_0b19_f1ea);
                put(&mut market, 616, BANK ^ 0x6e9d_e2b3_0b19_f1ea);
                for (offset, byte) in [(416, 2), (384, 3), (480, 4), (448, 5)] {
                    masked_key(&mut market, offset, key(byte));
                }
            }
        }
        let mints = std::array::from_fn(|i| {
            let mut data = vec![0; 82];
            data[44] = [9, 6][i];
            data[45] = 1;
            data
        });
        let vaults = std::array::from_fn(|i| {
            let mut data = vec![0; 165];
            data[..32].copy_from_slice(key([2, 3][i]).as_ref());
            data[32..64].copy_from_slice(key(1).as_ref());
            put(&mut data, 64, [1_000_000_000, 200_000_000][i]);
            data[108] = 1;
            data
        });
        let mut clock = vec![0; 40];
        put(&mut clock, 0, BANK);
        put(&mut clock, 32, TIME);
        let mut tick = vec![0; 64];
        put(&mut tick, 40, BANK);
        put(&mut tick, 56, TIME * 1_000_000_000);
        Self {
            program,
            market,
            mints,
            vaults,
            clock,
            tick,
        }
    }
    fn views(&self) -> [AccountView<'_>; 7] {
        let view = |address, owner, data| AccountView {
            address,
            owner,
            data,
            slot: BANK,
            executable: false,
        };
        [
            view(key(1), self.program, &self.market),
            view(key(2), TOKEN_PROGRAM_ID, &self.mints[0]),
            view(key(3), TOKEN_PROGRAM_ID, &self.mints[1]),
            view(key(4), TOKEN_PROGRAM_ID, &self.vaults[0]),
            view(key(5), TOKEN_PROGRAM_ID, &self.vaults[1]),
            view(CLOCK, super::SYSVAR_PROGRAM, &self.clock),
            view(BISONFI_MARKET_TICK, BISONFI_TICK_PROGRAM, &self.tick),
        ]
    }
    fn snapshot(&self) -> Result<Snapshot, Error> {
        validate(self.views())
    }
}
fn validate(v: [AccountView<'_>; 7]) -> Result<Snapshot, Error> {
    Snapshot::validate(
        v[0],
        [v[1], v[2]],
        [v[3], v[4]],
        v[5],
        (v[0].owner == BISONFI_PROGRAM).then_some(v[6]),
    )
}

#[test]
fn propamm_decodes_both_supported_layouts_without_inferring_quotes() {
    for venue in [Venue::BisonFi, Venue::HumidiFi] {
        let fixture = Fixture::new(venue);
        let snapshot = fixture.snapshot().unwrap();
        assert_eq!(snapshot.market().venue, venue);
        assert_eq!(snapshot.market().mints, [key(2), key(3)]);
        assert_eq!(snapshot.market().vaults, [key(4), key(5)]);
        assert_eq!(snapshot.vault_balances(), [1_000_000_000, 200_000_000]);
        assert_eq!(snapshot.decimals(), [9, 6]);
        assert_eq!(snapshot.screen(BANK, 2), Screening::NeedsExactSimulation);
    }
}

#[test]
fn propamm_schema_nine_uses_verified_observation_fields() {
    let mut fixture = Fixture::new(Venue::HumidiFi);
    put(&mut fixture.market, 1720, 9);
    let snapshot = fixture.snapshot().unwrap();
    assert_eq!(snapshot.market().version, 9);
    assert_eq!(snapshot.market().mints, [key(2), key(3)]);
    assert_eq!(snapshot.market().vaults, [key(4), key(5)]);
    assert_eq!(snapshot.screen(BANK, 2), Screening::NeedsExactSimulation);
    put(&mut fixture.market, 1720, 10);
    assert_eq!(
        fixture.snapshot(),
        Err(Error::UnsupportedVersion {
            venue: Venue::HumidiFi,
            version: 10
        })
    );
}

#[test]
fn propamm_rejects_every_truncation_owner_tag_and_future_schema() {
    for venue in [Venue::BisonFi, Venue::HumidiFi] {
        let mut f = Fixture::new(venue);
        for length in 0..f.market.len() {
            assert_eq!(
                Market::decode(&f.program, &f.market[..length]),
                Err(Error::Market)
            );
        }
        assert_eq!(Market::decode(&key(99), &f.market), Err(Error::Market));
        f.market.push(0);
        assert_eq!(Market::decode(&f.program, &f.market), Err(Error::Market));
        f.market.pop();
        let version_offset = if venue == Venue::BisonFi { 8 } else { 1720 };
        for version in [0, 10, u64::MAX] {
            put(&mut f.market, version_offset, version);
            assert_eq!(
                Market::decode(&f.program, &f.market),
                Err(Error::UnsupportedVersion { venue, version })
            );
        }
        f.market[if venue == Venue::BisonFi { 0 } else { 8 }] ^= 1;
        assert_eq!(Market::decode(&f.program, &f.market), Err(Error::Market));
    }
}

#[test]
fn propamm_fails_closed_on_every_account_identity_and_context() {
    let fixture = Fixture::new(Venue::BisonFi);
    for index in 0..7 {
        let mut views = fixture.views();
        views[index].slot += 2;
        assert_eq!(validate(views), Err(Error::Context), "slot {index}");
        let mut views = fixture.views();
        views[index].owner = key(90);
        assert!(validate(views).is_err(), "owner {index}");
        let mut views = fixture.views();
        views[index].executable = true;
        assert!(validate(views).is_err(), "executable {index}");
    }
    for index in 1..7 {
        let mut views = fixture.views();
        views[index].address = key(90);
        assert!(validate(views).is_err(), "address {index}");
    }
    let v = fixture.views();
    assert_eq!(
        Snapshot::validate(v[0], [v[1], v[2]], [v[3], v[4]], v[5], None),
        Err(Error::Tick)
    );
}

#[test]
fn propamm_rejects_aliased_keys_and_unusable_tokens() {
    for offset in [120, 152, 184, 216] {
        let mut f = Fixture::new(Venue::BisonFi);
        f.market[offset..offset + 32].fill(0);
        assert_eq!(f.snapshot(), Err(Error::Identity));
    }
    let mut f = Fixture::new(Venue::BisonFi);
    f.market[152..184].copy_from_slice(key(4).as_ref());
    assert_eq!(f.snapshot(), Err(Error::Identity));
    for index in 0..2 {
        for state in [0, 2, 3, 255] {
            let mut f = Fixture::new(Venue::HumidiFi);
            f.vaults[index][108] = state;
            assert_eq!(f.snapshot(), Err(Error::Token));
        }
        let mut f = Fixture::new(Venue::HumidiFi);
        f.vaults[index][32] ^= 1;
        assert_eq!(f.snapshot(), Err(Error::Identity));
        let mut f = Fixture::new(Venue::HumidiFi);
        f.vaults[index][0] ^= 1;
        assert_eq!(f.snapshot(), Err(Error::Identity));
        let mut f = Fixture::new(Venue::HumidiFi);
        f.mints[index][45] = 0;
        assert_eq!(f.snapshot(), Err(Error::Token));
        let mut f = Fixture::new(Venue::HumidiFi);
        f.mints[index].push(0);
        assert_eq!(f.snapshot(), Err(Error::Token));
    }
}

#[test]
fn propamm_screening_checks_inclusive_age_without_underflow() {
    let mut f = Fixture::new(Venue::HumidiFi);
    let snapshot = f.snapshot().unwrap();
    assert_eq!(
        snapshot.screen(BANK + 2, 2),
        Screening::NeedsExactSimulation
    );
    assert_eq!(snapshot.screen(BANK + 3, 3), Screening::StalePublication);
    assert_eq!(snapshot.screen(BANK + 1, 0), Screening::StaleObservation);
    assert_eq!(snapshot.screen(BANK - 1, 2), Screening::StaleObservation);
    assert_eq!(snapshot.screen(u64::MAX, 2), Screening::StaleObservation);
    put(&mut f.market, 616, (BANK + 1) ^ 0x6e9d_e2b3_0b19_f1ea);
    assert_eq!(
        f.snapshot().unwrap().screen(BANK, 2),
        Screening::FuturePublication
    );
    put(&mut f.clock, 0, BANK + 1);
    assert_eq!(
        f.snapshot().unwrap().screen(BANK, 2),
        Screening::NeedsExactSimulation
    );
    put(&mut f.clock, 0, BANK + 2);
    assert_eq!(f.snapshot(), Err(Error::Context));
    put(&mut f.clock, 0, BANK);
    put(&mut f.clock, 32, u64::MAX);
    assert_eq!(f.snapshot(), Err(Error::Context));
}

#[test]
fn propamm_stopped_empty_and_missing_tick_are_not_quotes() {
    let mut f = Fixture::new(Venue::BisonFi);
    f.market[824] = 1;
    assert_eq!(f.snapshot().unwrap().screen(BANK, 2), Screening::Halted);
    f.market[824] = 0;
    put(&mut f.vaults[0], 64, 0);
    assert_eq!(f.snapshot().unwrap().screen(BANK, 2), Screening::EmptyVault);
    put(&mut f.vaults[0], 64, 1);
    put(&mut f.tick, 40, BANK - 1);
    assert_eq!(
        f.snapshot().unwrap().screen(BANK, 2),
        Screening::TickMismatch
    );
    put(&mut f.tick, 40, BANK);
    put(&mut f.tick, 56, (TIME - 2) * 1_000_000_000);
    assert_eq!(
        f.snapshot().unwrap().screen(BANK, 2),
        Screening::TickMismatch
    );
    put(&mut f.tick, 56, TIME * 1_000_000_000 + 1_000_000_000);
    assert_eq!(
        f.snapshot().unwrap().screen(BANK, 2),
        Screening::NeedsExactSimulation
    );
    put(&mut f.tick, 56, TIME * 1_000_000_000 + 1_000_000_001);
    assert_eq!(
        f.snapshot().unwrap().screen(BANK, 2),
        Screening::TickMismatch
    );
    put(&mut f.clock, 32, i64::MAX as u64);
    assert_eq!(
        f.snapshot().unwrap().screen(BANK, 2),
        Screening::TickMismatch
    );
    f.tick.truncate(63);
    assert_eq!(f.snapshot(), Err(Error::Tick));
}

proptest::proptest! {
    #[test]
    fn propamm_arbitrary_bytes_never_panic(data in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..2100)) {
        for program in [BISONFI_PROGRAM, HUMIDIFI_PROGRAM] {
            // Malformed input is an expected rejection, never a panic.
            let _result = Market::decode(&program, &data);
        }
    }
}

#[cfg(feature = "chain")]
mod reader {
    use mtx_addon_kit::solana::chain::mock::MockChainClient;

    use super::{super::read, *};

    fn install(f: &Fixture, chain: &MockChainClient) {
        chain.set_slot(BANK);
        for view in f.views() {
            chain.set_account(
                view.address,
                solana_account::Account {
                    lamports: 1_000_000,
                    owner: view.owner,
                    data: view.data.to_vec(),
                    executable: false,
                    rent_epoch: 0,
                },
            );
        }
    }

    struct CountingChain {
        inner: MockChainClient,
        batches: std::sync::atomic::AtomicUsize,
        truncate: bool,
    }
    #[async_trait::async_trait]
    impl mtx_addon_kit::solana::chain::ChainClient for CountingChain {
        async fn account_snapshot(
            &self,
            keys: &[Pubkey],
        ) -> Result<
            mtx_addon_kit::solana::chain::client::AccountSnapshot,
            mtx_addon_kit::solana::chain::ChainError,
        > {
            self.batches
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(keys.len(), 82);
            let mut batch = self.inner.account_snapshot(keys).await?;
            if self.truncate {
                batch.accounts.pop();
            }
            Ok(batch)
        }
        async fn get_account(
            &self,
            _: &Pubkey,
        ) -> Result<Option<solana_account::Account>, mtx_addon_kit::solana::chain::ChainError>
        {
            panic!("refresh must not rediscover")
        }
        async fn get_multiple_accounts(
            &self,
            _: &[Pubkey],
        ) -> Result<Vec<Option<solana_account::Account>>, mtx_addon_kit::solana::chain::ChainError>
        {
            panic!("refresh requires context")
        }
        async fn get_program_accounts(
            &self,
            _: &Pubkey,
            _: Vec<solana_rpc_client_api::filter::RpcFilterType>,
        ) -> Result<Vec<(Pubkey, solana_account::Account)>, mtx_addon_kit::solana::chain::ChainError>
        {
            panic!("unexpected discovery")
        }
        async fn get_token_accounts_by_owner(
            &self,
            _: &Pubkey,
            _: &Pubkey,
        ) -> Result<Vec<(Pubkey, solana_account::Account)>, mtx_addon_kit::solana::chain::ChainError>
        {
            panic!("unexpected wallet read")
        }
        async fn get_balance(
            &self,
            _: &Pubkey,
        ) -> Result<u64, mtx_addon_kit::solana::chain::ChainError> {
            panic!("unexpected wallet read")
        }
        async fn get_slot(&self) -> Result<u64, mtx_addon_kit::solana::chain::ChainError> {
            panic!("slot must come from batch")
        }
        async fn get_latest_blockhash(
            &self,
        ) -> Result<solana_transaction::Hash, mtx_addon_kit::solana::chain::ChainError> {
            panic!("unexpected transaction construction")
        }
        async fn simulate(
            &self,
            _: &solana_transaction::versioned::VersionedTransaction,
            _: &[Pubkey],
        ) -> Result<
            mtx_addon_kit::solana::chain::SimulationOutcome,
            mtx_addon_kit::solana::chain::ChainError,
        > {
            panic!("observation is not simulation")
        }
        async fn send_and_confirm(
            &self,
            _: &solana_transaction::versioned::VersionedTransaction,
        ) -> Result<solana_transaction::Signature, mtx_addon_kit::solana::chain::ChainError>
        {
            panic!("observation cannot send")
        }
        async fn get_transaction(
            &self,
            _: &solana_transaction::Signature,
        ) -> Result<
            Option<mtx_addon_kit::solana::chain::TransactionSummary>,
            mtx_addon_kit::solana::chain::ChainError,
        > {
            panic!("unexpected receipt read")
        }
    }

    #[tokio::test]
    async fn propamm_sixteen_markets_share_one_batch_and_rejections_are_isolated() {
        let f = Fixture::new(Venue::BisonFi);
        let mut chain = CountingChain {
            inner: MockChainClient::new(),
            batches: Default::default(),
            truncate: false,
        };
        install(&f, &chain.inner);
        let mut watches = vec![read::Watch::new(
            key(1),
            Market::decode(&f.program, &f.market).unwrap(),
        )];
        for index in 1..read::MARKETS_MAX {
            let mut market = Market::decode(&f.program, &f.market).unwrap();
            let byte = u8::try_from(index * 5 + 10).unwrap();
            market.mints = [key(byte + 1), key(byte + 2)];
            market.vaults = [key(byte + 3), key(byte + 4)];
            watches.push(read::Watch::new(key(byte), market));
        }
        let results = read::refresh(&chain, &watches).await.unwrap();
        assert_eq!(results.len(), read::MARKETS_MAX);
        assert!(results[0].is_ok());
        assert!(
            results[1..]
                .iter()
                .all(|result| *result == Err(Error::Missing))
        );
        assert_eq!(chain.batches.load(std::sync::atomic::Ordering::Relaxed), 1);
        chain.truncate = true;
        assert!(read::refresh(&chain, &watches).await.is_err());
        assert_eq!(chain.batches.load(std::sync::atomic::Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn propamm_refresh_checks_discovery_races_and_missing_accounts() {
        let mut fixture = Fixture::new(Venue::BisonFi);
        let chain = MockChainClient::new();
        install(&fixture, &chain);
        let watch = read::discover(&chain, key(1)).await.unwrap();
        assert!(
            read::refresh(&chain, std::slice::from_ref(&watch))
                .await
                .unwrap()[0]
                .is_ok()
        );
        fixture.market[120..152].copy_from_slice(key(90).as_ref());
        install(&fixture, &chain);
        assert_eq!(
            read::refresh(&chain, std::slice::from_ref(&watch))
                .await
                .unwrap()[0],
            Err(Error::Identity)
        );
        install(&Fixture::new(Venue::BisonFi), &chain);
        chain.remove_account(&BISONFI_MARKET_TICK);
        assert_eq!(
            read::refresh(&chain, std::slice::from_ref(&watch))
                .await
                .unwrap()[0],
            Err(Error::Missing)
        );
        assert!(read::refresh(&chain, &[]).await.is_err());
        assert!(
            read::refresh(&chain, &[watch.clone(), watch.clone()])
                .await
                .is_err()
        );
        assert!(
            read::refresh(&chain, &vec![watch; read::MARKETS_MAX + 1])
                .await
                .is_err()
        );
    }
}
