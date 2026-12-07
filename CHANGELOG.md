# Changelog

## 0.3.0 - 2026-12-07

- Add JSON and CSV export for replay counters, symbol statistics, and complete price-level books.
- Include the release version and price scale in JSON output; mark truncated replays in both formats.

## 0.2.1 - 2026-12-07

- Add a `--version` option and reject ambiguous input-file arguments.
- Return a failure status when replay detects a truncated frame.
- Display negative spreads for crossed books instead of clamping them to zero.
- Declare the package repository, README, keywords, and Rust 1.82 minimum.
