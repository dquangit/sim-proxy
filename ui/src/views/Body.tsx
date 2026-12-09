import { useMemo, useState } from 'react';
import { formatSize, headersToText, prettyJson, useStoredState } from '../api';
import type { BodyView, HeaderMap } from '../types';

/** A header table. `collapsible` puts it under a "Headers (n)" toggle that's remembered across flows. */
export function Headers({ headers, collapsible }: { headers: HeaderMap; collapsible?: boolean }) {
  const [open, setOpen] = useStoredState('sim-proxy.headers-open', true);
  const rows = Object.entries(headers).flatMap(([k, v]) => (v === undefined ? [] : (Array.isArray(v) ? v : [v]).map((x, i) => [k, x, i] as const)));
  const table = !rows.length ? (
    <p className="muted">No headers</p>
  ) : (
    <table className="kv">
      <tbody>
        {rows.map(([k, v, i]) => (
          <tr key={`${k}-${i}`}>
            <th>{k}</th>
            <td>{v}</td>
          </tr>
        ))}
      </tbody>
    </table>
  );
  if (!collapsible) return table;
  return (
    <>
      <h4>
        <button className="link disclosure" aria-expanded={open} onClick={() => setOpen(!open)}>
          {open ? '▾' : '▸'} Headers ({rows.length})
        </button>
      </h4>
      {open && table}
    </>
  );
}

/** Colour JSON tokens. Input is already pretty-printed, so a regex pass is enough. */
function highlightJson(text: string) {
  const parts: React.ReactNode[] = [];
  const re = /("(?:\\.|[^"\\])*")(\s*:)?|\b(true|false|null)\b|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)/g;
  let last = 0;
  let m: RegExpExecArray | null;
  let i = 0;
  while ((m = re.exec(text))) {
    if (m.index > last) parts.push(text.slice(last, m.index));
    if (m[1]) {
      parts.push(
        <span key={i++} className={m[2] ? 'j-key' : 'j-str'}>
          {m[1]}
        </span>,
      );
      if (m[2]) parts.push(m[2]);
    } else if (m[3]) parts.push(<span key={i++} className="j-lit">{m[3]}</span>);
    else parts.push(<span key={i++} className="j-num">{m[4]}</span>);
    last = re.lastIndex;
  }
  parts.push(text.slice(last));
  return parts;
}

export function Body({ body, headers }: { body: BodyView; headers: HeaderMap }) {
  const [raw, setRaw] = useState(false);
  const type = String(headers['content-type'] ?? '');
  const pretty = useMemo(() => (body.encoding === 'utf8' ? prettyJson(body.text) : ''), [body]);
  const isJson = body.encoding === 'utf8' && pretty !== body.text || /json/.test(type);

  if (body.size === 0) return <p className="muted">Empty body</p>;
  if (body.encoding === 'base64') {
    if (type.startsWith('image/')) return <img className="preview" src={`data:${type};base64,${body.text}`} alt="" />;
    return <p className="muted">Binary body, {formatSize(body.size)} ({type || 'unknown type'})</p>;
  }
  const large = body.text.length > 300_000;
  return (
    <div className="body">
      <div className="body-tools">
        <span className="muted">{formatSize(body.size)}</span>
        {isJson && !large && (
          <button className="link" onClick={() => setRaw(!raw)}>
            {raw ? 'Pretty' : 'Raw'}
          </button>
        )}
        <button className="link" onClick={() => navigator.clipboard.writeText(raw ? body.text : pretty)}>
          Copy
        </button>
      </div>
      <pre className="code">{isJson && !raw && !large ? highlightJson(pretty) : raw ? body.text : pretty}</pre>
    </div>
  );
}

export const copyHeaders = (h: HeaderMap) => navigator.clipboard.writeText(headersToText(h));
