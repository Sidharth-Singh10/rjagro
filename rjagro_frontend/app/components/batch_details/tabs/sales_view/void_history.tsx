"use client";

import { BatchSaleVoid } from "@/app/types/interfaces";
import { History } from "lucide-react";

interface VoidHistoryProps {
    voids: BatchSaleVoid[];
    loading: boolean;
}

const VoidHistory: React.FC<VoidHistoryProps> = ({ voids, loading }) => {
    return (
        <div className="border-t border-gray-200">
            <div className="flex items-center justify-between px-4 py-3 bg-gray-50">
                <div className="flex items-center gap-2">
                    <History size={18} className="text-gray-500" />
                    <h3 className="text-sm font-semibold text-gray-800">Void History</h3>
                </div>
                <span className="text-xs text-gray-500">{voids.length} voided sale(s)</span>
            </div>
            <div className="overflow-x-auto">
                <table className="w-full">
                    <thead className="bg-gray-50 border-b border-t">
                        <tr>
                            <th className="px-4 py-2 text-left text-xs font-medium text-gray-500 uppercase">Sale</th>
                            <th className="px-4 py-2 text-left text-xs font-medium text-gray-500 uppercase">Item</th>
                            <th className="px-4 py-2 text-left text-xs font-medium text-gray-500 uppercase">Qty</th>
                            <th className="px-4 py-2 text-left text-xs font-medium text-gray-500 uppercase">Value</th>
                            <th className="px-4 py-2 text-left text-xs font-medium text-gray-500 uppercase">Reason</th>
                            <th className="px-4 py-2 text-left text-xs font-medium text-gray-500 uppercase">Voided By</th>
                            <th className="px-4 py-2 text-left text-xs font-medium text-gray-500 uppercase">Voided At</th>
                        </tr>
                    </thead>
                    <tbody className="bg-white divide-y divide-gray-200">
                        {loading ? (
                            <tr>
                                <td colSpan={7} className="px-4 py-6 text-center text-sm text-gray-500">Loading void history...</td>
                            </tr>
                        ) : voids.length === 0 ? (
                            <tr>
                                <td colSpan={7} className="px-4 py-6 text-center text-sm text-gray-500">No voided sales for this batch.</td>
                            </tr>
                        ) : (
                            voids.map((v) => (
                                <tr key={v.void_id} className="hover:bg-gray-50">
                                    <td className="px-4 py-3 text-sm text-gray-900 whitespace-nowrap">
                                        #{v.sale_id}
                                        {v.order_id ? <span className="text-xs text-gray-500"> · Order #{v.order_id}</span> : null}
                                    </td>
                                    <td className="px-4 py-3 text-sm text-gray-900">{v.item_code}</td>
                                    <td className="px-4 py-3 text-sm text-gray-900">{v.quantity}</td>
                                    <td className="px-4 py-3 text-sm text-gray-900 font-medium">₹{Number(v.value).toLocaleString("en-IN")}</td>
                                    <td className="px-4 py-3 text-sm text-gray-700 max-w-xs whitespace-pre-wrap break-words">{v.reason}</td>
                                    <td className="px-4 py-3 text-sm text-gray-700 whitespace-nowrap">
                                        {v.voided_by_name ? `${v.voided_by_name} (#${v.voided_by})` : `User #${v.voided_by}`}
                                    </td>
                                    <td className="px-4 py-3 text-sm text-gray-700 whitespace-nowrap">
                                        {new Date(v.voided_at).toLocaleString()}
                                    </td>
                                </tr>
                            ))
                        )}
                    </tbody>
                </table>
            </div>
        </div>
    );
};

export default VoidHistory;
