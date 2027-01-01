import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { handleAddBatchSale, fetchBatchSaleVoids } from "@/app/api/batch_sales";
import { AppTrader, BatchSale, BatchSalePayload, Trader } from "@/app/types/interfaces";
import BatchSalesHeader from "./header";
import BatchSalesList from "./list";
import AddBatchSaleModal from "./add";
import VoidSaleModal from "./void_sale_modal";
import VoidHistory from "./void_history";

interface BatchSalesTableProps {
    batchSales: BatchSale[];
    traders: Trader[];
    appTraders: AppTrader[];
    loading: boolean;
    batchId: number;
    queryClient: any;
    isAdmin?: boolean;
}

const BatchSalesTable: React.FC<BatchSalesTableProps> = ({
    batchSales,
    traders,
    appTraders,
    loading,
    batchId,
    queryClient,
    isAdmin = false,
}) => {
    const [isModalOpen, setIsModalOpen] = useState(false);
    const [isSubmitting, setIsSubmitting] = useState(false);
    const [voidSale, setVoidSale] = useState<BatchSale | null>(null);

    const { data: voidHistory = [], isLoading: voidHistoryLoading } = useQuery({
        queryKey: ["batch_sale_voids", batchId],
        queryFn: () => fetchBatchSaleVoids(batchId),
        enabled: isAdmin && !!batchId,
        staleTime: 30 * 1000,
    });

    const handleCreateSale = async (payload: BatchSalePayload) => {
        return handleAddBatchSale(
            payload,
            queryClient,
            setIsSubmitting,
        );
    };

    return (
        <div className="bg-white rounded-lg shadow relative">
            <BatchSalesHeader onAddClick={() => setIsModalOpen(true)} />

            <BatchSalesList
                batchSales={batchSales}
                traders={traders}
                appTraders={appTraders}
                loading={loading}
                isAdmin={isAdmin}
                onVoidSale={(sale) => setVoidSale(sale)}
            />

            {isAdmin && (
                <VoidHistory voids={voidHistory} loading={voidHistoryLoading} />
            )}

            <AddBatchSaleModal
                isAdmin={isAdmin}
                isOpen={isModalOpen}
                onClose={() => setIsModalOpen(false)}
                onSubmit={handleCreateSale}
                isSubmitting={isSubmitting}
                batchId={batchId}
                traders={traders}
                appTraders={appTraders}
            />

            {isAdmin && (
                <VoidSaleModal
                    sale={voidSale}
                    isOpen={!!voidSale}
                    onClose={() => setVoidSale(null)}
                    onVoided={() => setVoidSale(null)}
                    queryClient={queryClient}
                    batchId={batchId}
                />
            )}
        </div>
    );
};

export default BatchSalesTable;
