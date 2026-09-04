// src/book.rs
use std::collections::HashMap;

#[derive(Debug, Clone, Copy)]
pub struct Order {
    pub order_reference_number: u64,
    pub shares: u32,
    pub price: u32,
    pub is_buy: bool,
}

pub struct LimitOrderBook {
    pub resting_orders: HashMap<u64, Order>,
    pub total_buy_shares: u64,
    pub total_sell_shares: u64,
}

impl LimitOrderBook {
    pub fn new() -> Self {
        Self {
            // Pre-allocate memory so we don't trigger slow reallocations on the hot path
            resting_orders: HashMap::with_capacity(10_000_000),
            total_buy_shares: 0,
            total_sell_shares: 0,
        }
    }

    pub fn process_add_order(&mut self, order: Order) {
        if order.is_buy {
            self.total_buy_shares += order.shares as u64;
        } else {
            self.total_sell_shares += order.shares as u64;
        }
        
        self.resting_orders.insert(order.order_reference_number, order);
    }

    pub fn process_delete_order(&mut self, order_ref: u64) {
        // Remove the order completely from the book
        self.resting_orders.remove(&order_ref);
    }

    pub fn process_execute_order(&mut self, order_ref: u64, executed_shares: u32) {
        // Find the resting order. 
        if let Some(order) = self.resting_orders.get_mut(&order_ref) {
            if order.shares <= executed_shares {
                // The order is fully filled, remove it from the book
                self.resting_orders.remove(&order_ref);
            } else {
                // Partial fill, reduce the remaining shares
                order.shares -= executed_shares;
            }
        }
    }

    pub fn process_cancel_order(&mut self, order_ref: u64, canceled_shares: u32) {
        if let Some(order) = self.resting_orders.get_mut(&order_ref) {
            if order.shares <= canceled_shares {
                self.resting_orders.remove(&order_ref);
            } else {
                order.shares -= canceled_shares;
            }
        }
    }
  }