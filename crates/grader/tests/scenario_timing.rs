//! Registration-relative schedules survive Surfpool's next-slot scenario base.

use mtx_grader::chain::{self, Override};
use serde_json::json;
use solana_pubkey::Pubkey;
use surfpool_sdk::{BlockProductionMode, Surfnet};

#[tokio::test(flavor = "multi_thread")]
async fn overrides_keep_their_registration_relative_slots() {
    let surfnet = Surfnet::builder()
        .offline(true)
        .block_production_mode(BlockProductionMode::Manual)
        .start()
        .await
        .unwrap();
    let rpc = chain::rpc_client(&surfnet);
    let mint = Pubkey::new_unique();
    let owner = Pubkey::new_unique();
    let cheats = surfnet.cheatcodes();
    cheats.fund_token(&owner, &mint, 10, None).unwrap();
    let account = cheats.get_ata(&owner, &mint, None);
    chain::register_scenario(
        &rpc,
        "registration-relative balance",
        [0, 1, 3]
            .into_iter()
            .map(|slot| Override {
                template_id: "spl-token-account-balance",
                account,
                values: json!({ "amount": (20 + slot).to_string() }),
                slot,
                label: format!("slot {slot}"),
            })
            .collect(),
    )
    .unwrap();
    let balance = || {
        let data = rpc.get_account_data(&account).unwrap();
        u64::from_le_bytes(data[64..72].try_into().unwrap())
    };
    assert_eq!(balance(), 10);
    // Slots zero and one both target the first producible bank; the later
    // override wins deterministically. Slot three must not drift to four.
    for expected in [21, 21, 23] {
        chain::next_slot(&surfnet, &rpc).await.unwrap();
        assert_eq!(balance(), expected);
    }
}
