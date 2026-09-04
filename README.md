# NASDAQ ITCH 5.0 Parser

A zero-allocation, high-throughput Rust parser for the NASDAQ TotalView-ITCH 5.0 protocol and local Limit Order Book (LOB) reconstruction.

## Architecture

- **Zero-Copy Deserialization:** Direct bitwise payload extraction from memory-mapped files (`memmap2`).
- **State Management:** Active LOB pruning via Execute (E), Delete (D), and Cancel (X) message handling to prevent hot-path heap allocations.
- **Performance:** Sustains ~15-20M messages/second on a single core.

## Usage

1. Place your extracted binary ITCH 5.0 file in `data/sample.ITCH_50`.
2. Run the release build (requires LLVM optimizations for target throughput):

```bash
cargo run --release
```
