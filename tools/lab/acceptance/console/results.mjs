import { appendFileSync, existsSync, readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { safeTail } from '../diagnostics.mjs';

export const looksThemes = ['light', 'dark', 'custom', 'contrast'];

export const groups = {
  accounts: { controls: 1, hosts: 0, displays: ['x11'], boxes: ['296-1', '304-9'], ready: true },
  screens: { controls: 1, hosts: 0, displays: ['x11', 'wayland'], boxes: ['keyboard-input', '296-2', '296-3', '302-3'], ready: true },
  package: { controls: 0, hosts: 0, displays: ['x11', 'wayland'], boxes: ['302-2', '302-5', 'linux-removal'], ready: true },
  upgrade: { controls: 1, hosts: 0, displays: ['x11'], boxes: ['302-6'], ready: true },
  clusters: { controls: 2, hosts: 0, displays: ['x11'], boxes: ['304-1', '296-1', '304-3', '304-5', '304-6', '304-8', '300-6'], ready: true },
  trouble: { controls: 1, hosts: 0, displays: ['x11'], boxes: ['296-4', '304-7'], ready: true },
  looks: { controls: 1, hosts: 0, displays: looksThemes.map(theme => `x11-${theme}`), boxes: ['296-5', 'milestone-1'], ready: true },
  services: { controls: 1, hosts: 1, displays: ['x11'], boxes: ['266-1', '267-1', '267-6', '297-1', '306-6'], ready: true },
  canvas: { controls: 1, hosts: 1, displays: ['x11'], boxes: ['306-3', '306-4', '306-6'] },
  members: { controls: 1, hosts: 1, displays: ['x11'], boxes: ['309-2', '309-4'] },
};

export function matrix(selection) {
  const selected = selection.split(',');
  if (selection !== 'all' && selected.some(group => !Object.hasOwn(groups, group))) throw new Error('Unknown Console trial group');
  return Object.entries(groups).filter(([group, spec]) =>
    selection === 'all' ? spec.ready : selected.includes(group)
  ).flatMap(([group, { displays, controls, hosts, ready }]) =>
    displays.map(display => ({ group, display, controls, hosts, ready: Boolean(ready) }))
  );
}

const statuses = new Set(['passed', 'failed', 'not run']);
const causes = new Set(['console', 'trial']);
const pictureName = /^[a-z0-9][a-z0-9-]*\.png$/;

function valid(row) {
  const spec = Object.hasOwn(groups, row?.group) && groups[row.group];
  return spec && spec.displays.includes(row.display) && spec.boxes.includes(row.box) &&
    statuses.has(row.status) && causes.has(row.cause) && typeof row.reason === 'string' &&
    (row.picture === null || pictureName.test(row.picture));
}

export function evidence(path, row) {
  if (!valid(row)) throw new Error('Invalid Console trial evidence');
  appendFileSync(path, JSON.stringify(row) + '\n', { mode: 0o600 });
}

function collect(directory) {
  if (!existsSync(directory)) return [];
  return readdirSync(directory, { recursive: true, withFileTypes: true })
    .filter(entry => entry.isFile() && entry.name === 'results.jsonl')
    .flatMap(entry => readFileSync(join(entry.parentPath, entry.name), 'utf8').trim().split('\n'))
    .filter(Boolean)
    .map(line => {
      try { return JSON.parse(line); } catch { return null; }
    });
}

const cell = value => safeTail(String(value), 1).replace(/^\| /, '').replace(/[|<>&`]/g, ' ');

export function table(selection, rows, build) {
  const scheduled = matrix(selection);
  const output = [
    '| Group | Box | Result | Why | Picture |',
    '| --- | --- | --- | --- | --- |',
  ];
  let failed = false;
  for (const [group, spec] of Object.entries(groups)) {
    if (selection !== 'all' && !scheduled.some(entry => entry.group === group)) continue;
    for (const box of spec.boxes) {
      const checks = spec.displays.map(display => {
        const job = scheduled.find(entry => entry.group === group && entry.display === display);
        const observed = rows.filter(row => row?.group === group && row?.box === box && row?.display === display);
        if (observed.length === 1 && valid(observed[0])) return observed[0];
        let reason = 'trial did not reach this box';
        if (!spec.ready) reason = 'group is pending the second hand-over';
        else if (build !== 'success') reason = 'shared build did not finish';
        else if (observed.length) reason = 'invalid or duplicate trial evidence';
        else if (!job) reason = 'group was not scheduled';
        return { display, status: 'not run', cause: 'trial', reason, picture: null };
      });
      const status = checks.some(check => check.status === 'failed') ? 'failed'
        : checks.every(check => check.status === 'passed') ? 'passed' : 'not run';
      failed ||= status === 'failed';
      const reason = checks.map(row => {
        const prefix = spec.displays.length > 1 ? row.display + ' ' : '';
        const cause = row.status === 'failed' ? row.cause + ' failure. ' : '';
        return prefix + row.status + '. ' + cause + cell(row.reason);
      }).join(' / ');
      const pictures = checks.filter(row => row.picture).map(row => row.display + '/' + row.picture);
      output.push(`| ${group} | ${box} | ${status} | ${reason} | ${pictures.join(', ') || '—'} |`);
    }
  }
  return { text: output.join('\n') + '\n', failed };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [command, selection, directory, build] = process.argv.slice(2);
  if (command === 'matrix') console.log(JSON.stringify({ include: matrix(selection) }));
  else if (command === 'summary') {
    const result = table(selection, collect(directory), build);
    appendFileSync(process.env.GITHUB_STEP_SUMMARY, result.text);
    process.exitCode = Number(result.failed);
  } else throw new Error('Choose matrix or summary');
}
