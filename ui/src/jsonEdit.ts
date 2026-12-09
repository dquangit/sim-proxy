// Describes a JSON edit the way the server applies it (src/rules/engine.ts, applyJsonEdit).

const isPlainObject = (x: unknown): x is Record<string, unknown> => !!x && typeof x === 'object' && !Array.isArray(x);

export function jsonEqual(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (Array.isArray(a) && Array.isArray(b)) return a.length === b.length && a.every((x, i) => jsonEqual(x, b[i]));
  if (isPlainObject(a) && isPlainObject(b)) {
    const ka = Object.keys(a);
    return ka.length === Object.keys(b).length && ka.every((k) => k in b && jsonEqual(a[k], b[k]));
  }
  return false;
}

export interface JsonChange {
  kind: 'set' | 'add' | 'remove' | 'replace';
  path: string;
  from?: unknown;
  to?: unknown;
}

const join = (path: string, key: string | number) =>
  typeof key === 'number' ? `${path}[${key}]` : /^[A-Za-z_$][\w$]*$/.test(key) ? (path ? `${path}.${key}` : key) : `${path}[${JSON.stringify(key)}]`;

/** Every change the edit makes, at the deepest path the server will apply it. */
export function jsonChanges(original: unknown, edited: unknown, path = ''): JsonChange[] {
  if (jsonEqual(original, edited)) return [];
  if (isPlainObject(original) && isPlainObject(edited)) {
    const out: JsonChange[] = [];
    for (const k of Object.keys(original)) if (!(k in edited)) out.push({ kind: 'remove', path: join(path, k), from: original[k] });
    for (const [k, v] of Object.entries(edited)) {
      out.push(...(k in original ? jsonChanges(original[k], v, join(path, k)) : [{ kind: 'add' as const, path: join(path, k), to: v }]));
    }
    return out;
  }
  if (Array.isArray(original) && Array.isArray(edited) && original.length === edited.length) {
    return edited.flatMap((v, i) => jsonChanges(original[i], v, join(path, i)));
  }
  const kind = Array.isArray(original) && Array.isArray(edited) ? 'replace' : 'set';
  return [{ kind, path: path || '(whole body)', from: original, to: edited }];
}

export const preview = (v: unknown, max = 60) => {
  const s = JSON.stringify(v) ?? 'undefined';
  return s.length > max ? `${s.slice(0, max - 1)}…` : s;
};
