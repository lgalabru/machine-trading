//! Bounded read-only inventory quotes. One pair of snapshots serves every size.
use std::{
    error::Error,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use mtx_core::mandate::MarketRef;
use mtx_kit::chain::RpcChainClient;
use mtx_runtime::venue::amm::{Direction, Mode, Pool, State};
use serde::Serialize;

#[derive(Serialize)]
struct Route {
    direction: RouteSide,
    observed_ms: u64,
    source_units_max: u64,
    bridge_units: u64,
    output_units_min: u64,
    quoted_source_units: u64,
    quoted_output_units: u64,
}
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum RouteSide {
    Buy,
    Sell,
}
struct Snapshot {
    pool: Pool,
    state: State,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).take(8).collect();
    if args.len() != 7 || args.iter().any(|arg| arg.len() > 2048) {
        return Err("usage: inventory_quote RPC_URL INVENTORY_VENUE SETTLEMENT_VENUE buy|sell SOURCE_UNITS_MAX DEPTH_SETTLEMENT_UNITS ALTERNATE_SOURCE_UNITS".into());
    }
    let source: u64 = args[4].parse()?;
    let depth: u64 = args[5].parse()?;
    let alternate: u64 = args[6].parse()?;
    if alternate > 1_u64 << 53 {
        return Err("alternate source exceeds range".into());
    }
    if source <= 4 || depth <= 4 || source > 1_u64 << 53 || depth > 1_u64 << 53 {
        return Err("source or depth amount is out of range".into());
    }
    let buy = match args[3].as_str() {
        "buy" => true,
        "sell" => false,
        _ => return Err("invalid side".into()),
    };
    let inventory: MarketRef = args[1].parse()?;
    let settlement: MarketRef = args[2].parse()?;
    let chain = RpcChainClient::with_timeout(&args[0], Duration::from_secs(5));
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        let (inventory, settlement) = tokio::try_join!(
            Pool::read(&chain, &inventory),
            Pool::read(&chain, &settlement)
        )?;
        if inventory.quote.mint != settlement.base.mint
            || inventory.base.asset.decimals != 6
            || inventory.quote.asset.decimals != 9
            || settlement.quote.asset.decimals != 6
        {
            return Err::<_, Box<dyn Error>>("route mint or decimal mismatch".into());
        }
        let observed_ms = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
        let (a, b) = tokio::try_join!(
            State::read(&chain, &inventory),
            State::read(&chain, &settlement)
        )?;
        report(
            Snapshot {
                pool: inventory,
                state: a,
            },
            Snapshot {
                pool: settlement,
                state: b,
            },
            buy,
            source,
            depth,
            alternate,
            observed_ms,
        )
    })
    .await??;
    println!("{result}");
    Ok(())
}
fn report(
    inventory: Snapshot,
    settlement: Snapshot,
    buy: bool,
    source: u64,
    depth: u64,
    alternate: u64,
    observed_ms: u64,
) -> Result<serde_json::Value, Box<dyn Error>> {
    let mid_inventory = inventory.state.mid(&inventory.pool);
    let mid_settlement = settlement.state.mid(&settlement.pool);
    let price = mid_inventory * mid_settlement;
    if !price.is_finite() || price <= 0.0 {
        return Err("invalid reference price".into());
    }
    let probe = (depth as f64 / price).ceil();
    if !probe.is_finite() || probe <= 4.0 || probe > (1_u64 << 53) as f64 {
        return Err("probe exceeds amount range".into());
    }
    let primary = route(&inventory, &settlement, buy, source, observed_ms)?;
    let reverse = if buy {
        Some(route(
            &inventory,
            &settlement,
            false,
            primary.output_units_min,
            observed_ms,
        )?)
    } else {
        None
    };
    let alternate = if alternate > 4 {
        Some(route(&inventory, &settlement, buy, alternate, observed_ms)?)
    } else {
        None
    };
    let probe = route(&inventory, &settlement, false, probe as u64, observed_ms)?;
    Ok(
        serde_json::json!({"quote_only": true, "route": primary, "reverse": reverse, "probe_sell": probe, "alternate": alternate,
        "inventory_mid_quote": mid_inventory, "quote_mid_settlement": mid_settlement,
        "inventory_fee_fraction": inventory.state.fee_fraction(),
        "settlement_fee_fraction": settlement.state.fee_fraction()}),
    )
}
fn route(
    inventory: &Snapshot,
    settlement: &Snapshot,
    buy: bool,
    source: u64,
    observed_ms: u64,
) -> Result<Route, Box<dyn Error>> {
    if source <= 4 {
        return Err("source is below precision".into());
    }
    let (first, second, direction) = if buy {
        (settlement, inventory, Direction::QuoteIn)
    } else {
        (inventory, settlement, Direction::BaseIn)
    };
    let initial = first
        .state
        .quote(&first.pool.address, direction, Mode::ExactIn, source - 4)?;
    // Ten basis points of bridge headroom bounds requote drift. Callers independently
    // enforce their full cost ceiling, including both fees and network costs.
    let bridge = u64::try_from(u128::from(initial.amount_out) * 9990 / 10_000)?;
    if bridge == 0 {
        return Err("bridge output below precision".into());
    }
    let exact = first
        .state
        .quote(&first.pool.address, direction, Mode::ExactOut, bridge)?;
    if exact.amount_in > source - 2 {
        return Err("exact-output source exceeds ceiling".into());
    }
    let output = second
        .state
        .quote(&second.pool.address, direction, Mode::ExactIn, bridge)?;
    let floor = u64::try_from(u128::from(output.amount_out) * 9990 / 10_000)?;
    if floor == 0 {
        return Err("route output below precision".into());
    }
    Ok(Route {
        direction: if buy { RouteSide::Buy } else { RouteSide::Sell },
        observed_ms,
        source_units_max: source,
        bridge_units: bridge,
        output_units_min: floor,
        quoted_source_units: exact.amount_in,
        quoted_output_units: output.amount_out,
    })
}
