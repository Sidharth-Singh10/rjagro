import { AppTrader, BatchSale, Trader } from "@/app/types/interfaces";
import TableSkeletonRows from '@/app/components/ui/table_skeleton_rows';
import { Inbox, ChevronLeft, ChevronRight } from "lucide-react";

interface BatchSalesListProps {
    batchSales: BatchSale[];
    traders: Trader[];
    appTraders: AppTrader[];
    loading: boolean;
    isAdmin?: boolean;
    onVoidSale?: (sale: BatchSale) => void;
}

const BatchSalesList: React.FC<BatchSalesListProps> = ({
    batchSales,
    traders,
    appTraders,
    loading,
    isAdmin = false,
    onVoidSale,
}) => {
    const traderName = (sale: BatchSale): string => {
        if (sale.app_trader_id) {
            return appTraders.find((t) => t.id === sale.app_trader_id)?.name || "Unknown Trader";
        }
        return traders.find((t) => t.trader_id === sale.trader_id)?.name || "Unknown Trader";
    };
    const columnCount = isAdmin ? 9 : 8;
    return (
        <>
            <div className="overflow-x-auto">
                <table className="w-full">
                    <thead className="bg-gray-50 border-b">
                        <tr>
                            <th className="px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">Sale ID</th>
                            <th className="px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">Item</th>
                            <th className="px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">Trader</th>
                            <th className="px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">Total Weight</th>
                            <th className="px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">Rate</th>
                            <th className="px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">Quantity</th>
                            <th className="px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">Total Value</th>
                            <th className="px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">Sale Date</th>
                            {isAdmin && (
                                <th className="px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">Actions</th>
                            )}
                        </tr>
                    </thead>
                    <tbody className="bg-white divide-y divide-gray-200">
                        {loading ? (
                            <TableSkeletonRows cols={columnCount} />
                        ) : batchSales.length === 0 ? (
                            <tr>
                                <td colSpan={columnCount} className="px-4 py-12 text-center">
                                    <Inbox className="w-8 h-8 text-gray-300 mx-auto mb-2" aria-hidden />
                                    <p className="text-sm text-gray-500">No active batch sales found</p>
                                </td>
                            </tr>
                        ) : (
                            batchSales.map((sale) => (
                                <tr key={sale.id} className="hover:bg-gray-50">
                                    <td className="px-4 py-4 whitespace-nowrap text-sm text-gray-900">#{sale.id}</td>
                                    <td className="px-4 py-4 whitespace-nowrap text-sm text-gray-900">
                                        <div>
                                            <div className="font-medium">{sale.item_code}</div>
                                            <div className="text-gray-500 text-xs">{sale.item_name}</div>
                                        </div>
                                    </td>
                                    <td className="px-4 py-4 whitespace-nowrap text-sm text-gray-900">
                                        {traderName(sale)}
                                    </td>
                                    <td className="px-4 py-4 whitespace-nowrap text-sm text-gray-900">{sale.avg_weight}</td>
                                    <td className="px-4 py-4 whitespace-nowrap text-sm text-gray-900">{sale.rate}</td>
                                    <td className="px-4 py-4 whitespace-nowrap text-sm text-gray-900">{sale.quantity}</td>
                                    <td className="px-4 py-4 whitespace-nowrap text-sm text-gray-900 font-medium">₹{sale.value}</td>
                                    <td className="px-4 py-4 whitespace-nowrap text-sm text-gray-900">
                                        {new Date(sale.created_at).toLocaleDateString()}
                                    </td>
                                    {isAdmin && (
                                        <td className="px-4 py-4 whitespace-nowrap text-sm">
                                            <button
                                                onClick={() => onVoidSale?.(sale)}
                                                className="px-3 py-1.5 text-xs font-medium text-red-700 bg-red-50 border border-red-200 rounded-lg hover:bg-red-100"
                                            >
                                                Void Sale
                                            </button>
                                        </td>
                                    )}
                                </tr>
                            ))
                        )}
                    </tbody>
                </table>
            </div>

            {/* Pagination */}
            <div className="flex items-center justify-between px-4 py-3 border-t">
                <div className="text-sm text-gray-500">Showing {batchSales.length} active results</div>
                <div className="flex items-center gap-2">
                    <button className="flex items-center gap-1 px-3 py-2 text-gray-500 border border-gray-300 rounded-lg hover:bg-gray-50 disabled:opacity-50">
                        <ChevronLeft size={16} /> Previous
                    </button>
                    <button className="flex items-center gap-1 px-3 py-2 text-gray-500 border border-gray-300 rounded-lg hover:bg-gray-50 disabled:opacity-50">
                        Next <ChevronRight size={16} />
                    </button>
                </div>
            </div>
        </>
    );
};

export default BatchSalesList;
