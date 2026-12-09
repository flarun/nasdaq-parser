# NASDAQ ITCH 5.0 Parser

A zero-allocation, high-throughput Rust parser for the NASDAQ TotalView-ITCH 5.0 protocol and local Limit Order Book (LOB) reconstruction, with per-symbol price ladders, trade statistics and a small CLI.

## Features

- **Zero-Copy Deserialization:** Direct bitwise payload extraction from memory-mapped files (`memmap2`). Every decoder is length-checked (`parser::decode`), so a corrupt frame can never read out of bounds.
- **Full order lifecycle:** Add (`A`), Add with MPID (`F`), Execute (`E`), Execute with Price (`C`), Cancel (`X`), Delete (`D`), **Replace (`U`)**, non-cross Trade (`P`) and Stock Directory (`R`).
- **Per-symbol price-level book:** Aggregated shares/orders per price on both sides, with best bid/offer, spread and depth queries.
- **Correct share accounting:** Resting buy/sell share totals are decremented on fills, cancels, deletes and replaces. `LimitOrderBook::verify()` recomputes every level from the raw orders to prove the incremental state is consistent.
- **Trade statistics:** Traded shares, notional and VWAP per symbol. Non-printable executions remove liquidity but are excluded from volume, as the spec requires.
- **Replay exports:** Write replay counters, symbol statistics and all price levels to JSON or CSV.
- **Data-quality audit:** Count messages by type and distinguish malformed supported messages from unsupported message types.
- **Session/security status:** Decode System Event (`S`) messages and retain the latest Stock Trading Action (`H`) per symbol.
- **Strict replay:** Optionally fail on malformed/truncated input, unknown order references, or an inconsistent book.
- **Fast order map:** A locality-preserving hasher for order reference numbers keeps sequential references in neighbouring buckets (about 2.4-3.8x faster than a scattering hash on multi-million-order maps in my synthetic benchmarks).
- **Truncation detection:** A file that ends mid-message is reported instead of silently misparsed.
- **Synthetic data generator:** Create valid ITCH streams of any size, so tests and benchmarks need no multi-gigabyte NASDAQ file.

## Usage

### Real NASDAQ data

1. Place your extracted binary ITCH 5.0 file in `data/sample.ITCH_50`.
2. Run the release build (requires LLVM optimizations for target throughput):

```bash
cargo run --release
```

### No sample file? Generate one

```bash
cargo run --release -- --generate data/synthetic.itch --messages 5000000
cargo run --release -- data/synthetic.itch --symbol AAPL --depth 5 --verify
```

### CLI options

```
nasdaq-parser [FILE] [OPTIONS]
nasdaq-parser --generate FILE [--messages N] [--seed N]
nasdaq-parser --version

    --top N              Show the top N symbols by traded volume (default: 10)
    --symbol TICKER      Limit reports/exports to TICKER (repeatable)
    --depth N            Price levels per side to print for selected symbols (default: 5)
    --capacity N         Pre-allocate room for N resting orders
                         (default: file size / 40, capped at 10,000,000)
    --verify             Cross-check all price levels against the raw orders
    --strict             Fail on malformed/truncated input, unknown refs, or failed verification
    --export FILE        Export replay statistics and the full book (.json or .csv)
    --generate FILE      Write a synthetic ITCH stream instead of parsing
    --messages N         Message count for --generate (default: 5,000,000)
    --seed N             RNG seed for --generate (default: 1)
    -V, --version        Print the installed version
```

The parser exits unsuccessfully when an input stream ends in a partial frame.

### Export replay results

Choose the export format with the filename extension:

```bash
cargo run --release -- data/synthetic.itch --export reports/replay.json
cargo run --release -- data/synthetic.itch --export reports/replay.csv
```

JSON contains replay counters, book totals, symbol statistics, and every bid/ask price level. CSV contains one row per price level, with the replay counters and symbol statistics repeated on each row. Prices and notional are integers with 4 implied decimal places; the JSON export includes `price_scale: 10000`. A symbol with no resting levels still gets a CSV row. Truncated replays are marked in the export and still return a failure status. With symbol filters, replay counters, book totals, and verification still describe the full input; only per-symbol output is filtered.

Use `--symbol` more than once to filter the displayed top-symbol list, book depth, and exported symbol rows while still replaying the complete input:

```bash
cargo run --release -- data/synthetic.itch --symbol AAPL --symbol MSFT --export reports/selected.json
```

Add `--strict` to fail on malformed supported messages, truncated input, unknown order references, or failed book verification; strict mode runs the book verification automatically. Unsupported message types are counted by type and do not alone fail strict mode. System Event (`S`) counts and the most recent event code/time are reported; each symbol's latest Stock Trading Action (`H`) state, reason, and timestamp are included in exports. Other unmodeled ITCH types remain visible in the per-type audit counts.

## Library use

```rust
use nasdaq_parser::{book::LimitOrderBook, engine::replay};

let data = std::fs::read("data/sample.ITCH_50")?;
let mut book = LimitOrderBook::with_capacity(1_000_000);
let stats = replay(&data, &mut book);

if let Some((_, aapl)) = book.find_symbol("AAPL") {
    println!("{:?} / {:?}", aapl.best_bid(), aapl.best_ask());
}
```

## Architecture

| Module | Responsibility |
| --- | --- |
| `parser` | Frame iterator, checked `decode()` and the unchecked `parse_*` fast path |
| `book` | Global order map + per-symbol bid/ask ladders and statistics |
| `engine` | Replays a byte stream into a book and returns `ReplayStats` |
| `fasthash` | Locality-preserving hasher for order reference numbers |
| `synth` | ITCH encoder and deterministic synthetic stream generator |

Supported messages and their wire lengths:

| Type | Message | Bytes |
| --- | --- | --- |
| `R` | Stock Directory | 39 |
| `S` | System Event | 12 |
| `H` | Stock Trading Action | 25 |
| `A` / `F` | Add Order / with MPID | 36 / 40 |
| `E` | Order Executed | 31 |
| `C` | Order Executed With Price | 36 |
| `X` | Order Cancel | 23 |
| `D` | Order Delete | 19 |
| `U` | Order Replace | 35 |
| `P` | Trade (non-cross) | 44 |

Other message types are counted as unsupported/ignored and included in per-type counts. Supported message types with invalid lengths are separately counted as malformed. Prices are integers with 4 implied decimal places.

## Testing and benchmarks

```bash
cargo test            # unit tests, doc test and an end-to-end check against an independent model
cargo bench           # criterion: decode-only vs. full replay into the book
```

See [CHANGELOG.md](CHANGELOG.md) for release history.

The end-to-end test generates 200k messages, replays them, and checks the final order count, share totals and every price level against the generator's own bookkeeping.

Throughput depends heavily on your CPU and on the order-flow pattern (random access over a very large live order set is the worst case). Run `cargo bench` to measure your machine.

Tagged releases publish native Linux, macOS, and Windows binaries with a `SHA256SUMS` file on the GitHub Releases page. Continuous integration checks formatting, tests, documentation examples, and Clippy on all three platforms.
