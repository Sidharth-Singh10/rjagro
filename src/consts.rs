pub const CUSTOMER_ADVANCES_ACCOUNT_ID: i32 = 113;
pub const LIABILITY_ACCOUNT_ID: i32 = 105;
pub const CASH_ACCOUNT_ID: i32 = 101;
pub const REVENUE_ACCOUNT_ID: i32 = 108;
pub const RECEIVABLE_ACCOUNT_ID: i32 = 110;
pub const LOAN_ACCOUNT_ID: i32 = 111;
pub const INTEREST_ACCOUNT_ID: i32 = 112;

// Inventory (asset) accounts, derived from an item's category.
pub const FEED_INVENTORY_ACCOUNT_ID: i32 = 103;
pub const MEDICINE_INVENTORY_ACCOUNT_ID: i32 = 102;
pub const CHICKS_INVENTORY_ACCOUNT_ID: i32 = 104;

use rust_decimal::{Decimal, RoundingStrategy};

/// Round a rupee amount to the 2-decimal precision used by orders, receipts,
/// journals and ledger balances (half away from zero, matching PostgreSQL numeric).
pub fn round_money(amount: Decimal) -> Decimal {
    amount.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
}

/// True when `amount` has no more than 2 meaningful decimal places
/// (trailing zeroes do not count, so `100.500` is accepted as `100.5`).
pub fn has_at_most_two_decimals(amount: Decimal) -> bool {
    amount.normalize().scale() <= 2
}
