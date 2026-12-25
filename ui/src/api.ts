import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { AppInfo, Config, FlowSummary, HeaderMap, HostInfo, PendingBreakpoint, Rule } from './types';

export async function api<T = any>(path: string, init?: { method?: string; body?: unknown }): Promise<T> {
  const res = await fetch(path, {
    method: init?.method ?? (init?.body === undefined ? 'GET' : 'POST'),
    headers: init?.body === undefined ? undefined : { 'content-type': 'application/json' },
    body: init?.body === undefined ? undefined : JSON.stringify(init.body),
  });
  const data = res.headers.get('content-type')?.includes('json') ? await res.json() : await res.text();
  if (!res.ok) throw new Error((data as any)?.error ?? `${res.status} ${res.statusText}`);
  return data as T;
}

export interface LiveState {
  connected: boolean;
  flows: Map<string, FlowSummary>;
  rules: Rule[];
  breakpoints: PendingBreakpoint[];
  hosts: Map<string, HostInfo>;
  /** Every app seen, by key. */
  apps: Map<string, AppInfo>;
  /** Undefined until the server says hello. */
  config?: Config;
}

/** Live flows, rules, paused breakpoints, seen hosts and apps, and config over the server's WebSocket, reconnecting on drop. */
export function useLive(): LiveState {
  const [state, setState] = useState<LiveState>({ connected: false, flows: new Map(), rules: [], breakpoints: [], hosts: new Map(), apps: new Map() });
  const pendingFlows = useRef(new Map<string, FlowSummary>());

  useEffect(() => {
    let ws: WebSocket | undefined;
    let closed = false;
    let retry: number | undefined;
    // Batch flow updates per animation frame: busy apps send hundreds per second.
    let frame: number | undefined;
    const flush = () => {
      frame = undefined;
      const batch = pendingFlows.current;
      pendingFlows.current = new Map();
      setState((s) => {
        const flows = new Map(s.flows);
        for (const [id, f] of batch) flows.set(id, f);
        return { ...s, flows };
      });
    };

    const connect = () => {
      ws = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/ws`);
      ws.onmessage = (e) => {
        const { type, data } = JSON.parse(e.data);
        switch (type) {
          case 'hello':
            pendingFlows.current = new Map();
            setState({
              connected: true,
              flows: new Map((data.flows as FlowSummary[]).map((f) => [f.id, f])),
              rules: data.rules,
              breakpoints: data.breakpoints,
              hosts: new Map((data.hosts as HostInfo[]).map((h) => [h.host, h])),
              apps: new Map(((data.apps ?? []) as AppInfo[]).map((a) => [a.key, a])),
              config: data.config,
            });
            break;
          case 'flow':
            pendingFlows.current.set(data.id, data);
            frame ??= requestAnimationFrame(flush);
            break;
          case 'flows-removed':
            for (const id of data.ids as string[]) pendingFlows.current.delete(id);
            setState((s) => {
              const flows = new Map(s.flows);
              for (const id of data.ids as string[]) flows.delete(id);
              return { ...s, flows };
            });
            break;
          case 'flows-cleared':
            pendingFlows.current = new Map();
            setState((s) => ({ ...s, flows: new Map() }));
            break;
          case 'hosts':
            setState((s) => {
              const hosts = new Map(s.hosts);
              for (const h of data as HostInfo[]) hosts.set(h.host, h);
              return { ...s, hosts };
            });
            break;
          case 'hosts-cleared':
            setState((s) => ({ ...s, hosts: new Map() }));
            break;
          case 'apps':
            setState((s) => {
              const apps = new Map(s.apps);
              for (const a of data as AppInfo[]) apps.set(a.key, a);
              return { ...s, apps };
            });
            break;
          case 'apps-cleared':
            setState((s) => ({ ...s, apps: new Map() }));
            break;
          case 'config':
            setState((s) => ({ ...s, config: data }));
            break;
          case 'rules':
            setState((s) => ({ ...s, rules: data }));
            break;
          case 'breakpoint-added':
            // One paused while `hello` was being made is in both.
            setState((s) => (s.breakpoints.some((b) => b.id === data.id) ? s : { ...s, breakpoints: [...s.breakpoints, data] }));
            break;
          case 'breakpoint-removed':
            setState((s) => ({ ...s, breakpoints: s.breakpoints.filter((b) => b.id !== data.id) }));
            break;
        }
      };
      ws.onclose = () => {
        setState((s) => ({ ...s, connected: false }));
        if (!closed) retry = window.setTimeout(connect, 1000);
      };
    };
    connect();
    return () => {
      closed = true;
      clearTimeout(retry);
      if (frame) cancelAnimationFrame(frame);
      ws?.close();
    };
  }, []);

  return state;
}

// ---------- small helpers shared by the views ----------

/** useState that's kept in localStorage under `key`, so a view choice survives reloads. */
export function useStoredState<T>(key: string, initial: T): [T, (v: T) => void] {
  const read = (): T => {
    try {
      const saved = localStorage.getItem(key);
      return saved === null ? initial : (JSON.parse(saved) as T);
    } catch {
      return initial;
    }
  };
  const [value, setValue] = useState<T>(read);
  // Runs again when a hidden tab is shown: another tab may have changed the choice meanwhile.
  useLayoutEffect(() => setValue(read()), [key]); // eslint-disable-line react-hooks/exhaustive-deps
  const set = (v: T) => {
    setValue(v);
    localStorage.setItem(key, JSON.stringify(v));
  };
  return [value, set];
}

export const newId = () => Math.random().toString(36).slice(2, 10);

export function headersToText(h: HeaderMap): string {
  return Object.entries(h)
    .flatMap(([k, v]) => (v === undefined ? [] : (Array.isArray(v) ? v : [v]).map((x) => `${k}: ${x}`)))
    .join('\n');
}

export function textToHeaders(text: string): Record<string, string | string[]> {
  const out: Record<string, string | string[]> = {};
  for (const line of text.split('\n')) {
    const i = line.indexOf(':', line.startsWith(':') ? 1 : 0);
    if (i <= 0) continue;
    const k = line.slice(0, i).trim().toLowerCase();
    const v = line.slice(i + 1).trim();
    if (!k) continue;
    const prev = out[k];
    out[k] = prev === undefined ? v : Array.isArray(prev) ? [...prev, v] : [prev, v];
  }
  return out;
}

/**
 * Pretty-print JSON text; anything else comes back unchanged. Laid out like `JSON.stringify(…, null, 2)`,
 * but numbers are copied as written: parsing them would round long ids and turn 1.0 into 1.
 */
export function prettyJson(text: string): string {
  try {
    JSON.parse(text);
  } catch {
    return text;
  }
  // The text is valid JSON from here on, so each character says what comes next.
  const isSpace = (c: string) => c === ' ' || c === '\n' || c === '\r' || c === '\t';
  let out = '';
  let depth = 0;
  const newLine = () => `\n${'  '.repeat(depth)}`;
  for (let i = 0; i < text.length; ) {
    const c = text[i];
    if (c === '"') {
      const start = i++;
      while (text[i] !== '"') i += text[i] === '\\' ? 2 : 1;
      const string = text.slice(start, ++i);
      out += string.includes('\\') ? JSON.stringify(JSON.parse(string)) : string;
      continue;
    }
    i++;
    if (isSpace(c)) continue;
    if (c === '{' || c === '[') {
      while (isSpace(text[i])) i++;
      if (text[i] === '}' || text[i] === ']') {
        out += c + text[i++];
      } else {
        depth++;
        out += c + newLine();
      }
    } else if (c === '}' || c === ']') {
      depth--;
      out += newLine() + c;
    } else if (c === ',') {
      out += c + newLine();
    } else if (c === ':') {
      out += ': ';
    } else {
      out += c;
    }
  }
  return out;
}

export function formatSize(n?: number): string {
  if (n === undefined) return '';
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

export function formatDuration(ms?: number): string {
  if (ms === undefined) return '';
  return ms < 1000 ? `${ms} ms` : `${(ms / 1000).toFixed(2)} s`;
}

export function hostAndPath(url: string): { host: string; path: string; query: string } {
  try {
    const u = new URL(url);
    return { host: u.host, path: u.pathname, query: u.search.replace(/^\?/, '') };
  } catch {
    return { host: url, path: '', query: '' };
  }
}
