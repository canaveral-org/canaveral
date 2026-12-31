import assert from 'node:assert/strict';
import test from 'node:test';

import { summary } from './visits.mjs';

const visit = (at, ms, ok = true, visitor = 'any') => ({
  visitor,
  at,
  ms,
  ok,
  ...(ok ? {} : { errors: ['first', 'last'] }),
});

test('counts failures and the longest time without an answer', () => {
  const seen = summary(
    [visit(0, 5), visit(1000, 10), visit(1100, 20, false), visit(3000, 40), visit(5000, 1)],
    1000,
    4000,
  );
  assert.deepEqual(seen, {
    any: { requests: 3, failed: 1, longestGapMs: 2030, slowestMs: 40, errors: { last: 1 } },
  });
});

test('a visitor without any answer has a gap as long as the time', () => {
  assert.equal(summary([visit(10, 5, false)], 0, 500).any.longestGapMs, 500);
});

test('answers that come in another order do not hide a gap', () => {
  const seen = summary([visit(0, 900), visit(100, 10), visit(200, 10, true, 'other')], 0, 1000);
  assert.equal(seen.any.longestGapMs, 790);
  assert.equal(seen.other.longestGapMs, 790);
});
