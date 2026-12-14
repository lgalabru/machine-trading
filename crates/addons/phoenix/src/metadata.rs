//! Phoenix's `/exchange` metadata, read for the few numbers the strategy
//! interface needs: each market's lot and tick sizes and asset id, and the
//! exchange's trader-index keys. The response lists every market (109, 290
//! KB on 2026-11-13), and decoding it whole into `phoenix_rise`'s types
//! allocates every description, logo and tier; this reads the same JSON
//! borrowing what it keeps and skipping the rest, which a component pays for
//! in fuel.

use mtx_addon_kit::decide::{EdgeError, Scale, VenueUnits};
use serde::Deserialize;

/// Phoenix settles in USDC, whose smallest unit is a micro-USD.
const MICRO_USD_PER_USD: f64 = 1_000_000.0;

/// A Phoenix perp's units from the session's metadata (Phoenix's
/// `/exchange` response): what `mtx_kit::Driver` and `mtx_kit::export!`
/// read a perp's units with, as the core's
/// [`Driver`](mtx_addon_kit::decide::Driver)'s [`VenueUnits`]. Metadata that
/// isn't Phoenix's names none.
#[derive(Debug, Clone, Copy, Default)]
pub struct PhoenixUnits;

impl VenueUnits for PhoenixUnits {
    fn perps(metadata: &str, symbols: &[&str]) -> Vec<Option<Scale>> {
        markets(metadata, symbols)
            .into_iter()
            .map(|market| market.and_then(|market| scale_of(&market).ok()))
            .collect()
    }
}

/// A Phoenix perp's units, read from the venue's metadata:
/// `Scale::phoenix(exchange, symbol)`.
pub trait PhoenixScale: Sized {
    /// The units of the Phoenix perp `symbol`, from the venue's metadata
    /// (its `/exchange` response): lots of `10^-base_lots_decimals` base
    /// units, its tick size, and micro-USD.
    fn phoenix(exchange: &str, symbol: &str) -> Result<Self, EdgeError>;
}

impl PhoenixScale for Scale {
    fn phoenix(exchange: &str, symbol: &str) -> Result<Scale, EdgeError> {
        let market = markets(exchange, &[symbol])[0].ok_or(EdgeError::NoScale)?;
        scale_of(&market)
    }
}

/// The units of a Phoenix perp, from its entry in the metadata.
fn scale_of(market: &Market<'_>) -> Result<Scale, EdgeError> {
    let lots_per_base = 10f64.powi(i32::from(market.base_lots_decimals));
    // `venue::ticks_to_usd` of one tick: the same arithmetic, without the
    // venue feature's types.
    let quote_per_tick =
        market.tick_size as f64 * 10f64.powi(i32::from(market.base_lots_decimals) - 6);
    Scale::new(lots_per_base, 1.0 / quote_per_tick, MICRO_USD_PER_USD)
}

/// The market account of `symbol` in Phoenix's `/exchange` metadata
/// ([`Session::venue`](mtx_addon_kit::Session::venue)), if it names one.
pub fn phoenix_market_address(exchange: &str, symbol: &str) -> Option<String> {
    let exchange: serde_json::Value = serde_json::from_str(exchange).ok()?;
    exchange["markets"]
        .as_array()?
        .iter()
        .find(|market| market["symbol"] == symbol)?["marketPubkey"]
        .as_str()
        .map(str::to_string)
}

/// The exchange as the interface reads it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Exchange<'a> {
    /// What the traders watch reads, with the venue's decoding.
    #[cfg(feature = "venue")]
    #[serde(borrow)]
    pub keys: Keys<'a>,
    #[serde(borrow)]
    pub markets: Vec<Market<'a>>,
}

#[cfg(feature = "venue")]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Keys<'a> {
    #[serde(borrow)]
    pub global_trader_index: Vec<&'a str>,
    #[serde(borrow)]
    pub active_trader_buffer: Vec<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Market<'a> {
    pub symbol: &'a str,
    #[cfg(feature = "venue")]
    pub asset_id: u32,
    pub tick_size: u64,
    pub base_lots_decimals: i8,
}

impl<'a> Exchange<'a> {
    /// The metadata, or `None` where it isn't Phoenix's `/exchange` (a pool
    /// session's, or none).
    pub fn read(json: &'a str) -> Option<Exchange<'a>> {
        serde_json::from_str(json).ok()
    }

    pub fn market(&self, symbol: &str) -> Option<&Market<'a>> {
        self.markets.iter().find(|market| market.symbol == symbol)
    }
}

/// The entries of `symbols` in the metadata, each `None` where it lists no
/// such market, read without decoding the rest of the response.
///
/// Every market object Phoenix's `/exchange` returns starts with its
/// `"symbol"` key, and nothing else in the response has that key: so each
/// occurrence is a market's start, and only the wanted ones are decoded,
/// stopping once all are found. Where the response isn't shaped that way (a
/// `"symbol"` key that isn't a market's first, or one that doesn't decode as
/// a market), the whole response is read instead, so the result never
/// depends on the shortcut.
pub(crate) fn markets<'a>(json: &'a str, symbols: &[&str]) -> Vec<Option<Market<'a>>> {
    found_directly(json, symbols).unwrap_or_else(|| match Exchange::read(json) {
        Some(exchange) => symbols
            .iter()
            .map(|symbol| exchange.market(symbol).copied())
            .collect(),
        None => vec![None; symbols.len()],
    })
}

/// The exchange's trader-index keys, read the same way as [`markets`]: each
/// array found by its key, which appears once in the response; the whole
/// response where either is missing or appears again.
#[cfg(feature = "venue")]
pub(crate) fn keys(json: &str) -> Option<Keys<'_>> {
    let direct = || -> Option<Keys<'_>> {
        Some(Keys {
            global_trader_index: array_after(json, "\"globalTraderIndex\"")?,
            active_trader_buffer: array_after(json, "\"activeTraderBuffer\"")?,
        })
    };
    direct().or_else(|| Exchange::read(json).map(|exchange| exchange.keys))
}

/// The array of strings after the only occurrence of `key`.
#[cfg(feature = "venue")]
fn array_after<'a>(json: &'a str, key: &str) -> Option<Vec<&'a str>> {
    let at = json.find(key)?;
    let after = at + key.len();
    if json[after..].contains(key) {
        return None;
    }
    let value = json[after..].trim_start().strip_prefix(':')?;
    let mut stream = serde_json::Deserializer::from_str(value).into_iter::<Vec<&'a str>>();
    stream.next()?.ok()
}

/// [`markets`]' shortcut, or `None` where the response isn't shaped for it.
fn found_directly<'a>(json: &'a str, symbols: &[&str]) -> Option<Vec<Option<Market<'a>>>> {
    const KEY: &str = "\"symbol\"";
    let mut found: Vec<Option<Market<'a>>> = vec![None; symbols.len()];
    let mut missing = symbols.len();
    let mut from = 0;
    // Each pass moves `from` past a key, so the loop ends within the text.
    while missing > 0 {
        let Some(at) = json[from..].find(KEY).map(|offset| from + offset) else {
            break;
        };
        from = at + KEY.len();
        let start = json[..at].trim_end().len().checked_sub(1)?;
        if json.as_bytes()[start] != b'{' {
            return None;
        }
        let symbol = symbol_after(&json[from..])?;
        let Some(place) = symbols.iter().position(|wanted| *wanted == symbol) else {
            continue;
        };
        if found[place].is_some() {
            continue;
        }
        let mut stream =
            serde_json::Deserializer::from_str(&json[start..]).into_iter::<Market<'a>>();
        let market = stream.next()?.ok()?;
        assert_eq!(market.symbol, symbol, "the object decoded is the one found");
        found[place] = Some(market);
        missing -= 1;
    }
    Some(found)
}

/// The string value after a `"symbol"` key: `: "SOL"` gives `SOL`.
fn symbol_after(text: &str) -> Option<&str> {
    let value = text.trim_start().strip_prefix(':')?.trim_start();
    let value = value.strip_prefix('"')?;
    let end = value.find(['"', '\\'])?;
    // A symbol with an escape isn't read here: the whole read handles it.
    (value.as_bytes()[end] == b'"').then(|| &value[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lite read agrees with `phoenix_rise`'s on every market of a real
    /// response.
    #[cfg(feature = "venue")]
    #[test]
    fn the_lite_read_agrees_with_the_full_one() {
        let json = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../snapshots/phoenix-perps-2026-11-13/exchange.json"
        ))
        .expect("the snapshot's metadata");
        let full = crate::venue::PhoenixVenue::from_json(&json).expect("Phoenix's metadata");
        let lite = Exchange::read(&json).expect("the lite read");
        assert_eq!(lite.markets.len(), full.exchange().markets.len());
        for market in &full.exchange().markets {
            let read = lite.market(&market.symbol).expect("every market");
            assert_eq!(read.tick_size, market.tick_size);
            assert_eq!(read.base_lots_decimals, market.base_lots_decimals);
            assert_eq!(read.asset_id, market.asset_id);
        }
        assert_eq!(
            lite.keys.global_trader_index,
            full.exchange().keys.global_trader_index
        );
        assert_eq!(
            lite.keys.active_trader_buffer,
            full.exchange().keys.active_trader_buffer
        );
        let direct = keys(&json).expect("the keys");
        assert_eq!(direct.global_trader_index, lite.keys.global_trader_index);
        assert_eq!(direct.active_trader_buffer, lite.keys.active_trader_buffer);
    }

    /// The shortcut finds what the whole read finds, on every snapshot's
    /// metadata, for every market and for one that isn't there.
    #[test]
    fn the_shortcut_agrees_with_the_whole_read() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../snapshots");
        let mut read = 0;
        for entry in std::fs::read_dir(root).expect("the snapshots") {
            let path = entry.expect("a snapshot").path().join("exchange.json");
            let Ok(json) = std::fs::read_to_string(&path) else {
                continue;
            };
            let whole = Exchange::read(&json).expect("Phoenix's metadata");
            let mut symbols: Vec<&str> = whole.markets.iter().map(|m| m.symbol).collect();
            symbols.push("NOT-A-MARKET");
            let direct = found_directly(&json, &symbols).expect("the snapshots take the shortcut");
            for (symbol, market) in symbols.iter().zip(&direct) {
                assert_eq!(
                    market.as_ref(),
                    whole.market(symbol),
                    "{symbol} in {path:?}"
                );
            }
            read += 1;
        }
        assert!(read > 0, "at least one snapshot has Phoenix's metadata");
    }

    #[test]
    fn metadata_not_shaped_for_the_shortcut_is_read_whole() {
        // A market whose symbol isn't its first key.
        let json = r#"{"keys":{"globalTraderIndex":[],"activeTraderBuffer":[]},
            "markets":[{"assetId":1,"symbol":"SOL","tickSize":1,"baseLotsDecimals":2}]}"#;
        assert_eq!(found_directly(json, &["SOL"]), None);
        let read = markets(json, &["SOL", "BTC"]);
        assert_eq!(
            read[0].map(|m| (m.tick_size, m.base_lots_decimals)),
            Some((1, 2))
        );
        assert_eq!(read[1], None);
    }

    #[test]
    fn metadata_that_isnt_phoenix_reads_as_none() {
        assert!(Exchange::read("").is_none());
        assert!(Exchange::read(r#"{"pools":[]}"#).is_none());
    }
}
