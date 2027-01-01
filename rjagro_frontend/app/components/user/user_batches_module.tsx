'use client'
import React, { useState, useMemo } from 'react';
import TableSkeletonRows from '@/app/components/ui/table_skeleton_rows';
import { useQuery } from '@tanstack/react-query';
import { Inbox,  Bird, Archive, ChevronRight } from 'lucide-react';
import { fetchBatchClosures, fetchBatches } from '@/app/api/batches';
import { fetchBatchSales } from '@/app/api/batch_sales';
import { fetchBirdCountHistory } from '@/app/api/bird_count_history';
import { useBatchesSorting } from '@/app/hooks/custom_sorting';
import SortableHeader from '../tables/sortable_headers/header';
import Link from 'next/link';
import { BatchSale } from '@/app/types/interfaces';

const UserBatchesModule = () => {
    const [subTab, setSubTab] = useState<'Active' | 'Closures'>('Active');

    // --- Data Fetching ---
    const { data: batches = [], isLoading: batchesLoading } = useQuery({
        queryKey: ["batches"],
        queryFn: fetchBatches,
        staleTime: 5 * 60 * 1000,
    });

    const { data: batchClosures = [], isLoading: closuresLoading } = useQuery({
        queryKey: ["batch_closures"],
        queryFn: fetchBatchClosures,
        staleTime: 5 * 60 * 1000,
    });

    const { data: batchSales = [], isLoading: salesLoading } = useQuery({
        queryKey: ["batch_sales"],
        queryFn: fetchBatchSales,
        staleTime: 5 * 60 * 1000,
    });

    const { data: birdCountHistory = [], isLoading: historyLoading } = useQuery({
        queryKey: ["bird_count_history"],
        queryFn: fetchBirdCountHistory,
        staleTime: 5 * 60 * 1000,
    });

    const { sortedData, requestSort, getSortIcon } = useBatchesSorting(batches);

    const deathsByBatch = useMemo(() => {
        const map = new Map<number, number>();
        birdCountHistory.forEach(row => {
            map.set(row.batch_id, (map.get(row.batch_id) ?? 0) + (Number(row.deaths) || 0));
        });
        return map;
    }, [birdCountHistory]);

    // Mortality uses explicitly recorded history deaths, not stock arithmetic.
    const calculateMortality = (batch: (typeof batches)[number]): number => {
        if (batch.initial_bird_count === 0) return 0;
        const deaths = deathsByBatch.get(batch.batch_id) ?? 0;
        return (deaths / batch.initial_bird_count) * 100;
    };

    const calculateDaysRunning = (startDate: string, endDate: string, status: string): number => {
        const start = new Date(startDate);
        const end = status === 'Closed' ? new Date(endDate) : new Date();
        return Math.floor((end.getTime() - start.getTime()) / (1000 * 60 * 60 * 24)) + 1;
    };

    const loading = batchesLoading || closuresLoading || salesLoading || historyLoading;

    return (
        <div className="space-y-6">
            {/* Inner Module Navigation */}
            <div className="flex flex-wrap items-center gap-4 border-b border-gray-200 pb-2">
                <button
                    onClick={() => setSubTab('Active')}
                    className={`flex items-center space-x-2 pb-2 px-1 text-sm font-medium transition-colors ${subTab === 'Active' ? 'border-b-2 border-green-600 text-green-600' : 'text-gray-500 hover:text-gray-700'
                        }`}
                >
                    <Bird className="w-4 h-4" />
                    <span>Active Batches</span>
                </button>
                <button
                    onClick={() => setSubTab('Closures')}
                    className={`flex items-center space-x-2 pb-2 px-1 text-sm font-medium transition-colors ${subTab === 'Closures' ? 'border-b-2 border-green-600 text-green-600' : 'text-gray-500 hover:text-gray-700'
                        }`}
                >
                    <Archive className="w-4 h-4" />
                    <span>Batch Closures</span>
                </button>
            </div>

            {/* Content Area */}
            <div className="bg-white rounded-lg shadow-sm border border-gray-100 min-h-[500px]">
                {subTab === 'Active' && (
                    <div className="bg-white rounded-lg shadow">
                        <div className="flex items-center justify-between p-4 border-b">
                            <h2 className="text-xl font-semibold text-gray-800">Batches</h2>
                        </div>

                        <div className="overflow-x-auto">
                            <table className="w-full min-w-[900px]">
                                <thead className="bg-gray-50 border-b">
                                    <tr>
                                        <SortableHeader
                                            columnKey="batch_id"
                                            requestSort={requestSort}
                                            getSortIcon={getSortIcon}
                                            isSortable={true}
                                        >
                                            Batch ID
                                        </SortableHeader>
                                        <th className="px-2 sm:px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">
                                            Line ID
                                        </th>
                                        <th className="px-2 sm:px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">
                                            Supervisor
                                        </th>
                                        <th className="px-2 sm:px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">
                                            Farmer
                                        </th>
                                        <SortableHeader
                                            columnKey="start_date"
                                            requestSort={requestSort}
                                            getSortIcon={getSortIcon}
                                            isSortable={true}
                                        >
                                            Start Date
                                        </SortableHeader>
                                        <th className="px-2 sm:px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">
                                            Initial Chick Count
                                        </th>
                                        <th className="px-2 sm:px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">
                                            Current Chick Count
                                        </th>
                                        <th className="px-2 sm:px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">
                                            Mortality %
                                        </th>
                                        <th className="px-2 sm:px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">
                                            Status
                                        </th>
                                        <th className="px-2 sm:px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">
                                            Days Running
                                        </th>
                                    </tr>
                                </thead>
                                <tbody className="bg-white divide-y divide-gray-200">
                                    {loading ? (
                                        <TableSkeletonRows cols={10} />
                                    ) : batches.length === 0 ? (
                                        <tr>
                                            <td colSpan={10} className="px-4 py-12 text-center">
                                    <Inbox className="w-8 h-8 text-gray-300 mx-auto mb-2" aria-hidden />
                                    <p className="text-sm text-gray-500">No batches found</p>
                                </td>
                                        </tr>
                                    ) : (
                                        sortedData.map((batch) => (
                                            <tr key={batch.batch_id} className="group relative border-b border-gray-100 hover:bg-green-50/40 hover:shadow-[0_4px_12px_rgba(0,0,0,0.05)] transition-all duration-300 ease-in-out cursor-pointer" >
                                                <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm font-medium text-gray-900 relative overflow-hidden">
                                                    <div className="flex items-center gap-2 group">
                                                        <span>#{batch.batch_id}</span>

                                                        <Link
                                                            href={`/dashboard/batches/${batch.batch_id}`}
                                                            target="_blank"
                                                            rel="noopener noreferrer"
                                                            className="
                                                                opacity-0 -translate-x-2 group-hover:opacity-100 group-hover:translate-x-0
                                                                transition-all duration-300 delay-75 ease-out
                                                                flex items-center gap-1 text-xs font-semibold text-green-700 bg-green-100/80 px-2 py-0.5 rounded-full
                                                            "
                                                        >
                                                            View
                                                            <ChevronRight size={12} className="text-green-600" />
                                                        </Link>
                                                    </div>
                                                    <div className="absolute left-0 top-0 h-full w-1 bg-green-500 transform -translate-x-full group-hover:translate-x-0 transition-transform duration-300"></div>
                                                </td>
                                                <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm text-gray-900">
                                                    {batch.line_id}
                                                </td>
                                                <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm text-gray-900">
                                                    {batch.supervisor_name}
                                                </td>
                                                <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm text-gray-900">
                                                    {batch.farmer_name}
                                                </td>
                                                <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm text-gray-900">
                                                    {batch.start_date}
                                                </td>
                                                <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm text-gray-900">
                                                    {batch.initial_bird_count}
                                                </td>
                                                <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm text-gray-900">
                                                    {batch.current_bird_count}
                                                </td>
                                                <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm text-gray-900">
                                                    {(() => {
                                                        const mortality = calculateMortality(batch);
                                                        return (
                                                            <span className={`inline-flex px-2 py-1 text-xs font-semibold rounded-full ${mortality > 10
                                                                ? 'bg-red-100 text-red-800'
                                                                : mortality > 5
                                                                    ? 'bg-yellow-100 text-yellow-800'
                                                                    : 'bg-green-100 text-green-800'
                                                                }`}>
                                                                {mortality.toFixed(1)}%
                                                            </span>
                                                        );
                                                    })()}
                                                </td>
                                                <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm text-gray-900">
                                                    <span className={`inline-flex px-2 py-1 text-xs font-semibold rounded-full ${batch.status === 'Closed'
                                                        ? 'bg-red-100 text-red-800'
                                                        : 'bg-green-100 text-green-800'
                                                        }`}>
                                                        {batch.status}
                                                    </span>
                                                </td>
                                                <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm text-gray-900">
                                                    {calculateDaysRunning(batch.start_date, batch.end_date, batch.status)} days
                                                </td>
                                            </tr>
                                        ))
                                    )}
                                </tbody>
                            </table>
                        </div>
                    </div>
                )}

                {subTab === 'Closures' && (
                    <UserBatchClosuresTable
                        batchClosures={batchClosures}
                        batches={batches}
                        batchSales={batchSales}
                        deathsByBatch={deathsByBatch}
                        loading={loading}
                    />
                )}
            </div>
        </div>
    );
};

// User-facing batch closures table without financial data
interface UserBatchClosuresTableProps {
    batchClosures: Array<{
        id: number;
        batch_id: number;
        start_date: string;
        end_date: string;
        initial_chicken_count: number;
        available_chicken_count: number;
    }>;
    batches: Array<{
        batch_id: number;
        farmer_name: string;
    }>;
    batchSales: BatchSale[];
    deathsByBatch: Map<number, number>;
    loading: boolean;
}

const UserBatchClosuresTable: React.FC<UserBatchClosuresTableProps> = ({
    batchClosures,
    batches,
    batchSales,
    deathsByBatch,
    loading,
}) => {
    const calculateMortality = (batchId: number, initial: number): number => {
        if (initial === 0) return 0;
        const deaths = deathsByBatch.get(batchId) ?? 0;
        return (deaths / initial) * 100;
    };

    // Birds sold per batch (sum of active recorded sales). Never fall back to
    // available_chicken_count: after all sales are voided that would report
    // phantom sales.
    const soldByBatch = useMemo(() => {
        const map = new Map<number, number>();
        batchSales.forEach(s => {
            map.set(s.batch_id, (map.get(s.batch_id) ?? 0) + (Number(s.quantity) || 0));
        });
        return map;
    }, [batchSales]);

    return (
        <div className="bg-white rounded-lg shadow">
            {/* Header */}
            <div className="flex items-center justify-between p-4 border-b">
                <h2 className="text-xl font-semibold text-gray-800">Batch Closure Summary</h2>
            </div>

            {/* Table */}
            <div className="overflow-x-auto min-h-[400px]">
                <table className="w-full min-w-[650px]">
                    <thead className="bg-gray-50 border-b">
                        <tr>
                            <th className="px-2 sm:px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">ID</th>
                            <th className="px-2 sm:px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">Batch ID</th>
                            <th className="px-2 sm:px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">Farmer</th>
                            <th className="px-2 sm:px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">Duration</th>
                            <th className="px-2 sm:px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">Initial Count</th>
                            <th className="px-2 sm:px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">Total Birds Sold</th>
                            <th className="px-2 sm:px-4 py-3 text-left text-xs font-medium text-gray-500 uppercase tracking-wider">Mortality %</th>
                        </tr>
                    </thead>
                    <tbody className="bg-white divide-y divide-gray-200">
                        {loading ? (
                            <TableSkeletonRows cols={7} />
                        ) : batchClosures.length === 0 ? (
                            <tr>
                                <td colSpan={7} className="px-4 py-12 text-center">
                                    <Inbox className="w-8 h-8 text-gray-300 mx-auto mb-2" aria-hidden />
                                    <p className="text-sm text-gray-500">No batch closure summaries found</p>
                                </td>
                            </tr>
                        ) : (
                            batchClosures.map((closure) => (
                                <tr key={closure.id} className="hover:bg-gray-50">
                                    <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm text-gray-900">{closure.id}</td>
                                    <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm text-gray-900">#{closure.batch_id}</td>
                                    <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm text-gray-900">
                                        {(() => {
                                            const batch = batches.find(b => b.batch_id === closure.batch_id);
                                            return batch?.farmer_name || 'N/A';
                                        })()}
                                    </td>
                                    <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm text-gray-900">
                                        <div className="text-xs">
                                            <div>{closure.start_date}</div>
                                            <div className="text-gray-500">to {closure.end_date}</div>
                                        </div>
                                    </td>
                                    <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm text-gray-900">{closure.initial_chicken_count.toLocaleString()}</td>
                                    <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm text-gray-900">
                                        {(soldByBatch.get(closure.batch_id) ?? 0).toLocaleString()}
                                    </td>
                                    <td className="px-2 sm:px-4 py-3 sm:py-4 whitespace-nowrap text-sm">
                                        {(() => {
                                            const mortality = calculateMortality(
                                                closure.batch_id,
                                                closure.initial_chicken_count,
                                            );
                                            return (
                                                <span className={`px-2 py-1 rounded-full text-xs font-medium ${mortality > 10
                                                    ? 'bg-red-100 text-red-800'
                                                    : mortality > 5
                                                        ? 'bg-yellow-100 text-yellow-800'
                                                        : 'bg-green-100 text-green-800'
                                                    }`}>
                                                    {mortality.toFixed(1)}%
                                                </span>
                                            );
                                        })()}
                                    </td>
                                </tr>
                            ))
                        )}
                    </tbody>
                </table>
            </div>

            {/* Pagination */}
            <div className="flex flex-col sm:flex-row items-center justify-between gap-2 px-4 py-3 border-t">
                <div className="text-sm text-gray-500">
                    Showing {batchClosures.length} results
                </div>
            </div>
        </div>
    );
};

export default UserBatchesModule;
export { UserBatchClosuresTable };
