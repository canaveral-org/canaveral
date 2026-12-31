/**
 * What each visitor of the host loss test saw between two moments, in
 * milliseconds. Visits that started in that time count. The longest gap is
 * the longest time without an answer, from one good answer to the next. It
 * also counts from the start and up to the end.
 */
export function summary(visits, from, to) {
  const visitors = {};
  for (const visit of visits) {
    if (visit.at < from || visit.at >= to) {
      continue;
    }
    visitors[visit.visitor] ??= {
      requests: 0,
      failed: 0,
      longestGapMs: 0,
      slowestMs: 0,
      answers: [],
      errors: {},
    };
    const row = visitors[visit.visitor];
    row.requests += 1;
    if (visit.ok) {
      row.answers.push(visit.at + visit.ms);
      row.slowestMs = Math.max(row.slowestMs, visit.ms);
    } else {
      row.failed += 1;
      const last = visit.errors.at(-1);
      row.errors[last] = (row.errors[last] ?? 0) + 1;
    }
  }
  for (const row of Object.values(visitors)) {
    let last = from;
    for (const answer of [
      ...row.answers.filter((time) => time < to).toSorted((a, b) => a - b),
      to,
    ]) {
      row.longestGapMs = Math.max(row.longestGapMs, answer - last);
      last = answer;
    }
    delete row.answers;
  }
  return visitors;
}
