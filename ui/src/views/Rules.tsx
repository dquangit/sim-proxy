import { useEffect, useRef, useState } from 'react';
import { headersToText, newId, textToHeaders } from '../api';
import { CodeEditor } from '../CodeEditor';
import { useContextMenu, type MenuItem } from '../ContextMenu';
import { jsonChanges, preview } from '../jsonEdit';
import type { Match, Phase, RewriteAction, Rule } from '../types';
import { Split } from '../Split';

interface Props {
  rules: Rule[];
  /** Resolves to whether they were saved. */
  save: (rules: Rule[]) => Promise<boolean>;
  selected?: string;
  onSelect: (id?: string) => void;
}

const blank = (type: Rule['type']): Rule => {
  const base = { id: newId(), enabled: true, match: {} as Match };
  if (type === 'mock') return { ...base, type, name: 'New mock', status: 200, headers: { 'content-type': 'application/json' }, body: '{}' };
  if (type === 'rewrite') return { ...base, type, name: 'New rewrite', phase: 'response', actions: [blankAction('headersEdit'), blankAction('jsonEdit')] };
  // Off until it says what to match: on, it would pause every response right away.
  return { ...base, enabled: false, type, name: 'New breakpoint', phases: ['response'] };
};

function describeMatch(m: Match) {
  const parts = [m.method, m.host, m.query ? `${m.path ?? ''}?${m.query}` : m.path].filter(Boolean);
  return parts.length ? parts.join(' ') : 'all traffic';
}

export function Rules({ rules, save, selected, onSelect }: Props) {
  const current = rules.find((r) => r.id === selected);

  // The newest list, with changes the server hasn't sent back yet. A rule's editor saves a moment
  // after typing, even while closing, and must not bring back an older list.
  const latest = useRef(rules);
  useEffect(() => {
    latest.current = rules;
  }, [rules]);
  const set = async (next: Rule[]) => {
    const before = latest.current;
    latest.current = next;
    const saved = await save(next);
    if (!saved && latest.current === next) latest.current = before;
    return saved;
  };
  const patch = async (id: string, changes: Partial<Rule>) => {
    // Nothing to do for a rule deleted in the meantime.
    if (!latest.current.some((r) => r.id === id)) return true;
    return set(latest.current.map((r) => (r.id === id ? ({ ...r, ...changes } as Rule) : r)));
  };
  const add = (type: Rule['type']) => {
    const r = blank(type);
    set([r, ...rules]);
    onSelect(r.id);
  };
  const move = (i: number, d: number) => {
    const next = [...rules];
    const j = i + d;
    if (j < 0 || j >= next.length) return;
    [next[i], next[j]] = [next[j], next[i]];
    set(next);
  };
  const duplicate = (r: Rule) => {
    const copy = { ...structuredClone(r), id: newId(), name: `${r.name} copy` };
    set([copy, ...rules]);
    onSelect(copy.id);
  };
  const remove = (r: Rule) => {
    set(rules.filter((x) => x.id !== r.id));
    if (r.id === selected) onSelect(undefined);
  };
  const setEnabled = (r: Rule, enabled: boolean) => set(rules.map((x) => (x.id === r.id ? { ...x, enabled } : x)));

  const menu = useContextMenu();
  const ruleMenu = (r: Rule, i: number): MenuItem[] => [
    { label: r.enabled ? 'Disable' : 'Enable', onClick: () => setEnabled(r, !r.enabled) },
    { label: 'Duplicate', onClick: () => duplicate(r) },
    'separator',
    { label: 'Move to top', disabled: i === 0, onClick: () => set([r, ...rules.filter((x) => x.id !== r.id)]) },
    { label: 'Move up', disabled: i === 0, onClick: () => move(i, -1) },
    { label: 'Move down', disabled: i === rules.length - 1, onClick: () => move(i, 1) },
    { label: 'Move to bottom', disabled: i === rules.length - 1, onClick: () => set([...rules.filter((x) => x.id !== r.id), r]) },
    'separator',
    { label: 'Delete', danger: true, onClick: () => remove(r) },
  ];

  return (
    <Split id="rules" initial={0.3}>
      <section className="pane list-pane">
        <div className="toolbar">
          <button onClick={() => add('mock')}>+ Mock</button>
          <button onClick={() => add('rewrite')}>+ Rewrite</button>
          <button onClick={() => add('breakpoint')}>+ Breakpoint</button>
        </div>
        <ul className="plain-list rules">
          {rules.map((r, i) => (
            <li
              key={r.id}
              className={r.id === selected ? 'selected' : ''}
              onClick={() => onSelect(r.id)}
              onContextMenu={(e) => {
                onSelect(r.id);
                menu.open(e, ruleMenu(r, i));
              }}
            >
              <input
                type="checkbox"
                checked={r.enabled}
                title={r.enabled ? 'Enabled' : 'Disabled'}
                onClick={(e) => e.stopPropagation()}
                onChange={(e) => setEnabled(r, e.target.checked)}
              />
              <span className={`badge badge-${r.type}`}>{r.type}</span>
              <span className="grow">
                <span className={r.enabled ? '' : 'muted'}>{r.name}</span>
                <br />
                <span className="muted small mono">{describeMatch(r.match)}</span>
              </span>
              <span className="order">
                <button className="link" title="Move up" onClick={(e) => (e.stopPropagation(), move(i, -1))}>
                  ↑
                </button>
                <button className="link" title="Move down" onClick={(e) => (e.stopPropagation(), move(i, 1))}>
                  ↓
                </button>
              </span>
            </li>
          ))}
        </ul>
        {menu.element}
        {!rules.length && (
          <div className="empty muted">
            <p>No rules yet.</p>
            <p>Rules run top to bottom. The first matching mock answers the request. Every matching rewrite applies, in order.</p>
          </div>
        )}
      </section>
      <section className="pane detail-pane">
        {current ? (
          <RuleEditor
            key={current.id}
            rule={current}
            onChange={(changes) => patch(current.id, changes)}
            onDelete={() => remove(current)}
            onDuplicate={() => duplicate(current)}
          />
        ) : (
          <div className="empty muted">Select or add a rule</div>
        )}
      </section>
    </Split>
  );
}

/** Edits a local copy and saves it shortly after typing stops, so keystrokes don't race the server echo. */
function RuleEditor({ rule, onChange, onDelete, onDuplicate }: {
  rule: Rule;
  /** Resolves to whether the changes were saved. */
  onChange: (changes: Partial<Rule>) => Promise<boolean>;
  onDelete: () => void;
  onDuplicate: () => void;
}) {
  const [draft, setDraft] = useState<Rule>(rule);
  const timer = useRef<number | undefined>(undefined);
  // The fields edited since the last successful save. Every edit makes a new object.
  const unsaved = useRef<Partial<Rule> | undefined>(undefined);

  const saveNow = async () => {
    clearTimeout(timer.current);
    const changes = unsaved.current;
    // After a failed save, or an edit made while saving, they stay for the next save to include.
    if (changes && (await onChange(changes)) && unsaved.current === changes) unsaved.current = undefined;
  };

  useEffect(() => {
    // Take server-side changes (e.g. the enable checkbox in the list), keeping what's unsaved.
    setDraft({ ...rule, ...unsaved.current } as Rule);
  }, [rule]);
  useEffect(() => () => void saveNow(), []); // eslint-disable-line react-hooks/exhaustive-deps

  const update = (changes: Partial<Rule>) => {
    setDraft({ ...draft, ...changes } as Rule);
    unsaved.current = { ...unsaved.current, ...changes } as Partial<Rule>;
    clearTimeout(timer.current);
    timer.current = window.setTimeout(saveNow, 400);
  };
  const setMatch = (patch: Partial<Match>) => {
    const match = { ...draft.match, ...patch };
    for (const k of Object.keys(match) as (keyof Match)[]) if (!match[k]) delete match[k];
    update({ match });
  };

  return (
    <div className="detail editor">
      <div className="row">
        <span className={`badge badge-${draft.type}`}>{draft.type}</span>
        <input className="grow title-input" value={draft.name} onChange={(e) => update({ name: e.target.value })} />
        <label>
          <input type="checkbox" checked={draft.enabled} onChange={(e) => update({ enabled: e.target.checked })} /> Enabled
        </label>
        <button onClick={onDuplicate}>Duplicate</button>
        <button className="danger" onClick={onDelete}>
          Delete
        </button>
      </div>

      <fieldset>
        <legend>Match</legend>
        <div className="grid3">
          <label className="field">
            Method
            <select value={draft.match.method ?? ''} onChange={(e) => setMatch({ method: e.target.value || undefined })}>
              <option value="">Any</option>
              {['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD', 'OPTIONS'].map((m) => (
                <option key={m}>{m}</option>
              ))}
            </select>
          </label>
          <label className="field">
            Host
            <input className="mono" placeholder="api.example.com or *.example.com" value={draft.match.host ?? ''} onChange={(e) => setMatch({ host: e.target.value })} />
          </label>
          <label className="field">
            Path
            <input className="mono" placeholder="/v1/stores/*" value={draft.match.path ?? ''} onChange={(e) => setMatch({ path: e.target.value })} />
          </label>
        </div>
        <label className="field">
          Query
          <input className="mono" placeholder="status=confirmed & page" value={draft.match.query ?? ''} onChange={(e) => setMatch({ query: e.target.value })} />
        </label>
        <p className="muted small">
          Empty fields match anything. In paths, <code>*</code> matches within one segment and <code>**</code> across segments. Every query condition must hold, in any order, and
          other parameters are ignored: <code>key=value</code> (<code>*</code> allowed in the value), <code>key</code> to require it, <code>!key</code> to forbid it. For anything
          else, start the path with <code>re:</code> to match the path and query with a regex.
        </p>
      </fieldset>

      {draft.type === 'mock' && <MockFields rule={draft} update={update} />}
      {draft.type === 'rewrite' && <RewriteFields rule={draft} update={update} />}
      {draft.type === 'breakpoint' && (
        <fieldset>
          <legend>Apply to:</legend>
          {(['request', 'response'] as Phase[]).map((p) => (
            <label key={p} className="check">
              <input
                type="checkbox"
                checked={draft.phases.includes(p)}
                onChange={(e) => update({ phases: e.target.checked ? [...draft.phases, p] : draft.phases.filter((x) => x !== p) })}
              />{' '}
              {p === 'request' ? 'Request' : 'Response'}
            </label>
          ))}
        </fieldset>
      )}
    </div>
  );
}

function MockFields({ rule, update }: { rule: Extract<Rule, { type: 'mock' }>; update: (p: Partial<Rule>) => void }) {
  const [headers, setHeaders] = useState(headersToText(rule.headers));
  return (
    <fieldset>
      <legend>Respond with</legend>
      <div className="row">
        <label className="field inline">
          Status <input className="mono short" type="number" value={rule.status} onChange={(e) => update({ status: Number(e.target.value) })} />
        </label>
        <label className="field inline">
          Delay (ms) <input className="mono short" type="number" value={rule.delayMs ?? 0} onChange={(e) => update({ delayMs: Number(e.target.value) || undefined })} />
        </label>
      </div>
      <div className="field">
        <span>Headers <span className="muted small">(content-type is guessed when missing)</span></span>
        <CodeEditor
          className="headers"
          value={headers}
          json={false}
          minLines={3}
          aria-label="Mock headers"
          onChange={(next) => {
            setHeaders(next);
            const h = textToHeaders(next);
            update({ headers: Object.fromEntries(Object.entries(h).map(([k, v]) => [k, Array.isArray(v) ? v.join(', ') : v])) });
          }}
        />
      </div>
      <label className="field">
        Body file <span className="muted small">(absolute path on this Mac; replaces the body below, read on every request)</span>
        <input className="mono" placeholder="/Users/me/mocks/stores-empty.json" value={rule.bodyFile ?? ''} onChange={(e) => update({ bodyFile: e.target.value || undefined })} />
      </label>
      {!rule.bodyFile && (
        <div className="field">
          <span>Body</span>
          <CodeEditor value={rule.body} onChange={(body) => update({ body })} minLines={10} aria-label="Mock body" />
        </div>
      )}
    </fieldset>
  );
}

const ACTION_LABELS: Record<RewriteAction['type'], string> = {
  headersEdit: 'Edit headers',
  jsonEdit: 'Edit JSON',
  jsonSet: 'Set JSON field',
  jsonDelete: 'Delete JSON field',
  setStatus: 'Set status',
  setHeader: 'Set header',
  removeHeader: 'Remove header',
  replaceText: 'Replace text (regex)',
  setBody: 'Replace body',
  delay: 'Delay',
  fail: 'Fail connection',
};

function blankAction(type: RewriteAction['type']): RewriteAction {
  switch (type) {
    case 'jsonEdit':
    case 'headersEdit':
      return { type, original: {}, edited: {} };
    case 'jsonSet':
      return { type, path: '', value: null };
    case 'jsonDelete':
      return { type, path: '' };
    case 'setStatus':
      return { type, status: 500 };
    case 'setHeader':
      return { type, name: '', value: '' };
    case 'removeHeader':
      return { type, name: '' };
    case 'replaceText':
      return { type, find: '', replace: '' };
    case 'setBody':
      return { type, body: '' };
    case 'delay':
      return { type, ms: 3000 };
    case 'fail':
      return { type, kind: 'reset' };
  }
}

function RewriteFields({ rule, update }: { rule: Extract<Rule, { type: 'rewrite' }>; update: (p: Partial<Rule>) => void }) {
  // Stable keys for action rows, so a row's local text survives edits to other rows.
  const keys = useRef<string[]>(rule.actions.map(() => newId()));
  const setActions = (actions: RewriteAction[]) => update({ actions });
  const setAction = (i: number, a: RewriteAction) => setActions(rule.actions.map((x, j) => (j === i ? a : x)));

  return (
    <fieldset>
      <legend>Rewrite</legend>
      <label className="field inline">
        Apply to{' '}
        <select value={rule.phase} onChange={(e) => update({ phase: e.target.value as Phase })}>
          <option value="request">the request (before the server sees it)</option>
          <option value="response">the response (before the app sees it)</option>
        </select>
      </label>
      {rule.actions.map((a, i) => (
        <div className={`action-row ${a.type === 'jsonEdit' || a.type === 'headersEdit' ? 'wide' : ''}`} key={keys.current[i]}>
          <select
            value={a.type}
            onChange={(e) => {
              keys.current[i] = newId();
              setAction(i, blankAction(e.target.value as RewriteAction['type']));
            }}
          >
            {Object.entries(ACTION_LABELS).map(([k, v]) => (
              <option key={k} value={k} disabled={k === 'setStatus' && rule.phase === 'request'}>
                {v}
              </option>
            ))}
          </select>
          <ActionFields action={a} onChange={(x) => setAction(i, x)} />
          <button
            className="link"
            title="Remove"
            onClick={() => {
              keys.current.splice(i, 1);
              setActions(rule.actions.filter((_, j) => j !== i));
            }}
          >
            ✕
          </button>
        </div>
      ))}
      <button
        onClick={() => {
          keys.current.push(newId());
          const has = (t: RewriteAction['type']) => rule.actions.some((x) => x.type === t);
          setActions([...rule.actions, blankAction(!has('headersEdit') ? 'headersEdit' : !has('jsonEdit') ? 'jsonEdit' : 'setHeader')]);
        }}
      >
        + Action
      </button>
      <p className="muted small">
        In <b>Edit headers</b> and <b>Edit JSON</b>, change things where they are: only what you change, add or delete is applied, and everything else keeps the
        live value. Arrays whose length you change are replaced whole. JSON paths look like <code>data.items[0].name</code>. JSON values are parsed as JSON when they can be (<code>0</code>, <code>null</code>, <code>[]</code>, <code>"text"</code>), otherwise kept as text.
      </p>
    </fieldset>
  );
}

function ActionFields({ action: a, onChange }: { action: RewriteAction; onChange: (a: RewriteAction) => void }) {
  const [valueText, setValueText] = useState(a.type === 'jsonSet' ? (typeof a.value === 'string' ? JSON.stringify(a.value) : JSON.stringify(a.value ?? null)) : '');
  switch (a.type) {
    case 'jsonEdit':
      return <JsonEditFields action={a} onChange={onChange} />;
    case 'headersEdit':
      return <HeadersEditFields action={a} onChange={onChange} />;
    case 'jsonSet':
      return (
        <>
          <input className="mono" placeholder="data.points" value={a.path} onChange={(e) => onChange({ ...a, path: e.target.value })} />
          <input
            className="mono grow"
            placeholder="value (JSON)"
            value={valueText}
            onChange={(e) => {
              setValueText(e.target.value);
              let value: unknown = e.target.value;
              try {
                value = JSON.parse(e.target.value);
              } catch {
                /* plain text */
              }
              onChange({ ...a, value });
            }}
          />
        </>
      );
    case 'jsonDelete':
      return <input className="mono grow" placeholder="data.items[0]" value={a.path} onChange={(e) => onChange({ ...a, path: e.target.value })} />;
    case 'setStatus':
      return <input className="mono short" type="number" value={a.status} onChange={(e) => onChange({ ...a, status: Number(e.target.value) })} />;
    case 'setHeader':
      return (
        <>
          <input className="mono" placeholder="name" value={a.name} onChange={(e) => onChange({ ...a, name: e.target.value })} />
          <input className="mono grow" placeholder="value" value={a.value} onChange={(e) => onChange({ ...a, value: e.target.value })} />
        </>
      );
    case 'removeHeader':
      return <input className="mono grow" placeholder="name" value={a.name} onChange={(e) => onChange({ ...a, name: e.target.value })} />;
    case 'replaceText':
      return (
        <>
          <input className="mono" placeholder="find (regex)" value={a.find} onChange={(e) => onChange({ ...a, find: e.target.value })} />
          <input className="mono grow" placeholder="replace ($1 for groups)" value={a.replace} onChange={(e) => onChange({ ...a, replace: e.target.value })} />
        </>
      );
    case 'setBody':
      return <CodeEditor className="grow" value={a.body} onChange={(body) => onChange({ ...a, body })} minLines={4} aria-label="New body" />;
    case 'delay':
      return (
        <label className="field inline">
          <input className="mono short" type="number" value={a.ms} onChange={(e) => onChange({ ...a, ms: Number(e.target.value) })} /> ms
        </label>
      );
    case 'fail':
      return (
        <select value={a.kind} onChange={(e) => onChange({ ...a, kind: e.target.value as 'reset' | 'close' })}>
          <option value="reset">Reset (connection error)</option>
          <option value="close">Close (empty reply)</option>
        </select>
      );
  }
}

/** The whole body as editable JSON, with the changes listed underneath. */
function JsonEditFields({ action: a, onChange }: { action: Extract<RewriteAction, { type: 'jsonEdit' }>; onChange: (a: RewriteAction) => void }) {
  const [text, setText] = useState(() => JSON.stringify(a.edited, null, 2));
  const [error, setError] = useState<string>();
  const changes = jsonChanges(a.original, a.edited);
  const empty = jsonChanges({}, a.original).length === 0;

  return (
    <div className="json-edit">
      <CodeEditor
        value={text}
        json
        minLines={8}
        placeholder='{ "user": { "firstName": "Test" } }'
        aria-label="Edited JSON"
        onChange={(next) => {
          setText(next);
          try {
            onChange({ ...a, edited: JSON.parse(next || '{}') });
            setError(undefined);
          } catch (err: any) {
            setError(err.message);
          }
        }}
      />
      {error && <p className="banner error small">Not valid JSON yet, so the last valid version is kept: {error}</p>}
      <div className="json-changes">
        {changes.length === 0 ? (
          <span className="muted small">
            {empty ? 'Type the fields to change, e.g. { "user": { "firstName": "Test" } }. They merge into the live body.' : 'No changes yet: edit a value above.'}
          </span>
        ) : (
          <>
            <span className="muted small">
              {changes.length} change{changes.length === 1 ? '' : 's'} applied to the live body:
            </span>
            <ul>
              {changes.map((c) => (
                <li key={c.path} className={`change-${c.kind}`}>
                  <code>{c.path}</code>{' '}
                  {c.kind === 'remove'
                    ? 'removed'
                    : c.kind === 'add'
                      ? <>added: {preview(c.to)}</>
                      : c.kind === 'replace'
                        ? <>list replaced ({(c.from as unknown[]).length} → {(c.to as unknown[]).length} items)</>
                        : <>{preview(c.from)} → {preview(c.to)}</>}
                </li>
              ))}
            </ul>
          </>
        )}
        {changes.length > 0 && (
          <button
            className="link"
            onClick={() => {
              setText(JSON.stringify(a.original, null, 2));
              setError(undefined);
              onChange({ ...a, edited: a.original });
            }}
          >
            Undo all changes
          </button>
        )}
      </div>
    </div>
  );
}

/** Headers as `name: value` lines; lines changed, added or deleted are applied to the live message. */
function HeadersEditFields({ action: a, onChange }: { action: Extract<RewriteAction, { type: 'headersEdit' }>; onChange: (a: RewriteAction) => void }) {
  const [text, setText] = useState(() => headersToText(a.edited));
  const changes = headerChanges(a.original, a.edited);
  const empty = Object.keys(a.original).length === 0;

  return (
    <div className="json-edit">
      <CodeEditor
        className="headers"
        value={text}
        json={false}
        minLines={4}
        placeholder={'authorization: Bearer expired\ncache-control: no-store'}
        aria-label="Edited headers"
        onChange={(next) => {
          setText(next);
          onChange({ ...a, edited: textToHeaders(next) });
        }}
      />
      <div className="json-changes">
        {changes.length === 0 ? (
          <span className="muted small">{empty ? 'Type headers to set, one "name: value" per line.' : 'No header changes yet: edit, add or delete a line above.'}</span>
        ) : (
          <>
            <span className="muted small">
              {changes.length} header change{changes.length === 1 ? '' : 's'}:
            </span>
            <ul>
              {changes.map((c) => (
                <li key={c.name} className={`change-${c.kind}`}>
                  <code>{c.name}</code> {c.kind === 'remove' ? 'removed' : c.kind === 'add' ? <>added: {c.to}</> : <>{c.from} → {c.to}</>}
                </li>
              ))}
            </ul>
            <button
              className="link"
              onClick={() => {
                setText(headersToText(a.original));
                onChange({ ...a, edited: a.original });
              }}
            >
              Undo all changes
            </button>
          </>
        )}
      </div>
    </div>
  );
}

function headerChanges(original: Record<string, unknown>, edited: Record<string, unknown>) {
  const show = (v: unknown) => (Array.isArray(v) ? v.join(', ') : String(v ?? ''));
  const out: { name: string; kind: 'add' | 'remove' | 'set'; from?: string; to?: string }[] = [];
  for (const name of Object.keys(original)) if (!(name in edited)) out.push({ name, kind: 'remove' });
  for (const [name, value] of Object.entries(edited)) {
    if (!(name in original)) out.push({ name, kind: 'add', to: show(value) });
    else if (JSON.stringify(original[name]) !== JSON.stringify(value)) out.push({ name, kind: 'set', from: show(original[name]), to: show(value) });
  }
  return out;
}
