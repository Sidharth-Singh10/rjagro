import test from 'node:test';
import assert from 'node:assert/strict';
import { indexDeaths, mortality, formatMortality, overallMortality, monthlyMortality } from './mortality.ts';

const counts = indexDeaths([
    { batch_id: 19, deaths: 7 },
    { batch_id: 22, deaths: 300, additions: 100 },
    { batch_id: '22', deaths: '72' },
    { batch_id: 23, deaths: 0 },
    { batch_id: 1, deaths: 619 },
]);

test('recorded deaths determine mortality, even after selling all remaining birds', () => {
    assert.equal(formatMortality(mortality(counts, 1, 3553)), '17.42%');
    assert.equal(formatMortality(mortality(counts, 19, 1683)), '0.42%');
    assert.equal(formatMortality(mortality(counts, 22, 1938)), '19.20%');
    assert.equal(formatMortality(mortality(counts, 23, 2746)), '0.00%');
    assert.equal(formatMortality(mortality(counts, 19, 7)), '100.00%');
});

test('unknown or invalid data never looks like zero mortality', () => {
    assert.equal(formatMortality(mortality(indexDeaths(undefined), 1, 3553)), '—');
    assert.equal(mortality(counts, 99, 10), null);
    assert.equal(mortality(counts, 1, 0), null);
    assert.equal(mortality(indexDeaths([{ batch_id: 1, deaths: null }]), 1, 10), null);
});

test('monthly rates group by closure date and omit months without closures', () => {
    const rates = monthlyMortality(counts, [
        { batch_id: 19, initial_chicken_count: 1683, end_date: '2026-10-01' },
        { batch_id: 22, initial_chicken_count: 1938, end_date: '2026-10-31' },
        { batch_id: 23, initial_chicken_count: 2746, end_date: '2026-12-01' },
    ]);
    assert.equal(formatMortality(rates.get('2026-10')), '10.47%');
    assert.equal(rates.has('2026-11'), false);
    assert.equal(rates.get('2026-12'), 0);
});

test('aggregate rates weight each batch by initial birds and require complete history', () => {
    const batches = [{ batch_id: 19, initial_bird_count: 1683 }, { batch_id: 22, initial_bird_count: 1938 }];
    assert.equal(formatMortality(overallMortality(counts, batches)), '10.47%');
    assert.equal(overallMortality(counts, []), null);
    assert.equal(overallMortality(counts, [...batches, { batch_id: 99, initial_bird_count: 10 }]), null);
});
