import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type MouseEvent } from 'react';
import { api, formatDuration, formatSize, headersToText, hostAndPath, newId, prettyJson, useStoredState } from '../api';
import { describeTls, toggleHost } from '../hosts';
import type { ComposeDraft, Config, FlowDetail, FlowSummary, Match, MessageView, RewriteAction, Rule } from '../types';
import { Body, Headers } from './Body';
import { Split } from '../Split';
import { useColumnWidths } from '../columns';

interface Props {
  flows: Map<string, FlowSummary>;
  config?: Config;
  savingConfig: boolean;
  onSaveConfig: (config: Config) => void;
  onOpenHosts: () => void;
  onAddRule: (rule: Rule) => void;
  onCompose: (draft: ComposeDraft) => void;
}

const MAX_ROWS = 2000;

/** Default widths in px. Path has none: it takes whatever room the others leave. */
const COLUMNS = { time: 82, method: 64, status: 64, host: 220, duration: 76, size: 76 };
const PATH_MIN = 160;
const isMac = /Mac|iPhone|iPad/.test(navigator.platform);

function statusClass(f: FlowSummary) {
  if (f.state === 'tls-error' || f.state === 'aborted') return 'bad';
  if (f.state === 'paused') return 'paused';
  if (!f.status) return 'muted';
  if (f.status >= 500) return 'bad';
  if (f.status >= 400) return 'warn';
  if (f.status >= 300) return 'muted';
  return 'good';
}

function statusText(f: FlowSummary) {
  if (f.state === 'tls-error') return 'TLS ✕';
  if (f.state === 'aborted') return 'aborted';
  if (f.state === 'paused') return '⏸';
  if (f.state === 'pending') return '…';
  return String(f.status ?? '');
}

export function Traffic({ flows, onAddRule, onCompose, ...hostProps }: Props) {
  const [filter, setFilter] = useState('');
  const [hideTls, setHideTls] = useState(false);
  const [errorsOnly, setErrorsOnly] = useState(false);
  // The selection, and the row a Shift-click extends it from.
  const [selection, setSelection] = useState<ReadonlySet<string>>(new Set());
  const [anchorId, setAnchorId] = useState<string>();
  const [listError, setListError] = useState<string>();
  const listRef = useRef<HTMLDivElement>(null);
  const columns = useColumnWidths('traffic', COLUMNS);

  const rows = useMemo(() => {
    const terms = filter.toLowerCase().split(/\s+/).filter(Boolean);
    const out: FlowSummary[] = [];
    const all = [...flows.values()];
    for (let i = all.length - 1; i >= 0 && out.length < MAX_ROWS; i--) {
      const f = all[i];
      if (hideTls && f.state === 'tls-error') continue;
      if (errorsOnly && !(f.state === 'aborted' || f.state === 'tls-error' || (f.status ?? 0) >= 400)) continue;
      const hay = `${f.method} ${f.url} ${f.status ?? ''} ${f.tags.join(' ')}`.toLowerCase();
      if (terms.some((t) => (t.startsWith('-') ? t.length > 1 && hay.includes(t.slice(1)) : !hay.includes(t)))) continue;
      out.push(f);
    }
    return out;
  }, [flows, filter, hideTls, errorsOnly]);

  // Only rows on screen count: a filter hides rows, and they mustn't be deleted unseen.
  const selectedRows = useMemo(() => rows.filter((f) => selection.has(f.id)), [rows, selection]);
  const selected = selectedRows.length === 1 ? selectedRows[0] : undefined;

  const selectOnly = (id?: string) => {
    setSelection(new Set(id ? [id] : []));
    setAnchorId(id);
  };

  const onRowClick = (e: MouseEvent, id: string) => {
    listRef.current?.focus();
    const toggle = isMac ? e.metaKey : e.ctrlKey;
    const anchor = anchorId ? rows.findIndex((f) => f.id === anchorId) : -1;
    if (e.shiftKey && anchor >= 0) {
      const here = rows.findIndex((f) => f.id === id);
      const range = rows.slice(Math.min(anchor, here), Math.max(anchor, here) + 1).map((f) => f.id);
      setSelection(new Set(toggle ? [...selection, ...range] : range));
      return;
    }
    if (toggle) {
      const next = new Set(selection);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      setSelection(next);
      setAnchorId(id);
      return;
    }
    selectOnly(id);
  };

  const deleteSelected = async () => {
    if (selectedRows.length === 0) return;
    // Afterwards, select the row that takes the place of the first one deleted, like Mail does.
    const first = rows.findIndex((f) => selection.has(f.id));
    const next = rows.slice(first).find((f) => !selection.has(f.id)) ?? rows.slice(0, first).reverse().find((f) => !selection.has(f.id));
    try {
      await api('/api/flows/delete', { body: { ids: selectedRows.map((f) => f.id) } });
      setListError(undefined);
      selectOnly(next?.id);
    } catch (e: any) {
      setListError(`Could not delete: ${e.message}`);
    }
  };

  const onListKey = (e: KeyboardEvent) => {
    const command = isMac ? e.metaKey : e.ctrlKey;
    if (command && e.key.toLowerCase() === 'a') {
      e.preventDefault();
      setSelection(new Set(rows.map((f) => f.id)));
      setAnchorId(rows[0]?.id);
    } else if ((e.key === 'Backspace' || e.key === 'Delete') && !e.altKey) {
      e.preventDefault();
      void deleteSelected();
    } else if (e.key === 'Escape') {
      selectOnly(undefined);
    }
  };

  return (
    // List above, detail below. Its own id: the old side-by-side split saved a width share, not a height.
    <Split id="traffic-stacked" initial={0.45} direction="column">
      <section className="pane list-pane">
        <div className="toolbar">
          <input
            className="grow"
            placeholder="Filter: words in URL, status, tags; -word excludes"
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
          />
          <label>
            <input type="checkbox" checked={errorsOnly} onChange={(e) => setErrorsOnly(e.target.checked)} /> Errors
          </label>
          <label>
            <input type="checkbox" checked={hideTls} onChange={(e) => setHideTls(e.target.checked)} /> Hide TLS failures
          </label>
          {hostProps.config && (
            <label
              className={hostProps.config.noCache ? 'no-cache-on' : ''}
              title="Strip caching headers both ways, so the app always downloads a fresh, full response (no 304 Not Modified)"
            >
              <input
                type="checkbox"
                checked={hostProps.config.noCache}
                disabled={hostProps.savingConfig}
                onChange={(e) => hostProps.onSaveConfig({ ...hostProps.config!, noCache: e.target.checked })}
              />{' '}
              Disable cache
            </label>
          )}
          {hostProps.config && (
            <button className="tls-chip" title={`${describeTls(hostProps.config.tls)}. Click to change.`} onClick={hostProps.onOpenHosts}>
              {describeTls(hostProps.config.tls)}
            </button>
          )}
          <a className="button" href="/api/export.har">
            Export HAR
          </a>
          <button onClick={() => api('/api/flows', { method: 'DELETE' }).then(() => selectOnly(undefined))}>Clear</button>
        </div>
        {listError && (
          <div className="banner error" onClick={() => setListError(undefined)}>
            {listError}
          </div>
        )}
        <div className="table-wrap" ref={listRef} tabIndex={0} onKeyDown={onListKey}>
          <table
            className="flows"
            style={{ minWidth: (Object.keys(COLUMNS) as (keyof typeof COLUMNS)[]).reduce((sum, k) => sum + columns.width(k), PATH_MIN) }}
          >
            <colgroup>
              <col style={{ width: columns.width('time') }} />
              <col style={{ width: columns.width('method') }} />
              <col style={{ width: columns.width('status') }} />
              <col style={{ width: columns.width('host') }} />
              <col />
              <col style={{ width: columns.width('duration') }} />
              <col style={{ width: columns.width('size') }} />
            </colgroup>
            <thead>
              <tr>
                <th>
                  Time<span {...columns.handle('time', 'right')} />
                </th>
                <th>
                  Method<span {...columns.handle('method', 'right')} />
                </th>
                <th>
                  Status<span {...columns.handle('status', 'right')} />
                </th>
                <th>
                  Host<span {...columns.handle('host', 'right')} />
                </th>
                <th>Path</th>
                <th className="c-num">
                  <span {...columns.handle('duration', 'left')} />
                  Duration
                </th>
                <th className="c-num">
                  <span {...columns.handle('size', 'left')} />
                  Size
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((f) => (
                <tr
                  key={f.id}
                  className={selection.has(f.id) ? 'selected' : ''}
                  // Shift-click selects a range; without this it also selects the text in between.
                  onMouseDown={(e) => e.shiftKey && e.preventDefault()}
                  onClick={(e) => onRowClick(e, f.id)}
                >
                  <td className="ellipsis muted">{new Date(f.startedAt).toLocaleTimeString()}</td>
                  <td className="ellipsis c-method">{f.method}</td>
                  <td className={`ellipsis c-status ${statusClass(f)}`}>{statusText(f)}</td>
                  <td className="ellipsis" title={f.host}>
                    {f.host}
                  </td>
                  <td className="ellipsis" title={f.path}>
                    {f.path}
                    {f.tags.map((t) => (
                      <span key={t} className={`tag tag-${t.split(':')[0].replace(/\s.*/, '')}`}>
                        {t}
                      </span>
                    ))}
                  </td>
                  <td className="ellipsis c-num muted">{formatDuration(f.durationMs)}</td>
                  <td className="ellipsis c-num muted">{formatSize(f.size)}</td>
                </tr>
              ))}
            </tbody>
          </table>
          {rows.length === 0 && (
            <div className="empty">
              {flows.size === 0 ? (
                <>
                  <p>No traffic yet.</p>
                  <p className="muted">Open the Setup tab to point a simulator or emulator at sim-proxy.</p>
                </>
              ) : (
                <p className="muted">Nothing matches the filter.</p>
              )}
            </div>
          )}
        </div>
      </section>
      <section className="pane detail-pane">
        {selected ? (
          <FlowDetailView summary={selected} onAddRule={onAddRule} onCompose={onCompose} {...hostProps} />
        ) : selectedRows.length > 1 ? (
          <div className="empty">
            <p>{selectedRows.length} requests selected</p>
            <p>
              <button className="danger" onClick={() => void deleteSelected()}>
                Delete {selectedRows.length} requests
              </button>
            </p>
            <p className="muted small">{isMac ? '⌘A selects all, ⌫ deletes, Esc deselects' : 'Ctrl+A selects all, Delete deletes, Esc deselects'}</p>
          </div>
        ) : (
          <div className="empty muted">
            <p>Select a request</p>
            <p className="small">{isMac ? '⌘-click or Shift-click to select several' : 'Ctrl-click or Shift-click to select several'}</p>
          </div>
        )}
      </section>
    </Split>
  );
}

function matchFor(f: FlowSummary): Match {
  const { host, path, query } = hostAndPath(f.url);
  return query ? { method: f.method, host, path, query } : { method: f.method, host, path };
}

function hostnameOf(url: string): string {
  try {
    return new URL(url).hostname.replace(/^\[|\]$/g, '');
  } catch {
    return url; // TLS failures carry a bare host
  }
}

/** One button that flips whether this flow's host is intercepted. */
function HostToggle({ url, config, savingConfig, onSaveConfig }: Pick<Props, 'config' | 'savingConfig' | 'onSaveConfig'> & { url: string }) {
  if (!config) return null;
  const host = hostnameOf(url);
  const action = toggleHost(config, host);
  return (
    <button disabled={savingConfig} title={action.title} onClick={() => onSaveConfig(action.next)}>
      {action.label.startsWith('Remove') ? action.label : `${action.label} ${host}`}
    </button>
  );
}

function FlowDetailView({ summary, onAddRule, onCompose, ...hostProps }: { summary: FlowSummary } & Omit<Props, 'flows'>) {
  const [detail, setDetail] = useState<FlowDetail>();
  const [error, setError] = useState<string>();
  const [side, setSide] = useState<Side>('response');
  const [layout, setLayout] = useStoredState<Layout>('sim-proxy.detail-layout', 'tabs');
  const [original, setOriginal] = useState<Record<Side, boolean>>({ request: false, response: false });
  const [replayNote, setReplayNote] = useState<string>();

  // Refetch when the flow progresses (paused → done, response arrives, tags change).
  const version = `${summary.id}|${summary.state}|${summary.status}|${summary.tags.length}`;
  useEffect(() => {
    api<FlowDetail>(`/api/flows/${summary.id}`)
      .then((d) => {
        setDetail(d);
        setError(undefined);
      })
      .catch((e) => setError(e.message));
  }, [version]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    setOriginal({ request: false, response: false });
    setReplayNote(undefined);
  }, [summary.id]);

  if (error) return <div className="empty muted">{error}</div>;
  if (!detail || detail.id !== summary.id) return <div className="empty muted">Loading…</div>;

  if (detail.state === 'tls-error') {
    return (
      <div className="detail">
        <h3 className="url">TLS handshake with {detail.url}</h3>
        <p className="banner error">{detail.error}</p>
        <p className="muted">
          If this host should be inspected, install the CA (Setup tab). If the app or the system pins this host's certificate, stop intercepting it,
          so its traffic goes straight through untouched.
        </p>
        <div className="actions">
          <HostToggle url={detail.url} {...hostProps} />
        </div>
      </div>
    );
  }

  const requestForReuse = detail.requestSent ?? detail.request;

  const toDraft = (): ComposeDraft => ({
    method: detail.method,
    url: detail.url,
    headers: headersToText(requestForReuse?.headers ?? {}),
    body: requestForReuse?.body.encoding === 'utf8' ? prettyJson(requestForReuse.body.text) : '',
  });

  const replayNow = async () => {
    setReplayNote('Sending…');
    try {
      const d = toDraft();
      const r = await api('/api/replay', {
        body: { method: d.method, url: d.url, headers: requestForReuse?.headers ?? {}, body: requestForReuse?.body.encoding === 'utf8' ? requestForReuse.body.text : undefined },
      });
      setReplayNote(`Replayed: ${r.statusCode} in ${formatDuration(r.durationMs)}. It's at the top of the list, tagged "replay".`);
    } catch (e: any) {
      setReplayNote(`Replay failed: ${e.message}`);
    }
  };

  const base = { id: newId(), enabled: true, match: matchFor(detail) };
  const { path } = hostAndPath(detail.url);
  const mockFromResponse = (): Rule => ({
    ...base,
    name: `Mock ${detail.method} ${path}`,
    type: 'mock',
    status: detail.response?.statusCode ?? 200,
    headers: detail.response?.headers['content-type'] ? { 'content-type': String(detail.response.headers['content-type']) } : {},
    body: detail.response?.body.encoding === 'utf8' ? prettyJson(detail.response.body.text) : '',
  });

  // Start from what was captured, so the user edits the real headers and JSON rather than typing paths.
  const rewriteFrom = (phase: Side): Rule => {
    const message = phase === 'request' ? detail.request : detail.response;
    const headers = message?.headers ?? {};
    const actions: RewriteAction[] = [{ type: 'headersEdit', original: headers, edited: structuredClone(headers) }];
    try {
      if (message?.body.encoding === 'utf8' && message.body.text.trim()) {
        const json = JSON.parse(message.body.text);
        actions.push({ type: 'jsonEdit', original: json, edited: structuredClone(json) });
      }
    } catch {
      /* not JSON: headers only */
    }
    return { ...base, name: `Rewrite ${phase} ${path}`, type: 'rewrite', phase, actions };
  };

  return (
    <div className={`detail ${layout === 'tabs' ? '' : 'fill'}`}>
      <h3 className="url">
        <span className="method">{detail.method}</span> {detail.url}
      </h3>
      <div className="meta">
        {detail.status !== undefined && <span>Status {detail.status}</span>}
        {detail.durationMs !== undefined && <span>{formatDuration(detail.durationMs)}</span>}
        {detail.httpVersion && <span>HTTP/{detail.httpVersion}</span>}
        {detail.clientIp && <span>from {detail.clientIp}</span>}
        {detail.tags.map((t) => (
          <span key={t} className={`tag tag-${t.split(':')[0].replace(/\s.*/, '')}`}>
            {t}
          </span>
        ))}
      </div>
      {detail.error && <p className="banner error">{detail.error}</p>}
      <div className="actions">
        <button onClick={replayNow}>Replay</button>
        <button onClick={() => onCompose(toDraft())}>Edit &amp; send</button>
        <button onClick={() => onAddRule(mockFromResponse())} disabled={!detail.response}>
          Mock this response
        </button>
        <button onClick={() => onAddRule(rewriteFrom('request'))}>Rewrite request…</button>
        <button onClick={() => onAddRule(rewriteFrom('response'))} disabled={!detail.response}>
          Rewrite response…
        </button>
        <button onClick={() => onAddRule({ ...base, name: `Pause ${path}`, type: 'breakpoint', phases: ['response'] })}>Breakpoint</button>
        <HostToggle url={detail.url} {...hostProps} />
      </div>
      {replayNote && <p className="muted small">{replayNote}</p>}

      <div className="subtabs">
        {layout === 'tabs' ? (
          (['request', 'response'] as const).map((k) => (
            <button key={k} className={side === k ? 'active' : ''} onClick={() => setSide(k)}>
              {sideTitle(detail, k)}
            </button>
          ))
        ) : (
          <span className="muted small">Drag the divider to resize</span>
        )}
        {layout === 'tabs' && <OriginalToggle detail={detail} side={side} original={original} onChange={setOriginal} />}
        <span className="layout-switch" role="group" aria-label="Request and response layout">
          {LAYOUTS.map(([id, icon, label]) => (
            <button key={id} className={layout === id ? 'active' : ''} title={label} aria-label={label} onClick={() => setLayout(id)}>
              {icon}
            </button>
          ))}
        </span>
      </div>
      {layout === 'tabs' ? (
        <MessagePanel detail={detail} side={side} original={original[side]} />
      ) : (
        <Split key={layout} id={`detail-${layout}`} initial={0.5} direction={layout} className="messages">
          {(['request', 'response'] as const).map((k) => (
            <section key={k} className="message-pane">
              <div className="message-title">
                <b>{sideTitle(detail, k)}</b>
                <OriginalToggle detail={detail} side={k} original={original} onChange={setOriginal} />
              </div>
              <MessagePanel detail={detail} side={k} original={original[k]} />
            </section>
          ))}
        </Split>
      )}
    </div>
  );
}

type Side = 'request' | 'response';
type Layout = 'tabs' | 'row' | 'column';
const LAYOUTS: [Layout, string, string][] = [
  ['tabs', 'Tabs', 'One at a time, in tabs'],
  ['row', 'Side by side', 'Request and response side by side'],
  ['column', 'Stacked', 'Request above response'],
];

const edited = (detail: FlowDetail, side: Side) => (side === 'request' ? !!detail.requestSent : !!detail.responseOriginal);
const sideTitle = (detail: FlowDetail, side: Side) => `${side === 'request' ? 'Request' : 'Response'}${edited(detail, side) ? ' (edited)' : ''}`;

/** "Show as the app/server sent it", for a side a rule or breakpoint changed. */
function OriginalToggle({
  detail,
  side,
  original,
  onChange,
}: {
  detail: FlowDetail;
  side: Side;
  original: Record<Side, boolean>;
  onChange: (o: Record<Side, boolean>) => void;
}) {
  if (!edited(detail, side)) return null;
  return (
    <label className="right small">
      <input type="checkbox" checked={original[side]} onChange={(e) => onChange({ ...original, [side]: e.target.checked })} />{' '}
      {side === 'request' ? 'Show as the app sent it' : 'Show as the server sent it'}
    </label>
  );
}

/** Headers and body of one side of a flow. */
function MessagePanel({ detail, side, original }: { detail: FlowDetail; side: Side; original: boolean }) {
  if (side === 'request') {
    const req: MessageView | undefined = original ? detail.request : detail.requestSent ?? detail.request;
    if (!req) return <p className="muted">No request recorded.</p>;
    return (
      <>
        <Headers headers={req.headers} collapsible />
        <h4>Body</h4>
        <Body body={req.body} headers={req.headers} />
      </>
    );
  }
  const res = original ? detail.responseOriginal : detail.response;
  if (!res) return <p className="muted">{detail.state === 'paused' ? 'Paused at a breakpoint: see the Breakpoints tab.' : 'No response yet.'}</p>;
  return (
    <>
      <h4>
        Status {res.statusCode} {res.statusMessage}
      </h4>
      <Headers headers={res.headers} collapsible />
      <h4>Body</h4>
      <Body body={res.body} headers={res.headers} />
    </>
  );
}
