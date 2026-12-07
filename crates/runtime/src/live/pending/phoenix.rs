//! mtx's Phoenix v1 decoder: orders to the book into
//! [`Intent::BookOrder`].
//!
//! Phoenix's instruction data is a one-byte tag, then Borsh arguments
//! (`mtx_kit::protocols::phoenix::v1::ix`). The order instructions carry an
//! order packet whose first bytes are its kind and side, then for a
//! post-only or limit order its price in ticks and size in base lots, and
//! for an immediate-or-cancel order an optional price and its base lots.
//! Every instruction names the program, its log authority, the market and
//! the trader first.

use mtx_core::{
    Side,
    feed::{Address, CompiledInstruction},
    pending::{BookOrder, Intent, OrderAction},
};
use mtx_kit::protocols::phoenix::v1::PROGRAM_ID;

use super::PendingDecoder;

/// `Swap` and `SwapWithFreeFunds`: an immediate-or-cancel packet.
const SWAP: u8 = 0;
const SWAP_WITH_FREE_FUNDS: u8 = 1;
/// `PlaceLimitOrder` and `PlaceLimitOrderWithFreeFunds`: any packet.
const PLACE_LIMIT_ORDER: u8 = 2;
const PLACE_LIMIT_ORDER_WITH_FREE_FUNDS: u8 = 3;
/// `CancelAllOrders` and `CancelAllOrdersWithFreeFunds`: no arguments.
const CANCEL_ALL_ORDERS: u8 = 6;
const CANCEL_ALL_ORDERS_WITH_FREE_FUNDS: u8 = 7;

/// The market's place among every instruction's accounts.
const MARKET_ACCOUNT: usize = 2;

const PROGRAMS: [Address; 1] = [PROGRAM_ID.to_bytes()];

/// Decodes top-level Phoenix v1 orders and cancels.
pub struct PhoenixOrders;

impl PendingDecoder for PhoenixOrders {
    fn label(&self) -> &str {
        "phoenix-orders"
    }

    fn programs(&self) -> &[Address] {
        &PROGRAMS
    }

    fn decode(&self, keys: &[Address], instruction: &CompiledInstruction) -> Option<Intent> {
        let index = *instruction.accounts.get(MARKET_ACCOUNT)?;
        let market = *keys.get(usize::from(index))?;
        let (&tag, packet) = instruction.data.split_first()?;
        let order = match tag {
            CANCEL_ALL_ORDERS | CANCEL_ALL_ORDERS_WITH_FREE_FUNDS => Order {
                // A cancel has no side; `Buy` is a placeholder the action
                // says to ignore.
                side: Side::Buy,
                price_ticks: None,
                size_lots: 0,
                action: OrderAction::CancelAll,
            },
            SWAP | SWAP_WITH_FREE_FUNDS => match packet_order(packet)? {
                order if order.action == OrderAction::Take => order,
                _ => return None,
            },
            PLACE_LIMIT_ORDER | PLACE_LIMIT_ORDER_WITH_FREE_FUNDS => packet_order(packet)?,
            _ => return None,
        };
        Some(Intent::BookOrder(BookOrder {
            venue: PROGRAMS[0],
            market,
            side: order.side,
            price_ticks: order.price_ticks,
            size_lots: order.size_lots,
            action: order.action,
        }))
    }
}

struct Order {
    side: Side,
    price_ticks: Option<u64>,
    size_lots: u64,
    action: OrderAction,
}

/// The order an order packet's leading fields describe.
fn packet_order(packet: &[u8]) -> Option<Order> {
    let side = match *packet.get(1)? {
        0 => Side::Buy,
        1 => Side::Sell,
        _ => return None,
    };
    let word = |at: usize| -> Option<u64> {
        Some(u64::from_le_bytes(packet.get(at..at + 8)?.try_into().ok()?))
    };
    match *packet.first()? {
        // Post-only, limit: price in ticks, then base lots.
        0 | 1 => Some(Order {
            side,
            price_ticks: Some(word(2)?),
            size_lots: word(10)?,
            action: OrderAction::Place,
        }),
        // Immediate-or-cancel: an optional price, then base lots.
        2 => {
            let (price_ticks, lots_at) = match *packet.get(2)? {
                0 => (None, 3),
                1 => (Some(word(3)?), 11),
                _ => return None,
            };
            Some(Order {
                side,
                price_ticks,
                size_lots: word(lots_at)?,
                action: OrderAction::Take,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use mtx_kit::protocols::phoenix::v1::{
        ix::{self, MarketKeys, OrderPacket},
        state::BookSide,
    };
    use solana_pubkey::Pubkey;

    use super::*;
    use crate::live::pending::amm::tests::compiled;

    fn market() -> MarketKeys {
        MarketKeys {
            market: Pubkey::new_unique(),
            base_mint: Pubkey::new_unique(),
            quote_mint: Pubkey::new_unique(),
            base_vault: Pubkey::new_unique(),
            quote_vault: Pubkey::new_unique(),
        }
    }

    /// What mtx's decoder reads of `instruction`.
    fn read(instruction: solana_transaction::Instruction) -> Option<BookOrder> {
        let transaction = compiled(&[instruction], 1, 1);
        match PhoenixOrders.decode(&transaction.account_keys, &transaction.instructions[0])? {
            Intent::BookOrder(order) => Some(order),
            _ => None,
        }
    }

    #[test]
    fn orders_decode_as_the_kit_encodes_them() {
        let keys = market();
        let trader = Pubkey::new_unique();
        let expect = |side, price_ticks, size_lots, action| BookOrder {
            venue: PROGRAM_ID.to_bytes(),
            market: keys.market.to_bytes(),
            side,
            price_ticks,
            size_lots,
            action,
        };
        let cases = [
            (
                ix::place_limit_order(
                    &keys,
                    &trader,
                    &OrderPacket::post_only(BookSide::Bid, 150, 4),
                ),
                expect(Side::Buy, Some(150), 4, OrderAction::Place),
            ),
            (
                ix::place_limit_order_with_free_funds(
                    &keys,
                    &trader,
                    &OrderPacket::limit(BookSide::Ask, 151, 5),
                ),
                expect(Side::Sell, Some(151), 5, OrderAction::Place),
            ),
            (
                ix::swap(
                    &keys,
                    &trader,
                    &OrderPacket::ioc(BookSide::Ask, Some(149), 6),
                ),
                expect(Side::Sell, Some(149), 6, OrderAction::Take),
            ),
            (
                ix::swap(&keys, &trader, &OrderPacket::ioc(BookSide::Bid, None, 7)),
                expect(Side::Buy, None, 7, OrderAction::Take),
            ),
            (
                ix::place_limit_order(
                    &keys,
                    &trader,
                    &OrderPacket::ioc(BookSide::Bid, Some(152), 8),
                ),
                expect(Side::Buy, Some(152), 8, OrderAction::Take),
            ),
        ];
        for (instruction, expected) in cases {
            assert_eq!(read(instruction), Some(expected));
        }
        let cancel = read(ix::cancel_all_orders(&keys, &trader)).expect("a cancel");
        assert_eq!(
            (cancel.market, cancel.action, cancel.size_lots),
            (keys.market.to_bytes(), OrderAction::CancelAll, 0)
        );
    }

    #[test]
    fn what_isnt_a_whole_order_is_ignored() {
        let keys = market();
        let trader = Pubkey::new_unique();
        let good = ix::place_limit_order(&keys, &trader, &OrderPacket::limit(BookSide::Bid, 1, 1));
        let mut truncated = good.clone();
        truncated.data.truncate(12);
        let mut bad_side = good.clone();
        bad_side.data[2] = 2;
        let mut bad_kind = good.clone();
        bad_kind.data[1] = 3;
        // A swap must be immediate-or-cancel.
        let resting_swap = ix::swap(&keys, &trader, &OrderPacket::limit(BookSide::Bid, 1, 1));
        let mut few_accounts = good.clone();
        few_accounts.accounts.truncate(2);
        let deposit = ix::deposit_funds(&keys, &trader, 1, 1);
        for ignored in [
            truncated,
            bad_side,
            bad_kind,
            resting_swap,
            few_accounts,
            deposit,
        ] {
            assert_eq!(read(ignored), None);
        }
    }
}
