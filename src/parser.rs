// src/parser.rs
//! Zero-copy decoding of NASDAQ TotalView-ITCH 5.0 messages.
//!
//! Two layers are offered:
//!
//! * [`Frames`] splits a raw byte stream (2-byte big-endian length prefix per
//!   message, as found in `.ITCH_50` files) into message slices.
//! * [`decode`] validates the type/length of one message slice and returns a
//!   typed [`Message`]. It never panics on malformed input.
//!
//! The individual `parse_*` functions are the unchecked fast path: they index
//! straight into the slice and panic if it is shorter than the message layout.

/// Length of the common ITCH 5.0 message header.
pub const HEADER_LEN: usize = 11;

/// Wire lengths (excluding the 2-byte frame prefix) of the supported messages.
pub mod msg_len {
    pub const STOCK_DIRECTORY: usize = 39;
    pub const SYSTEM_EVENT: usize = 12;
    pub const STOCK_TRADING_ACTION: usize = 25;
    pub const ADD_ORDER: usize = 36;
    pub const ADD_ORDER_MPID: usize = 40;
    pub const ORDER_EXECUTED: usize = 31;
    pub const ORDER_EXECUTED_WITH_PRICE: usize = 36;
    pub const ORDER_CANCEL: usize = 23;
    pub const ORDER_DELETE: usize = 19;
    pub const ORDER_REPLACE: usize = 35;
    pub const TRADE: usize = 44;
}

#[inline(always)]
fn be_u16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

#[inline(always)]
fn be_u32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

#[inline(always)]
fn be_u64(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().unwrap())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageHeader {
    pub msg_type: u8,
    pub stock_locate: u16,
    pub tracking_number: u16,
    pub timestamp_ns: u64,
}

/// Parses the standard 11-byte ITCH 5.0 message header.
/// Uses zero-copy bitwise operations.
#[inline(always)]
pub fn parse_header(bytes: &[u8]) -> MessageHeader {
    let timestamp_ns = u64::from_be_bytes([
        0, 0, bytes[5], bytes[6], bytes[7], bytes[8], bytes[9], bytes[10],
    ]);

    MessageHeader {
        msg_type: bytes[0],
        stock_locate: be_u16(bytes, 1),
        tracking_number: be_u16(bytes, 3),
        timestamp_ns,
    }
}

// ---------------------------------------------------------------------------
// Message structs
// ---------------------------------------------------------------------------

/// 'R' - Stock Directory. Maps a numeric stock locate to its ticker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StockDirectoryMessage {
    pub stock_locate: u16,
    pub stock: [u8; 8], // 8-byte, space padded ASCII ticker
}

/// 'S' - System Event. The event code marks a market-session transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemEventMessage {
    pub event_code: u8,
    pub timestamp_ns: u64,
}

/// 'H' - Stock Trading Action. Informational security trading state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StockTradingActionMessage {
    pub stock_locate: u16,
    pub stock: [u8; 8],
    pub trading_state: u8,
    pub reason: [u8; 4],
    pub timestamp_ns: u64,
}

/// 'A' - Add Order (no MPID) and 'F' - Add Order with MPID attribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddOrderMessage {
    pub stock_locate: u16,
    pub order_reference_number: u64,
    pub is_buy: bool,
    pub shares: u32,
    pub stock: [u8; 8],               // 8-byte ASCII ticker
    pub price: u32,                   // Implied 4 decimal places
    pub attribution: Option<[u8; 4]>, // Some(..) only for 'F' messages
}

/// 'D' - Order Delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrderDeletedMessage {
    pub order_reference_number: u64,
}

/// 'E' - Order Executed (at the resting order's price).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrderExecutedMessage {
    pub order_reference_number: u64,
    pub executed_shares: u32,
}

/// 'X' - Order Cancel (partial).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrderCancelMessage {
    pub order_reference_number: u64,
    pub canceled_shares: u32,
}

/// 'C' - Order Executed With Price.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrderExecutedWithPriceMessage {
    pub order_reference_number: u64,
    pub executed_shares: u32,
    pub printable: bool, // false => must not be reflected in time & sales / volume
    pub execution_price: u32,
}

/// 'U' - Order Replace. Atomically removes `original` and adds `new`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrderReplaceMessage {
    pub original_order_reference_number: u64,
    pub new_order_reference_number: u64,
    pub shares: u32,
    pub price: u32,
}

/// 'P' - Trade (non-cross). Executions against non-displayed orders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TradeMessage {
    pub stock_locate: u16,
    pub is_buy: bool,
    pub shares: u32,
    pub stock: [u8; 8],
    pub price: u32,
    pub match_number: u64,
}

/// A decoded ITCH 5.0 message of a type this crate understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message {
    StockDirectory(StockDirectoryMessage),
    SystemEvent(SystemEventMessage),
    StockTradingAction(StockTradingActionMessage),
    AddOrder(AddOrderMessage),
    OrderExecuted(OrderExecutedMessage),
    OrderExecutedWithPrice(OrderExecutedWithPriceMessage),
    OrderCancel(OrderCancelMessage),
    OrderDelete(OrderDeletedMessage),
    OrderReplace(OrderReplaceMessage),
    Trade(TradeMessage),
}

// ---------------------------------------------------------------------------
// Unchecked field extraction (callers guarantee the length)
// ---------------------------------------------------------------------------

/// Parses a 36-byte 'Add Order' (or 40-byte 'Add Order with MPID') message.
#[inline(always)]
pub fn parse_add_order(bytes: &[u8]) -> AddOrderMessage {
    let mut stock = [0u8; 8];
    stock.copy_from_slice(&bytes[24..32]);

    let attribution = if bytes.len() >= msg_len::ADD_ORDER_MPID {
        let mut mpid = [0u8; 4];
        mpid.copy_from_slice(&bytes[36..40]);
        Some(mpid)
    } else {
        None
    };

    AddOrderMessage {
        stock_locate: be_u16(bytes, 1),
        order_reference_number: be_u64(bytes, 11),
        is_buy: bytes[19] == b'B', // 'B' for Buy, 'S' for Sell
        shares: be_u32(bytes, 20),
        stock,
        price: be_u32(bytes, 32),
        attribution,
    }
}

/// Parses the 19-byte 'Order Delete' message
#[inline(always)]
pub fn parse_order_delete(bytes: &[u8]) -> OrderDeletedMessage {
    OrderDeletedMessage {
        order_reference_number: be_u64(bytes, 11),
    }
}

/// Parses the 31-byte 'Order Executed' message
#[inline(always)]
pub fn parse_order_execute(bytes: &[u8]) -> OrderExecutedMessage {
    OrderExecutedMessage {
        order_reference_number: be_u64(bytes, 11),
        executed_shares: be_u32(bytes, 19),
    }
}

/// Parses the 23-byte 'Order Cancel' message
#[inline(always)]
pub fn parse_order_cancel(bytes: &[u8]) -> OrderCancelMessage {
    OrderCancelMessage {
        order_reference_number: be_u64(bytes, 11),
        canceled_shares: be_u32(bytes, 19),
    }
}

/// Parses the 36-byte 'Order Executed With Price' message
#[inline(always)]
pub fn parse_order_execute_with_price(bytes: &[u8]) -> OrderExecutedWithPriceMessage {
    OrderExecutedWithPriceMessage {
        order_reference_number: be_u64(bytes, 11),
        executed_shares: be_u32(bytes, 19),
        // bytes 23..31 hold the match number
        printable: bytes[31] == b'Y',
        execution_price: be_u32(bytes, 32),
    }
}

/// Parses the 35-byte 'Order Replace' message
#[inline(always)]
pub fn parse_order_replace(bytes: &[u8]) -> OrderReplaceMessage {
    OrderReplaceMessage {
        original_order_reference_number: be_u64(bytes, 11),
        new_order_reference_number: be_u64(bytes, 19),
        shares: be_u32(bytes, 27),
        price: be_u32(bytes, 31),
    }
}

/// Parses the 44-byte non-cross 'Trade' message
#[inline(always)]
pub fn parse_trade(bytes: &[u8]) -> TradeMessage {
    let mut stock = [0u8; 8];
    stock.copy_from_slice(&bytes[24..32]);

    TradeMessage {
        stock_locate: be_u16(bytes, 1),
        // bytes 11..19 hold an order reference that is always zero
        is_buy: bytes[19] == b'B',
        shares: be_u32(bytes, 20),
        stock,
        price: be_u32(bytes, 32),
        match_number: be_u64(bytes, 36),
    }
}

/// Parses the 39-byte 'Stock Directory' message (only locate + ticker are kept)
#[inline(always)]
pub fn parse_stock_directory(bytes: &[u8]) -> StockDirectoryMessage {
    let mut stock = [0u8; 8];
    stock.copy_from_slice(&bytes[11..19]);

    StockDirectoryMessage {
        stock_locate: be_u16(bytes, 1),
        stock,
    }
}

/// Parses the 12-byte 'S' System Event message.
#[inline(always)]
pub fn parse_system_event(bytes: &[u8]) -> SystemEventMessage {
    SystemEventMessage {
        event_code: bytes[11],
        timestamp_ns: parse_header(bytes).timestamp_ns,
    }
}

/// Parses the 25-byte 'H' Stock Trading Action message.
#[inline(always)]
pub fn parse_stock_trading_action(bytes: &[u8]) -> StockTradingActionMessage {
    let mut stock = [0u8; 8];
    stock.copy_from_slice(&bytes[11..19]);
    let mut reason = [0u8; 4];
    reason.copy_from_slice(&bytes[21..25]);

    StockTradingActionMessage {
        stock_locate: be_u16(bytes, 1),
        stock,
        trading_state: bytes[19],
        reason,
        timestamp_ns: parse_header(bytes).timestamp_ns,
    }
}

/// Returns whether `msg_type` has a decoder in this crate.
pub fn supports_message_type(msg_type: u8) -> bool {
    matches!(
        msg_type,
        b'A' | b'C' | b'D' | b'E' | b'F' | b'H' | b'P' | b'R' | b'S' | b'U' | b'X'
    )
}

// ---------------------------------------------------------------------------
// Checked decoding
// ---------------------------------------------------------------------------

/// Decodes one message slice (without the 2-byte frame prefix).
///
/// Returns `None` for message types this crate does not model *and* for
/// supported types whose length does not match the specification, so a corrupt
/// frame can never cause an out-of-bounds read.
#[inline]
pub fn decode(msg: &[u8]) -> Option<Message> {
    let ty = *msg.first()?;
    Some(match (ty, msg.len()) {
        (b'A', msg_len::ADD_ORDER) | (b'F', msg_len::ADD_ORDER_MPID) => {
            Message::AddOrder(parse_add_order(msg))
        }
        (b'X', msg_len::ORDER_CANCEL) => Message::OrderCancel(parse_order_cancel(msg)),
        (b'D', msg_len::ORDER_DELETE) => Message::OrderDelete(parse_order_delete(msg)),
        (b'E', msg_len::ORDER_EXECUTED) => Message::OrderExecuted(parse_order_execute(msg)),
        (b'C', msg_len::ORDER_EXECUTED_WITH_PRICE) => {
            Message::OrderExecutedWithPrice(parse_order_execute_with_price(msg))
        }
        (b'U', msg_len::ORDER_REPLACE) => Message::OrderReplace(parse_order_replace(msg)),
        (b'P', msg_len::TRADE) => Message::Trade(parse_trade(msg)),
        (b'R', msg_len::STOCK_DIRECTORY) => Message::StockDirectory(parse_stock_directory(msg)),
        (b'S', msg_len::SYSTEM_EVENT) => Message::SystemEvent(parse_system_event(msg)),
        (b'H', msg_len::STOCK_TRADING_ACTION) => {
            Message::StockTradingAction(parse_stock_trading_action(msg))
        }
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Framing
// ---------------------------------------------------------------------------

/// Iterator over length-prefixed ITCH frames in a byte slice.
///
/// Iteration stops at the first incomplete frame; [`Frames::truncated`] then
/// reports `true` so callers can tell a clean EOF from a cut-off file.
pub struct Frames<'a> {
    data: &'a [u8],
    offset: usize,
    truncated: bool,
}

impl<'a> Frames<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            offset: 0,
            truncated: false,
        }
    }

    /// True if iteration ended because the data stopped mid-frame.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Number of bytes consumed so far.
    pub fn offset(&self) -> usize {
        self.offset
    }
}

impl<'a> Iterator for Frames<'a> {
    type Item = &'a [u8];

    #[inline]
    fn next(&mut self) -> Option<&'a [u8]> {
        let rest = &self.data[self.offset..];
        if rest.is_empty() {
            return None;
        }
        if rest.len() < 2 {
            self.truncated = true;
            return None;
        }
        let len = be_u16(rest, 0) as usize;
        if rest.len() < 2 + len {
            self.truncated = true;
            return None;
        }
        self.offset += 2 + len;
        Some(&rest[2..2 + len])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::encode;

    fn sample_messages() -> Vec<Message> {
        vec![
            Message::StockDirectory(StockDirectoryMessage {
                stock_locate: 7,
                stock: *b"AAPL    ",
            }),
            Message::SystemEvent(SystemEventMessage {
                event_code: b'Q',
                timestamp_ns: 34_200_000_000_123,
            }),
            Message::StockTradingAction(StockTradingActionMessage {
                stock_locate: 7,
                stock: *b"AAPL    ",
                trading_state: b'H',
                reason: *b"NEWS",
                timestamp_ns: 34_200_000_000_123,
            }),
            Message::AddOrder(AddOrderMessage {
                stock_locate: 7,
                order_reference_number: 0x0102_0304_0506_0708,
                is_buy: true,
                shares: 500,
                stock: *b"AAPL    ",
                price: 1_234_500,
                attribution: None,
            }),
            Message::AddOrder(AddOrderMessage {
                stock_locate: 7,
                order_reference_number: 42,
                is_buy: false,
                shares: 100,
                stock: *b"AAPL    ",
                price: 1_234_600,
                attribution: Some(*b"GSCO"),
            }),
            Message::OrderExecuted(OrderExecutedMessage {
                order_reference_number: 42,
                executed_shares: 10,
            }),
            Message::OrderExecutedWithPrice(OrderExecutedWithPriceMessage {
                order_reference_number: 42,
                executed_shares: 20,
                printable: true,
                execution_price: 1_234_650,
            }),
            Message::OrderCancel(OrderCancelMessage {
                order_reference_number: 42,
                canceled_shares: 5,
            }),
            Message::OrderDelete(OrderDeletedMessage {
                order_reference_number: 42,
            }),
            Message::OrderReplace(OrderReplaceMessage {
                original_order_reference_number: 42,
                new_order_reference_number: 43,
                shares: 300,
                price: 1_234_000,
            }),
            Message::Trade(TradeMessage {
                stock_locate: 7,
                is_buy: false,
                shares: 250,
                stock: *b"AAPL    ",
                price: 1_234_560,
                match_number: 99,
            }),
        ]
    }

    #[test]
    fn encode_decode_roundtrip() {
        for msg in sample_messages() {
            let mut buf = Vec::new();
            encode(&mut buf, 34_200_000_000_123, &msg);
            let frame = Frames::new(&buf).next().unwrap();
            let decoded = decode(frame).expect("decodes");
            // Messages without a locate on the wire decode with locate 0 context only,
            // but none of their struct fields depend on it.
            assert_eq!(decoded, msg);
        }
    }

    #[test]
    fn header_fields_are_big_endian() {
        let bytes = [b'A', 0x01, 0x02, 0x03, 0x04, 0, 0, 0, 0, 0x01, 0x00];
        let h = parse_header(&bytes);
        assert_eq!(h.msg_type, b'A');
        assert_eq!(h.stock_locate, 0x0102);
        assert_eq!(h.tracking_number, 0x0304);
        assert_eq!(h.timestamp_ns, 256);
    }

    #[test]
    fn decode_rejects_wrong_length_and_unknown_types() {
        assert!(decode(&[]).is_none());
        assert!(decode(&[b'A'; 35]).is_none());
        assert!(decode(&[b'A'; 37]).is_none());
        assert!(decode(&[b'D'; 20]).is_none());
        assert!(decode(&[b'S'; 11]).is_none());
        assert!(decode(&[b'H'; 24]).is_none());
        assert!(decode(&[b'A'; 36]).is_some());
        assert!(supports_message_type(b'S'));
        assert!(!supports_message_type(b'Q'));
    }

    #[test]
    fn frames_detect_truncation() {
        let mut buf = Vec::new();
        encode(
            &mut buf,
            1,
            &Message::OrderDelete(OrderDeletedMessage {
                order_reference_number: 1,
            }),
        );
        let full = buf.len();

        let mut frames = Frames::new(&buf);
        assert!(frames.next().is_some());
        assert!(frames.next().is_none());
        assert!(!frames.truncated());
        assert_eq!(frames.offset(), full);

        let cut = &buf[..full - 1];
        let mut frames = Frames::new(cut);
        assert!(frames.next().is_none());
        assert!(frames.truncated());

        let lone_byte = &buf[..1];
        let mut frames = Frames::new(lone_byte);
        assert!(frames.next().is_none());
        assert!(frames.truncated());
    }
}
