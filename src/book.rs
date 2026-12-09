// src/book.rs
//! Limit order book reconstruction.
//!
//! One global map of resting orders (keyed by ITCH order reference number)
//! plus a price-level ladder per symbol (keyed by stock locate), so best
//! bid/offer and depth queries are cheap while every update stays O(log levels).

use std::collections::{BTreeMap, HashMap};

use crate::fasthash::IdHashMap;

/// Capacity used by [`LimitOrderBook::new`]. Real full-day files should use
/// [`LimitOrderBook::with_capacity`] with a figure in the millions.
pub const DEFAULT_CAPACITY: usize = 1 << 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Order {
    pub order_reference_number: u64,
    pub shares: u32,
    pub price: u32,
    pub is_buy: bool,
    pub stock_locate: u16,
}

/// Aggregate liquidity at one price.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Level {
    pub shares: u64,
    pub orders: u32,
}

/// Executed-volume statistics for one symbol.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SymbolStats {
    pub adds: u64,
    /// Printable executions (E, C) and non-cross trades (P).
    pub trades: u64,
    pub traded_shares: u64,
    /// Sum of `price * shares`, in 1/10_000 dollars.
    pub notional: u128,
}

impl SymbolStats {
    /// Volume-weighted average price in dollars, if anything traded.
    pub fn vwap(&self) -> Option<f64> {
        if self.traded_shares == 0 {
            None
        } else {
            Some(self.notional as f64 / self.traded_shares as f64 / 10_000.0)
        }
    }
}

/// Price ladder and statistics for a single symbol.
#[derive(Debug, Default)]
pub struct SymbolBook {
    pub stock: [u8; 8],
    /// Most recent ITCH Stock Trading Action state, if observed.
    pub trading_state: Option<u8>,
    /// Reason associated with the most recent trading state.
    pub trading_reason: [u8; 4],
    /// Timestamp of the most recent trading state, in nanoseconds since midnight.
    pub trading_status_timestamp_ns: Option<u64>,
    pub bids: BTreeMap<u32, Level>,
    pub asks: BTreeMap<u32, Level>,
    pub stats: SymbolStats,
}

impl SymbolBook {
    /// Ticker with the space/NUL padding removed (empty if no directory entry was seen).
    pub fn symbol(&self) -> &str {
        std::str::from_utf8(&self.stock)
            .unwrap_or("")
            .trim_end_matches([' ', '\0'])
    }

    pub fn best_bid(&self) -> Option<(u32, Level)> {
        self.bids.iter().next_back().map(|(p, l)| (*p, *l))
    }

    pub fn best_ask(&self) -> Option<(u32, Level)> {
        self.asks.iter().next().map(|(p, l)| (*p, *l))
    }

    /// Best ask minus best bid in price units; negative means a crossed book.
    pub fn spread(&self) -> Option<i64> {
        Some(self.best_ask()?.0 as i64 - self.best_bid()?.0 as i64)
    }

    /// Up to `n` price levels of one side, best price first.
    pub fn depth(&self, is_buy: bool, n: usize) -> Vec<(u32, Level)> {
        if is_buy {
            self.bids
                .iter()
                .rev()
                .take(n)
                .map(|(p, l)| (*p, *l))
                .collect()
        } else {
            self.asks.iter().take(n).map(|(p, l)| (*p, *l)).collect()
        }
    }

    fn side_mut(&mut self, is_buy: bool) -> &mut BTreeMap<u32, Level> {
        if is_buy {
            &mut self.bids
        } else {
            &mut self.asks
        }
    }

    fn is_active(&self) -> bool {
        self.stock != [0u8; 8]
            || self.trading_state.is_some()
            || self.stats.adds > 0
            || self.stats.trades > 0
    }
}

pub struct LimitOrderBook {
    pub resting_orders: IdHashMap<u64, Order>,
    /// Shares currently resting on the bid side (decreases on fills and cancels).
    pub total_buy_shares: u64,
    /// Shares currently resting on the ask side (decreases on fills and cancels).
    pub total_sell_shares: u64,
    symbols: Vec<SymbolBook>,
}

impl Default for LimitOrderBook {
    fn default() -> Self {
        Self::new()
    }
}

impl LimitOrderBook {
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_CAPACITY)
    }

    pub fn with_capacity(orders: usize) -> Self {
        Self {
            // Pre-allocate memory so we don't trigger slow reallocations on the hot path
            resting_orders: IdHashMap::with_capacity_and_hasher(orders, Default::default()),
            total_buy_shares: 0,
            total_sell_shares: 0,
            symbols: Vec::new(),
        }
    }

    // ----- queries ---------------------------------------------------------

    pub fn symbol(&self, locate: u16) -> Option<&SymbolBook> {
        self.symbols.get(locate as usize)
    }

    /// All symbols that have a directory entry or any order activity.
    pub fn symbols(&self) -> impl Iterator<Item = (u16, &SymbolBook)> {
        self.symbols
            .iter()
            .enumerate()
            .filter(|(_, s)| s.is_active())
            .map(|(i, s)| (i as u16, s))
    }

    pub fn find_symbol(&self, ticker: &str) -> Option<(u16, &SymbolBook)> {
        self.symbols()
            .find(|(_, s)| s.symbol().eq_ignore_ascii_case(ticker))
    }

    // ----- updates ---------------------------------------------------------

    /// Records the ticker for a stock locate (ITCH 'R' message).
    pub fn set_stock(&mut self, locate: u16, stock: [u8; 8]) {
        self.symbol_mut(locate).stock = stock;
    }

    /// Records the latest ITCH Stock Trading Action for a stock locate.
    pub fn set_trading_status(
        &mut self,
        locate: u16,
        state: u8,
        reason: [u8; 4],
        timestamp_ns: u64,
    ) {
        let symbol = self.symbol_mut(locate);
        symbol.trading_state = Some(state);
        symbol.trading_reason = reason;
        symbol.trading_status_timestamp_ns = Some(timestamp_ns);
    }

    pub fn process_add_order(&mut self, order: Order) {
        if let Some(stale) = self
            .resting_orders
            .insert(order.order_reference_number, order)
        {
            // A reused reference number: unwind the stale order so level and
            // share counters cannot drift.
            self.apply_remove(&stale, stale.shares, true);
        }
        self.apply_add(&order);
    }

    /// Full cancel. Returns `false` if the order reference is unknown.
    pub fn process_delete_order(&mut self, order_ref: u64) -> bool {
        match self.resting_orders.remove(&order_ref) {
            Some(order) => {
                self.apply_remove(&order, order.shares, true);
                true
            }
            None => false,
        }
    }

    /// Partial cancel. Returns `false` if the order reference is unknown.
    pub fn process_cancel_order(&mut self, order_ref: u64, canceled_shares: u32) -> bool {
        self.reduce(order_ref, canceled_shares).is_some()
    }

    /// Execution at the resting order's own price. Returns `false` if unknown.
    pub fn process_execute_order(&mut self, order_ref: u64, executed_shares: u32) -> bool {
        match self.reduce(order_ref, executed_shares) {
            Some((order, filled)) => {
                self.record_trade(order.stock_locate, order.price, filled);
                true
            }
            None => false,
        }
    }

    /// Execution at an explicit price. A non-printable execution still removes
    /// liquidity from the book but is excluded from volume statistics.
    pub fn process_execute_order_with_price(
        &mut self,
        order_ref: u64,
        executed_shares: u32,
        price: u32,
        printable: bool,
    ) -> bool {
        match self.reduce(order_ref, executed_shares) {
            Some((order, filled)) => {
                if printable {
                    self.record_trade(order.stock_locate, price, filled);
                }
                true
            }
            None => false,
        }
    }

    /// Atomic replace: the new order keeps the side and symbol of the old one
    /// but loses time priority (it is a brand-new reference number).
    /// Returns `false` if the original reference is unknown.
    pub fn process_replace_order(
        &mut self,
        original_ref: u64,
        new_ref: u64,
        shares: u32,
        price: u32,
    ) -> bool {
        let Some(old) = self.resting_orders.remove(&original_ref) else {
            return false;
        };
        self.apply_remove(&old, old.shares, true);
        self.process_add_order(Order {
            order_reference_number: new_ref,
            shares,
            price,
            is_buy: old.is_buy,
            stock_locate: old.stock_locate,
        });
        true
    }

    /// Non-cross trade against hidden liquidity: counts toward volume only.
    pub fn process_trade(&mut self, locate: u16, price: u32, shares: u32) {
        self.record_trade(locate, price, shares);
    }

    // ----- internals -------------------------------------------------------

    fn symbol_mut(&mut self, locate: u16) -> &mut SymbolBook {
        let idx = locate as usize;
        if idx >= self.symbols.len() {
            self.symbols.resize_with(idx + 1, SymbolBook::default);
        }
        &mut self.symbols[idx]
    }

    fn record_trade(&mut self, locate: u16, price: u32, shares: u32) {
        let stats = &mut self.symbol_mut(locate).stats;
        stats.trades += 1;
        stats.traded_shares += shares as u64;
        stats.notional += price as u128 * shares as u128;
    }

    /// Takes up to `shares` off a resting order. Returns the order as it was
    /// *before* the reduction and the number of shares actually removed.
    fn reduce(&mut self, order_ref: u64, shares: u32) -> Option<(Order, u32)> {
        let order = self.resting_orders.get_mut(&order_ref)?;
        let before = *order;
        let removed = shares.min(order.shares);
        let gone = removed >= order.shares;
        if gone {
            self.resting_orders.remove(&order_ref);
        } else {
            order.shares -= removed;
        }
        self.apply_remove(&before, removed, gone);
        Some((before, removed))
    }

    fn apply_add(&mut self, order: &Order) {
        if order.is_buy {
            self.total_buy_shares += order.shares as u64;
        } else {
            self.total_sell_shares += order.shares as u64;
        }

        let sym = self.symbol_mut(order.stock_locate);
        sym.stats.adds += 1;
        let level = sym.side_mut(order.is_buy).entry(order.price).or_default();
        level.shares += order.shares as u64;
        level.orders += 1;
    }

    /// Removes `shares` of `order` from the aggregates; `gone` means the order
    /// itself left the book (as opposed to a partial reduction).
    fn apply_remove(&mut self, order: &Order, shares: u32, gone: bool) {
        if order.is_buy {
            self.total_buy_shares -= shares as u64;
        } else {
            self.total_sell_shares -= shares as u64;
        }

        let side = self.symbol_mut(order.stock_locate).side_mut(order.is_buy);
        if let Some(level) = side.get_mut(&order.price) {
            level.shares -= shares as u64;
            if gone {
                level.orders -= 1;
            }
            if level.orders == 0 {
                side.remove(&order.price);
            }
        }
    }

    // ----- verification ----------------------------------------------------

    /// Recomputes every price level and share total from the raw order map and
    /// compares them with the incrementally maintained state. O(orders): meant
    /// for tests and the CLI's `--verify` flag, not the hot path.
    pub fn verify(&self) -> Result<(), String> {
        let mut expected: HashMap<(u16, bool, u32), Level> = HashMap::new();
        let (mut buy, mut sell) = (0u64, 0u64);

        for o in self.resting_orders.values() {
            let l = expected
                .entry((o.stock_locate, o.is_buy, o.price))
                .or_default();
            l.shares += o.shares as u64;
            l.orders += 1;
            if o.is_buy {
                buy += o.shares as u64;
            } else {
                sell += o.shares as u64;
            }
        }

        if buy != self.total_buy_shares {
            return Err(format!(
                "buy share total {} != recomputed {}",
                self.total_buy_shares, buy
            ));
        }
        if sell != self.total_sell_shares {
            return Err(format!(
                "sell share total {} != recomputed {}",
                self.total_sell_shares, sell
            ));
        }

        let mut matched = 0usize;
        for (locate, sym) in self.symbols.iter().enumerate() {
            for (is_buy, side) in [(true, &sym.bids), (false, &sym.asks)] {
                for (price, level) in side {
                    match expected.get(&(locate as u16, is_buy, *price)) {
                        Some(want) if want == level => matched += 1,
                        other => {
                            return Err(format!(
                                "locate {locate} {} @ {price}: book has {level:?}, orders imply {other:?}",
                                if is_buy { "bid" } else { "ask" }
                            ))
                        }
                    }
                }
            }
        }
        if matched != expected.len() {
            return Err(format!(
                "{} price levels implied by orders but only {matched} present in ladders",
                expected.len()
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(r: u64, shares: u32, price: u32, is_buy: bool) -> Order {
        Order {
            order_reference_number: r,
            shares,
            price,
            is_buy,
            stock_locate: 1,
        }
    }

    #[test]
    fn totals_track_adds_fills_cancels_and_deletes() {
        let mut b = LimitOrderBook::new();
        b.process_add_order(order(1, 100, 10_0000, true));
        b.process_add_order(order(2, 200, 10_1000, false));
        assert_eq!((b.total_buy_shares, b.total_sell_shares), (100, 200));

        assert!(b.process_execute_order(1, 40)); // partial fill
        assert_eq!(b.total_buy_shares, 60);
        assert!(b.process_cancel_order(2, 50)); // partial cancel
        assert_eq!(b.total_sell_shares, 150);

        assert!(b.process_delete_order(1));
        assert!(b.process_execute_order(2, 150)); // full fill
        assert_eq!((b.total_buy_shares, b.total_sell_shares), (0, 0));
        assert!(b.resting_orders.is_empty());
        b.verify().unwrap();
    }

    #[test]
    fn levels_aggregate_and_best_prices() {
        let mut b = LimitOrderBook::new();
        b.process_add_order(order(1, 100, 10_0000, true));
        b.process_add_order(order(2, 300, 10_0000, true));
        b.process_add_order(order(3, 50, 9_9900, true));
        b.process_add_order(order(4, 70, 10_0200, false));
        b.process_add_order(order(5, 80, 10_0100, false));

        let s = b.symbol(1).unwrap();
        assert_eq!(
            s.best_bid(),
            Some((
                10_0000,
                Level {
                    shares: 400,
                    orders: 2
                }
            ))
        );
        assert_eq!(
            s.best_ask(),
            Some((
                10_0100,
                Level {
                    shares: 80,
                    orders: 1
                }
            ))
        );
        assert_eq!(s.spread(), Some(100));

        let bids = s.depth(true, 5);
        assert_eq!(
            bids.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
            vec![10_0000, 9_9900]
        );
        let asks = s.depth(false, 1);
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].0, 10_0100);

        // Removing one of two orders keeps the level; removing the last drops it.
        b.process_delete_order(1);
        assert_eq!(b.symbol(1).unwrap().best_bid().unwrap().1.orders, 1);
        b.process_delete_order(2);
        assert_eq!(b.symbol(1).unwrap().best_bid().unwrap().0, 9_9900);
        b.verify().unwrap();
    }

    #[test]
    fn overfill_is_clamped_to_resting_size() {
        let mut b = LimitOrderBook::new();
        b.process_add_order(order(1, 100, 10_0000, true));
        assert!(b.process_execute_order(1, 500));
        assert_eq!(b.symbol(1).unwrap().stats.traded_shares, 100);
        assert_eq!(b.total_buy_shares, 0);
        assert!(!b.process_execute_order(1, 1)); // now unknown
        b.verify().unwrap();
    }

    #[test]
    fn replace_moves_liquidity_and_keeps_side() {
        let mut b = LimitOrderBook::new();
        b.process_add_order(order(1, 100, 10_0000, true));
        assert!(b.process_replace_order(1, 2, 250, 10_0500));

        assert!(!b.resting_orders.contains_key(&1));
        let new = b.resting_orders[&2];
        assert!(new.is_buy);
        assert_eq!((new.shares, new.price), (250, 10_0500));
        assert_eq!(b.total_buy_shares, 250);
        assert_eq!(b.symbol(1).unwrap().best_bid().unwrap().0, 10_0500);
        assert_eq!(b.symbol(1).unwrap().bids.len(), 1);

        assert!(!b.process_replace_order(99, 100, 1, 1)); // unknown original
        b.verify().unwrap();
    }

    #[test]
    fn executed_with_price_uses_explicit_price_and_respects_printable() {
        let mut b = LimitOrderBook::new();
        b.process_add_order(order(1, 1_000, 10_0000, false));

        assert!(b.process_execute_order_with_price(1, 100, 10_0500, true));
        assert!(b.process_execute_order_with_price(1, 100, 99_9999, false)); // hidden from stats
        let stats = b.symbol(1).unwrap().stats;
        assert_eq!(stats.trades, 1);
        assert_eq!(stats.traded_shares, 100);
        assert_eq!(stats.notional, 100 * 10_0500);
        assert_eq!(b.total_sell_shares, 800); // both still consumed liquidity

        b.process_trade(1, 10_0000, 100);
        let stats = b.symbol(1).unwrap().stats;
        assert_eq!(stats.traded_shares, 200);
        let vwap = stats.vwap().unwrap();
        assert!((vwap - 10.0250).abs() < 1e-9, "vwap = {vwap}");
        b.verify().unwrap();
    }

    #[test]
    fn duplicate_reference_does_not_corrupt_counters() {
        let mut b = LimitOrderBook::new();
        b.process_add_order(order(7, 100, 10_0000, true));
        b.process_add_order(order(7, 60, 10_0100, true));
        assert_eq!(b.resting_orders.len(), 1);
        assert_eq!(b.total_buy_shares, 60);
        assert_eq!(b.symbol(1).unwrap().bids.len(), 1);
        b.verify().unwrap();
    }

    #[test]
    fn unknown_references_report_false() {
        let mut b = LimitOrderBook::new();
        assert!(!b.process_delete_order(1));
        assert!(!b.process_cancel_order(1, 1));
        assert!(!b.process_execute_order(1, 1));
        assert!(!b.process_execute_order_with_price(1, 1, 1, true));
    }

    #[test]
    fn symbol_names_and_lookup() {
        let mut b = LimitOrderBook::new();
        b.set_stock(3, *b"MSFT    ");
        b.set_stock(9, *b"A       ");
        assert_eq!(b.symbol(3).unwrap().symbol(), "MSFT");
        assert_eq!(b.find_symbol("msft").unwrap().0, 3);
        assert_eq!(b.find_symbol("A").unwrap().0, 9);
        assert!(b.find_symbol("NOPE").is_none());
        assert_eq!(b.symbols().count(), 2);
    }
}
