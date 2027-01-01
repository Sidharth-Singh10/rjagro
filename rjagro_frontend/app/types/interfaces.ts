import { ItemCategory } from "./enums";

export interface Item {
  item_code: string;
  item_name: string;
  item_category: ItemCategory;
  unit: string;
}

export interface Purchase {
  payment_type: string;
  purchase_id: number;
  item_code: string;
  item_name: string;
  cost_per_unit: number;
  total_cost: number;
  quantity: number;
  purchase_date: string;
  supplier_id: number;
  created_by: number;
  payment_account?: LedgerAccountType;
  purchase_order_id?: number | null;
}

export interface PurchaseOrderItem {
  item_code: string;
  quantity: number;
  cost_per_unit: number;
}

export interface PurchaseOrderPayload {
  supplier_id: number;
  supplier: string;
  purchase_date: string;
  payment_type: string;
  created_by: number;
  items: PurchaseOrderItem[];
}

export interface NewPurchase {
  item_code: string;
  item_name: string;
  cost_per_unit: number | '';
  quantity: number | '';
  supplier: string;
  purchase_date: string;
  payment_type: string;
  supplier_id?: number;
  payment_account?: LedgerAccountType;
  inventory_account_id?: number;
  payment_account_id?: number;
}

export interface Farmer {
  farmer_id: number;
  name: string;
  phone_number: string;
  address: string;
  bank_account_no: string;
  bank_name: string;
  ifsc_code: string;
  area_size: number;
  created_at: string;
}

export interface NewFarmer {
  name: string;
  phone_number: string;
  address: string;
  bank_account_no: string;
  bank_name: string;
  ifsc_code: string;
  area_size: number | '';
}

export interface Supplier {
  supplier_id: number;
  supplier_type: SupplierType;
  name: string;
  phone_number: string;
  address: string;
  bank_account_no: string;
  bank_name: string;
  ifsc_code: string;
  created_at: string;
  amount_due: string;
}

export interface SupplierPayload {
  supplier_type: SupplierType;
  name: string;
  phone_number: string;
  address: string;
  bank_account_no: string;
  bank_name: string;
  ifsc_code: string;
}
export enum SupplierType {
  Feed = 'Feed',
  Chick = 'Chick',
  Medicine = 'Medicine',
}


export interface Trader {
  trader_id: number;
  name: string;
  amount_due: string;
  phone_number: string;
  address: string;
  bank_account_no: string;
  bank_name: string;
  ifsc_code: string;
  created_at: string;
}

export interface NewTrader {
  name: string;
  phone_number: string;
  address: string;
  bank_account_no: string;
  bank_name: string;
  ifsc_code: string;
}

export interface ProductionLine {
  line_id: number;
  line_name: string;
  supervisor_id: number;
  supervisor_name: string;
  created_at: string;
}

export interface ProductionLinePayload {
  line_name: string;
  supervisor_id: number | '';
}

export interface SupervisorSimplified {
  user_id: number;
  name: string;
  role: string;
}

export interface Batch {
  batch_id: number;
  line_id: number;
  supervisor_id: number;
  supervisor_name: string;
  farmer_id: number;
  farmer_name: string;
  start_date: string;
  end_date: string;
  initial_bird_count: number;
  current_bird_count: number;
  status: string;
  created_at: string;
  avg_body_weight?: string | null;
  activated_at?: string | null;
  closed_at?: string | null;
  farm?: Farm | null;
  bird_ledger_reconciled_at?: string | null;
  bird_ledger_opening_count?: number | null;
}

export interface Farm {
  farm_id: number;
  farmer_id: number;
  code: string;
  name: string;
  location?: string | null;
  video_url?: string | null;
  gmaps_url?: string | null;
  created_at: string;
}

export interface FarmPayload {
  farmer_id: number | '';
  code: string;
  name: string;
  location: string;
  video_url: string;
  gmaps_url: string;
}

export interface Timeslot {
  timeslot_id: number;
  batch_id: number;
  slot_start: string;
  slot_end: string;
  created_at: string;
}

export interface BatchPayload {
  line_id: number | '';
  supervisor_id: number | '';
  farmer_id: number | '';
  start_date: string;
  end_date: string;
  initial_bird_count: number | '';
  current_bird_count: number | '';
  chick_item_code: string[];
  created_by: number | '';
}

export interface BatchRequirement {
  requirement_id: number;
  line_id: number;
  line_name: string;
  batch_id: number;
  supervisor_name: string;
  farmer_name: string;
  item_code: string;
  item_name: string;
  item_unit: string;
  quantity: string;
  status: string;
  request_date: string;
}

export interface NewBatchRequirement {
  batch_id: number | '';
  item_code: string;
  quantity: number | '';
}

export interface BatchAllocation {
  allocation_id: number;
  requirement_id: number;
  allocated_qty: string;
  allocation_date: string;
  allocated_value: string;
  allocated_by: number;
}

export interface NewBatchAllocation {
  requirement_id: number | '';
  allocated_qty: number | '';
  allocated_by: number | '';
}


export interface Inventory {
  item_code: string;
  current_qty: number;
  last_updated: string;
}

export interface InventoryWithItemDetails extends Inventory {
  item_name?: string; // Joined from items table on frontend
  unit?: string; // Joined from items table on frontend
}

export interface NewInventory {
  item_code: string;
  item_name: string;
  current_qty: number | '';
}

export interface InventoryPayload {
  item_code: string;
  current_qty: number;
}

export enum MovementType {
  PURCHASE = 'purchase',
  ALLOCATION = 'allocation',
  ADJUSTMENT = 'adjustment',
  TRANSFER = 'transfer'
}

export interface InventoryMovement {
  movement_id: number;
  item_code: string;
  qty_change: number;
  movement_type: MovementType;
  reference_id?: number;
  movement_date: string;
}

export interface InventoryMovementPayload {
  item_code: string;
  qty_change: number;
  movement_type: MovementType;
  reference_id?: number;
  movement_date: string;
}

export interface NewInventoryMovement {
  item_code: string;
  item_name: string;
  qty_change: number | '';
  movement_type: MovementType;
  reference_id: number | '';
  movement_date: string;
}

export enum LedgerAccountType {
  Asset = "Asset",
  Liability = "Liability",
  Equity = "Equity",
  Revenue = "Revenue",
  Expense = "Expense"
}

export interface LedgerEntry {
  entry_id: number;
  account_id: number;
  account_name?: string;
  account_type?: string;
  debit?: number;
  credit?: number;
  txn_date: string;
  reference_table?: string;
  reference_id?: number;
  narration?: string;
  txn_group_id: string;
  created_at: string;
  created_by?: number;
  created_by_name?: string;
}

export interface LedgerEntryPayload {
  account_id: number;
  debit?: number;
  credit?: number;
  txn_date: string;
  reference_table?: string;
  reference_id?: number;
  narration?: string;
  created_by?: number;
}

export interface NewLedgerEntry {
  account_id: number | '';
  debit: number | '';
  credit: number | '';
  txn_date: string;
  reference_table: string;
  reference_id: number | '';
  narration: string;
}

export interface PaginatedLedgerEntries {
  items: LedgerEntry[];
  page: number;
  page_size: number;
  total_count: number;
  total_pages: number;
  total_debit: number;
  total_credit: number;
}

export interface LedgerMonthAccountSummary {
  /** Month key, e.g. "2026-09". */
  month: string;
  account_id: number;
  total_debit: number;
  total_credit: number;
  count: number;
}

export interface SupplierPaymentTotal {
  supplier_id: number;
  total: number;
  count: number;
}

export interface TraderPaymentTotal {
  trader_id: number;
  total: number;
  count: number;
}

export interface PaginatedInventoryMovements {
  items: InventoryMovement[];
  page: number;
  page_size: number;
  total_count: number;
  total_pages: number;
}

export interface PaginatedStockReceipts {
  items: StockReceipt[];
  page: number;
  page_size: number;
  total_count: number;
  total_pages: number;
}

export interface PaginatedPurchases {
  items: Purchase[];
  page: number;
  page_size: number;
  total_count: number;
  total_pages: number;
  total_amount: number;
}

export interface PaginatedAllocationLines {
  items: BatchAllocationLine[];
  page: number;
  page_size: number;
  total_count: number;
  total_pages: number;
}

export interface PaginatedAllocations {
  items: BatchAllocation[];
  page: number;
  page_size: number;
  total_count: number;
  total_pages: number;
}

export interface FeedSummary {
  feed_on_hand: number;
  avg_daily_consumption: number;
  days_cover: number;
}

export interface AllocationCategoryTotal {
  month: string;
  category: string;
  total: number;
}

export interface AllocationBatchCost {
  batch_id: number;
  category: string;
  total: number;
}

export interface BatchFcr {
  batch_id: number;
  feed_kg: number;
  weight_kg: number;
  fcr: number;
}

export interface BatchFeedLine {
  item_code: string;
  item_name: string;
  qty: number;
  unit?: string;
  kg: number;
  returned_qty?: number;
  returned_kg?: number;
}

export interface StockReceiptPayload {
  purchase_id?: number;
  item_code: string;
  received_qty: number;
  unit_cost: number;
  received_date: string;
  supplier?: string;
}


export interface StockReceipt {
  lot_id: number;
  purchase_id?: number;
  item_code: string;
  item_name?: string;
  received_qty: number;
  remaining_qty: number;
  unit_cost: number;
  received_date: string;
  supplier?: string;
}

export interface NewStockReceipt {
  purchase_id: number | '';
  item_code: string;
  item_name: string;
  received_qty: number | '';
  remaining_qty: number | '';
  unit_cost: number | '';
  received_date: string;
  supplier: string;
}

export interface BatchAllocationLine {
  allocation_line_id: number;
  allocation_id: number;
  batch_id?: number;
  lot_id: number;
  qty: number;
  unit_cost: number;
  line_value: number;
  allocation_date?: string;
  requirement_id?: number;
  item_code?: string;
  item_name?: string;
  lot_number?: string;
}

export interface BatchAllocationLinePayload {
  allocation_id: number;
  lot_id: number;
  qty: number;
  unit_cost: number;
  line_value: number;
}

export interface NewBatchAllocationLine {
  allocation_id: number | '';
  lot_id: number | '';
  qty: number | '';
  unit_cost: number | '';
}

export interface LedgerAccount {
  account_id: number;
  name: string;
  account_type: string;
  current_balance: number;
  created_at: string;
}

export interface NewLedgerAccount {
  name: string;
  account_type: string;
  current_balance: number | '';
}

export interface LedgerAccountPayload {
  name: string;
  account_type: string;
  current_balance: number;
}

export interface PurchasePayload {
  item_code: string;
  cost_per_unit: number;
  total_cost?: number;
  purchase_date: string;
  supplier: string;
  supplier_id?: number;
  quantity: number;
  created_by: number;
  payment_type: string;
  payment_account: LedgerAccountType;
  inventory_account_id?: number;
  payment_account_id?: number;
}


export interface FarmerCommissionHistory {
  id: number;
  farmer_id: number;
  commission_amount: number;
  description?: string;
  created_at: string;
}

export interface CreateFarmerCommission {
  farmer_id: number;
  commission_amount: number | '';
  description: string;
  created_by?: number;
}

export interface BirdCountHistory {
  record_id: number;
  batch_id: number;
  batch_line_id?: number;
  farmer_name?: string;
  record_date: string;
  deaths: number;
  additions: number;
  notes: string;
  created_at: string;
}

export interface BirdCountHistoryPayload {
  batch_id: number;
  record_date: string;
  deaths: number;
  additions: number;
  notes?: string;
}

export interface NewBirdCountHistory {
  batch_id: number | '';
  record_date: string;
  deaths: number | '';
  additions: number | '';
  notes: string;
}

export interface BatchClosure {
  id: number;
  batch_id: number;
  start_date: string;
  end_date: string;
  initial_chicken_count: number;
  available_chicken_count: number;
  revenue: number;
  gross_profit: number;
}

export interface BatchClosurePayload {
  batch_id: number;
  start_date: string;
  end_date: string;
  initial_chicken_count: number;
  available_chicken_count: number;
  revenue: number;
  gross_profit: number;
}

export interface CreateBatchClosure {
  batch_id: number | '';
  start_date: string;
  end_date: string;
  initial_chicken_count: number | '';
  available_chicken_count: number | '';
  revenue: number | '';
  gross_profit: number | '';
}

export interface BatchSale {
  id: number;
  item_code: string;
  item_name: string;
  batch_id: number;
  trader_id: number;
  app_trader_id?: number | null;
  avg_weight: number;
  rate: number;
  quantity: number;
  value: number;
  created_at: string;
  payment_type?: string;
  sale_date?: string;
}

export interface BatchSalePayload {
  approval?: { reason: string; expected_limit: string; expected_balance: string };
  item_code: string;
  batch_id: number;
  trader_id: number;
  avg_weight: number;
  rate: number;
  quantity: number;
  payment_type: string;
  created_by: number;
  app_trader_id?: number;
  sale_date: string;
}

export interface BatchSaleVoid {
  void_id: number;
  sale_id: number;
  batch_id: number;
  item_code: string;
  trader_id: number;
  app_trader_id?: number | null;
  avg_weight: number;
  rate: number;
  quantity: number;
  value: number;
  payment_type: string;
  sale_date: string;
  order_id?: number | null;
  reason: string;
  voided_by: number;
  voided_by_name?: string | null;
  voided_at: string;
  txn_group_id: string;
}

export interface VoidBatchSalePayload {
  reason: string;
}

export interface AppTrader {
  id: number;
  name: string;
  phone: string;
  email: string;
  credit_limit?: string | null;
  credit_terms_days?: number | null;
  linked_trader_id?: number | null;
}

export interface TraderLedgerView {
  trader_id: number;
  total_debits: string;
  total_payments: string;
  balance: string;
  current_balance?: string;
  opening_balance?: string;
  period_debits?: string;
  period_payments?: string;
  period_movement?: string;
  closing_balance?: string;
  entries: TraderLedgerEntryView[];
}

export interface TraderLedgerEntryView {
  id?: number | null;
  order_id?: number | null;
  inquiry_number?: string | null;
  entry_type: string;
  amount: string;
  payment_mode?: string | null;
  screenshot_url?: string | null;
  created_at: string;
}

export interface CreateTraderPaymentPayload {
  amount: number;
  payment_mode: string;
  screenshot_url?: string;
  idempotency_key: string;
}

export interface NewBatchSale {
  item_code: string;
  item_name: string;
  batch_id: number | '';
  farmer_name: string;
  trader_id: number | '';
  trader_name: string;
  avg_weight: number | '';
  rate: number | '';
  quantity: number | '';
  value: number | '';
  payment_type: string;
}

export interface StockReturn {
  return_id: number;
  allocation_line_id: number;
  batch_id: number;
  return_qty: number;
  unit_cost: number;
  return_value: number;
  return_date: string;
  created_at: string;
  item_code: string;
  lot_id: number;
}

export interface StockReturnPayload {
  allocation_line_id: number;
  batch_id: number;
  return_qty: number;
  unit_cost: number;
  return_value: number;
  return_date: string;
}

/** One allocation line that still has quantity available to return. */
export interface ReturnableAllocationLine {
  allocation_line_id: number;
  lot_id: number;
  allocated_qty: number;
  returned_qty: number;
  returnable_qty: number;
  unit_cost: number;
}

export interface SupplierPayable {
  purchase_id: number;
  purchase_date: string;
  item_code: string;
  quantity: string;
  total_cost: string;
}

export interface SupplierPayment {
  payment_id: number,
  supplier_id: number,
  amount: number,
  payment_date: string,
  payment_mode: string,
  reference_number: string,
  txn_group_id: string,
  notes: string,
  created_at: string,
}

export interface SupplierPaymentPayload {
  supplier_id: number;
  amount: number;
  payment_date: string; // "YYYY-MM-DD"
  payment_mode: string;
  reference_number?: string;
  notes?: string;
  created_by: number;
}

export interface SupplierLedgerEntry {
  date: string,
  description: string,
  reference: string,
  amount: string,
  entry_type: string | null,
  purchase_id: number | null,
  purchase_order_id: number | null,
  payment_id: number | null,
}

export interface SupplierHistoryEntry extends SupplierLedgerEntry {
  purchases: SupplierLedgerEntry[],
}

export interface TraderReceivable {
  id: number,
  batch_id: number,
  item_code: string,
  quantity: number,
  total_cost: number,
  sale_date: string,
}

export interface TraderPayment {
  payment_id: number,
  trader_id: number,
  amount: number,
  payment_date: string,
  payment_mode: string,
  reference_number: string,
  txn_group_id: string,
  notes: string,
  created_at: string,
}

export interface TraderPaymentPayload {
  trader_id: number;
  amount: number;
  payment_date: string; // "YYYY-MM-DD"
  payment_mode: string;
  reference_number?: string;
  notes?: string;
  created_by: number;
  idempotency_key: string;
}

export interface TraderLedgerEntry {
  date: string,
  description: string,
  reference: string,
  amount: string,
  entry_type: string,
}

export interface GrowingChargesInputs {
  batch_id: number;
  bird_shortage: number;
  other_deduction: number;
  bird_shortage_cost: number;
  fcr_incentive: number;
  market_incentive: number;
  tds_per: number;
}


export interface Loan {
  loan_id: number;
  lender_name: string;
  principal_amount: number;
  interest_rate: number | null;
  loan_date: string;
  due_date: string | null;
  outstanding_balance: number;
  status: string;
  txn_group_id: string | null;
  notes: string | null;
  created_at: string;
  created_by: number | null;
}

export interface LoanPayload {
  lender_name: string;
  principal_amount: number;
  interest_rate?: number;
  loan_date: string;
  due_date?: string;
  notes?: string;
  created_by: number;
}

export interface NewLoan {
  lender_name: string;
  principal_amount: number | '';
  interest_rate: number | '';
  loan_date: string;
  due_date: string;
  notes: string;
}

export interface LoanPayment {
  payment_id: number;
  loan_id: number;
  principal_amount: number;
  interest_amount: number;
  total_amount: number;
  payment_date: string;
  payment_mode: string | null;
  reference_number: string | null;
  txn_group_id: string | null;
  notes: string | null;
  created_at: string;
  created_by: number | null;
}

export interface LoanPaymentPayload {
  loan_id: number;
  principal_amount: number;
  interest_amount: number;
  total_amount: number;
  payment_date: string;
  payment_mode?: string;
  reference_number?: string;
  notes?: string;
  created_by: number;
}

export interface NewLoanPayment {
  loan_id: number | '';
  principal_amount: number | '';
  interest_amount: number | '';
  total_amount: number | '';
  payment_date: string;
  payment_mode: string;
  reference_number: string;
  notes: string;
}

export interface AllocatedRequirement {
  requirement_id: number;
  item_code: string;
  requested_qty: string;
  allocation_id: number;
  allocated_qty: string;
  allocated_value: string;
  allocation_date: string;
}

export enum OtherExpenseCategory {
  FeedTransfer = 'FeedTransfer',
  LoadingUnloading = 'LoadingUnloading',
  Petrol = 'Petrol',
  EmployeeExpenses = 'EmployeeExpenses',
  Misc = 'Misc',
  FeedDelivery = 'FeedDelivery',
  Medicine = 'Medicine',
}

export const OTHER_EXPENSE_CATEGORY_LABELS: Record<OtherExpenseCategory, string> = {
  [OtherExpenseCategory.FeedTransfer]: 'Feed Transfer',
  [OtherExpenseCategory.LoadingUnloading]: 'Loading/Unloading Charges',
  [OtherExpenseCategory.Petrol]: 'Petrol',
  [OtherExpenseCategory.EmployeeExpenses]: 'Employee Expenses',
  [OtherExpenseCategory.Misc]: 'Misc',
  [OtherExpenseCategory.FeedDelivery]: 'Feed Delivery',
  [OtherExpenseCategory.Medicine]: 'Medicine',
};

export interface OtherExpense {
  id: number;
  category: OtherExpenseCategory;
  amount: number;
  description?: string;
  expense_date: string;
  created_by: number;
  created_at: string;
}

export interface CreateOtherExpensePayload {
  category: OtherExpenseCategory;
  amount: number;
  description?: string;
  expense_date: string;
  created_by: number;
}

export interface UpdateOtherExpensePayload {
  category: OtherExpenseCategory;
  amount: number;
  description?: string;
  expense_date: string;
}

export interface PaginatedOtherExpenses {
  items: OtherExpense[];
  page: number;
  page_size: number;
  total_count: number;
  total_pages: number;
  total_amount: number;
}

export interface OtherExpenseCategoryTotal {
  category: OtherExpenseCategory;
  total: number;
  count: number;
}

export interface OtherExpenseMonthSummary {
  /** Month key, e.g. "2026-09". */
  month: string;
  total: number;
  count: number;
  by_category: OtherExpenseCategoryTotal[];
}

export interface NewOtherExpense {
  category: OtherExpenseCategory | '';
  amount: number | '';
  description: string;
  expense_date: string;
}

// ─── Stored metrics history ──────────────────────────────────────────────────

export type MetricPeriodType = 'day' | 'month';

export interface MetricSnapshot {
  id: number;
  period_type: MetricPeriodType;
  period_key: string;
  metric_key: string;
  value: number;
  computed_at: string;
}

export interface MetricSnapshotQuery {
  period_type?: MetricPeriodType;
  from?: string;
  to?: string;
  metrics?: string[];
}
// ─── Backup history ─────────────────────────────────────────────────────────

export type BackupStatus = 'running' | 'success' | 'partial' | 'failed';

export interface BackupRun {
  id: number;
  started_at: string;
  finished_at: string | null;
  status: BackupStatus;
  triggered_by: 'scheduled' | 'manual';
  dump_bytes: number | null;
  filename: string | null;
  remote_host: string | null;
  remote_ok: boolean;
  error: string | null;
  duration_ms: number | null;
  /** Row still marked `running` well past its expected duration. */
  stale: boolean;
}

export interface BackupSchedule {
  every_days: number;
  days_of_month: number[];
  time_utc: string;
  source: string;
}

export interface BackupSummary {
  last_success_at: string | null;
  last_success_filename: string | null;
  hours_since_success: number | null;
  last_run: BackupRun | null;
  /** -1 when nothing in the window succeeded. */
  runs_since_last_success: number;
  next_scheduled_at: string;
  schedule: BackupSchedule;
  window: {
    runs: number;
    success: number;
    partial: number;
    failed: number;
    running: number;
  };
  total_bytes: number;
  remote_host: string | null;
}

export interface BackupLog {
  summary: BackupSummary;
  runs: BackupRun[];
}
