import { useState } from 'react';
import { api, formatDuration, textToHeaders } from '../api';
import type { BodyView, ComposeDraft, HeaderMap } from '../types';
import { Body, Headers } from './Body';
import { Split } from '../Split';

interface Result {
  statusCode: number;
  headers: HeaderMap;
  body: BodyView;
  durationMs: number;
}

export function Composer({ draft, onChange }: { draft: ComposeDraft; onChange: (d: ComposeDraft) => void }) {
  const [result, setResult] = useState<Result>();
  const [error, setError] = useState<string>();
  const [sending, setSending] = useState(false);

  const send = async () => {
    setSending(true);
    setError(undefined);
    try {
      setResult(
        await api<Result>('/api/replay', {
          body: { method: draft.method, url: draft.url, headers: textToHeaders(draft.headers), body: draft.body || undefined },
        }),
      );
    } catch (e: any) {
      setResult(undefined);
      setError(e.message);
    } finally {
      setSending(false);
    }
  };

  return (
    <Split id="compose" initial={0.5}>
      <section className="pane list-pane">
        <div className="detail editor">
          <div className="row">
            <select value={draft.method} onChange={(e) => onChange({ ...draft, method: e.target.value })}>
              {['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD', 'OPTIONS'].map((m) => (
                <option key={m}>{m}</option>
              ))}
            </select>
            <input className="grow mono" value={draft.url} onChange={(e) => onChange({ ...draft, url: e.target.value })} onKeyDown={(e) => e.key === 'Enter' && send()} />
            <button className="primary" onClick={send} disabled={sending}>
              {sending ? 'Sending…' : 'Send'}
            </button>
          </div>
          <label className="field">
            Headers <span className="muted small">(one "name: value" per line)</span>
            <textarea className="mono" rows={10} value={draft.headers} onChange={(e) => onChange({ ...draft, headers: e.target.value })} />
          </label>
          <label className="field">
            Body
            <textarea className="mono" rows={14} spellCheck={false} value={draft.body} onChange={(e) => onChange({ ...draft, body: e.target.value })} />
          </label>
          <p className="muted small">The request goes through sim-proxy, so your rules apply. It also shows up in Traffic, tagged "replay".</p>
        </div>
      </section>
      <section className="pane detail-pane">
        {error && <p className="banner error">{error}</p>}
        {result ? (
          <div className="detail">
            <h3>
              {result.statusCode} · {formatDuration(result.durationMs)}
            </h3>
            <Headers headers={result.headers} collapsible />
            <h4>Body</h4>
            <Body body={result.body} headers={result.headers} />
          </div>
        ) : (
          !error && <div className="empty muted">Send a request to see the response. "Edit &amp; send" on a request in Traffic fills this in.</div>
        )}
      </section>
    </Split>
  );
}
