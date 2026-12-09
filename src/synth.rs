// src/synth.rs
//! Synthetic ITCH 5.0 stream generation.
//!
//! Lets you exercise the parser, tests and benchmarks without a multi-gigabyte
//! NASDAQ sample. The generator keeps its own model of the live order set, so
//! every message it emits is valid and the final state is known independently
//! of [`LimitOrderBook`](crate::book::LimitOrderBook).

use std::io::{self, Write};

use crate::parser::*;

/// Tickers used by the generator (locates are `index + 1`).
pub const SYMBOLS: [&str; 16] = [
    "AAPL", "MSFT", "NVDA", "AMZN", "GOOG", "META", "TSLA", "AMD", "INTC", "NFLX", "ORCL", "CSCO",
    "ADBE", "QCOM", "PYPL", "COST",
];

/// Pads a ticker to the 8-byte space-padded wire format.
pub fn pad_ticker(name: &str) -> [u8; 8] {
    let mut out = [b' '; 8];
    let bytes = name.as_bytes();
    let n = bytes.len().min(8);
    out[..n].copy_from_slice(&bytes[..n]);
    out
}

#[inline]
fn put_header(out: &mut Vec<u8>, ty: u8, locate: u16, ts_ns: u64) {
    out.push(ty);
    out.extend_from_slice(&locate.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // tracking number
    out.extend_from_slice(&ts_ns.to_be_bytes()[2..]); // 48-bit timestamp
}

/// Appends `msg` to `out` as a length-prefixed frame.
///
/// Messages that carry no stock locate on our structs (executes, cancels,
/// deletes, replaces) are written with locate 0; the book resolves the symbol
/// from the resting order instead.
pub fn encode(out: &mut Vec<u8>, ts_ns: u64, msg: &Message) {
    let start = out.len();
    out.extend_from_slice(&[0, 0]); // length placeholder

    match msg {
        Message::StockDirectory(m) => {
            put_header(out, b'R', m.stock_locate, ts_ns);
            out.extend_from_slice(&m.stock);
            let mut tail = [b' '; msg_len::STOCK_DIRECTORY - HEADER_LEN - 8];
            tail[0] = b'Q'; // market category
            tail[1] = b'N'; // financial status: normal
            out.extend_from_slice(&tail);
        }
        Message::SystemEvent(m) => {
            put_header(out, b'S', 0, ts_ns);
            out.push(m.event_code);
        }
        Message::StockTradingAction(m) => {
            put_header(out, b'H', m.stock_locate, ts_ns);
            out.extend_from_slice(&m.stock);
            out.push(m.trading_state);
            out.push(0);
            out.extend_from_slice(&m.reason);
        }
        Message::AddOrder(m) => {
            let ty = if m.attribution.is_some() { b'F' } else { b'A' };
            put_header(out, ty, m.stock_locate, ts_ns);
            out.extend_from_slice(&m.order_reference_number.to_be_bytes());
            out.push(if m.is_buy { b'B' } else { b'S' });
            out.extend_from_slice(&m.shares.to_be_bytes());
            out.extend_from_slice(&m.stock);
            out.extend_from_slice(&m.price.to_be_bytes());
            if let Some(mpid) = m.attribution {
                out.extend_from_slice(&mpid);
            }
        }
        Message::OrderExecuted(m) => {
            put_header(out, b'E', 0, ts_ns);
            out.extend_from_slice(&m.order_reference_number.to_be_bytes());
            out.extend_from_slice(&m.executed_shares.to_be_bytes());
            out.extend_from_slice(&0u64.to_be_bytes()); // match number
        }
        Message::OrderExecutedWithPrice(m) => {
            put_header(out, b'C', 0, ts_ns);
            out.extend_from_slice(&m.order_reference_number.to_be_bytes());
            out.extend_from_slice(&m.executed_shares.to_be_bytes());
            out.extend_from_slice(&0u64.to_be_bytes()); // match number
            out.push(if m.printable { b'Y' } else { b'N' });
            out.extend_from_slice(&m.execution_price.to_be_bytes());
        }
        Message::OrderCancel(m) => {
            put_header(out, b'X', 0, ts_ns);
            out.extend_from_slice(&m.order_reference_number.to_be_bytes());
            out.extend_from_slice(&m.canceled_shares.to_be_bytes());
        }
        Message::OrderDelete(m) => {
            put_header(out, b'D', 0, ts_ns);
            out.extend_from_slice(&m.order_reference_number.to_be_bytes());
        }
        Message::OrderReplace(m) => {
            put_header(out, b'U', 0, ts_ns);
            out.extend_from_slice(&m.original_order_reference_number.to_be_bytes());
            out.extend_from_slice(&m.new_order_reference_number.to_be_bytes());
            out.extend_from_slice(&m.shares.to_be_bytes());
            out.extend_from_slice(&m.price.to_be_bytes());
        }
        Message::Trade(m) => {
            put_header(out, b'P', m.stock_locate, ts_ns);
            out.extend_from_slice(&0u64.to_be_bytes()); // order reference (always 0)
            out.push(if m.is_buy { b'B' } else { b'S' });
            out.extend_from_slice(&m.shares.to_be_bytes());
            out.extend_from_slice(&m.stock);
            out.extend_from_slice(&m.price.to_be_bytes());
            out.extend_from_slice(&m.match_number.to_be_bytes());
        }
    }

    let len = (out.len() - start - 2) as u16;
    out[start..start + 2].copy_from_slice(&len.to_be_bytes());
}

/// What the generator's own model says the book should look like at the end.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct GenSummary {
    pub messages: u64,
    pub live_orders: u64,
    pub live_buy_shares: u64,
    pub live_sell_shares: u64,
}

/// xorshift64*: tiny, fast and fully deterministic for a given seed.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 11) % n
    }
}

struct Live {
    reference: u64,
    locate: u16,
    is_buy: bool,
    shares: u32,
    price: u32,
}

/// Quote around a per-symbol base price: bids sit below it and asks above it,
/// so the generated book is never crossed. Prices are in 1/10_000 dollars,
/// on a one-cent tick.
fn pick_price(rng: &mut Rng, locate: u16, is_buy: bool) -> u32 {
    let base = 50_0000 + locate as u32 * 5_0000;
    let away = 100 * (1 + rng.below(20) as u32);
    if is_buy {
        base - away
    } else {
        base + away
    }
}

/// Writes `messages` valid ITCH frames (stock directory first, then a random
/// mix of adds, cancels, deletes, executions, replaces and trades).
pub fn generate<W: Write>(w: &mut W, messages: u64, seed: u64) -> io::Result<GenSummary> {
    let mut rng = Rng::new(seed);
    let mut buf: Vec<u8> = Vec::with_capacity(1 << 20);
    let mut live: Vec<Live> = Vec::new();
    let mut ts: u64 = 34_200_000_000_000; // 09:30:00 in ns since midnight
    let mut next_ref: u64 = 1;
    let mut count: u64 = 0;

    for (i, name) in SYMBOLS.iter().enumerate() {
        if count >= messages {
            break;
        }
        encode(
            &mut buf,
            ts,
            &Message::StockDirectory(StockDirectoryMessage {
                stock_locate: i as u16 + 1,
                stock: pad_ticker(name),
            }),
        );
        count += 1;
    }

    while count < messages {
        ts += 1 + rng.below(50_000);
        let roll = rng.below(100);

        let msg = if live.is_empty() || roll < 42 {
            let locate = 1 + rng.below(SYMBOLS.len() as u64) as u16;
            let is_buy = rng.below(2) == 0;
            let shares = 100 * (1 + rng.below(10) as u32);
            let price = pick_price(&mut rng, locate, is_buy);
            let reference = next_ref;
            next_ref += 1;
            live.push(Live {
                reference,
                locate,
                is_buy,
                shares,
                price,
            });
            Message::AddOrder(AddOrderMessage {
                stock_locate: locate,
                order_reference_number: reference,
                is_buy,
                shares,
                stock: pad_ticker(SYMBOLS[locate as usize - 1]),
                price,
                attribution: if rng.below(10) == 0 {
                    Some(*b"SYNT")
                } else {
                    None
                },
            })
        } else {
            let idx = rng.below(live.len() as u64) as usize;
            match roll {
                42..=59 => {
                    let o = live.swap_remove(idx);
                    Message::OrderDelete(OrderDeletedMessage {
                        order_reference_number: o.reference,
                    })
                }
                60..=69 => {
                    let amount = 1 + rng.below(live[idx].shares as u64) as u32;
                    let reference = live[idx].reference;
                    take(&mut live, idx, amount);
                    Message::OrderCancel(OrderCancelMessage {
                        order_reference_number: reference,
                        canceled_shares: amount,
                    })
                }
                70..=79 => {
                    let amount = 1 + rng.below(live[idx].shares as u64) as u32;
                    let reference = live[idx].reference;
                    take(&mut live, idx, amount);
                    Message::OrderExecuted(OrderExecutedMessage {
                        order_reference_number: reference,
                        executed_shares: amount,
                    })
                }
                80..=86 => {
                    let amount = 1 + rng.below(live[idx].shares as u64) as u32;
                    let reference = live[idx].reference;
                    let price = live[idx].price;
                    take(&mut live, idx, amount);
                    Message::OrderExecutedWithPrice(OrderExecutedWithPriceMessage {
                        order_reference_number: reference,
                        executed_shares: amount,
                        printable: rng.below(10) != 0,
                        execution_price: price,
                    })
                }
                87..=94 => {
                    let old = &live[idx];
                    let (locate, is_buy, original) = (old.locate, old.is_buy, old.reference);
                    let shares = 100 * (1 + rng.below(10) as u32);
                    let price = pick_price(&mut rng, locate, is_buy);
                    let reference = next_ref;
                    next_ref += 1;
                    live[idx] = Live {
                        reference,
                        locate,
                        is_buy,
                        shares,
                        price,
                    };
                    Message::OrderReplace(OrderReplaceMessage {
                        original_order_reference_number: original,
                        new_order_reference_number: reference,
                        shares,
                        price,
                    })
                }
                _ => {
                    let locate = 1 + rng.below(SYMBOLS.len() as u64) as u16;
                    Message::Trade(TradeMessage {
                        stock_locate: locate,
                        is_buy: rng.below(2) == 0,
                        shares: 100 * (1 + rng.below(5) as u32),
                        stock: pad_ticker(SYMBOLS[locate as usize - 1]),
                        price: 50_0000 + locate as u32 * 5_0000,
                        match_number: count,
                    })
                }
            }
        };

        encode(&mut buf, ts, &msg);
        count += 1;

        if buf.len() >= (1 << 20) - 128 {
            w.write_all(&buf)?;
            buf.clear();
        }
    }

    w.write_all(&buf)?;

    let mut summary = GenSummary {
        messages: count,
        live_orders: live.len() as u64,
        ..GenSummary::default()
    };
    for o in &live {
        if o.is_buy {
            summary.live_buy_shares += o.shares as u64;
        } else {
            summary.live_sell_shares += o.shares as u64;
        }
    }
    Ok(summary)
}

/// Removes `amount` shares from `live[idx]`, dropping the order when empty.
fn take(live: &mut Vec<Live>, idx: usize, amount: u32) {
    if amount >= live[idx].shares {
        live.swap_remove(idx);
    } else {
        live[idx].shares -= amount;
    }
}
