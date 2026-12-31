import { pathToFileURL } from 'node:url';

const checks = {
  A: [
    'plan before mutation',
    'apply web, API, worker, volume, file secret, internet and private port',
    'apply again makes no changes',
    'hand edit appears in plan',
    'resume a killed partial apply',
    'omitted volume is retained',
    'explicit volume deletion',
    'export reapplies without changes',
    'environment secret on a separate service',
  ],
  B: ['data after container restart', 'data after service update', 'data after node reboot'],
  C: [
    'replacement read after restart',
    'key replacement keeps the secret usable and retires the old key',
    'absence from ps',
    'absence from proc cmdline',
    'absence from logs',
    'absence from API responses',
    'absence from node state on disk',
  ],
  D: [
    'opted-in internet access',
    'default internet denial',
    'opted-in node isolation',
    'default node isolation',
    'all policies after executor restart',
  ],
  E: [
    'external cross-node connect',
    'unmarked port refused',
    'project key with client:connect',
    'project key without client:connect',
    'members reach only marked ports of shown apps',
    'concurrent PostgreSQL connections',
    'device removal closes a connection through another voter',
    'all voters refuse the removed device',
    'connection history is private to the project and person',
  ],
  F: [
    'forced renewal without interruption',
    'hostname claim by another project refused',
    'withdrawal closes address',
  ],
  G: [
    'abrupt loss with continuous requests',
    'force removal and replacement elsewhere',
    'no duplicate execution',
    'highest priority starts first',
    'removed node boots again',
  ],
  H: [
    'one node at a time with continuous requests',
    'missing node pause and resume',
    'majority at risk pause and resume',
    'insufficient capacity pause and resume',
    'first installation fails and rolls back',
    'stop and resume',
    'chosen setting survives',
    'new default reaches unconfigured nodes',
    'new setting defaults reach only who chose nothing',
  ],
  I: [
    'published HTTPS calls the API from the installed stack',
    'HTTPS answers on surviving addresses during a 130-second power cut',
    'the same host rejoins and serves HTTPS with its original copies',
    'five copies run without duplicates after the host returns',
  ],
  J: [
    'ordinary renewal is enabled by default on installed control',
    'ordinary renewal survives an offline follower',
    'ordinary renewal survives an offline leader',
  ],
  K: [
    'sandbox worker offers the trial image',
    'two Normal sandboxes start',
    'equal sandboxes keep running',
    'higher sandboxes keep running',
    'higher sandbox gets room and the paused sandbox resumes',
    'Normal sandbox gets room from Low and the paused sandbox resumes',
    'higher service gets room and the paused sandbox resumes',
    'nothing is paused when that would not make enough room',
  ],
  L: [
    'three web copies roll from version one to two under traffic',
    'the unhealthy release stops and working copies keep serving',
    'one rollback command restores version one under traffic',
    'release history identifies the author, time and running release',
    'the same volume keeps its data across the releases and rollback',
    'another app and all six daemons keep serving',
    'a second default rollback keeps the rejected version out',
    'another leader takes over during install and finishes the release',
    'copy count and service stopped by hand survive rollback',
    'rollback restores the newest good version after the second service fails',
    'rollback replaces a running release',
  ],
  M: [
    'fixed HTTPS address serves the installed stack',
    'a live source keeps its address',
    'the same address serves after confirmed host loss',
    'the moved address and all copies stay on surviving hosts',
  ],
};

export function unrun(selection, reason) {
  if (selection !== 'all' && !Object.hasOwn(checks, selection)) {
    throw new Error('choose all or A through M');
  }
  return Object.entries(checks)
    .filter(([group]) => selection === 'all' || group === selection)
    .flatMap(([group, names]) =>
      names.map((check) => ({ group, check, status: 'not run', reason })),
    );
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [, , selection, reason = 'inventory only'] = process.argv;
  for (const result of unrun(selection, reason)) {
    console.log(JSON.stringify(result));
  }
}
