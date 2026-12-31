export const troubleControls = {
  project: 'Trial Project',
  projects: 'Projects',
  storage: 'Databases',
  connection: 'Connection',
  newProject: 'New project',
  name: 'Name',
  create: 'Create',
  unreachable: /could not reach the installation|cannot be reached|connection lost/i,
  age: /(?:last (?:read|heard from|updated|seen)|out of date since|as of |(?:old|outdated) since|how the project was on)/i,
  // Distinct live values from the fixture, and copy or machine states that
  // should not be presented as current just because their name changed.
  live: /\b(?:Trial (?:Project|Workshop|Operator)|acceptance-11|trial-(?:web|vm|address|data))\b|trial\/sandbox|^(?:Ready|Running|Healthy|Waiting now)$|^This project has no (?:service|route|virtual machine|requests)\b/i,
};

const local = new Set(['Appearance']);

export function outageObservation(route, before, now) {
  if (local.has(route)) return 'local';
  const { unreachable, age, live } = troubleControls;
  const retained = now.some(name => live.test(name) || before.includes(name));
  const offline = now.some(name => unreachable.test(name));
  if (retained) return offline && now.some(name => age.test(name)) ? 'aged' : 'unmarked';
  return offline ? 'cleared' : 'unverified';
}
