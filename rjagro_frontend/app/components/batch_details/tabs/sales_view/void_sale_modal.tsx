"use client";

import { useEffect, useState } from "react";
import { AlertTriangle, X } from "lucide-react";
import { BatchSale } from "@/app/types/interfaces";
import { handleVoidBatchSale } from "@/app/api/batch_sales";

interface VoidSaleModalProps {
    sale: BatchSale | null;
    isOpen: boolean;
    onClose: () => void;
    onVoided: (saleId: number) => void;
    queryClient: any;
    batchId: number;
}

const VoidSaleModal: React.FC<VoidSaleModalProps> = ({
    sale,
    isOpen,
    onClose,
    onVoided,
    queryClient,
    batchId,
}) => {
    const [reason, setReason] = useState("");
    const [submitting, setSubmitting] = useState(false);
    const [error, setError] = useState<string | null>(null);

    useEffect(() => {
        if (isOpen) {
            setReason("");
            setError(null);
            setSubmitting(false);
        }
    }, [isOpen, sale?.id]);

    if (!isOpen || !sale) return null;

    const trimmedReason = reason.trim();

    const submit = async () => {
        if (!trimmedReason) {
            setError("A non-blank void reason is required.");
            return;
        }
        setSubmitting(true);
        setError(null);
        const ok = await handleVoidBatchSale(sale.id, trimmedReason, queryClient, batchId);
        setSubmitting(false);
        if (ok) {
            onVoided(sale.id);
            onClose();
        } else {
            setError("Void was rejected. The sale, its links and postings must be reconciled before retrying.");
        }
    };

    return (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/60 p-4 backdrop-blur-sm">
            <div className="bg-white rounded-xl shadow-2xl w-full max-w-lg border border-gray-100">
                <div className="flex items-center justify-between p-5 border-b border-gray-100">
                    <div>
                        <h3 className="text-lg font-bold text-gray-900">Void Sale #{sale.id}</h3>
                        <p className="text-sm text-gray-500 mt-0.5">
                            Batch #{sale.batch_id} · {sale.item_code} · ₹{Number(sale.value).toLocaleString("en-IN")}
                        </p>
                    </div>
                    <button
                        onClick={onClose}
                        disabled={submitting}
                        className="text-gray-400 hover:text-gray-800 hover:bg-gray-100 p-2 rounded-full transition-colors"
                        aria-label="Close void sale dialog"
                    >
                        <X size={20} />
                    </button>
                </div>

                <div className="p-5 space-y-4">
                    <div className="flex items-start gap-2 bg-amber-50 border border-amber-200 text-amber-800 rounded-lg p-3 text-sm">
                        <AlertTriangle size={18} className="mt-0.5 shrink-0" />
                        <p>
                            Voiding preserves the original sale, journal postings, payments and audit history.
                            It appends an inverse journal entry, restores stock/revenue and reverses the linked
                            charge exactly once. This cannot be undone from this screen.
                        </p>
                    </div>

                    <div>
                        <label className="block text-sm font-medium text-gray-700 mb-1" htmlFor="void-reason">
                            Reason <span className="text-red-600">*</span>
                        </label>
                        <textarea
                            id="void-reason"
                            value={reason}
                            onChange={(e) => setReason(e.target.value)}
                            rows={3}
                            required
                            placeholder="Explain why this sale is being voided"
                            className="w-full px-3.5 py-2.5 border border-gray-300 rounded-lg shadow-sm focus:ring-2 focus:ring-red-500/30 focus:border-red-500 outline-none"
                        />
                        {!trimmedReason && (
                            <p className="text-xs text-gray-500 mt-1">Reason is mandatory and cannot be blank.</p>
                        )}
                    </div>

                    {error && (
                        <p className="text-sm text-red-600 bg-red-50 border border-red-200 rounded-lg p-3">{error}</p>
                    )}
                </div>

                <div className="px-5 py-4 border-t border-gray-100 bg-gray-50/80 flex justify-end gap-3 rounded-b-xl">
                    <button
                        onClick={onClose}
                        disabled={submitting}
                        className="px-4 py-2 text-sm font-medium text-gray-700 bg-white border border-gray-300 rounded-lg hover:bg-gray-50 disabled:opacity-60"
                    >
                        Cancel
                    </button>
                    <button
                        onClick={submit}
                        disabled={submitting || !trimmedReason}
                        className="px-4 py-2 text-sm font-medium text-white bg-red-600 rounded-lg hover:bg-red-700 disabled:opacity-50 disabled:cursor-not-allowed"
                    >
                        {submitting ? "Voiding..." : "Void Sale"}
                    </button>
                </div>
            </div>
        </div>
    );
};

export default VoidSaleModal;
