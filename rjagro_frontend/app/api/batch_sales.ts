import { BatchSale, BatchSalePayload, BatchSaleVoid } from "../types/interfaces";
import api from "../utils/api";
import { toast } from "react-toastify";

export const fetchBatchSales = async (): Promise<BatchSale[]> => {
  const response = await api.get("/getall/batch_sales");
  return response.data;
};

export const fetchBatchSalesByBatchId = async (batch_id: number): Promise<BatchSale[]> => {
  const response = await api.get(`/getbyid/sales/${batch_id}`);
  return response.data;
};

export const fetchBatchSaleVoids = async (batch_id?: number): Promise<BatchSaleVoid[]> => {
  const params = batch_id !== undefined ? `?batch_id=${batch_id}` : "";
  const response = await api.get(`/getall/batch_sale_voids${params}`);
  return response.data;
};

export const handleAddBatchSale = async (
  payload: BatchSalePayload,
  queryClient: any,
  setLoading: (loading: boolean) => void,
  onSuccess?: () => void
) => {
  if (
    !payload.item_code ||
    !payload.batch_id ||
    (payload.trader_id === undefined && !payload.app_trader_id) ||
    (!payload.trader_id && !payload.app_trader_id) ||
    !payload.avg_weight ||
    !payload.rate ||
    !payload.quantity ||
    !payload.payment_type
  ) {
    toast.error("Please fill in all required fields");
    return;
  }

  setLoading(true);
  toast.info("Adding batch sale...");

  try {
    await api.post("/insert/batch_sales", payload);

    queryClient.invalidateQueries(["batch_sales"]);

    toast.success("Batch sale added successfully!");
    if (onSuccess) onSuccess();
  } catch (error) {
    console.error("Error adding batch sale:", error);
    toast.error("Error adding batch sale");
  } finally {
    setLoading(false);
  }
};

// Void a batch sale (audited, admin-only). Physical deletion is retired.
export const handleVoidBatchSale = async (
  saleId: number,
  reason: string,
  queryClient?: any,
  batchId?: number
): Promise<boolean> => {
  const trimmedReason = reason.trim();
  if (!trimmedReason) {
    toast.error("A void reason is required");
    return false;
  }

  try {
    await api.post(`/admin/batch_sales/${saleId}/void`, { reason: trimmedReason });

    toast.success(`Batch sale #${saleId} voided`);
    queryClient?.invalidateQueries({ queryKey: ["batch_sales"] });
    if (batchId !== undefined) {
      queryClient?.invalidateQueries({ queryKey: ["batch_sales_new", batchId] });
      queryClient?.invalidateQueries({ queryKey: ["batch_sales_close", batchId] });
      queryClient?.invalidateQueries({ queryKey: ["batch_sale_voids", batchId] });
    }
    queryClient?.invalidateQueries({ queryKey: ["batch_closures"] });
    queryClient?.invalidateQueries({ queryKey: ["traders"] });
    queryClient?.invalidateQueries({ queryKey: ["app-traders"] });
    queryClient?.invalidateQueries({ queryKey: ["app-trader-ledger"] });
    return true;
  } catch (error: any) {
    console.error("Error voiding batch sale:", error);
    const status = error?.response?.status;
    if (status === 409) {
      toast.error("Cannot void sale: it is already voided or its links/postings need reconciliation");
    } else if (status === 403) {
      toast.error("Only an administrator can void a sale");
    } else if (status === 400) {
      toast.error("A non-blank reason is required");
    } else {
      toast.error("Error voiding batch sale");
    }
    return false;
  }
};
