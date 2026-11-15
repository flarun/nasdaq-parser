// src/lib.rs
//! NASDAQ TotalView-ITCH 5.0 parser and limit order book reconstruction.
//!
//! ```
//! use nasdaq_parser::{engine::replay, book::LimitOrderBook, synth};
//!
//! let mut data = Vec::new();
//! synth::generate(&mut data, 10_000, 42).unwrap();
//!
//! let mut book = LimitOrderBook::new();
//! let stats = replay(&data, &mut book);
//! assert_eq!(stats.messages, 10_000);
//! book.verify().unwrap();
//! ```

pub mod book;
pub mod engine;
pub mod fasthash;
pub mod parser;
pub mod synth;

/// Formats an ITCH price (4 implied decimals) as dollars, e.g. `1234500` -> `"123.4500"`.
pub fn format_price(price: u32) -> String {
    format!("{}.{:04}", price / 10_000, price % 10_000)
}

#[cfg(test)]
mod tests {
    use super::format_price;

    #[test]
    fn prices_format_with_four_decimals() {
        assert_eq!(format_price(0), "0.0000");
        assert_eq!(format_price(1_234_500), "123.4500");
        assert_eq!(format_price(505), "0.0505");
    }
}
