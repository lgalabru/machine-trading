use cp_amm::state::Pool;
fn main() {
    println!("[");
    let mut comma = false;
    for mode in 0..5u8 {
        for collect in 0..3u8 {
            for dynamic in [false, true] {
                for a_to_b in [false, true] {
                    for amount in [1, 1000, 1_000_000, 200_000_000] {
                        let mut p = Pool::default();
                        p.token_a_mint = [1u8; 32].into();
                        p.token_b_mint = [2u8; 32].into();
                        p.token_a_vault = [3u8; 32].into();
                        p.token_b_vault = [4u8; 32].into();
                        p.liquidity = 1_000_000_000u128 << 64;
                        p.sqrt_price = 1u128 << 64;
                        p.sqrt_min_price = 1u128 << 60;
                        p.sqrt_max_price = 1u128 << 68;
                        p.activation_point = 100;
                        p.activation_type = 0;
                        p.layout_version = 1;
                        p.fee_version = 1;
                        p.collect_fee_mode = collect;
                        p.token_a_amount = 1_000_000_000;
                        p.token_b_amount = 1_000_000_000;
                        p.pool_fees.init_sqrt_price = 1u128 << 63;
                        p.pool_fees.protocol_fee_percent = 20;
                        let b = &mut p.pool_fees.base_fee.base_fee_info.data;
                        b[..8].copy_from_slice(&30_000_000u64.to_le_bytes());
                        b[8] = mode;
                        b[14..16].copy_from_slice(&10u16.to_le_bytes());
                        b[16..24].copy_from_slice(&5u64.to_le_bytes());
                        b[24..32].copy_from_slice(&100u64.to_le_bytes());
                        if mode >= 3 {
                            b[16..20].copy_from_slice(&10u32.to_le_bytes());
                            b[20..24].copy_from_slice(&100u32.to_le_bytes());
                        }
                        if dynamic {
                            p.pool_fees.dynamic_fee.initialized = 1;
                            p.pool_fees.dynamic_fee.bin_step = 10;
                            p.pool_fees.dynamic_fee.variable_fee_control = 100;
                            p.pool_fees.dynamic_fee.volatility_accumulator = 50_000;
                        }
                        let result = rust_sdk::quote_exact_out::get_quote(
                            &p, 1000, 130, amount, a_to_b, false,
                        );
                        let bytes = bytemuck::bytes_of(&p);
                        let hex = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
                        if comma {
                            println!(",");
                        }
                        comma = true;
                        let result = match result {
                            Ok(q) if q.included_fee_input_amount > 0 => format!(
                                "{{\"out\":{},\"fee\":{}}}",
                                q.included_fee_input_amount,
                                q.claiming_fee
                                    + q.compounding_fee
                                    + q.protocol_fee
                                    + q.referral_fee
                            ),
                            _ => "null".into(),
                        };
                        print!(
                            "{{\"pool_hex\":\"f19a6d0411b16dbc{hex}\",\"slot\":130,\"timestamp_s\":1000,\"input\":{amount},\"a_to_b\":{a_to_b},\"expected\":{result}}}"
                        );
                    }
                }
            }
        }
    }
    println!("\n]");
}
