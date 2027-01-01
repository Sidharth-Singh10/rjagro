'use client';

import React, { useEffect, useState } from 'react';
import { X, CreditCard, Receipt, Plus, ArrowLeft, Save, BookOpen, TrendingUp } from 'lucide-react';
import { toast } from 'react-toastify';
import { EntryType } from '@/app/types/enums';
import { TraderLedgerEntry, TraderPayment, TraderReceivable } from '@/app/types/interfaces';
import { fetchTraderLedger, fetchTraderPayments, fetchTraderReceivable, handleAddTraderPayment } from '@/app/api/traders';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useAuth } from '@/app/hooks/useAuth';
import {
    ENDPOINT_LEGACY_TRADER_PAYMENT,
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

interface TraderDetailsModalProps {
    traderId: number | null;
    isOpen: boolean;
    onClose: () => void;
}

type TabType = 'receivable' | 'received' | 'ledger';
type ViewMode = 'list' | 'form';

export const TraderDetailsModal: React.FC<TraderDetailsModalProps> = ({ traderId, isOpen, onClose }) => {
    const [activeTab, setActiveTab] = useState<TabType>('receivable');
    const [viewMode, setViewMode] = useState<ViewMode>('list');
    const queryClient = useQueryClient();

    const enabled = isOpen && !!traderId;

    const { data: receivables = [], isLoading: receivablesLoading } = useQuery<TraderReceivable[]>({
        queryKey: ['trader_receivables', traderId],
        queryFn: () => fetchTraderReceivable(traderId!),
        enabled,
        staleTime: 5 * 60 * 1000,
    });

    const { data: payments = [], isLoading: paymentsLoading } = useQuery<TraderPayment[]>({
        queryKey: ['trader_payments', traderId],
        queryFn: () => fetchTraderPayments(traderId!),
        enabled,
        staleTime: 5 * 60 * 1000,
    });

    const { data: ledger = [], isLoading: ledgerLoading } = useQuery<TraderLedgerEntry[]>({
        queryKey: ['trader_ledger', traderId],
        queryFn: () => fetchTraderLedger(traderId!),
        enabled,
        staleTime: 5 * 60 * 1000,
    });

    const loading = receivablesLoading || paymentsLoading || ledgerLoading;

    const refreshData = () => {
        queryClient.invalidateQueries({ queryKey: ['trader_receivables', traderId] });
        queryClient.invalidateQueries({ queryKey: ['trader_payments', traderId] });
        queryClient.invalidateQueries({ queryKey: ['trader_ledger', traderId] });
    };

    if (!isOpen || !traderId) return null;

    return (
        <div className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/50 backdrop-blur-sm animate-in fade-in duration-200">
            <div className="bg-white rounded-xl shadow-2xl w-full max-w-5xl max-h-[90vh] overflow-hidden flex flex-col">

                {/* Header */}
                <div className="flex justify-between items-center p-6 border-b bg-white z-10">
                    <div>
                        <h2 className="text-xl font-bold text-gray-900">
                            {viewMode === 'list' ? 'Trader Details' : 'Record Payment Receipt'}
                        </h2>
                        <p className="text-sm text-gray-500">ID: #{traderId}</p>
                    </div>
                    <div className="flex items-center gap-2">
                        {viewMode === 'list' ? (
                            <button
                                onClick={() => setViewMode('form')}
                                className="flex items-center gap-2 px-4 py-2 bg-green-600 text-white rounded-lg hover:bg-green-700 transition-colors text-sm font-medium"
                            >
                                <Plus size={18} />
                                Receive Payment
                            </button>
                        ) : (
                            <button
                                onClick={() => setViewMode('list')}
                                className="flex items-center gap-2 px-4 py-2 bg-gray-100 text-gray-700 rounded-lg hover:bg-gray-200 transition-colors text-sm font-medium"
                            >
                                <ArrowLeft size={18} />
                                Back to List
                            </button>
                        )}
                        <button onClick={onClose} className="p-2 hover:bg-gray-100 rounded-full transition-colors ml-2">
                            <X size={24} className="text-gray-500" />
                        </button>
                    </div>
                </div>

                {/* Content Area */}
                <div className="flex-1 overflow-y-auto bg-gray-50/50">

                    {viewMode === 'form' ? (
                        <div className="p-8 max-w-2xl mx-auto">
                            <PaymentForm
                                traderId={traderId}
                                onSuccess={() => {
                                    refreshData();
                                    setViewMode('list');
                                    setActiveTab('received');
                                }}
                                onCancel={() => setViewMode('list')}
                            />
                        </div>
                    ) : (
                        <>
                            {/* Tabs Navigation */}
                            <div className="flex border-b bg-white sticky top-0 z-10">
                                <button
                                    onClick={() => setActiveTab('receivable')}
                                    className={`flex items-center gap-2 px-6 py-4 text-sm font-medium transition-colors border-b-2 ${activeTab === 'receivable'
                                        ? 'border-green-600 text-green-600 bg-green-50/50'
                                        : 'border-transparent text-gray-500 hover:text-gray-700 hover:bg-gray-50'
                                        }`}
                                >
                                    <TrendingUp size={18} />
                                    Receivables (Sales)
                                </button>
                                <button
                                    onClick={() => setActiveTab('received')}
                                    className={`flex items-center gap-2 px-6 py-4 text-sm font-medium transition-colors border-b-2 ${activeTab === 'received'
                                        ? 'border-green-600 text-green-600 bg-green-50/50'
                                        : 'border-transparent text-gray-500 hover:text-gray-700 hover:bg-gray-50'
                                        }`}
                                >
                                    <CreditCard size={18} />
                                    Payments Received
                                </button>
                                <button
                                    onClick={() => setActiveTab('ledger')}
                                    className={`flex items-center gap-2 px-6 py-4 text-sm font-medium transition-colors border-b-2 ${activeTab === 'ledger'
                                        ? 'border-green-600 text-green-600 bg-green-50/50'
                                        : 'border-transparent text-gray-500 hover:text-gray-700 hover:bg-gray-50'
                                        }`}
                                >
                                    <BookOpen size={18} />
                                    History
                                </button>
                            </div>

                            <div className="p-6">
                                {loading ? (
                                    <div className="flex justify-center items-center h-48">
                                        <div className="animate-spin rounded-full h-8 w-8 border-b-2 border-green-600"></div>
                                    </div>
                                ) : (
                                    <>
                                        {activeTab === 'receivable' && <ReceivablesTable data={receivables} />}
                                        {activeTab === 'received' && <PaymentsTable data={payments} />}
                                        {activeTab === 'ledger' && <LedgerTable data={ledger} />}
                                    </>
                                )}
                            </div>
                        </>
                    )}
                </div>
            </div>
        </div>
    );
};

// --- Sub Components ---
const PaymentForm = ({ traderId, onSuccess, onCancel }: {
    traderId: number,
    onSuccess: () => void,
    onCancel: () => void
}) => {
    const { user } = useAuth();
    const [loading, setLoading] = useState(false);
    const [pendingIntents, setPendingIntents] = useState<PendingPaymentIntent[]>([]);
    const [storageStatus, setStorageStatus] = useState<PaymentIntentStorageStatus>("ok");
    const [confirmingDiscard, setConfirmingDiscard] = useState(false);
    const [discardAcknowledged, setDiscardAcknowledged] = useState(false);
    const [formData, setFormData] = useState({
        amount: '',
        payment_date: new Date().toISOString().split('T')[0],
        payment_mode: 'Bank Transfer',
        reference_number: '',
        notes: ''
    });

    useEffect(() => {
        setConfirmingDiscard(false);
        setDiscardAcknowledged(false);
        if (!user?.user_id) {
            setPendingIntents([]);
            setStorageStatus("ok");
            return;
        }
        const scope = {
            actorId: user.user_id,
            endpoint: ENDPOINT_LEGACY_TRADER_PAYMENT,
            traderId,
        };
        const status = getPaymentIntentStorageStatus(scope);
        setStorageStatus(status);
        setPendingIntents(status === "ok" ? listPendingPaymentIntents(scope) : []);
    }, [traderId, user?.user_id]);

    const refreshPendingState = () => {
        if (!user?.user_id) {
            setPendingIntents([]);
            setStorageStatus("ok");
            return;
        }
        const scope = {
            actorId: user.user_id,
            endpoint: ENDPOINT_LEGACY_TRADER_PAYMENT,
            traderId,
        };
        const status = getPaymentIntentStorageStatus(scope);
        setStorageStatus(status);
        setPendingIntents(status === "ok" ? listPendingPaymentIntents(scope) : []);
    };

    const handleAmountChange = (e: React.ChangeEvent<HTMLInputElement>) => {
        const val = e.target.value.replace(/,/g, '');
        if (val === '' || /^\d*\.?\d*$/.test(val)) {
            setFormData({ ...formData, amount: val });
        }
    };

    const handleSubmit = async (e: React.FormEvent) => {
        e.preventDefault();
        if (loading) return;
        const amountNumber = Number(formData.amount);
        if (!formData.amount || !Number.isFinite(amountNumber) || amountNumber <= 0) {
            toast.error("Please enter a valid payment amount");
            return;
        }
        if (!formData.payment_date) {
            toast.error("Please select a payment date");
            return;
        }
        const actorId = user?.user_id;
        if (!actorId) {
            toast.error("Sign in again to record a payment");
            return;
        }
        const scope = {
            actorId,
            endpoint: ENDPOINT_LEGACY_TRADER_PAYMENT,
            traderId,
        };
        const payloadBase = {
            trader_id: traderId,
            amount: amountNumber,
            payment_date: formData.payment_date,
            payment_mode: formData.payment_mode,
            reference_number: formData.reference_number,
            notes: formData.notes,
        };
        const fingerprint = paymentPayloadFingerprint(payloadBase);
        await withPaymentLock(scope, async () => {
            const reservation = reservePaymentIntent(scope, fingerprint);
            if (reservation.status === "missing_actor") {
                toast.error("Sign in again to record a payment");
                return;
            }
            if (reservation.status === "storage_error") {
                setStorageStatus(reservation.reason);
                setPendingIntents([]);
                toast.error(
                    reservation.reason === "corrupt"
                        ? "Saved payment progress is corrupted. No payment was sent; repair browser storage before trying again."
                        : "Browser storage is unavailable, so payment progress cannot be kept safely. No payment was sent."
                );
                return;
            }
            if (reservation.status === "pending_resolution_required") {
                setPendingIntents(reservation.pending);
                toast.error("Resolve the pending payment attempt below before recording a changed or new payment.");
                return;
            }
            const idempotencyKey = reservation.idempotencyKey;
            refreshPendingState();
            setLoading(true);
            try {
                await handleAddTraderPayment({
                    ...payloadBase,
                    created_by: actorId,
                    idempotency_key: idempotencyKey,
                });
                releasePaymentIntent(scope, idempotencyKey);
                refreshPendingState();
                toast.success("Payment recorded successfully!");
                onSuccess();
            } catch (error) {
                const ambiguous = paymentFailureIsAmbiguous(error);
                const keepsPending = paymentFailureKeepsPendingIntent(error);
                if (!keepsPending) {
                    releasePaymentIntent(scope, idempotencyKey);
                }
                refreshPendingState();
                if (ambiguous) {
                    toast.error("Payment outcome is unknown. Retry identical details safely (same idempotency key); check the receipt before discarding.");
                } else if (keepsPending) {
                    toast.error("Payment was not recorded, but the pending idempotency key was kept for a safe identical retry.");
                } else {
                    toast.error("Error recording payment");
                }
                console.error("Error recording payment:", error);
            } finally {
                setLoading(false);
            }
        }, message => toast.error(message));
    };

    return (
        <form onSubmit={handleSubmit} className="bg-white p-6 rounded-lg shadow-sm border border-gray-200">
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
                                disabled={loading}
                                onClick={() => {
                                    if (loading) return;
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
                                    disabled={loading}
                                    onChange={(e) => setDiscardAcknowledged(e.target.checked)}
                                />
                                I checked the ledger/receipt and understand the discard risk.
                            </label>
                            <div className="mt-2 flex gap-2">
                                <button
                                    type="button"
                                    disabled={loading || !discardAcknowledged}
                                    onClick={() => {
                                        if (loading || !discardAcknowledged) return;
                                        const actorId = user?.user_id;
                                        if (!actorId) return;
                                        const scope = {
                                            actorId,
                                            endpoint: ENDPOINT_LEGACY_TRADER_PAYMENT,
                                            traderId,
                                        };
                                        void withPaymentLock(scope, async () => {
                                          for (const attempt of pendingIntents) {
                                              if (!discardPendingPaymentIntent(scope, attempt.fingerprint)) {
                                                  refreshPendingState();
                                                  toast.error("Could not safely discard the pending attempt from browser storage.");
                                                  return;
                                              }
                                          }
                                          refreshPendingState();
                                        }, message => toast.error(message));
                                        setConfirmingDiscard(false);
                                        setDiscardAcknowledged(false);
                                        refreshPendingState();
                                    }}
                                    className="rounded bg-amber-700 px-2 py-1 font-semibold text-white disabled:opacity-50"
                                >
                                    {pendingIntents.length > 1
                                        ? `Confirm discard all ${pendingIntents.length} pending attempts`
                                        : "Confirm discard pending attempt"}
                                </button>
                                <button
                                    type="button"
                                    disabled={loading}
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
            <h3 className="text-lg font-medium text-gray-900 mb-4">Record Payment from Trader</h3>
            <div className="grid grid-cols-1 md:grid-cols-2 gap-6">
                <div className="col-span-2 md:col-span-1">
                    <label className="block text-sm font-medium text-gray-700 mb-1">Amount Received</label>
                    <div className="relative">
                        <div className="absolute inset-y-0 left-0 pl-3 flex items-center pointer-events-none">
                            <span className="text-gray-500 sm:text-sm">₹</span>
                        </div>
                        <input
                            type="text"
                            inputMode="decimal"
                            required
                            className="pl-7 block w-full text-gray-900 rounded-md border-gray-300 shadow-sm focus:border-green-500 focus:ring-green-500 sm:text-sm p-2 border"
                            value={formData.amount}
                            onChange={handleAmountChange}
                            placeholder="0.00"
                        />
                    </div>
                </div>
                <div className="col-span-2 md:col-span-1">
                    <label className="block text-sm font-medium text-gray-700 mb-1">Receipt Date</label>
                    <input
                        type="date"
                        required
                        className="block w-full text-gray-900 rounded-md border-gray-300 shadow-sm focus:border-green-500 focus:ring-green-500 sm:text-sm p-2 border"
                        value={formData.payment_date}
                        onChange={(e) => setFormData({ ...formData, payment_date: e.target.value })}
                    />
                </div>
                <div className="col-span-2 md:col-span-1">
                    <label className="block text-sm font-medium text-gray-700 mb-1">Payment Mode</label>
                    <select
                        className="block w-full rounded-md text-gray-900 border-gray-300 shadow-sm focus:border-green-500 focus:ring-green-500 sm:text-sm p-2 border"
                        value={formData.payment_mode}
                        onChange={(e) => setFormData({ ...formData, payment_mode: e.target.value })}
                    >
                        <option value="Bank Transfer">Bank Transfer</option>
                        <option value="Cash">Cash</option>
                        <option value="Cheque">Cheque</option>
                        <option value="UPI">UPI</option>
                    </select>
                </div>
                <div className="col-span-2 md:col-span-1">
                    <label className="block text-sm font-medium text-gray-700 mb-1">Reference No / ID</label>
                    <input
                        type="text"
                        className="block w-full rounded-md text-gray-900 border-gray-300 shadow-sm focus:border-green-500 focus:ring-green-500 sm:text-sm p-2 border"
                        placeholder="e.g. TXN-12345"
                        value={formData.reference_number}
                        onChange={(e) => setFormData({ ...formData, reference_number: e.target.value })}
                    />
                </div>
                <div className="col-span-2">
                    <label className="block text-sm font-medium text-gray-700 mb-1">Notes (Optional)</label>
                    <textarea
                        rows={3}
                        className="block w-full rounded-md text-gray-900 border-gray-300 shadow-sm focus:border-green-500 focus:ring-green-500 sm:text-sm p-2 border"
                        placeholder="Additional details..."
                        value={formData.notes}
                        onChange={(e) => setFormData({ ...formData, notes: e.target.value })}
                    />
                </div>
            </div>
            <div className="mt-8 flex justify-end gap-3 pt-4 border-t">
                <button type="button" onClick={onCancel} disabled={loading} className="px-4 py-2 text-sm font-medium text-gray-700 bg-white border border-gray-300 rounded-md shadow-sm hover:bg-gray-50">Cancel</button>
                <button type="submit" disabled={loading} className="inline-flex justify-center items-center gap-2 px-4 py-2 text-sm font-medium text-white bg-green-600 border border-transparent rounded-md shadow-sm hover:bg-green-700 focus:outline-none focus:ring-2 focus:ring-offset-2 focus:ring-green-500 disabled:opacity-50 disabled:cursor-not-allowed">
                    {loading ? <>Processing...</> : <><Save size={16} /> Save Receipt</>}
                </button>
            </div>
        </form>
    );
};

const ReceivablesTable = ({ data }: { data: TraderReceivable[] }) => (
    data.length === 0 ? <EmptyState message="No receivable transactions (sales) found." /> :
        <div className="bg-white border rounded-lg overflow-hidden shadow-sm animate-in fade-in slide-in-from-bottom-2 duration-300">
            <table className="w-full text-sm text-left">
                <thead className="bg-gray-50 text-gray-500 font-medium border-b">
                    <tr>
                        <th className="px-4 py-3">Sale ID</th>
                        <th className="px-4 py-3">Date</th>
                        {/* Assuming TraderReceivable has similar fields to SupplierPayable */}
                        <th className="px-4 py-3">Item Code</th>
                        <th className="px-4 py-3 text-right">Qty</th>
                        <th className="px-4 py-3 text-right">Total Amount</th>
                    </tr>
                </thead>
                <tbody className="divide-y divide-gray-100">
                    {data.map((row, idx) => (
                        // Using index as fallback key if sale_id is missing, adjust based on actual interface
                        <tr key={row.id || idx} className="hover:bg-gray-50">
                            <td className="px-4 py-3 font-medium text-gray-900">#{row.id}</td>
                            <td className="px-4 py-3 text-gray-600">{new Date(row.sale_date).toLocaleDateString()}</td>
                            <td className="px-4 py-3 text-gray-600">{row.item_code}</td>
                            <td className="px-4 py-3 text-gray-900 text-right">{row.quantity}</td>
                            <td className="px-4 py-3 text-gray-900 font-medium text-right text-right">{row.total_cost}</td>
                        </tr>
                    ))}
                </tbody>
            </table>
        </div>
);

const PaymentsTable = ({ data }: { data: TraderPayment[] }) => (
    data.length === 0 ? <EmptyState message="No payments received found." /> :
        <div className="bg-white border rounded-lg overflow-hidden shadow-sm animate-in fade-in slide-in-from-bottom-2 duration-300">
            <table className="w-full text-sm text-left">
                <thead className="bg-gray-50 text-gray-500 font-medium border-b">
                    <tr>
                        <th className="px-4 py-3">Receipt ID</th>
                        <th className="px-4 py-3">Date</th>
                        <th className="px-4 py-3">Mode</th>
                        <th className="px-4 py-3">Ref No</th>
                        <th className="px-4 py-3">Notes</th>
                        <th className="px-4 py-3 text-right">Amount</th>
                    </tr>
                </thead>
                <tbody className="divide-y divide-gray-100">
                    {data.map((row) => (
                        <tr key={row.payment_id} className="hover:bg-gray-50">
                            <td className="px-4 py-3 font-medium text-gray-900">#{row.payment_id}</td>
                            <td className="px-4 py-3 text-gray-600">{new Date(row.payment_date).toLocaleDateString()}</td>
                            <td className="px-4 py-3"><span className="px-2 py-1 rounded-full text-xs font-medium bg-green-100 text-green-700 capitalize">{row.payment_mode}</span></td>
                            <td className="px-4 py-3 text-gray-600 font-mono text-xs">{row.reference_number || '-'}</td>
                            <td className="px-4 py-3 text-gray-600 max-w-xs truncate" title={row.notes}>{row.notes || '-'}</td>
                            <td className="px-4 py-3 text-green-600 font-medium text-right">{row.amount}</td>
                        </tr>
                    ))}
                </tbody>
            </table>
        </div>
);

const LedgerTable = ({ data }: { data: TraderLedgerEntry[] }) => (
    data.length === 0 ? <EmptyState message="No ledger entries found." /> :
        <div className="bg-white border rounded-lg overflow-hidden shadow-sm animate-in fade-in slide-in-from-bottom-2 duration-300">
            <table className="w-full text-sm text-left">
                <thead className="bg-gray-50 text-gray-500 font-medium border-b">
                    <tr>
                        <th className="px-4 py-3">Date</th>
                        <th className="px-4 py-3">Description</th>
                        <th className="px-4 py-3">Ref</th>
                        <th className="px-4 py-3">Type</th>
                        <th className="px-4 py-3 text-right">Billed (Dr)</th>
                        <th className="px-4 py-3 text-right">Received (Cr)</th>
                    </tr>
                </thead>
                <tbody className="divide-y divide-gray-100">
                    {data.map((row, index) => {

                        const isReceivable = row.entry_type === EntryType.Receivable || row.entry_type === 'SALE';
                        const isPayment = row.entry_type === EntryType.Cash || row.entry_type === EntryType.Settlement;

                        return (
                            <tr key={index} className="hover:bg-gray-50">
                                <td className="px-4 py-3 text-gray-600 whitespace-nowrap">
                                    {new Date(row.date).toLocaleDateString()}
                                </td>
                                <td className="px-4 py-3 font-medium text-gray-900">{row.description}</td>
                                <td className="px-4 py-3 text-gray-500 font-mono text-xs">{row.reference || '-'}</td>
                                <td className="px-4 py-3">
                                    <span className={`px-2 py-1 rounded-full text-xs font-medium border ${isPayment
                                        ? 'bg-green-50 text-green-700 border-green-200'
                                        : 'bg-green-50 text-green-700 border-green-200'
                                        }`}>
                                        {row.entry_type || ''}
                                    </span>
                                </td>

                                {/* Billed Column (Debits) */}
                                <td className="px-4 py-3 font-medium text-right text-gray-900">
                                    {isReceivable ? row.amount : '-'}
                                </td>

                                {/* Received Column (Credits) */}
                                <td className="px-4 py-3 font-medium text-right text-green-600">
                                    {isPayment ? row.amount : '-'}
                                </td>
                            </tr>
                        );
                    })}
                </tbody>
            </table>
        </div>
);

const EmptyState = ({ message }: { message: string }) => (
    <div className="flex flex-col items-center justify-center h-40 text-gray-400 bg-white border border-dashed rounded-lg">
        <Receipt size={32} className="mb-2 opacity-50" />
        <p>{message}</p>
    </div>
);