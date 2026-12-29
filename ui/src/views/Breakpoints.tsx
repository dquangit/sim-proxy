import { Activity, useEffect, useRef, useState } from 'react';
import { api, headersToText, prettyJson, textToHeaders } from '../api';
import { CodeEditor } from '../CodeEditor';
import type { Decision, PendingBreakpoint } from '../types';
import { Split } from '../Split';

interface Props {
  pending: PendingBreakpoint[];
  selectedId?: string;
  onSelect: (id: string) => void;
}

export function Breakpoints({ pending, selectedId, onSelect }: Props) {
  const selected = pending.find((p) => p.id === selectedId) ?? pending[0];
  // Editors opened so far stay around while hidden, so selecting another pause doesn't lose their edits.
  const [opened, setOpened] = useState<string[]>([]);
  if (selected && !opened.includes(selected.id)) setOpened([...opened.filter((id) => pending.some((p) => p.id === id)), selected.id]);

  return (
    <Split id="breakpoints" initial={0.3}>
      <section className="pane list-pane">
        <div className="toolbar">
          <span className="grow muted">{pending.length ? `${pending.length} paused` : 'Nothing paused'}</span>
          {pending.length > 1 && <button onClick={() => api('/api/breakpoints/resume-all', { body: {} })}>Resume all</button>}
        </div>
        <ul className="plain-list">
          {pending.map((p) => (
            <li key={p.id} className={p === selected ? 'selected' : ''} onClick={() => onSelect(p.id)}>
              <span className={`phase phase-${p.phase}`}>{p.phase}</span> <b>{p.method}</b> <span className="ellipsis">{p.url}</span>
            </li>
          ))}
        </ul>
        {!pending.length && (
          <div className="empty muted">
            <p>Add a breakpoint rule in the Rules tab, or right-click a request in Traffic and choose "Breakpoint".</p>
            <p>Matching requests or responses wait here until you resume them. Untouched pauses resume on their own after 5 minutes.</p>
          </div>
        )}
      </section>
      <section className="pane detail-pane">
        {pending
          .filter((p) => opened.includes(p.id))
          .map((p) => (
            <Activity key={p.id} mode={p === selected ? 'visible' : 'hidden'}>
              <Editor item={p} />
            </Activity>
          ))}
        {!selected && <div className="empty muted">Nothing paused</div>}
      </section>
    </Split>
  );
}

function Editor({ item }: { item: PendingBreakpoint }) {
  const m = item.message;
  const isBinary = m.body.encoding === 'base64';
  const [method, setMethod] = useState(m.method ?? item.method);
  const [url, setUrl] = useState(m.url ?? item.url);
  const [status, setStatus] = useState(String(m.statusCode ?? 200));
  const [headers, setHeaders] = useState(headersToText(m.headers));
  const [shownBody] = useState(() => (isBinary ? m.body.text : prettyJson(m.body.text)));
  const [body, setBody] = useState(shownBody);
  const [reply, setReply] = useState({ open: false, status: '200', headers: 'content-type: application/json', body: '{}' });
  const [error, setError] = useState<string>();
  const [waited, setWaited] = useState(0);

  useEffect(() => {
    const t = setInterval(() => setWaited(Math.floor((Date.now() - item.createdAt) / 1000)), 1000);
    return () => clearInterval(t);
  }, [item.createdAt]);

  const send = async (decision: Decision) => {
    try {
      await api(`/api/breakpoints/${item.id}`, { body: decision });
    } catch (e: any) {
      setError(e.message);
    }
  };

  // An edit starts the pause's 5 minutes over. While typing, saying so now and then is enough.
  const touched = useRef(0);
  const edit =
    <T,>(set: (value: T) => void) =>
    (value: T) => {
      set(value);
      if (Date.now() - touched.current < 10_000) return;
      touched.current = Date.now();
      api(`/api/breakpoints/${item.id}/touch`, { body: {} }).catch((e) => setError(e.message));
    };

  const edited = () => ({
    ...(item.phase === 'request' ? { method, url } : { statusCode: Number(status) }),
    headers: textToHeaders(headers),
    // Reformatted for reading, so an untouched body isn't sent back: the original goes on as it came.
    ...(body === shownBody ? {} : { body, bodyBase64: isBinary }),
  });

  return (
    <div className="detail editor">
      <h3 className="url">
        Paused {item.phase} · <span className="method">{item.method}</span> {item.url}
      </h3>
      <p className="muted small">
        Waiting {waited}s. The app may time out on its own (often after 60s).
      </p>
      {error && <p className="banner error">{error}</p>}

      {item.phase === 'request' ? (
        <div className="row">
          <select value={method} onChange={(e) => edit(setMethod)(e.target.value)}>
            {['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD', 'OPTIONS'].map((x) => (
              <option key={x}>{x}</option>
            ))}
          </select>
          <input className="grow mono" value={url} onChange={(e) => edit(setUrl)(e.target.value)} />
        </div>
      ) : (
        <label className="field inline">
          Status <input className="mono short" value={status} onChange={(e) => edit(setStatus)(e.target.value)} />
        </label>
      )}

      <div className="field">
        <span>Headers <span className="muted small">(one "name: value" per line)</span></span>
        <CodeEditor className="headers" value={headers} onChange={edit(setHeaders)} json={false} minLines={3} aria-label="Headers" />
      </div>
      <div className="field">
        <span>Body {isBinary && <span className="muted small">(binary, shown as base64)</span>}</span>
        <CodeEditor value={body} onChange={edit(setBody)} json={isBinary ? false : undefined} minLines={8} aria-label="Body" />
      </div>

      <div className="actions">
        <button className="primary" onClick={() => send({ action: 'resume', message: edited() })}>
          {item.phase === 'request' ? 'Send edited request' : 'Return edited response'}
        </button>
        <button onClick={() => send({ action: 'resume' })}>Resume unchanged</button>
        <button className="danger" onClick={() => send({ action: 'abort' })}>
          Abort (close connection)
        </button>
        {item.phase === 'request' && <button onClick={() => edit(setReply)({ ...reply, open: !reply.open })}>Reply without calling the server…</button>}
      </div>

      {reply.open && (
        <fieldset className="reply">
          <legend>Reply to the app</legend>
          <label className="field inline">
            Status <input className="mono short" value={reply.status} onChange={(e) => edit(setReply)({ ...reply, status: e.target.value })} />
          </label>
          <div className="field">
            <span>Headers</span>
            <CodeEditor className="headers" value={reply.headers} onChange={edit((h: string) => setReply((r) => ({ ...r, headers: h })))} json={false} minLines={3} aria-label="Reply headers" />
          </div>
          <div className="field">
            <span>Body</span>
            <CodeEditor value={reply.body} onChange={edit((b: string) => setReply((r) => ({ ...r, body: b })))} minLines={6} aria-label="Reply body" />
          </div>
          <button
            className="primary"
            onClick={() => send({ action: 'reply', message: { statusCode: Number(reply.status), headers: textToHeaders(reply.headers), body: reply.body } })}
          >
            Send reply
          </button>
        </fieldset>
      )}
    </div>
  );
}
