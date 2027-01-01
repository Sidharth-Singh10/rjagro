import { BirdCountHistory, BirdCountHistoryPayload } from '../types/interfaces';
import api from '../utils/api';
import { toast } from 'react-toastify';
import type { QueryClient } from '@tanstack/react-query';

function refreshBirdCounts(client: QueryClient) {
    return Promise.all(['bird_count_history', 'batch_new', 'batches'].map(key =>
        client.invalidateQueries({ queryKey: [key] })
    ));
}

export const fetchBirdCountHistory = async (): Promise<BirdCountHistory[]> => {
    const response = await api.get('/getall/bird_count_history');
    return response.data;
};

export const fetchBirdCountHistoryById = async (batchId: number): Promise<BirdCountHistory[]> => {
    const response = await api.get(`getbyid/bird_count_history/${batchId}`);
    return response.data;
};

export const handleAddBirdCountHistory = async (
    payload: BirdCountHistoryPayload,
    queryClient: QueryClient,
    setLoading: (loading: boolean) => void,
    onSuccess?: () => void
) => {
    if (
        typeof payload.batch_id !== 'number' || isNaN(payload.batch_id) ||
        typeof payload.record_date !== 'string' || !payload.record_date.trim() ||
        typeof payload.deaths !== 'number' || isNaN(payload.deaths) ||
        typeof payload.additions !== 'number' || isNaN(payload.additions)
    ) {
        toast.error('Please fill in all required fields');
        return;
    }

    setLoading(true);
    toast.info('Adding bird count record...');

    try {
        await api.post('/insert/bird_count_history', payload);

        await refreshBirdCounts(queryClient);

        toast.success('Bird count record added successfully!');
        if (onSuccess) onSuccess();
    } catch (error) {
        console.error('Error adding bird count record:', error);
        toast.error('Error adding bird count record');
    } finally {
        setLoading(false);
    }
};

export const handleDeleteBirdCountHistory = async (
    recordId: number,
    queryClient?: QueryClient
) => {
    try {
        await api.delete(`/delete/bird_count_history/${recordId}`);

        toast.success(`Bird count record #${recordId} deleted!`);
        if (queryClient) await refreshBirdCounts(queryClient);
    } catch (error) {
        console.error('Error deleting bird count record:', error);
        toast.error('Error deleting bird count record');
    }
};
