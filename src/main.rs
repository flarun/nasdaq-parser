// src/main.rs

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use memmap2::MmapOptions;
use nasdaq_parser::book::{Level, LimitOrderBook, SymbolBook};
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
    --symbol TICKER      Limit reports/exports to TICKER (repeatable)
    --depth N            Price levels per side to print for selected symbols (default: 5)
    --capacity N         Pre-allocate room for N resting orders
                         (default: file size / 40, capped at 10,000,000)
    --verify             Cross-check all price levels against the raw orders at the end
    --strict             Fail on malformed/truncated input, unknown refs, or failed verification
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
    symbols: Vec<String>,
    depth: usize,
    capacity: Option<usize>,
    verify: bool,
    strict: bool,
    export: Option<ExportTarget>,
    generate: Option<String>,
    messages: u64,
    seed: u64,
}

struct ExportTarget {
    path: String,
    format: ExportFormat,
}

struct ExportContext<'a> {
    stats: &'a ReplayStats,
    book: &'a LimitOrderBook,
    symbol_filter: Option<&'a BTreeSet<u16>>,
    requested_symbols: &'a [String],
    verification: Option<&'a Result<(), String>>,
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
        symbols: Vec::new(),
        depth: 5,
        capacity: None,
        verify: false,
        strict: false,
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
            "--symbol" => cfg.symbols.push(value(&mut args, "--symbol")?),
            "--depth" => cfg.depth = value(&mut args, "--depth")?,
            "--capacity" => cfg.capacity = Some(value(&mut args, "--capacity")?),
            "--verify" => cfg.verify = true,
            "--strict" => cfg.strict = true,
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

    println!("System Events:         {}", stats.system_events);
    println!("Trading Actions:       {}", stats.trading_actions);
    println!("Malformed Messages:    {}", stats.malformed_messages);
    println!(
        "Unsupported Messages:  {}",
        stats.ignored - stats.malformed_messages
    );
    println!("Truncated Input:       {}", stats.truncated);
    print_message_type_counts(&stats);
    if stats.truncated {
        eprintln!("warning: file ends in the middle of a message (truncated download?)");
    }

    let symbol_filter = resolve_symbol_filter(&lob, &cfg.symbols)?;
    print_top_symbols(&lob, cfg.top, symbol_filter.as_ref());
    if let Some(selected) = &symbol_filter {
        for &locate in selected {
            if let Some(sym) = lob.symbol(locate) {
                print_depth(locate, sym, cfg.depth);
            }
        }
    }

    let verification = (cfg.verify || cfg.strict).then(|| lob.verify());
    if let Some(result) = &verification {
        match result {
            Ok(()) => println!("\nBook verification: OK"),
            Err(error) => eprintln!("\nBook verification FAILED: {error}"),
        }
    }

    if let Some(export) = &cfg.export {
        write_export(
            export,
            &cfg.file,
            &stats,
            &lob,
            symbol_filter.as_ref(),
            &cfg.symbols,
            verification.as_ref(),
        )?;
        println!("\nWrote replay export to '{}'", export.path);
    }

    Ok(
        if replay_failed(&stats, cfg.strict, verification.as_ref()) {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        },
    )
}

fn replay_failed(
    stats: &ReplayStats,
    strict: bool,
    verification: Option<&Result<(), String>>,
) -> bool {
    stats.truncated
        || verification.is_some_and(Result::is_err)
        || (strict && (stats.malformed_messages > 0 || stats.unknown_order_refs > 0))
}

fn resolve_symbol_filter(
    book: &LimitOrderBook,
    requested: &[String],
) -> io::Result<Option<BTreeSet<u16>>> {
    if requested.is_empty() {
        return Ok(None);
    }

    let mut locates = BTreeSet::new();
    for ticker in requested {
        match book.find_symbol(ticker) {
            Some((locate, _)) => {
                locates.insert(locate);
            }
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("symbol '{ticker}' not found in this file"),
                ));
            }
        }
    }
    Ok(Some(locates))
}

fn print_message_type_counts(stats: &ReplayStats) {
    let counts = format_message_type_counts(stats);
    if !counts.is_empty() {
        println!("Message Type Counts:    {counts}");
    }
}

fn message_type_label(msg_type: u8) -> String {
    if msg_type.is_ascii_graphic() {
        char::from(msg_type).to_string()
    } else {
        format!("0x{msg_type:02X}")
    }
}

fn format_message_type_counts(stats: &ReplayStats) -> String {
    stats
        .message_type_counts
        .iter()
        .enumerate()
        .filter(|(_, count)| **count > 0)
        .map(|(msg_type, count)| format!("{}={count}", message_type_label(msg_type as u8)))
        .collect::<Vec<_>>()
        .join(";")
}

fn write_export(
    export: &ExportTarget,
    input_path: &str,
    stats: &ReplayStats,
    book: &LimitOrderBook,
    symbol_filter: Option<&BTreeSet<u16>>,
    requested_symbols: &[String],
    verification: Option<&Result<(), String>>,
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
    let context = ExportContext {
        stats,
        book,
        symbol_filter,
        requested_symbols,
        verification,
    };
    match export.format {
        ExportFormat::Csv => write_csv_export(&mut out, &context)?,
        ExportFormat::Json => write_json_export(&mut out, &context)?,
    }
    out.flush()
}

fn write_json_export(out: &mut impl Write, context: &ExportContext<'_>) -> io::Result<()> {
    let stats = context.stats;
    let book = context.book;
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
        "    \"malformed_messages\": {},",
        stats.malformed_messages
    )?;
    writeln!(
        out,
        "    \"unknown_order_refs\": {},",
        stats.unknown_order_refs
    )?;
    writeln!(out, "    \"system_events\": {},", stats.system_events)?;
    writeln!(out, "    \"trading_actions\": {},", stats.trading_actions)?;
    writeln!(out, "    \"truncated\": {}", stats.truncated)?;
    writeln!(out, "  }},")?;
    write!(out, "  \"last_system_event\": ")?;
    write_optional_code(out, stats.last_system_event)?;
    writeln!(
        out,
        ",\n  \"last_system_event_timestamp_ns\": {},",
        stats
            .last_system_event_timestamp_ns
            .map_or_else(|| "null".to_string(), |timestamp| timestamp.to_string())
    )?;
    writeln!(out, "  \"message_type_counts\": {{")?;
    let mut first_type = true;
    for (msg_type, count) in stats.message_type_counts.iter().enumerate() {
        if *count == 0 {
            continue;
        }
        if !first_type {
            writeln!(out, ",")?;
        }
        write!(out, "    ")?;
        serde_json::to_writer(&mut *out, &message_type_label(msg_type as u8))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        write!(out, ": {count}")?;
        first_type = false;
    }
    writeln!(out, "\n  }},")?;
    write!(out, "  \"symbol_filter\": ")?;
    write_json_string_array(out, context.requested_symbols)?;
    writeln!(out, ",")?;
    write!(out, "  \"book_verification\": ")?;
    match context.verification {
        Some(Ok(())) => write!(out, "{{\"ok\": true}}")?,
        Some(Err(error)) => {
            write!(out, "{{\"ok\": false, \"error\": ")?;
            serde_json::to_writer(&mut *out, error)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            write!(out, "}}")?;
        }
        None => write!(out, "null")?,
    }
    writeln!(out, ",")?;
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

    for (symbol_index, (locate, symbol)) in book
        .symbols()
        .filter(|(locate, _)| {
            context
                .symbol_filter
                .is_none_or(|selected| selected.contains(locate))
        })
        .enumerate()
    {
        if symbol_index > 0 {
            writeln!(out, ",")?;
        }
        write!(out, "    {{\"stock_locate\": {locate}, \"symbol\": ")?;
        serde_json::to_writer(&mut *out, symbol.symbol())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        write!(out, ", \"trading_status\": ")?;
        if let Some(state) = symbol.trading_state {
            write!(out, "{{\"code\": ")?;
            write_optional_code(out, Some(state))?;
            write!(out, ", \"description\": ")?;
            serde_json::to_writer(&mut *out, trading_state_description(state))
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            write!(
                out,
                ", \"timestamp_ns\": {}",
                symbol
                    .trading_status_timestamp_ns
                    .map_or_else(|| "null".to_string(), |timestamp| timestamp.to_string())
            )?;
            write!(out, ", \"reason\": ")?;
            serde_json::to_writer(&mut *out, &trading_reason(symbol))
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            write!(out, "}}")?;
        } else {
            write!(out, "null")?;
        }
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

fn write_optional_code(out: &mut impl Write, code: Option<u8>) -> io::Result<()> {
    if let Some(code) = code {
        serde_json::to_writer(&mut *out, char::from(code).to_string().as_str())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    } else {
        write!(out, "null")
    }
}

fn write_json_string_array(out: &mut impl Write, values: &[String]) -> io::Result<()> {
    write!(out, "[")?;
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            write!(out, ", ")?;
        }
        serde_json::to_writer(&mut *out, value)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    }
    write!(out, "]")
}

fn write_json_level(out: &mut impl Write, price: u32, level: Level) -> io::Result<()> {
    write!(
        out,
        "{{\"price\": {price}, \"shares\": {}, \"orders\": {}}}",
        level.shares, level.orders
    )
}

fn write_csv_export(out: &mut impl Write, context: &ExportContext<'_>) -> io::Result<()> {
    writeln!(
        out,
        "version,messages,stock_directory,system_events,last_system_event,last_system_event_timestamp_ns,trading_actions,add_orders,cancel_orders,delete_orders,execute_orders,replace_orders,trades,ignored,malformed_messages,unknown_order_refs,truncated,message_type_counts,book_verified,verification_error,symbol_filter,stock_locate,symbol,trading_state,trading_status_timestamp_ns,trading_reason,side,price,shares,orders,symbol_adds,symbol_trades,symbol_traded_shares,symbol_notional,symbol_vwap"
    )?;

    let mut row_count = 0;
    for (locate, symbol) in context.book.symbols().filter(|(locate, _)| {
        context
            .symbol_filter
            .is_none_or(|selected| selected.contains(locate))
    }) {
        let mut has_levels = false;
        for (price, level) in symbol.bids.iter().rev() {
            write_csv_row(out, context, locate, symbol, "bid", Some((*price, *level)))?;
            has_levels = true;
            row_count += 1;
        }
        for (price, level) in &symbol.asks {
            write_csv_row(out, context, locate, symbol, "ask", Some((*price, *level)))?;
            has_levels = true;
            row_count += 1;
        }
        if !has_levels {
            write_csv_row(out, context, locate, symbol, "", None)?;
            row_count += 1;
        }
    }
    if row_count == 0 {
        write_csv_audit_row(out, context)?;
    }
    Ok(())
}

fn write_csv_row(
    out: &mut impl Write,
    context: &ExportContext<'_>,
    locate: u16,
    symbol: &SymbolBook,
    side: &str,
    level: Option<(u32, Level)>,
) -> io::Result<()> {
    write!(out, "{},", env!("CARGO_PKG_VERSION"))?;
    write_csv_audit_fields(out, context)?;
    write!(out, "{locate},")?;
    write_csv_field(out, symbol.symbol())?;
    write!(out, ",")?;
    write_csv_field(
        out,
        &symbol
            .trading_state
            .map_or_else(String::new, |state| char::from(state).to_string()),
    )?;
    write!(out, ",")?;
    write!(
        out,
        "{}",
        symbol
            .trading_status_timestamp_ns
            .map_or_else(String::new, |timestamp| timestamp.to_string())
    )?;
    write!(out, ",")?;
    write_csv_field(out, &trading_reason(symbol))?;
    write!(out, ",{side},")?;
    if let Some((price, level)) = level {
        write!(out, "{price},{},{}", level.shares, level.orders)?;
    } else {
        write!(out, ",,")?;
    }
    write!(
        out,
        ",{},{},{},{},{}",
        symbol.stats.adds,
        symbol.stats.trades,
        symbol.stats.traded_shares,
        symbol.stats.notional,
        symbol
            .stats
            .vwap()
            .map_or_else(String::new, |vwap| format!("{vwap:.4}"))
    )?;
    writeln!(out)
}

fn write_csv_audit_row(out: &mut impl Write, context: &ExportContext<'_>) -> io::Result<()> {
    write!(out, "{},", env!("CARGO_PKG_VERSION"))?;
    write_csv_audit_fields(out, context)?;
    for _ in 0..13 {
        write!(out, ",")?;
    }
    writeln!(out)
}

fn write_csv_audit_fields(out: &mut impl Write, context: &ExportContext<'_>) -> io::Result<()> {
    let stats = context.stats;
    write!(
        out,
        "{},{},{},{},{},{},{},{},{},{},{},{},{},{},",
        stats.messages,
        stats.stock_directory,
        stats.system_events,
        stats
            .last_system_event
            .map_or_else(String::new, |code| char::from(code).to_string()),
        stats
            .last_system_event_timestamp_ns
            .map_or_else(String::new, |timestamp| timestamp.to_string()),
        stats.trading_actions,
        stats.add_orders,
        stats.cancel_orders,
        stats.delete_orders,
        stats.execute_orders,
        stats.replace_orders,
        stats.trades,
        stats.ignored,
        stats.malformed_messages
    )?;
    write!(out, "{},{},", stats.unknown_order_refs, stats.truncated)?;
    write_csv_field(out, &format_message_type_counts(stats))?;
    write!(out, ",")?;
    match context.verification {
        Some(Ok(())) => write!(out, "true,")?,
        Some(Err(_)) => write!(out, "false,")?,
        None => write!(out, ",")?,
    }
    if let Some(Err(error)) = context.verification {
        write_csv_field(out, error)?;
    }
    write!(out, ",")?;
    write_csv_field(out, &context.requested_symbols.join(";"))?;
    write!(out, ",")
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

fn trading_state_description(state: u8) -> &'static str {
    match state {
        b'H' => "halted",
        b'P' => "paused",
        b'Q' => "quotation only",
        b'T' => "trading",
        _ => "unknown",
    }
}

fn trading_reason(symbol: &SymbolBook) -> String {
    String::from_utf8_lossy(&symbol.trading_reason)
        .trim_end_matches([' ', '\0'])
        .to_string()
}

fn print_top_symbols(lob: &LimitOrderBook, top: usize, symbol_filter: Option<&BTreeSet<u16>>) {
    if top == 0 {
        return;
    }
    let mut rows: Vec<_> = lob
        .symbols()
        .filter(|(locate, s)| {
            s.stats.trades > 0 && symbol_filter.is_none_or(|selected| selected.contains(locate))
        })
        .collect();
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
    if let Some(state) = sym.trading_state {
        println!(
            "Trading status: {} ({}) at {} ns; reason: {}",
            trading_state_description(state),
            char::from(state),
            sym.trading_status_timestamp_ns
                .map_or_else(|| "unknown".to_string(), |timestamp| timestamp.to_string()),
            trading_reason(sym)
        );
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
        assert!(matches!(
            parse_args_from(["--strict"].map(str::to_string).into_iter()),
            Ok(CliAction::Run(Config { strict: true, .. }))
        ));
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
        let mut stats = ReplayStats {
            messages: 3,
            system_events: 1,
            trading_actions: 1,
            last_system_event: Some(b'Q'),
            last_system_event_timestamp_ns: Some(1),
            ..ReplayStats::default()
        };
        stats.message_type_counts[b'S' as usize] = 1;
        stats.message_type_counts[b'H' as usize] = 1;
        book.set_trading_status(1, b'H', *b"NEWS", 2);
        let context = ExportContext {
            stats: &stats,
            book: &book,
            symbol_filter: None,
            requested_symbols: &[],
            verification: None,
        };
        let mut output = Vec::new();

        write_json_export(&mut output, &context).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(value["replay"]["messages"], 3);
        assert_eq!(value["last_system_event"], "Q");
        assert_eq!(value["last_system_event_timestamp_ns"], 1);
        assert_eq!(value["message_type_counts"]["H"], 1);
        assert_eq!(value["symbols"][0]["symbol"], "AAPL");
        assert_eq!(value["symbols"][0]["trading_status"]["code"], "H");
        assert_eq!(value["symbols"][0]["trading_status"]["timestamp_ns"], 2);
        assert_eq!(value["symbols"][0]["trading_status"]["reason"], "NEWS");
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
        let stats = ReplayStats::default();
        let context = ExportContext {
            stats: &stats,
            book: &book,
            symbol_filter: None,
            requested_symbols: &[],
            verification: None,
        };
        let mut output = Vec::new();

        write_csv_export(&mut output, &context).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("\"AB,C\",,,,bid,12345,250,1"));
    }

    #[test]
    fn csv_export_keeps_audit_data_when_no_symbols_exist() {
        let book = LimitOrderBook::new();
        let stats = ReplayStats::default();
        let context = ExportContext {
            stats: &stats,
            book: &book,
            symbol_filter: None,
            requested_symbols: &[],
            verification: None,
        };
        let mut output = Vec::new();

        write_csv_export(&mut output, &context).unwrap();
        let output = String::from_utf8(output).unwrap();
        let mut lines = output.lines();
        let headers = lines.next().unwrap().split(',').count();
        assert_eq!(lines.next().unwrap().split(',').count(), headers);
        assert!(lines.next().is_none());
    }

    #[test]
    fn symbol_selection_is_case_insensitive_and_export_only() {
        let mut book = LimitOrderBook::new();
        for (reference, locate, ticker) in [(1, 1, *b"AAPL    "), (2, 2, *b"MSFT    ")] {
            book.set_stock(locate, ticker);
            book.process_add_order(nasdaq_parser::book::Order {
                order_reference_number: reference,
                shares: 250,
                price: 12_345,
                is_buy: true,
                stock_locate: locate,
            });
        }
        let requested = vec!["aapl".to_string()];
        let filter = resolve_symbol_filter(&book, &requested).unwrap().unwrap();
        assert_eq!(filter, BTreeSet::from([1]));
        assert_eq!(book.resting_orders.len(), 2);

        let stats = ReplayStats::default();
        let context = ExportContext {
            stats: &stats,
            book: &book,
            symbol_filter: Some(&filter),
            requested_symbols: &requested,
            verification: None,
        };
        let mut output = Vec::new();
        write_json_export(&mut output, &context).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["symbols"].as_array().unwrap().len(), 1);
        assert_eq!(value["symbols"][0]["symbol"], "AAPL");
        assert_eq!(value["book"]["resting_orders"], 2);
    }

    #[test]
    fn unknown_selected_symbols_are_an_explicit_error() {
        let book = LimitOrderBook::new();
        let error = resolve_symbol_filter(&book, &["MISSING".to_string()]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn strict_mode_fails_only_on_audit_issues_or_bad_verification() {
        let clean = ReplayStats::default();
        assert!(!replay_failed(&clean, true, Some(&Ok(()))));

        let mut malformed = clean;
        malformed.malformed_messages = 1;
        malformed.ignored = 1;
        assert!(!replay_failed(&malformed, false, None));
        assert!(replay_failed(&malformed, true, Some(&Ok(()))));

        let mut unknown_ref = clean;
        unknown_ref.unknown_order_refs = 1;
        assert!(replay_failed(&unknown_ref, true, Some(&Ok(()))));

        let mut truncated = clean;
        truncated.truncated = true;
        assert!(replay_failed(&truncated, false, None));

        let unsupported_only = ReplayStats {
            ignored: 1,
            ..ReplayStats::default()
        };
        assert!(!replay_failed(&unsupported_only, true, Some(&Ok(()))));
        assert!(replay_failed(
            &clean,
            false,
            Some(&Err("bad book".to_string()))
        ));
    }
}
