// src/engine.rs
//! Drives a [`LimitOrderBook`] from a raw ITCH 5.0 byte stream.

use crate::book::{LimitOrderBook, Order};
use crate::parser::{decode, supports_message_type, Frames, Message};

/// Counters describing one replay run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayStats {
    /// Every frame seen, including ones we do not model.
    pub messages: u64,
    pub stock_directory: u64,
    pub system_events: u64,
    pub trading_actions: u64,
    pub add_orders: u64,
    pub cancel_orders: u64,
    pub delete_orders: u64,
    pub execute_orders: u64,
    pub replace_orders: u64,
    pub trades: u64,
    /// Frames whose type is not modeled or whose supported type has an invalid length.
    pub ignored: u64,
    /// Frames whose type is decoded by this crate but whose wire length is invalid.
    pub malformed_messages: u64,
    /// Count of frames for each byte-valued message type.
    pub message_type_counts: [u64; 256],
    /// Most recent system event code, if any.
    pub last_system_event: Option<u8>,
    /// Timestamp of the most recent system event, in nanoseconds since midnight.
    pub last_system_event_timestamp_ns: Option<u64>,
    /// Modify/cancel/execute messages naming an order that is not on the book.
    pub unknown_order_refs: u64,
    /// True if the data ended in the middle of a frame.
    pub truncated: bool,
}

impl Default for ReplayStats {
    fn default() -> Self {
        Self {
            messages: 0,
            stock_directory: 0,
            system_events: 0,
            trading_actions: 0,
            add_orders: 0,
            cancel_orders: 0,
            delete_orders: 0,
            execute_orders: 0,
            replace_orders: 0,
            trades: 0,
            ignored: 0,
            malformed_messages: 0,
            message_type_counts: [0; 256],
            last_system_event: None,
            last_system_event_timestamp_ns: None,
            unknown_order_refs: 0,
            truncated: false,
        }
    }
}

/// Replays a whole ITCH buffer into `book`.
pub fn replay(data: &[u8], book: &mut LimitOrderBook) -> ReplayStats {
    replay_with_progress(data, book, u64::MAX, |_| {})
}

/// Like [`replay`], but calls `on_progress` every `every` messages.
pub fn replay_with_progress<F>(
    data: &[u8],
    book: &mut LimitOrderBook,
    every: u64,
    mut on_progress: F,
) -> ReplayStats
where
    F: FnMut(&ReplayStats),
{
    let mut stats = ReplayStats::default();
    let mut frames = Frames::new(data);
    let mut next_report = every;

    for frame in &mut frames {
        stats.messages += 1;
        if let Some(&msg_type) = frame.first() {
            stats.message_type_counts[msg_type as usize] += 1;
        }

        match decode(frame) {
            Some(Message::AddOrder(m)) => {
                book.set_stock(m.stock_locate, m.stock);
                book.process_add_order(Order {
                    order_reference_number: m.order_reference_number,
                    shares: m.shares,
                    price: m.price,
                    is_buy: m.is_buy,
                    stock_locate: m.stock_locate,
                });
                stats.add_orders += 1;
            }
            Some(Message::OrderCancel(m)) => {
                if !book.process_cancel_order(m.order_reference_number, m.canceled_shares) {
                    stats.unknown_order_refs += 1;
                }
                stats.cancel_orders += 1;
            }
            Some(Message::OrderDelete(m)) => {
                if !book.process_delete_order(m.order_reference_number) {
                    stats.unknown_order_refs += 1;
                }
                stats.delete_orders += 1;
            }
            Some(Message::OrderExecuted(m)) => {
                if !book.process_execute_order(m.order_reference_number, m.executed_shares) {
                    stats.unknown_order_refs += 1;
                }
                stats.execute_orders += 1;
            }
            Some(Message::OrderExecutedWithPrice(m)) => {
                if !book.process_execute_order_with_price(
                    m.order_reference_number,
                    m.executed_shares,
                    m.execution_price,
                    m.printable,
                ) {
                    stats.unknown_order_refs += 1;
                }
                stats.execute_orders += 1;
            }
            Some(Message::OrderReplace(m)) => {
                if !book.process_replace_order(
                    m.original_order_reference_number,
                    m.new_order_reference_number,
                    m.shares,
                    m.price,
                ) {
                    stats.unknown_order_refs += 1;
                }
                stats.replace_orders += 1;
            }
            Some(Message::Trade(m)) => {
                book.set_stock(m.stock_locate, m.stock);
                book.process_trade(m.stock_locate, m.price, m.shares);
                stats.trades += 1;
            }
            Some(Message::StockDirectory(m)) => {
                book.set_stock(m.stock_locate, m.stock);
                stats.stock_directory += 1;
            }
            Some(Message::SystemEvent(m)) => {
                stats.system_events += 1;
                stats.last_system_event = Some(m.event_code);
                stats.last_system_event_timestamp_ns = Some(m.timestamp_ns);
            }
            Some(Message::StockTradingAction(m)) => {
                book.set_stock(m.stock_locate, m.stock);
                book.set_trading_status(m.stock_locate, m.trading_state, m.reason, m.timestamp_ns);
                stats.trading_actions += 1;
            }
            None => {
                stats.ignored += 1;
                if frame
                    .first()
                    .is_none_or(|msg_type| supports_message_type(*msg_type))
                {
                    stats.malformed_messages += 1;
                }
            }
        }

        if stats.messages >= next_report {
            on_progress(&stats);
            next_report = next_report.saturating_add(every);
        }
    }

    stats.truncated = frames.truncated();
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::*;
    use crate::synth::{encode, generate, SYMBOLS};

    #[test]
    fn end_to_end_matches_independent_model() {
        let mut data = Vec::new();
        let summary = generate(&mut data, 200_000, 0xC0FFEE).unwrap();

        let mut book = LimitOrderBook::new();
        let stats = replay(&data, &mut book);

        assert!(!stats.truncated);
        assert_eq!(stats.messages, summary.messages);
        assert_eq!(stats.unknown_order_refs, 0);
        assert_eq!(stats.ignored, 0);
        assert_eq!(stats.stock_directory as usize, SYMBOLS.len());

        // The generator tracks the live set on its own; the book must agree.
        assert_eq!(book.resting_orders.len() as u64, summary.live_orders);
        assert_eq!(book.total_buy_shares, summary.live_buy_shares);
        assert_eq!(book.total_sell_shares, summary.live_sell_shares);
        book.verify().unwrap();

        // Every symbol should have been named and the ladders must never be crossed.
        assert_eq!(book.symbols().count(), SYMBOLS.len());
        for (_, sym) in book.symbols() {
            assert!(!sym.symbol().is_empty());
            assert!(
                sym.spread().is_none_or(|s| s > 0),
                "crossed book for {}",
                sym.symbol()
            );
        }
    }

    #[test]
    fn generator_is_deterministic() {
        let (mut a, mut b) = (Vec::new(), Vec::new());
        generate(&mut a, 5_000, 7).unwrap();
        generate(&mut b, 5_000, 7).unwrap();
        assert_eq!(a, b);
        let mut c = Vec::new();
        generate(&mut c, 5_000, 8).unwrap();
        assert_ne!(a, c);
    }

    #[test]
    fn truncated_stream_is_reported_not_misparsed() {
        let mut data = Vec::new();
        generate(&mut data, 1_000, 1).unwrap();
        let cut = &data[..data.len() - 3];

        let mut book = LimitOrderBook::new();
        let stats = replay(cut, &mut book);
        assert!(stats.truncated);
        assert_eq!(stats.messages, 999);
    }

    #[test]
    fn unknown_and_unsupported_messages_are_counted() {
        let mut data = Vec::new();
        encode(
            &mut data,
            1,
            &Message::OrderDelete(OrderDeletedMessage {
                order_reference_number: 404,
            }),
        );
        // A 12-byte System Event ('S') frame.
        data.extend_from_slice(&[0, 12, b'S', 0, 0, 0, 0, 0, 0, 0, 0, 0, b'O', 0]);
        let mut book = LimitOrderBook::new();
        let stats = replay(&data, &mut book);
        assert_eq!(stats.messages, 2);
        assert_eq!(stats.delete_orders, 1);
        assert_eq!(stats.unknown_order_refs, 1);
        assert_eq!(stats.system_events, 1);
        assert_eq!(stats.ignored, 0);
        assert!(!stats.truncated);
    }

    #[test]
    fn progress_callback_fires_on_schedule() {
        let mut data = Vec::new();
        generate(&mut data, 1_000, 3).unwrap();
        let mut seen = Vec::new();
        let mut book = LimitOrderBook::new();
        replay_with_progress(&data, &mut book, 250, |s| seen.push(s.messages));
        assert_eq!(seen, vec![250, 500, 750, 1_000]);
    }

    #[test]
    fn status_messages_and_malformed_types_are_audited() {
        let mut data = Vec::new();
        encode(
            &mut data,
            1,
            &Message::SystemEvent(SystemEventMessage {
                event_code: b'Q',
                timestamp_ns: 1,
            }),
        );
        encode(
            &mut data,
            2,
            &Message::StockTradingAction(StockTradingActionMessage {
                stock_locate: 3,
                stock: *b"MSFT    ",
                trading_state: b'H',
                reason: *b"NEWS",
                timestamp_ns: 2,
            }),
        );
        data.extend_from_slice(&[0, 11, b'A', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        data.extend_from_slice(&[0, 12, b'Z', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);

        let mut book = LimitOrderBook::new();
        let stats = replay(&data, &mut book);

        assert_eq!(stats.system_events, 1);
        assert_eq!(stats.last_system_event, Some(b'Q'));
        assert_eq!(stats.last_system_event_timestamp_ns, Some(1));
        assert_eq!(stats.trading_actions, 1);
        assert_eq!(stats.malformed_messages, 1);
        assert_eq!(stats.ignored, 2);
        assert_eq!(stats.message_type_counts[b'S' as usize], 1);
        assert_eq!(stats.message_type_counts[b'H' as usize], 1);
        assert_eq!(stats.message_type_counts[b'A' as usize], 1);
        assert_eq!(stats.message_type_counts[b'Z' as usize], 1);
        let symbol = book.symbol(3).unwrap();
        assert_eq!(symbol.symbol(), "MSFT");
        assert_eq!(symbol.trading_state, Some(b'H'));
        assert_eq!(symbol.trading_reason, *b"NEWS");
        assert_eq!(symbol.trading_status_timestamp_ns, Some(2));
        book.verify().unwrap();
    }
}
