// src/main.rs

use std::fs::File;
use std::io::{BufWriter, Write};
use std::process::ExitCode;
use std::time::Instant;

use memmap2::MmapOptions;
use nasdaq_parser::book::LimitOrderBook;
use nasdaq_parser::engine::replay_with_progress;
use nasdaq_parser::{format_price, synth};

const DEFAULT_FILE: &str = "data/sample.ITCH_50";
const DEFAULT_CAPACITY: usize = 10_000_000;

const USAGE: &str = "\
nasdaq-parser - NASDAQ TotalView-ITCH 5.0 parser and order book builder

USAGE:
    nasdaq-parser [FILE] [OPTIONS]
    nasdaq-parser --generate FILE [--messages N] [--seed N]

ARGS:
    FILE                 ITCH 5.0 file to replay (default: data/sample.ITCH_50)

OPTIONS:
    --top N              Show the top N symbols by traded volume (default: 10)
    --symbol TICKER      Print order book depth for TICKER after the replay
    --depth N            Price levels per side to print with --symbol (default: 5)
    --capacity N         Pre-allocate room for N resting orders
                         (default: file size / 40, capped at 10,000,000)
    --verify             Cross-check all price levels against the raw orders at the end
    --generate FILE      Write a synthetic ITCH stream to FILE instead of parsing
    --messages N         Message count for --generate (default: 5,000,000)
    --seed N             RNG seed for --generate (default: 1)
    -V, --version        Print version
    -h, --help           Print this help
";

enum CliAction {
    Help,
    Version,
    Run(Config),
}

struct Config {
    file: String,
    top: usize,
    symbol: Option<String>,
    depth: usize,
    capacity: Option<usize>,
    verify: bool,
    generate: Option<String>,
    messages: u64,
    seed: u64,
}

fn parse_args_from(args: impl Iterator<Item = String>) -> Result<CliAction, String> {
    let mut cfg = Config {
        file: DEFAULT_FILE.to_string(),
        top: 10,
        symbol: None,
        depth: 5,
        capacity: None,
        verify: false,
        generate: None,
        messages: 5_000_000,
        seed: 1,
    };

    fn value<T: std::str::FromStr>(
        args: &mut impl Iterator<Item = String>,
        flag: &str,
    ) -> Result<T, String> {
        let raw = args
            .next()
            .ok_or_else(|| format!("{flag} requires a value"))?;
        raw.replace('_', "")
            .parse()
            .map_err(|_| format!("invalid value '{raw}' for {flag}"))
    }

    let mut file_provided = false;
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--top" => cfg.top = value(&mut args, "--top")?,
            "--symbol" => cfg.symbol = Some(value(&mut args, "--symbol")?),
            "--depth" => cfg.depth = value(&mut args, "--depth")?,
            "--capacity" => cfg.capacity = Some(value(&mut args, "--capacity")?),
            "--verify" => cfg.verify = true,
            "--generate" => cfg.generate = Some(value(&mut args, "--generate")?),
            "--messages" => cfg.messages = value(&mut args, "--messages")?,
            "--seed" => cfg.seed = value(&mut args, "--seed")?,
            flag if flag.starts_with('-') => return Err(format!("unknown option '{flag}'")),
            path => {
                if file_provided {
                    return Err("only one input FILE may be provided".to_string());
                }
                cfg.file = path.to_string();
                file_provided = true;
            }
        }
    }
    if cfg.generate.is_some() && file_provided {
        return Err("input FILE cannot be used with --generate".to_string());
    }
    Ok(CliAction::Run(cfg))
}

fn parse_args() -> Result<CliAction, String> {
    parse_args_from(std::env::args().skip(1))
}

fn main() -> ExitCode {
    let cfg = match parse_args() {
        Ok(CliAction::Run(cfg)) => cfg,
        Ok(CliAction::Help) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(CliAction::Version) => {
            println!("nasdaq-parser {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("error: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };

    let result = match &cfg.generate {
        Some(path) => run_generate(path, &cfg),
        None => run_parse(&cfg),
    };

    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_generate(path: &str, cfg: &Config) -> std::io::Result<ExitCode> {
    if let Some(dir) = std::path::Path::new(path).parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }
    let mut out = BufWriter::new(File::create(path)?);
    let start = Instant::now();
    let summary = synth::generate(&mut out, cfg.messages, cfg.seed)?;
    out.flush()?;
    println!(
        "Wrote {} synthetic messages to '{}' in {:.2?} ({} orders left resting)",
        summary.messages,
        path,
        start.elapsed(),
        summary.live_orders
    );
    Ok(ExitCode::SUCCESS)
}

fn run_parse(cfg: &Config) -> std::io::Result<ExitCode> {
    println!("=== HFT NASDAQ ITCH Parser ===");

    let file = match File::open(&cfg.file) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("Could not open '{}': {e}", cfg.file);
            eprintln!("Tip: create a test file with `nasdaq-parser --generate {DEFAULT_FILE}`");
            return Ok(ExitCode::FAILURE);
        }
    };

    let file_len = file.metadata()?.len() as usize;
    if file_len == 0 {
        eprintln!("'{}' is empty.", cfg.file);
        return Ok(ExitCode::FAILURE);
    }

    let mmap = unsafe { MmapOptions::new().map(&file)? };
    #[cfg(unix)]
    let _ = mmap.advise(memmap2::Advice::Sequential);
    println!("Successfully memory-mapped file: {} bytes", mmap.len());

    let capacity = cfg
        .capacity
        .unwrap_or_else(|| (file_len / 40).clamp(1 << 16, DEFAULT_CAPACITY));
    let mut lob = LimitOrderBook::with_capacity(capacity);

    let start = Instant::now();
    let stats = replay_with_progress(&mmap, &mut lob, 10_000_000, |s| {
        let elapsed = start.elapsed().as_secs_f64();
        println!(
            "Parsed {}M messages... ({:.2}M msgs/sec)",
            s.messages / 1_000_000,
            (s.messages as f64 / 1_000_000.0) / elapsed
        );
    });
    let elapsed = start.elapsed();

    println!("\n=== PARSE COMPLETE ===");
    println!("Total Messages Parsed: {}", stats.messages);
    println!("Total Add Orders:      {}", stats.add_orders);
    println!("Total Cancel Orders:   {}", stats.cancel_orders);
    println!("Total Delete Orders:   {}", stats.delete_orders);
    println!("Total Execute Orders:  {}", stats.execute_orders);
    println!("Total Replace Orders:  {}", stats.replace_orders);
    println!("Total Trades (P):      {}", stats.trades);
    println!("Ignored Messages:      {}", stats.ignored);
    println!("Unknown Order Refs:    {}", stats.unknown_order_refs);
    println!("Resting Orders in LOB: {}", lob.resting_orders.len());
    println!("Resting Buy Shares:    {}", lob.total_buy_shares);
    println!("Resting Sell Shares:   {}", lob.total_sell_shares);
    println!("Time Elapsed:          {:.2?}", elapsed);
    println!(
        "Final Throughput:      {:.2} million msgs/sec",
        (stats.messages as f64 / 1_000_000.0) / elapsed.as_secs_f64()
    );

    if stats.truncated {
        eprintln!("warning: file ends in the middle of a message (truncated download?)");
    }

    print_top_symbols(&lob, cfg.top);

    if let Some(ticker) = &cfg.symbol {
        match lob.find_symbol(ticker) {
            Some((locate, sym)) => print_depth(locate, sym, cfg.depth),
            None => eprintln!("\nSymbol '{ticker}' not found in this file."),
        }
    }

    if cfg.verify {
        match lob.verify() {
            Ok(()) => println!("\nBook verification: OK"),
            Err(e) => {
                eprintln!("\nBook verification FAILED: {e}");
                return Ok(ExitCode::FAILURE);
            }
        }
    }

    Ok(if stats.truncated {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn print_top_symbols(lob: &LimitOrderBook, top: usize) {
    if top == 0 {
        return;
    }
    let mut rows: Vec<_> = lob.symbols().filter(|(_, s)| s.stats.trades > 0).collect();
    rows.sort_by_key(|(_, s)| std::cmp::Reverse(s.stats.traded_shares));
    if rows.is_empty() {
        return;
    }

    println!(
        "\n=== TOP {} SYMBOLS BY TRADED VOLUME ===",
        top.min(rows.len())
    );
    println!(
        "{:<8} {:>12} {:>14} {:>12} {:>12} {:>12}",
        "SYMBOL", "TRADES", "SHARES", "VWAP", "BID", "ASK"
    );
    for (locate, s) in rows.into_iter().take(top) {
        let name = if s.symbol().is_empty() {
            format!("#{locate}")
        } else {
            s.symbol().to_string()
        };
        let vwap = s
            .stats
            .vwap()
            .map_or("-".to_string(), |v| format!("{v:.4}"));
        let bid = s
            .best_bid()
            .map_or("-".to_string(), |(p, _)| format_price(p));
        let ask = s
            .best_ask()
            .map_or("-".to_string(), |(p, _)| format_price(p));
        println!(
            "{:<8} {:>12} {:>14} {:>12} {:>12} {:>12}",
            name, s.stats.trades, s.stats.traded_shares, vwap, bid, ask
        );
    }
}

fn print_depth(locate: u16, sym: &nasdaq_parser::book::SymbolBook, depth: usize) {
    let name = if sym.symbol().is_empty() {
        format!("#{locate}")
    } else {
        sym.symbol().to_string()
    };
    println!("\n=== BOOK: {name} (top {depth} levels) ===");
    println!(
        "{:>12} {:>10} {:>8}   |   {:>12} {:>10} {:>8}",
        "BID PX", "SHARES", "ORDERS", "ASK PX", "SHARES", "ORDERS"
    );

    let bids = sym.depth(true, depth);
    let asks = sym.depth(false, depth);
    for i in 0..bids.len().max(asks.len()) {
        let left = bids
            .get(i)
            .map_or(format!("{:>12} {:>10} {:>8}", "", "", ""), |(p, l)| {
                format!("{:>12} {:>10} {:>8}", format_price(*p), l.shares, l.orders)
            });
        let right = asks
            .get(i)
            .map_or(format!("{:>12} {:>10} {:>8}", "", "", ""), |(p, l)| {
                format!("{:>12} {:>10} {:>8}", format_price(*p), l.shares, l.orders)
            });
        println!("{left}   |   {right}");
    }
    if let Some(spread) = sym.spread() {
        println!("Spread: {}", format_signed_price(spread));
    }
}

fn format_signed_price(price: i64) -> String {
    let magnitude = price.unsigned_abs();
    format!(
        "{}{}.{:04}",
        if price < 0 { "-" } else { "" },
        magnitude / 10_000,
        magnitude % 10_000
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_prices_preserve_crossed_spreads() {
        assert_eq!(format_signed_price(125), "0.0125");
        assert_eq!(format_signed_price(-125), "-0.0125");
    }

    #[test]
    fn cli_reports_version_and_rejects_ambiguous_inputs() {
        assert!(matches!(
            parse_args_from(["--version"].map(str::to_string).into_iter()),
            Ok(CliAction::Version)
        ));
        assert!(parse_args_from(["one.itch", "two.itch"].map(str::to_string).into_iter()).is_err());
        assert!(parse_args_from(
            ["--generate", "out.itch", "input.itch"]
                .map(str::to_string)
                .into_iter()
        )
        .is_err());
    }
}
