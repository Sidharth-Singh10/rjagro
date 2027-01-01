'use client'
import React, { useEffect, useState } from 'react';
import TableSkeletonRows from '@/app/components/ui/table_skeleton_rows';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Inbox,  ArrowLeft, Banknote, BookOpen, CreditCard, Save, Users } from 'lucide-react';
import {
    createAppTraderPayment,
    fetchAppTraderLedger,
    fetchAppTraderStatement,
    fetchAppTraders,
} from '@/app/api/app_traders';
import {
    AppTrader,
    CreateTraderPaymentPayload,
    TraderLedgerEntryView,
    TraderLedgerView,
} from '@/app/types/interfaces';
import { useAuth } from '@/app/hooks/useAuth';
import {
    ENDPOINT_LEDGER_PAYMENT,
    discardPendingPaymentIntent,
    getPaymentIntentStorageStatus,
    listPendingPaymentIntents,
    paymentFailureIsAmbiguous,
    paymentFailureKeepsPendingIntent,
    paymentPayloadFingerprint,
    releasePaymentIntent,
    reservePaymentIntent,
    withPaymentLock,
    type PaymentIntentStorageStatus,
    type PendingPaymentIntent,
} from '@/app/utils/payment_idempotency';

const fmtMoney = (value?: string | null): string => {
    if (!value) return "0.00";
    return Number(value).toLocaleString(undefined, {
        minimumFractionDigits: 2,
        maximumFractionDigits: 2,
    });
};

const fmtMoneyOrUnavailable = (value?: string | null): string => {
    if (value == null || !String(value).trim()) return "—";
    const num = Number(value);
    if (!Number.isFinite(num)) return "—";
    return fmtMoney(value);
};

const fmtSignedMoney = (value?: string | null): string => {
    if (value == null || !String(value).trim()) return "—";
    const num = Number(value);
    if (!Number.isFinite(num)) return "—";
    if (num < 0) return `-₹${fmtMoney(String(Math.abs(num)))}`;
    return `₹${fmtMoney(value)}`;
};

const fmtDate = (iso: string): string => {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return iso;
    return d.toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" });
};

const SummaryCard = ({
    label,
    value,
    tone,
    signedValue,
}: {
    label: string;
    value: string;
    tone: "debit" | "payment" | "balance";
    signedValue?: string;
}) => (
    <div className={`bg-white rounded-xl border p-5 shadow-sm ${
        tone === "debit" ? "border-gray-200" : tone === "payment" ? "border-green-100" : "border-gray-200"
    }`}>
        <p className="text-xs font-medium uppercase tracking-wider text-gray-500">{label}</p>
        <p className={`mt-2 text-2xl font-bold ${
            tone === "debit" ? "text-gray-900" : tone === "payment" ? "text-green-600" : "text-gray-900"
        }`}>
            {signedValue !== undefined ? signedValue : value === "—" ? "—" : `₹${value}`}
        </p>
    </div>
);

const AppTradersModule: React.FC = () => {
    const queryClient = useQueryClient();
    const { user } = useAuth();
    const [selected, setSelected] = useState<AppTrader | null>(null);
    const [from, setFrom] = useState("");
    const [to, setTo] = useState("");
    const [filtered, setFiltered] = useState(false);
    const [showPayment, setShowPayment] = useState(false);
    const [amount, setAmount] = useState("");
    const [mode, setMode] = useState("cash");
    const [screenshotUrl, setScreenshotUrl] = useState("");
    const [busy, setBusy] = useState(false);
    const [actionError, setActionError] = useState<string | null>(null);
    const [actionSuccess, setActionSuccess] = useState<string | null>(null);
    const [pendingIntents, setPendingIntents] = useState<PendingPaymentIntent[]>([]);
    const [storageStatus, setStorageStatus] = useState<PaymentIntentStorageStatus>("ok");
    const [confirmingDiscard, setConfirmingDiscard] = useState(false);
    const [discardAcknowledged, setDiscardAcknowledged] = useState(false);

    useEffect(() => {
        setConfirmingDiscard(false);
        setDiscardAcknowledged(false);
        if (!selected || !user?.user_id) {
            setPendingIntents([]);
            setStorageStatus("ok");
            return;
        }
        const scope = {
            actorId: user.user_id,
            endpoint: ENDPOINT_LEDGER_PAYMENT,
            traderId: selected.id,
        };
        const status = getPaymentIntentStorageStatus(scope);
        setStorageStatus(status);
        setPendingIntents(status === "ok" ? listPendingPaymentIntents(scope) : []);
    }, [selected, user?.user_id]);

    const refreshPendingState = () => {
        if (!selected || !user?.user_id) {
            setPendingIntents([]);
            setStorageStatus("ok");
            return;
        }
        const scope = {
            actorId: user.user_id,
            endpoint: ENDPOINT_LEDGER_PAYMENT,
            traderId: selected.id,
        };
        const status = getPaymentIntentStorageStatus(scope);
        setStorageStatus(status);
        setPendingIntents(status === "ok" ? listPendingPaymentIntents(scope) : []);
    };

    const { data: traders = [], isLoading: tradersLoading } = useQuery({
        queryKey: ['app-traders'],
        queryFn: fetchAppTraders,
        staleTime: 5 * 60 * 1000,
    });

    const ledgerQueryKey = filtered
        ? ['app-trader-ledger', selected?.id, from, to]
        : ['app-trader-ledger', selected?.id];

    const { data: ledger, isLoading: ledgerLoading } = useQuery<TraderLedgerView>({
        queryKey: ledgerQueryKey,
        queryFn: async () => {
            if (!selected) return Promise.reject(new Error("No trader selected"));
            if (filtered) {
                const statement = await fetchAppTraderStatement(selected.id, from || undefined, to || undefined);
                // Older APIs return only period totals. Never treat those as current dues.
                if (statement.current_balance != null) return statement;
                const current = await fetchAppTraderLedger(selected.id);
                return { ...current, entries: statement.entries };
            }
            return fetchAppTraderLedger(selected.id);
        },
        enabled: !!selected,
        staleTime: 30 * 1000,
    });

    const current = ledger?.current_balance ?? ledger?.balance;
    const balance = current == null || !String(current).trim() ? NaN : Number(current);
    const resetPayment = () => {
        setAmount("");
        setMode("cash");
        setScreenshotUrl("");
        setActionError(null);
        setActionSuccess(null);
    };

    const submitPayment = async () => {
        if (!selected || busy) return;
        const amt = Number(amount);
        if (!amt || amt <= 0) {
            setActionError("Enter a valid payment amount");
            return;
        }
        const actorId = user?.user_id;
        if (!actorId) {
            setActionError("Sign in again to record a payment");
            return;
        }
        const scope = {
            actorId,
            endpoint: ENDPOINT_LEDGER_PAYMENT,
            traderId: selected.id,
        };
        const screenshot = screenshotUrl.trim() || undefined;
        const fingerprint = paymentPayloadFingerprint({
            trader_id: selected.id,
            amount: amt,
            payment_mode: mode,
            screenshot_url: screenshot ?? null,
        });
        await withPaymentLock(scope, async () => {
            const reservation = reservePaymentIntent(scope, fingerprint);
            if (reservation.status === "missing_actor") {
                setActionError("Sign in again to record a payment");
                return;
            }
            if (reservation.status === "storage_error") {
                setStorageStatus(reservation.reason);
                setPendingIntents([]);
                setActionError(
                    reservation.reason === "corrupt"
                        ? "Saved payment progress is corrupted. No payment was sent; repair browser storage before trying again."
                        : "Browser storage is unavailable, so payment progress cannot be kept safely. No payment was sent."
                );
                return;
            }
            if (reservation.status === "pending_resolution_required") {
                setPendingIntents(reservation.pending);
                setActionError(
                    "A previous payment attempt for this trader is unresolved. Retry identical details, or check the ledger/receipt and deliberately discard the pending attempt before recording a changed/new payment."
                );
                return;
            }
            const idempotencyKey = reservation.idempotencyKey;
            refreshPendingState();
            setBusy(true);
            setActionError(null);
            setActionSuccess(null);
            try {
                const payload: CreateTraderPaymentPayload = {
                    amount: amt,
                    payment_mode: mode,
                    screenshot_url: screenshot,
                    idempotency_key: idempotencyKey,
                };
                await createAppTraderPayment(selected.id, payload);
                releasePaymentIntent(scope, idempotencyKey);
                refreshPendingState();
                queryClient.invalidateQueries({ queryKey: ['app-trader-ledger', selected.id] });
                queryClient.invalidateQueries({ queryKey: ['sale-credit', selected.id] });
                setShowPayment(false);
                resetPayment();
                setActionSuccess(`Payment of ₹${fmtMoney(String(amt))} recorded for ${selected.name}`);
            } catch (e) {
                const ambiguous = paymentFailureIsAmbiguous(e);
                const keepsPending = paymentFailureKeepsPendingIntent(e);
                if (!keepsPending) {
                    releasePaymentIntent(scope, idempotencyKey);
                }
                refreshPendingState();
                const message = e instanceof Error ? e.message : "Failed to record payment";
                let suffix = "";
                if (ambiguous) {
                    suffix = ". The payment outcome is unknown — retrying identical details reuses the same idempotency key. Check the ledger/receipt before discarding.";
                } else if (keepsPending) {
                    suffix = ". The pending idempotency key was kept; resolve the error and retry identical details, or review and deliberately discard it.";
                }
                setActionError(`${message}${suffix}`);
            } finally {
                setBusy(false);
            }
        }, setActionError);
    };

    const applyFilter = () => {
        setFiltered(true);
    };

    const clearFilter = () => {
        setFrom("");
        setTo("");
        setFiltered(false);
    };

    return (
        <div className="space-y-6">
            {actionSuccess && (
                <div className="bg-green-50 border border-green-200 text-green-700 px-4 py-3 rounded-lg text-sm">
                    {actionSuccess}
                </div>
            )}

            {!selected ? (
                <div className="bg-white rounded-xl shadow-sm border border-gray-100">
                    <div className="flex items-center justify-between p-5 border-b border-gray-100">
                        <div>
                            <h2 className="text-lg font-semibold text-gray-900">App Traders</h2>
                            <p className="text-sm text-gray-500 mt-0.5">
                                Mobile-app traders registered on the live-selling platform
                            </p>
                        </div>
                        <Users className="text-green-600" size={22} />
                    </div>
                    <div className="overflow-x-auto">
                        <table className="w-full text-sm">
                            <thead className="bg-gray-50 text-gray-500 font-medium border-b">
                                <tr>
                                    <th className="px-5 py-3 text-left">Trader</th>
                                    <th className="px-5 py-3 text-left">Phone</th>
                                    <th className="px-5 py-3 text-left">Email</th>
                                    <th className="px-5 py-3 text-right">Credit Limit (₹)</th>
                                    <th className="px-5 py-3 text-right">Terms (days)</th>
                                    <th className="px-5 py-3 text-left">Linked Legacy Trader</th>
                                    <th className="px-5 py-3 text-right">Ledger</th>
                                </tr>
                            </thead>
                            <tbody className="divide-y divide-gray-100">
                                {tradersLoading ? (
                                    <TableSkeletonRows cols={7} />
                                ) : traders.length === 0 ? (
                                    <tr>
                                        <td colSpan={7} className="px-4 py-12 text-center">
                                    <Inbox className="w-8 h-8 text-gray-300 mx-auto mb-2" aria-hidden />
                                    <p className="text-sm text-gray-500">No app traders found</p>
                                </td>
                                    </tr>
                                ) : (
                                    traders.map((trader) => (
                                        <tr key={trader.id} className="hover:bg-green-50/40 transition-colors cursor-pointer" onClick={() => { setSelected(trader); setFiltered(false); setFrom(""); setTo(""); }}>
                                            <td className="px-5 py-4">
                                                <div className="font-medium text-gray-900">{trader.name}</div>
                                                <div className="text-xs text-gray-400">ID #{trader.id}</div>
                                            </td>
                                            <td className="px-5 py-4 text-gray-600">{trader.phone}</td>
                                            <td className="px-5 py-4 text-gray-600">{trader.email}</td>
                                            <td className="px-5 py-4 text-right font-medium text-gray-900">{fmtMoney(trader.credit_limit)}</td>
                                            <td className="px-5 py-4 text-right text-gray-600">{trader.credit_terms_days ?? "—"}</td>
                                            <td className="px-5 py-4 text-gray-600">
                                                {trader.linked_trader_id ? (
                                                    <span className="inline-flex items-center gap-1 text-xs bg-green-50 text-green-700 border border-green-100 rounded-full px-2 py-0.5">
                                                        #{trader.linked_trader_id}
                                                    </span>
                                                ) : (
                                                    <span className="text-xs text-amber-600">No link — sales to this trader are disabled</span>
                                                )}
                                            </td>
                                            <td className="px-5 py-4 text-right">
                                                <button
                                                    onClick={(e) => { e.stopPropagation(); setSelected(trader); setFiltered(false); setFrom(""); setTo(""); }}
                                                    className="inline-flex items-center gap-1.5 px-3 py-1.5 bg-green-600 text-white text-xs font-medium rounded-lg hover:bg-green-700 transition-colors"
                                                >
                                                    <BookOpen size={14} /> View
                                                </button>
                                            </td>
                                        </tr>
                                    ))
                                )}
                            </tbody>
                        </table>
                    </div>
                </div>
            ) : (
                <div className="space-y-5">
                    <div className="flex items-center justify-between">
                        <button
                            onClick={() => { setSelected(null); setFiltered(false); resetPayment(); }}
                            className="inline-flex items-center gap-2 px-4 py-2 text-sm font-medium text-gray-700 bg-white border border-gray-300 rounded-lg hover:bg-gray-50 transition-colors"
                        >
                            <ArrowLeft size={16} /> All App Traders
                        </button>
                        <div className="text-right">
                            <h2 className="text-lg font-semibold text-gray-900">{selected.name}</h2>
                            <p className="text-sm text-gray-500">{selected.phone} · {selected.email}</p>
                        </div>
                    </div>

                    <div className="grid grid-cols-1 sm:grid-cols-2 xl:grid-cols-4 gap-4">
                        <SummaryCard label="Net Debits" value={fmtMoneyOrUnavailable(ledger?.total_debits)} tone="debit" />
                        <SummaryCard label="Total Payments" value={fmtMoneyOrUnavailable(ledger?.total_payments)} tone="payment" />
                        <SummaryCard label="Outstanding (Current)" value={fmtMoneyOrUnavailable(String(Math.max(balance, 0)))} tone="balance" />
                        <SummaryCard label="Advance (Current)" value={fmtMoneyOrUnavailable(String(Math.max(-balance, 0)))} tone="payment" />
                    </div>

                    {filtered && ledger && (
                        <div className="space-y-2">
                            <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
                                <SummaryCard
                                    label="Opening Balance"
                                    value=""
                                    signedValue={fmtSignedMoney(ledger.opening_balance)}
                                    tone="balance"
                                />
                                <SummaryCard
                                    label="Period Movement"
                                    value=""
                                    signedValue={fmtSignedMoney(ledger.period_movement)}
                                    tone="balance"
                                />
                                <SummaryCard
                                    label="Closing Balance (Selected End)"
                                    value=""
                                    signedValue={fmtSignedMoney(ledger.closing_balance)}
                                    tone="balance"
                                />
                            </div>
                            <p className="text-xs text-gray-500">
                                Outstanding and advance include all transactions. Opening balance, movement, closing balance and the entries below cover the selected dates.
                            </p>
                        </div>
                    )}

                    <div className="bg-white rounded-xl shadow-sm border border-gray-100">
                        <div className="flex flex-wrap items-center justify-between gap-3 p-5 border-b border-gray-100">
                            <div className="flex items-center gap-3">
                                <label className="text-sm font-medium text-gray-700">From</label>
                                <input
                                    type="date"
                                    value={from}
                                    onChange={(e) => setFrom(e.target.value)}
                                    className="px-3 py-1.5 border border-gray-300 rounded-lg text-sm focus:ring-2 focus:ring-green-500/30 outline-none"
                                />
                                <label className="text-sm font-medium text-gray-700">To</label>
                                <input
                                    type="date"
                                    value={to}
                                    onChange={(e) => setTo(e.target.value)}
                                    className="px-3 py-1.5 border border-gray-300 rounded-lg text-sm focus:ring-2 focus:ring-green-500/30 outline-none"
                                />
                                <button
                                    onClick={applyFilter}
                                    className="px-3 py-1.5 bg-gray-900 text-white text-sm font-medium rounded-lg hover:bg-gray-700 transition-colors"
                                >
                                    Apply
                                </button>
                                {filtered && (
                                    <button
                                        onClick={clearFilter}
                                        className="px-3 py-1.5 text-sm font-medium text-gray-600 border border-gray-300 rounded-lg hover:bg-gray-50 transition-colors"
                                    >
                                        Clear
                                    </button>
                                )}
                            </div>
                            <div className="flex items-center gap-2">
                                {!showPayment ? (
                                    <button
                                        onClick={() => { setShowPayment(true); setActionError(null); }}
                                        className="inline-flex items-center gap-2 px-4 py-2 bg-green-600 text-white text-sm font-medium rounded-lg hover:bg-green-700 transition-colors"
                                    >
                                        <CreditCard size={16} /> Record Payment
                                    </button>
                                ) : (
                                    <button
                                        onClick={() => { setShowPayment(false); setActionError(null); }}
                                        className="inline-flex items-center gap-2 px-4 py-2 bg-gray-100 text-gray-700 text-sm font-medium rounded-lg hover:bg-gray-200 transition-colors"
                                    >
                                        <ArrowLeft size={16} /> Cancel
                                    </button>
                                )}
                            </div>
                        </div>

                        {showPayment && (
                            <div className="p-5 border-b border-gray-100 bg-green-50/30">
                                {storageStatus !== "ok" && (
                                    <div className="mb-4 rounded-lg border border-red-200 bg-red-50 px-3 py-2 text-xs text-red-700">
                                        Payment progress storage is {storageStatus}. For safety no payment can be submitted until browser storage is available and uncorrupted.
                                    </div>
                                )}
                                {pendingIntents.length > 0 && (
                                    <div className="mb-4 rounded-lg border border-amber-200 bg-amber-50 px-3 py-2 text-xs text-amber-800">
                                        <div className="flex flex-wrap items-center justify-between gap-2">
                                            <span>
                                                {pendingIntents.length > 1
                                                    ? `${pendingIntents.length} previous payment attempts are unresolved.`
                                                    : "A previous payment attempt may not have completed."} Retrying identical details reuses its idempotency key; new or changed details are blocked until pending attempts are resolved.
                                            </span>
                                            {!confirmingDiscard && (
                                                <button
                                                    type="button"
                                                    disabled={busy}
                                                    onClick={() => {
                                                        if (busy) return;
                                                        setConfirmingDiscard(true);
                                                        setDiscardAcknowledged(false);
                                                    }}
                                                    className="font-medium underline disabled:opacity-50"
                                                >
                                                    Review pending attempt{pendingIntents.length > 1 ? "s" : ""}
                                                </button>
                                            )}
                                        </div>
                                        {confirmingDiscard && (
                                            <div className="mt-3 border-t border-amber-200 pt-3">
                                                <p>
                                                    Check the trader ledger/receipt first. Discarding does not undo a payment that already committed; it only abandons the saved key(s) and allows a new payment, which may duplicate an earlier successful one.
                                                </p>
                                                <label className="mt-2 flex items-start gap-2 font-medium">
                                                    <input
                                                        type="checkbox"
                                                        checked={discardAcknowledged}
                                                        disabled={busy}
                                                        onChange={(e) => setDiscardAcknowledged(e.target.checked)}
                                                    />
                                                    I checked the ledger/receipt and understand the discard risk.
                                                </label>
                                                <div className="mt-2 flex gap-2">
                                                    <button
                                                        type="button"
                                                        disabled={busy || !discardAcknowledged}
                                                        onClick={() => {
                                                            if (busy || !discardAcknowledged) return;
                                                            const scope = {
                                                                actorId: user?.user_id,
                                                                endpoint: ENDPOINT_LEDGER_PAYMENT,
                                                                traderId: selected.id,
                                                            };
                                                            void withPaymentLock(scope, async () => {
                                                              for (const attempt of pendingIntents) {
                                                                  if (!discardPendingPaymentIntent(scope, attempt.fingerprint)) {
                                                                      refreshPendingState();
                                                                      setActionError("Could not safely discard the pending attempt from browser storage.");
                                                                      return;
                                                                  }
                                                              }
                                                              refreshPendingState();
                                                            }, setActionError);
                                                            setConfirmingDiscard(false);
                                                            setDiscardAcknowledged(false);
                                                            refreshPendingState();
                                                            setActionError(null);
                                                        }}
                                                        className="rounded bg-amber-700 px-2 py-1 font-semibold text-white disabled:opacity-50"
                                                    >
                                                        {pendingIntents.length > 1
                                                            ? `Confirm discard all ${pendingIntents.length} pending attempts`
                                                            : "Confirm discard pending attempt"}
                                                    </button>
                                                    <button
                                                        type="button"
                                                        disabled={busy}
                                                        onClick={() => {
                                                            setConfirmingDiscard(false);
                                                            setDiscardAcknowledged(false);
                                                        }}
                                                        className="rounded border border-amber-300 px-2 py-1 disabled:opacity-50"
                                                    >
                                                        Cancel
                                                    </button>
                                                </div>
                                            </div>
                                        )}
                                    </div>
                                )}
                                <h3 className="text-sm font-semibold text-gray-900 mb-4 flex items-center gap-2">
                                    <Banknote size={16} className="text-green-600" /> Record Payment from {selected.name}
                                </h3>
                                <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
                                    <div>
                                        <label className="block text-sm font-medium text-gray-700 mb-1.5">Amount (₹)</label>
                                        <p className="text-xs text-gray-600 mb-2">Payments clear dues first. Any excess becomes an advance for future sales.</p>
                                        <input
                                            type="number"
                                            min="0"
                                            step="0.01"
                                            value={amount}
                                            onChange={(e) => setAmount(e.target.value)}
                                            placeholder="0.00"
                                            className="w-full px-3.5 py-2.5 border border-gray-300 rounded-lg shadow-sm focus:ring-2 focus:ring-green-500/40 outline-none"
                                        />
                                    </div>
                                    <div>
                                        <label className="block text-sm font-medium text-gray-700 mb-1.5">Payment Mode</label>
                                        <select
                                            value={mode}
                                            onChange={(e) => setMode(e.target.value)}
                                            className="w-full px-3.5 py-2.5 border border-gray-300 rounded-lg shadow-sm bg-white focus:ring-2 focus:ring-green-500/40 outline-none"
                                        >
                                            <option value="cash">Cash</option>
                                            <option value="bank">Bank</option>
                                        </select>
                                    </div>
                                    <div>
                                        <label className="block text-sm font-medium text-gray-700 mb-1.5">Screenshot URL (optional)</label>
                                        <input
                                            type="text"
                                            value={screenshotUrl}
                                            onChange={(e) => setScreenshotUrl(e.target.value)}
                                            placeholder="https://..."
                                            className="w-full px-3.5 py-2.5 border border-gray-300 rounded-lg shadow-sm focus:ring-2 focus:ring-green-500/40 outline-none"
                                        />
                                    </div>
                                </div>
                                {actionError && (
                                    <p className="mt-3 text-sm text-red-600">{actionError}</p>
                                )}
                                <div className="mt-4 flex justify-end gap-3">
                                    <button
                                        onClick={() => { setShowPayment(false); setActionError(null); }}
                                        disabled={busy}
                                        className="px-4 py-2 text-sm font-medium text-gray-700 bg-white border border-gray-300 rounded-lg hover:bg-gray-50 transition-colors disabled:opacity-60"
                                    >
                                        Cancel
                                    </button>
                                    <button
                                        onClick={submitPayment}
                                        disabled={busy}
                                        className="inline-flex items-center gap-2 px-5 py-2 bg-green-600 text-white text-sm font-medium rounded-lg hover:bg-green-700 transition-colors disabled:opacity-60 disabled:cursor-not-allowed"
                                    >
                                        {busy ? (
                                            <span className="animate-spin h-4 w-4 border-2 border-white/80 border-t-transparent rounded-full"></span>
                                        ) : (
                                            <Save size={16} />
                                        )}
                                        {busy ? "Saving..." : "Confirm Payment"}
                                    </button>
                                </div>
                            </div>
                        )}

                        {ledgerLoading ? (
                            <div className="flex justify-center items-center h-40">
                                <div className="animate-spin rounded-full h-8 w-8 border-b-2 border-green-600"></div>
                            </div>
                        ) : ledger && ledger.entries.length === 0 ? (
                            <div className="flex flex-col items-center justify-center h-40 text-gray-400 bg-white">
                                <BookOpen size={32} className="mb-2 opacity-50" />
                                <p>No ledger entries{filtered ? " in this date range" : ""}</p>
                                {filtered && (
                                    <p className="mt-1 text-xs text-gray-400">
                                        Opening, movement, closing, and current balances remain shown above.
                                    </p>
                                )}
                            </div>
                        ) : ledger ? (
                            <div className="overflow-x-auto">
                                <table className="w-full text-sm">
                                    <thead className="bg-gray-50 text-gray-500 font-medium border-b">
                                        <tr>
                                            <th className="px-5 py-3 text-left">Date</th>
                                            <th className="px-5 py-3 text-left">Description</th>
                                            <th className="px-5 py-3 text-left">Reference</th>
                                            <th className="px-5 py-3 text-left">Type</th>
                                            <th className="px-5 py-3 text-right">Debit (₹)</th>
                                            <th className="px-5 py-3 text-right">Payment (₹)</th>
                                        </tr>
                                    </thead>
                                    <tbody className="divide-y divide-gray-100">
                                        {ledger.entries.map((entry: TraderLedgerEntryView) => {
                                            const isDebit = entry.entry_type === "debit";
                                            const isPayment = entry.entry_type === "payment";
                                            const isReversal = entry.entry_type === "reversal";
                                            return (
                                                <tr key={entry.id ?? `${entry.entry_type}-${entry.created_at}`} className="hover:bg-gray-50">
                                                    <td className="px-5 py-4 whitespace-nowrap text-gray-600">{fmtDate(entry.created_at)}</td>
                                                    <td className="px-5 py-4 font-medium text-gray-900">
                                                        {isDebit
                                                            ? entry.inquiry_number
                                                                ? `Order debit · ${entry.inquiry_number}`
                                                                : "Batch sale debit"
                                                            : isReversal
                                                                ? "Batch sale void reversal"
                                                                : `Payment${entry.payment_mode ? ` (${entry.payment_mode})` : ""}`}
                                                    </td>
                                                    <td className="px-5 py-4 text-gray-500 font-mono text-xs">
                                                        {entry.inquiry_number ?? (entry.id ? `#${entry.id}` : "—")}
                                                    </td>
                                                    <td className="px-5 py-4">
                                                        <span className={`inline-flex px-2 py-1 rounded-full text-xs font-medium border ${
                                                            isReversal
                                                                ? "bg-amber-50 text-amber-700 border-amber-200"
                                                                : isPayment
                                                                    ? "bg-green-50 text-green-700 border-green-200"
                                                                    : "bg-green-50 text-green-700 border-green-200"
                                                        }`}>
                                                            {isDebit ? "Debit" : isPayment ? "Payment" : isReversal ? "Reversal" : entry.entry_type}
                                                        </span>
                                                    </td>
                                                    <td className="px-5 py-4 text-right font-medium text-gray-900">
                                                        {isDebit ? `₹${fmtMoney(entry.amount)}` : isReversal ? `-₹${fmtMoney(entry.amount)}` : "—"}
                                                    </td>
                                                    <td className="px-5 py-4 text-right font-medium text-green-600">
                                                        {isPayment ? `₹${fmtMoney(entry.amount)}` : "—"}
                                                    </td>
                                                </tr>
                                            );
                                        })}
                                    </tbody>
                                </table>
                            </div>
                        ) : null}
                    </div>
                </div>
            )}
        </div>
    );
};

export default AppTradersModule;
