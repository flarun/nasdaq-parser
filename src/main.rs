// src/main.rs

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use memmap2::MmapOptions;
use nasdaq_parser::book::{Level, LimitOrderBook, SymbolStats};
use nasdaq_parser::engine::{replay_with_progress, ReplayStats};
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
    --export FILE        Export replay statistics and the full book (.json or .csv)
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
    export: Option<ExportTarget>,
    generate: Option<String>,
    messages: u64,
    seed: u64,
}

struct ExportTarget {
    path: String,
    format: ExportFormat,
}

#[derive(Clone, Copy)]
enum ExportFormat {
    Csv,
    Json,
}

impl ExportFormat {
    fn from_path(path: &str) -> Result<Self, String> {
        match Path::new(path).extension().and_then(|ext| ext.to_str()) {
            Some(ext) if ext.eq_ignore_ascii_case("csv") => Ok(Self::Csv),
            Some(ext) if ext.eq_ignore_ascii_case("json") => Ok(Self::Json),
            _ => Err(format!(
                "unsupported export format for '{path}'; use a .csv or .json file"
            )),
        }
    }
}

fn parse_args_from(args: impl Iterator<Item = String>) -> Result<CliAction, String> {
    let mut cfg = Config {
        file: DEFAULT_FILE.to_string(),
        top: 10,
        symbol: None,
        depth: 5,
        capacity: None,
        verify: false,
        export: None,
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
            "--export" => {
                let path: String = value(&mut args, "--export")?;
                let format = ExportFormat::from_path(&path)?;
                cfg.export = Some(ExportTarget { path, format });
            }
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
    if cfg.generate.is_some() && (file_provided || cfg.export.is_some()) {
        return Err("--generate cannot be combined with an input FILE or --export".to_string());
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

    if let Some(export) = &cfg.export {
        write_export(export, &cfg.file, &stats, &lob)?;
        println!("\nWrote replay export to '{}'", export.path);
    }

    Ok(if stats.truncated {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn write_export(
    export: &ExportTarget,
    input_path: &str,
    stats: &ReplayStats,
    book: &LimitOrderBook,
) -> io::Result<()> {
    let path = Path::new(&export.path);
    if let (Ok(input), Ok(output)) = (Path::new(input_path).canonicalize(), path.canonicalize()) {
        if input == output {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "export path must not overwrite the input file",
            ));
        }
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let mut out = BufWriter::new(File::create(path)?);
    match export.format {
        ExportFormat::Csv => write_csv_export(&mut out, stats, book)?,
        ExportFormat::Json => write_json_export(&mut out, stats, book)?,
    }
    out.flush()
}

fn write_json_export(
    out: &mut impl Write,
    stats: &ReplayStats,
    book: &LimitOrderBook,
) -> io::Result<()> {
    writeln!(out, "{{")?;
    write!(out, "  \"version\": ")?;
    serde_json::to_writer(&mut *out, env!("CARGO_PKG_VERSION"))
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    writeln!(out, ",\n  \"price_scale\": 10000,")?;
    writeln!(out, "  \"replay\": {{")?;
    writeln!(out, "    \"messages\": {},", stats.messages)?;
    writeln!(out, "    \"stock_directory\": {},", stats.stock_directory)?;
    writeln!(out, "    \"add_orders\": {},", stats.add_orders)?;
    writeln!(out, "    \"cancel_orders\": {},", stats.cancel_orders)?;
    writeln!(out, "    \"delete_orders\": {},", stats.delete_orders)?;
    writeln!(out, "    \"execute_orders\": {},", stats.execute_orders)?;
    writeln!(out, "    \"replace_orders\": {},", stats.replace_orders)?;
    writeln!(out, "    \"trades\": {},", stats.trades)?;
    writeln!(out, "    \"ignored\": {},", stats.ignored)?;
    writeln!(
        out,
        "    \"unknown_order_refs\": {},",
        stats.unknown_order_refs
    )?;
    writeln!(out, "    \"truncated\": {}", stats.truncated)?;
    writeln!(out, "  }},")?;
    writeln!(out, "  \"book\": {{")?;
    writeln!(
        out,
        "    \"resting_orders\": {},",
        book.resting_orders.len()
    )?;
    writeln!(
        out,
        "    \"resting_buy_shares\": {},",
        book.total_buy_shares
    )?;
    writeln!(
        out,
        "    \"resting_sell_shares\": {}",
        book.total_sell_shares
    )?;
    writeln!(out, "  }},")?;
    writeln!(out, "  \"symbols\": [")?;

    for (symbol_index, (locate, symbol)) in book.symbols().enumerate() {
        if symbol_index > 0 {
            writeln!(out, ",")?;
        }
        write!(out, "    {{\"stock_locate\": {locate}, \"symbol\": ")?;
        serde_json::to_writer(&mut *out, symbol.symbol())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        write!(
            out,
            ", \"stats\": {{\"adds\": {}, \"trades\": {}, \"traded_shares\": {}, \"notional\": {}, \"vwap\": ",
            symbol.stats.adds,
            symbol.stats.trades,
            symbol.stats.traded_shares,
            symbol.stats.notional
        )?;
        match symbol.stats.vwap() {
            Some(vwap) => write!(out, "{vwap}")?,
            None => write!(out, "null")?,
        }
        write!(out, "}}, \"bids\": [")?;
        for (index, (price, level)) in symbol.bids.iter().rev().enumerate() {
            if index > 0 {
                write!(out, ", ")?;
            }
            write_json_level(out, *price, *level)?;
        }
        write!(out, "], \"asks\": [")?;
        for (index, (price, level)) in symbol.asks.iter().enumerate() {
            if index > 0 {
                write!(out, ", ")?;
            }
            write_json_level(out, *price, *level)?;
        }
        write!(out, "]}}")?;
    }

    writeln!(out, "\n  ]\n}}")
}

fn write_json_level(out: &mut impl Write, price: u32, level: Level) -> io::Result<()> {
    write!(
        out,
        "{{\"price\": {price}, \"shares\": {}, \"orders\": {}}}",
        level.shares, level.orders
    )
}

fn write_csv_export(
    out: &mut impl Write,
    stats: &ReplayStats,
    book: &LimitOrderBook,
) -> io::Result<()> {
    writeln!(
        out,
        "version,messages,stock_directory,add_orders,cancel_orders,delete_orders,execute_orders,replace_orders,trades,ignored,unknown_order_refs,truncated,stock_locate,symbol,side,price,shares,orders,adds,traded_shares,notional,vwap"
    )?;

    for (locate, symbol) in book.symbols() {
        let mut has_levels = false;
        for (price, level) in symbol.bids.iter().rev() {
            write_csv_row(
                out,
                stats,
                locate,
                symbol.symbol(),
                "bid",
                Some((*price, *level)),
                symbol.stats,
            )?;
            has_levels = true;
        }
        for (price, level) in &symbol.asks {
            write_csv_row(
                out,
                stats,
                locate,
                symbol.symbol(),
                "ask",
                Some((*price, *level)),
                symbol.stats,
            )?;
            has_levels = true;
        }
        if !has_levels {
            write_csv_row(out, stats, locate, symbol.symbol(), "", None, symbol.stats)?;
        }
    }
    Ok(())
}

fn write_csv_row(
    out: &mut impl Write,
    replay: &ReplayStats,
    locate: u16,
    symbol: &str,
    side: &str,
    level: Option<(u32, Level)>,
    stats: SymbolStats,
) -> io::Result<()> {
    write!(out, "{},", env!("CARGO_PKG_VERSION"))?;
    write!(
        out,
        "{},{},{},{},{},{},{},{},{},{},{},{},",
        replay.messages,
        replay.stock_directory,
        replay.add_orders,
        replay.cancel_orders,
        replay.delete_orders,
        replay.execute_orders,
        replay.replace_orders,
        replay.trades,
        replay.ignored,
        replay.unknown_order_refs,
        replay.truncated,
        locate
    )?;
    write_csv_field(out, symbol)?;
    write!(out, ",{side},")?;
    if let Some((price, level)) = level {
        write!(out, "{price},{},{}", level.shares, level.orders)?;
    } else {
        write!(out, ",,")?;
    }
    write!(
        out,
        ",{},{},{},{},{}",
        stats.adds,
        stats.trades,
        stats.traded_shares,
        stats.notional,
        stats
            .vwap()
            .map_or_else(String::new, |vwap| format!("{vwap:.4}"))
    )?;
    writeln!(out)
}

fn write_csv_field(out: &mut impl Write, field: &str) -> io::Result<()> {
    if field
        .bytes()
        .any(|byte| matches!(byte, b',' | b'"' | b'\r' | b'\n'))
    {
        write!(out, "\"{}\"", field.replace('"', "\"\""))
    } else {
        out.write_all(field.as_bytes())
    }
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
        assert!(parse_args_from(["--export", "book.xml"].map(str::to_string).into_iter()).is_err());
        assert!(parse_args_from(
            ["--generate", "out.itch", "--export", "book.json"]
                .map(str::to_string)
                .into_iter()
        )
        .is_err());
    }

    #[test]
    fn json_export_contains_replay_and_full_book_data() {
        let mut book = LimitOrderBook::new();
        book.set_stock(1, *b"AAPL    ");
        book.process_add_order(nasdaq_parser::book::Order {
            order_reference_number: 1,
            shares: 250,
            price: 1_234_500,
            is_buy: true,
            stock_locate: 1,
        });
        let stats = ReplayStats {
            messages: 3,
            ..ReplayStats::default()
        };
        let mut output = Vec::new();

        write_json_export(&mut output, &stats, &book).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["version"], "0.3.0");
        assert_eq!(value["replay"]["messages"], 3);
        assert_eq!(value["symbols"][0]["symbol"], "AAPL");
        assert_eq!(value["symbols"][0]["bids"][0]["price"], 1_234_500);
        assert_eq!(value["symbols"][0]["bids"][0]["shares"], 250);
        assert_eq!(value["symbols"][0]["asks"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn csv_export_quotes_symbol_fields_and_lists_levels() {
        let mut book = LimitOrderBook::new();
        book.set_stock(1, *b"AB,C    ");
        book.process_add_order(nasdaq_parser::book::Order {
            order_reference_number: 1,
            shares: 250,
            price: 12_345,
            is_buy: true,
            stock_locate: 1,
        });
        let mut output = Vec::new();

        write_csv_export(&mut output, &ReplayStats::default(), &book).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("\"AB,C\",bid,12345,250,1"));
    }
}
