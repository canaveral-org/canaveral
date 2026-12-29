import { appendFileSync, existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { unrun } from './results.mjs';

export function completeResults(records) {
  const preflight = records.filter(record => record.preflight || record.milestone || record.groupError);
  const findings = new Map(records.filter(record => record.group).map(record => [`${record.group}:${record.check}`, record]));
  const checks = unrun('all', 'no observation').map(record => findings.get(`${record.group}:${record.check}`) ?? record);
  return [...preflight, ...checks];
}

export function summarize(records) {
  const complete = completeResults(records);
  const preflight = complete.filter(record => !record.group);
  const checks = complete.filter(record => record.group);
  const safe = (value) => String(value ?? '').replaceAll(/[|\r\n]/g, ' ');
  return [
    '## Installed Linux acceptance', '',
    '| Preflight | Status | Exit |', '| --- | --- | --- |',
    ...preflight.map(record => `| ${safe(record.preflight ?? record.milestone ?? `group ${record.groupError}`)} | ${safe(record.status ?? 'fail')} | ${safe(record.exit ?? (record.line ? `line ${record.line}` : ''))} |`), '',
    '| Group | Check | Status | Observation |', '| --- | --- | --- | --- |',
    ...checks.map(record => `| ${safe(record.group)} | ${safe(record.check)} | ${safe(record.status)} | ${safe(record.measurement || record.reason || (record.exit ? `exit=${record.exit}` : ''))} |`), '',
  ].join('\n');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const report = join(process.env.RUNNER_TEMP, 'cvl-acceptance-results.jsonl');
  const records = existsSync(report) ? readFileSync(report, 'utf8').trim().split('\n').filter(Boolean).map(line => JSON.parse(line)) : [];
  writeFileSync(report, completeResults(records).map(record => JSON.stringify(record)).join("\n") + "\n");
  appendFileSync(process.env.GITHUB_STEP_SUMMARY, summarize(records));
}
