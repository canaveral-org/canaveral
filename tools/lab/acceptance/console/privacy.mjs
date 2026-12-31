const secretSurface = /canaveral:\/\/connect|(?:cnv|cvl)_[\w.-]{16,}|-----BEGIN |[a-z0-9+_=-]{64,}|\b(?:i have saved it|shown only once|shown once|your recovery (?:code|key))\b/i;

export function flat(node) {
  return node ? [node, ...node.kids.flatMap(flat)] : [];
}

/** What things are called or say, where that is safe to print. */
export function sayNames(nodes, secrets = [], { most = 8, length = 60 } = {}) {
  const safe = nodes.map(({ name }) => name.length <= 260 && !secretSurface.test(name) &&
    !secrets.some(secret => secret && name.includes(secret)) ? `“${name.slice(0, length)}”` : 'one that is not printed');
  return [...new Set(safe)].slice(0, most).join(', ');
}

/** What an open dialog or notice says, for the report of a failed step. */
export function sayOpen(root, { exposed, secrets = [] }) {
  if (exposed) return '';
  const open = flat(root).filter(node => ['dialog', 'alert'].includes(node.role)).flatMap(flat);
  return sayNames(open.filter(node => node.name && /^(?:dialog|alert|label|static|paragraph|heading)$/.test(node.role)),
    secrets, { most: 10, length: 200 });
}

export function canCapture(root, { exposed, expected, secrets = [] }) {
  if (exposed || !root) return false;
  const nodes = flat(root);
  return (expected === undefined || nodes.some(node => node.name === expected)) && nodes.every(({ name, role, protected: hidden }) =>
    !hidden && role !== 'password entry' && !['dialog', 'alert'].includes(role) &&
    !secretSurface.test(name) && !secrets.some(secret => secret && name.includes(secret))
  );
}
