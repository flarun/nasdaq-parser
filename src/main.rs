// src/main.rs

mod parser;
mod book;

use std::fs::File;
use std::time::Instant;
use memmap2::MmapOptions;
use parser::{parse_header, parse_add_order, parse_order_delete, parse_order_execute};
use book::{LimitOrderBook, Order};

fn main() -> std::io::Result<()> {
    println!("=== HFT NASDAQ ITCH Parser ===");

    let file_path = "data/sample.ITCH_50"; 
    
    let file = match File::open(file_path) {
        Ok(f) => f,
        Err(_) => {
            println!("Could not find '{}'.", file_path);
            return Ok(()); 
        }
    };

    let mmap = unsafe { MmapOptions::new().map(&file)? };
    println!("Successfully memory-mapped file: {} bytes", mmap.len());

    // Initialize our Limit Order Book
    let mut lob = LimitOrderBook::new();

    let start = Instant::now();
    let mut offset = 0;
    
    // Tracking metrics
    let mut message_count = 0;
    let mut add_order_count = 0;
    let mut delete_order_count = 0;
    let mut execute_order_count = 0;

    while offset < mmap.len() {
        if offset + 2 > mmap.len() { break; }
        
        // Read 2-byte message length (Big Endian)
        let msg_len = (mmap[offset] as u16) << 8 | (mmap[offset + 1] as u16);
        let msg_len = msg_len as usize;
        offset += 2;

        if msg_len >= 11 && offset + msg_len <= mmap.len() {
            let msg_bytes = &mmap[offset..offset + msg_len];
            
            // Parse the 11-byte header
            let header = parse_header(&msg_bytes[0..11]);
            
            // We can match directly on the ASCII byte representations
            match (header.msg_type, msg_len) {
                (b'A', 36) => {
                    let add_msg = parse_add_order(msg_bytes);
                    lob.process_add_order(Order {
                        order_reference_number: add_msg.order_reference_number,
                        shares: add_msg.shares,
                        price: add_msg.price,
                        is_buy: add_msg.is_buy,
                    });
                    add_order_count += 1;
                }
                (b'D', 19) => {
                    let del_msg = parse_order_delete(msg_bytes);
                    lob.process_delete_order(del_msg.order_reference_number);
                    delete_order_count += 1;
                }
                (b'E', 31) => {
                    let exec_msg = parse_order_execute(msg_bytes);
                    lob.process_execute_order(exec_msg.order_reference_number, exec_msg.executed_shares);
                    execute_order_count += 1;
                }
                _ => {
                    // Ignore all other message types for now
                }
            }
            
            message_count += 1;

            // Progress indicator: Print every 10 million messages
            if message_count % 10_000_000 == 0 {
                let elapsed = start.elapsed().as_secs_f64();
                println!("Parsed {}M messages... ({:.2}M msgs/sec)", 
                    message_count / 1_000_000, 
                    (message_count as f64 / 1_000_000.0) / elapsed
                );
            }
        }

        offset += msg_len;
    }

    let elapsed = start.elapsed();
    println!("\n=== PARSE COMPLETE ===");
    println!("Total Messages Parsed: {}", message_count);
    println!("Total Add Orders:      {}", add_order_count);
    println!("Total Delete Orders:   {}", delete_order_count);
    println!("Total Execute Orders:  {}", execute_order_count);
    println!("Resting Orders in LOB: {}", lob.resting_orders.len());
    println!("Time Elapsed:          {:.2?}", elapsed);
    println!("Final Throughput:      {:.2} million msgs/sec", (message_count as f64 / 1_000_000.0) / elapsed.as_secs_f64());

    Ok(())
}