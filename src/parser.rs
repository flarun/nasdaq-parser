// src/parser.rs

#[derive(Debug, PartialEq)]
pub struct MessageHeader {
    pub msg_type: u8,
    pub stock_locate: u16,
    pub tracking_number: u16,
    pub timestamp_ns: u64,
}

/// Parses the standard 11-byte ITCH 5.0 message header.
/// Uses zero-copy bitwise operations.
#[inline(always)]
pub fn parse_header(bytes: &[u8]) -> MessageHeader {
    let stock_locate = (bytes[1] as u16) << 8 | (bytes[2] as u16);
    
    let tracking_number = (bytes[3] as u16) << 8 | (bytes[4] as u16);
    
    let timestamp_ns = ((bytes[5] as u64) << 40)
        | ((bytes[6] as u64) << 32)
        | ((bytes[7] as u64) << 24)
        | ((bytes[8] as u64) << 16)
        | ((bytes[9] as u64) << 8)
        | (bytes[10] as u64);

    MessageHeader {
        msg_type: bytes[0],
        stock_locate,
        tracking_number,
        timestamp_ns,
    }
}

#[derive(Debug)]
pub struct AddOrderMessage {
    pub order_reference_number: u64,
    pub is_buy: bool,
    pub shares: u32,
    pub stock: [u8; 8], // 8-byte ASCII ticker
    pub price: u32,     // Implied 4 decimal places
}

/// Parses the 36-byte 'Add Order' message.
#[inline(always)]
pub fn parse_add_order(bytes: &[u8]) -> AddOrderMessage {
    // Order Ref: bytes 11-18
    let order_reference_number = u64::from_be_bytes(bytes[11..19].try_into().unwrap());
    
    // Shares: bytes 20-23
    let shares = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    
    // Stock Ticker: bytes 24-31
    let mut stock = [0u8; 8];
    stock.copy_from_slice(&bytes[24..32]);
    
    // Price: bytes 32-35
    let price = u32::from_be_bytes(bytes[32..36].try_into().unwrap());

    AddOrderMessage {
        order_reference_number,
        is_buy: bytes[19] == b'B', // 'B' for Buy, 'S' for Sell
        shares,
        stock,
        price,
    }
}

#[derive(Debug)]
pub struct OrderDeletedMessage {
    pub order_reference_number: u64,
}

/// Parses the 19-byte 'Order Delete' message
#[inline(always)]
pub fn parse_order_delete(bytes: &[u8]) -> OrderDeletedMessage {
    let order_reference_number = u64::from_be_bytes(bytes[11..19].try_into().unwrap());
    OrderDeletedMessage { order_reference_number }
}

#[derive(Debug)]
pub struct OrderExecutedMessage {
    pub order_reference_number: u64,
    pub executed_shares: u32,
}

/// Parses the 31-byte 'Order Executed' message
#[inline(always)]
pub fn parse_order_execute(bytes: &[u8]) -> OrderExecutedMessage {
    let order_reference_number = u64::from_be_bytes(bytes[11..19].try_into().unwrap());
    let executed_shares = u32::from_be_bytes(bytes[19..23].try_into().unwrap());
    
    OrderExecutedMessage {
        order_reference_number,
        executed_shares,
    }
}

#[derive(Debug)]
pub struct OrderCancelMessage {
    pub order_reference_number: u64,
    pub canceled_shares: u32,
}

#[inline(always)]
pub fn parse_order_cancel(bytes: &[u8]) -> OrderCancelMessage {
    OrderCancelMessage {
        order_reference_number: u64::from_be_bytes(bytes[11..19].try_into().unwrap()),
        canceled_shares: u32::from_be_bytes(bytes[19..23].try_into().unwrap()),
    }
}

#[derive(Debug)]
pub struct OrderExecutedWithPriceMessage {
    pub order_reference_number: u64,
    pub executed_shares: u32,
    pub execution_price: u32,
}

/// Parses the 36-byte 'Order Executed With Price' message
#[inline(always)]
pub fn parse_order_execute_with_price(bytes: &[u8]) -> OrderExecutedWithPriceMessage {
    let order_reference_number = u64::from_be_bytes(bytes[11..19].try_into().unwrap());
    let executed_shares = u32::from_be_bytes(bytes[19..23].try_into().unwrap());
    let execution_price = u32::from_be_bytes(bytes[32..36].try_into().unwrap());

    OrderExecutedWithPriceMessage {
        order_reference_number,
        executed_shares,
        execution_price,
    }
}