import type { Batch, BatchClosure, BirdCountHistory } from '../types/interfaces';

type Deaths = ReadonlyMap<number, number>;
type Placement = Pick<Batch, 'batch_id' | 'initial_bird_count'>;

// Stock also changes on sales, returns and reconciliation. Only history
// records establish deaths, including an explicitly recorded zero.
export function indexDeaths(history?: Pick<BirdCountHistory, 'batch_id' | 'deaths'>[]) {
    const totals = new Map<number, number>();
    for (const row of history ?? []) {
        const id = Number(row.batch_id);
        const count = Number(row.deaths);
        const valid = /^\d+$/.test(String(row.deaths)) && Number.isSafeInteger(count);
        totals.set(id, (totals.get(id) ?? 0) + (valid ? count : NaN));
    }
    return totals;
}

function percentage(deaths: number, initial: number) {
    return initial > 0 && Number.isSafeInteger(initial) && Number.isSafeInteger(deaths)
        ? 100 * deaths / initial : null;
}

export function mortality(counts: Deaths, batchId: number, initial: number) {
    return percentage(counts.get(Number(batchId)) ?? NaN, Number(initial));
}

export function overallMortality(counts: Deaths, batches: Placement[]) {
    let deaths = 0, initial = 0;
    for (const batch of batches) {
        const size = Number(batch.initial_bird_count);
        const count = counts.get(Number(batch.batch_id));
        if (count === undefined || !Number.isSafeInteger(size) || size <= 0) return null;
        deaths += count;
        initial += size;
    }
    return percentage(deaths, initial);
}

export function monthlyMortality(counts: Deaths, closures: Pick<BatchClosure, 'batch_id' | 'end_date' | 'initial_chicken_count'>[]) {
    const months = new Map<string, Placement[]>();
    for (const row of closures) {
        const month = row.end_date.slice(0, 7);
        const batches = months.get(month) ?? [];
        batches.push({ batch_id: row.batch_id, initial_bird_count: row.initial_chicken_count });
        months.set(month, batches);
    }
    return new Map(Array.from(months, ([month, batches]) => [month, overallMortality(counts, batches)]));
}

export const formatMortality = (rate: number | null) =>
    rate === null ? '—' : `${rate.toFixed(2)}%`;
