import { useMemo, useState } from 'react';
import { api } from '../api';
import { copyText, useContextMenu, type MenuItem } from '../ContextMenu';
import { activeList, addPattern, coveringPattern, isIntercepted, parentWildcard, removePattern, toggleHost } from '../hosts';
import type { AppInfo, Config, HostInfo } from '../types';
import { AppsSection } from './AppsSection';

interface Props {
  config?: Config;
  hosts: Map<string, HostInfo>;
  apps: Map<string, AppInfo>;
  saving: boolean;
  onSave: (config: Config) => void;
}

/** Sort key that groups hosts by domain: `api.example.test` → `test.example.api`. */
const domainKey = (host: string) => host.split('.').reverse().join('.');

function ago(t: number) {
  const s = Math.round((Date.now() - t) / 1000);
  if (s < 60) return `${s}s ago`;
  if (s < 3600) return `${Math.round(s / 60)}m ago`;
  return new Date(t).toLocaleTimeString();
}

export function Hosts({ config, hosts, apps, saving, onSave }: Props) {
  const [draft, setDraft] = useState('');
  const menu = useContextMenu();
  const [filter, setFilter] = useState('');
  const [show, setShow] = useState<'all' | 'intercepted' | 'tunnelled'>('all');

  const rows = useMemo(() => {
    if (!config) return [];
    const terms = filter.toLowerCase().split(/\s+/).filter(Boolean);
    return [...hosts.values()]
      .filter((h) => terms.every((t) => h.host.includes(t)))
      .filter((h) => show === 'all' || (show === 'intercepted') === isIntercepted(config.tls, h.host))
      .sort((a, b) => domainKey(a.host).localeCompare(domainKey(b.host)));
  }, [hosts, config, filter, show]);

  if (!config) return <div className="empty muted">Loading…</div>;
  const tls = config.tls;
  const list = activeList(tls);
  const only = tls.mode === 'only';

  const add = () => {
    if (!draft.trim()) return;
    onSave(addPattern(config, draft));
    setDraft('');
  };

  const hostMenu = (host: string): MenuItem[] => {
    const on = isIntercepted(tls, host);
    const action = toggleHost(config, host);
    const parent = parentWildcard(host);
    const via = coveringPattern(list, host);
    return [
      { label: action.label.startsWith('Remove') ? action.label : `${action.label} ${host}`, title: action.title, disabled: saving, onClick: () => onSave(action.next) },
      parent && !list.includes(parent) && !via
        ? { label: `${on ? 'Stop intercepting' : 'Intercept'} ${parent}`, disabled: saving, onClick: () => onSave(addPattern(config, parent)) }
        : 'separator',
      'separator',
      { label: 'Copy host', onClick: () => void copyText(host) },
    ];
  };

  return (
    <div className="hosts">
      <AppsSection config={config} apps={apps} saving={saving} onSave={onSave} ago={ago} />
      <section className="card">
        <h3>Which hosts to intercept</h3>
        <div className="segmented">
          <button className={!only ? 'active' : ''} disabled={saving} onClick={() => onSave({ ...config, tls: { ...tls, mode: 'all' } })}>
            Every host except…
          </button>
          <button className={only ? 'active' : ''} disabled={saving} onClick={() => onSave({ ...config, tls: { ...tls, mode: 'only' } })}>
            Only these hosts
          </button>
        </div>
        <p className="muted small">
          {only
            ? 'Only the hosts below are decrypted, recorded and changed by rules. Everything else goes straight through and stays out of the Traffic list.'
            : 'Every host is decrypted and recorded, except the hosts below, which go straight through. Use this for hosts that pin their certificates.'}{' '}
          <code>*</code> matches any characters, so <code>*.example.com</code> covers <code>api.example.com</code> but not <code>example.com</code>.
        </p>

        <div className="chips">
          {list.map((p) => (
            <span key={p} className={`chip ${only ? 'chip-on' : ''}`}>
              {p}
              <button className="link" title={`Remove ${p}`} disabled={saving} onClick={() => onSave(removePattern(config, p))}>
                ×
              </button>
            </span>
          ))}
          {list.length === 0 && <span className="muted">{only ? 'No hosts yet.' : 'No exceptions.'}</span>}
        </div>
        <form
          className="add-host"
          onSubmit={(e) => {
            e.preventDefault();
            add();
          }}
        >
          <input className="mono grow" placeholder={only ? '*.your-backend.com' : 'pinned.example.com'} value={draft} onChange={(e) => setDraft(e.target.value)} />
          <button type="submit" className="primary" disabled={saving || !draft.trim()}>
            {only ? 'Intercept' : 'Pass through'}
          </button>
        </form>
        {only && list.length === 0 && <p className="banner error">Nothing is intercepted: every host goes straight through. Add a host above or pick one below.</p>}
        <p className="muted small">
          {saving ? 'Applying…' : 'Changes apply to new connections at once. An app may keep an open connection until it reconnects.'}
          {!only && tls.interceptOnly.length > 0 && ` Your "only these hosts" list (${tls.interceptOnly.length}) is kept for when you switch back.`}
          {only && tls.passthrough.length > 0 && ` Your exception list (${tls.passthrough.length}) is kept for when you switch back.`}
        </p>
      </section>

      <section className="card host-table-card">
        <div className="host-toolbar">
          <h3>Hosts seen ({hosts.size})</h3>
          <input className="grow" placeholder="Filter hosts" value={filter} onChange={(e) => setFilter(e.target.value)} />
          <select value={show} onChange={(e) => setShow(e.target.value as typeof show)}>
            <option value="all">All</option>
            <option value="intercepted">Intercepted</option>
            <option value="tunnelled">Not intercepted</option>
          </select>
          <button onClick={() => api('/api/hosts', { method: 'DELETE' })}>Clear</button>
        </div>
        {rows.length === 0 ? (
          <p className="muted empty">
            {hosts.size === 0 ? 'No hosts yet. Every host the device contacts shows up here, intercepted or not.' : 'Nothing matches the filter.'}
          </p>
        ) : (
          <table className="flows host-table">
            <thead>
              <tr>
                <th>Host</th>
                <th className="c-host-state">Now</th>
                <th className="c-num" title="Requests decrypted and recorded">
                  Requests
                </th>
                <th className="c-num" title="Connections passed straight through">
                  Tunnels
                </th>
                <th className="c-num" title="TLS handshakes the client rejected">
                  TLS ✕
                </th>
                <th className="c-num">Last seen</th>
                <th className="c-host-actions" />
              </tr>
            </thead>
            <tbody>
              {rows.map((h) => {
                const on = isIntercepted(tls, h.host);
                const via = coveringPattern(list, h.host);
                const action = toggleHost(config, h.host);
                const parent = parentWildcard(h.host);
                // Offer the domain-wide wildcard only when adding it would flip this host.
                const offerParent = parent && !list.includes(parent) && !via;
                return (
                  <tr key={h.host} onContextMenu={(e) => menu.open(e, hostMenu(h.host))}>
                    <td className="ellipsis mono" title={h.host}>
                      {h.host}
                    </td>
                    <td className="c-host-state">
                      <span className={`tag ${on ? 'tag-ok' : ''}`}>{on ? 'intercepted' : 'not intercepted'}</span>
                      {via && via !== h.host && <span className="muted small"> via {via}</span>}
                    </td>
                    <td className="c-num">{h.intercepted || ''}</td>
                    <td className="c-num muted">{h.tunnelled || ''}</td>
                    <td className="c-num bad" title={h.tlsErrors ? 'Install the CA on the device, or stop intercepting this host if it pins its certificate' : ''}>
                      {h.tlsErrors || ''}
                    </td>
                    <td className="c-num muted">{ago(h.lastSeen)}</td>
                    <td className="c-host-actions">
                      <button className={on ? '' : 'primary'} disabled={saving} title={action.title} onClick={() => onSave(action.next)}>
                        {action.label}
                      </button>
                      {offerParent && (
                        <button disabled={saving} title={`${on ? 'Stop intercepting' : 'Intercept'} every host under ${parent.slice(2)}`} onClick={() => onSave(addPattern(config, parent))}>
                          {on ? 'Stop' : 'Intercept'} {parent}
                        </button>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </section>
      {menu.element}
    </div>
  );
}
