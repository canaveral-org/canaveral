import { appendFileSync, existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

import { unrun } from './results.mjs';

const allGroups = [...new Set(unrun('all').map((record) => record.group))];

export function completeResults(records, groups = allGroups) {
  const preflight = records.filter(
    (record) => record.preflight || record.milestone || record.groupError,
  );
  const findings = new Map(
    records
      .filter((record) => record.group)
      .map((record) => [`${record.group}:${record.check}`, record]),
  );
  const checks = groups
    .filter((group) => group !== 'guests')
    .flatMap((group) => {
      const failure = preflight.find(
        (record) => record.lane === group && (record.groupError || record.status === 'fail'),
      );
      const reason = failure
        ? `${failure.preflight ?? failure.step ?? 'group setup'} failed`
        : 'no observation';
      return unrun(group, reason).map(
        (record) => findings.get(`${record.group}:${record.check}`) ?? record,
      );
    });
  return [...preflight, ...checks];
}

function ranPriorityFallback(records) {
  return records.some(
    (record) =>
      record.lane === 'K' &&
      record.preflight === 'runner microVM fallback' &&
      record.status === 'pass',
  );
}

export function failedChecks(records, groups) {
  const priorityFallback = ranPriorityFallback(records);
  return completeResults(records, groups).filter(
    (record) =>
      record.status !== 'pass' &&
      !(
        priorityFallback &&
        record.group === 'K' &&
        record.status === 'not run' &&
        record.reason === 'nested KVM unavailable in the installed host'
      ),
  );
}

export function summarize(records, groups) {
  const complete = completeResults(records, groups);
  const preflight = complete.filter((record) => !record.group);
  const checks = complete.filter((record) => record.group);
  const priorityChecks = checks.filter((record) => record.group === 'K');
  const prioritySkipped = priorityChecks.filter((record) => record.status === 'not run').length;
  const left = groups ? allGroups.filter((group) => !groups.includes(group)) : [];
  const safe = (value) => String(value ?? '').replaceAll(/[|\r\n]/g, ' ');
  return [
    '## Installed Linux acceptance',
    '',
    ...(left.length > 0 ? [`Not selected, so nothing is known of: ${left.join(', ')}.`, ''] : []),
    ...(prioritySkipped > 0 && ranPriorityFallback(preflight)
      ? [
          `**Group K ran ${priorityChecks.length - prioritySkipped} of ${priorityChecks.length} installed checks.**`,
          'Nested KVM was unavailable in the installed host. The runner fallback passed on the GitHub runner.',
          '',
        ]
      : []),
    '| Preflight | Status | Observation |',
    '| --- | --- | --- |',
    ...preflight.map(
      (record) =>
        `| ${safe(record.lane ? `${record.lane} · ` : '')}${safe(record.preflight ?? record.milestone ?? record.step ?? `group ${record.groupError}`)} | ${safe(record.status ?? 'fail')} | ${safe(record.measurement ?? record.exit ?? (record.line ? `line ${record.line}` : ''))} |`,
    ),
    '',
    '| Group | Check | Status | Observation |',
    '| --- | --- | --- | --- |',
    ...checks.map(
      (record) =>
        `| ${safe(record.group)} | ${safe(record.check)} | ${safe(record.status)} | ${safe(record.measurement || record.reason || (record.exit ? `exit=${record.exit}` : ''))} |`,
    ),
    '',
  ].join('\n');
}

export function collect(root, groups) {
  return groups.flatMap((lane) => {
    const report = join(root, `installed-linux-results-${lane}`, 'cvl-acceptance-results.jsonl');
    if (!existsSync(report)) {
      return [{ lane, preflight: 'result artifact missing', status: 'fail' }];
    }
    try {
      const records = readFileSync(report, 'utf8')
        .trim()
        .split('\n')
        .filter(Boolean)
        .map((line) => JSON.parse(line));
      if (
        records.length === 0 ||
        records.some((record) => !record || (record.group && record.group !== lane))
      ) {
        throw new Error('invalid result records');
      }
      return records.map((record) => ({ ...record, lane }));
    } catch {
      return [{ lane, preflight: 'invalid result artifact', status: 'fail' }];
    }
  });
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const groups = process.env.CVL_GROUPS ? JSON.parse(process.env.CVL_GROUPS) : allGroups;
  const records = collect(join(process.env.RUNNER_TEMP, 'cvl-results'), groups);
  for (const [name, result] of [
    ['Build', process.env.CVL_BUILD_RESULT],
    ['Matrix', process.env.CVL_MATRIX_RESULT],
  ]) {
    if (result !== 'success') {
      records.unshift({ preflight: `${name} job`, status: 'fail', exit: result });
    }
  }
  appendFileSync(process.env.GITHUB_STEP_SUMMARY, summarize(records, groups));
  if (failedChecks(records, groups).length > 0) {
    process.exitCode = 1;
  }
}
