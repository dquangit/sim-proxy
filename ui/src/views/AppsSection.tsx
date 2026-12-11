import { useMemo, useState } from 'react';
import { api } from '../api';
import { activeAppList, addApp, appPlace, coveringApp, isAppIntercepted, removeApp, toggleApp } from '../apps';
import { copyText, useContextMenu, type MenuItem } from '../ContextMenu';
import type { AppInfo, Config } from '../types';

interface Props {
  config: Config;
  apps: Map<string, AppInfo>;
  saving: boolean;
  onSave: (config: Config) => void;
  ago: (t: number) => string;
}

const KIND_ORDER = { simulator: 0, android: 1, device: 2, mac: 3, unknown: 4 } as const;

/** Which apps sim-proxy decrypts, and every app seen so far. */
export function AppsSection({ config, apps, saving, onSave, ago }: Props) {
  const [draft, setDraft] = useState('');
  const menu = useContextMenu();
  const settings = config.apps;
  const only = settings.mode === 'only';
  const list = activeAppList(settings);

  const rows = useMemo(
    () => [...apps.values()].sort((a, b) => KIND_ORDER[a.kind] - KIND_ORDER[b.kind] || a.name.localeCompare(b.name, undefined, { sensitivity: 'base' })),
    [apps],
  );

  const add = (key: string) => {
    if (!key.trim()) return;
    onSave(addApp(config, key));
    setDraft('');
  };
  const shortcut = only
    ? { key: 'simulator:*', label: 'Intercept all simulator apps', title: 'Decrypt every app running in an iOS simulator' }
    : { key: 'mac:*', label: 'Pass all Mac apps through', title: "Leave Mac apps such as browsers alone; the simulator, Android and phones are still intercepted" };

  const rowMenu = (a: AppInfo): MenuItem[] => {
    const action = toggleApp(config, a.key, a.name);
    const onlyThese = (keys: string[]) => ({ ...config, apps: { ...settings, mode: 'only' as const, only: keys } });
    const isOnly = (key: string) => only && settings.only.length === 1 && settings.only[0] === key;
    return [
      { label: action.label === 'Intercept' || action.label === 'Stop intercepting' ? `${action.label} ${a.name}` : action.label, title: action.title, disabled: saving, onClick: () => onSave(action.next) },
      { label: `Intercept only ${a.name}`, disabled: saving || isOnly(a.key), onClick: () => onSave(onlyThese([a.key])) },
      { label: 'Intercept only simulator apps', disabled: saving || isOnly('simulator:*'), onClick: () => onSave(onlyThese(['simulator:*'])) },
      'separator',
      { label: `Copy name`, onClick: () => void copyText(a.name) },
      { label: `Copy key (${a.key})`, onClick: () => void copyText(a.key) },
    ];
  };

  return (
    <section className="card">
      <h3>Which apps to intercept</h3>
      <div className="segmented">
        <button className={!only ? 'active' : ''} disabled={saving} onClick={() => onSave({ ...config, apps: { ...settings, mode: 'all' } })}>
          Every app except…
        </button>
        <button className={only ? 'active' : ''} disabled={saving} onClick={() => onSave({ ...config, apps: { ...settings, mode: 'only' } })}>
          Only these apps
        </button>
      </div>
      <p className="muted small">
        A request is decrypted and recorded only when <b>both</b> its app and its host are intercepted. Every other app goes straight through, untouched, so a
        browser on the Mac keeps working while the simulator is intercepted. sim-proxy tells apart the simulator's apps and Mac apps; Android through adb counts as
        one app, and a phone on Wi-Fi as one device.
      </p>

      <div className="chips">
        {list.map((p) => (
          <span key={p} className={`chip ${only ? 'chip-on' : ''}`}>
            {p}
            <button className="link" title={`Remove ${p}`} disabled={saving} onClick={() => onSave(removeApp(config, p))}>
              ×
            </button>
          </span>
        ))}
        {list.length === 0 && <span className="muted">{only ? 'No apps yet.' : 'No exceptions: every app is intercepted.'}</span>}
      </div>
      <form
        className="add-host"
        onSubmit={(e) => {
          e.preventDefault();
          add(draft);
        }}
      >
        <input className="mono grow" placeholder={only ? 'simulator:MyApp' : 'mac:Firefox'} value={draft} onChange={(e) => setDraft(e.target.value)} />
        <button type="submit" className="primary" disabled={saving || !draft.trim()}>
          {only ? 'Intercept' : 'Pass through'}
        </button>
        {!list.includes(shortcut.key) && (
          <button type="button" disabled={saving} title={shortcut.title} onClick={() => add(shortcut.key)}>
            {shortcut.label}
          </button>
        )}
      </form>
      {only && list.length === 0 && <p className="banner error">No app is intercepted: everything goes straight through. Pick an app below.</p>}

      <div className="host-toolbar apps-toolbar">
        <h4>Apps seen ({apps.size})</h4>
        <span className="grow" />
        <button onClick={() => api('/api/apps', { method: 'DELETE' })}>Clear</button>
      </div>
      {rows.length === 0 ? (
        <p className="muted small">No apps yet. Each app that connects through sim-proxy shows up here.</p>
      ) : (
        <div className="apps-table-wrap">
          <table className="flows host-table">
            <thead>
              <tr>
                <th>App</th>
                <th className="c-app-place">Runs on</th>
                <th className="c-host-state">Now</th>
                <th className="c-num" title="Requests decrypted and recorded">
                  Requests
                </th>
                <th className="c-num" title="Connections passed straight through">
                  Tunnels
                </th>
                <th className="c-num">Last seen</th>
                <th className="c-host-actions" />
              </tr>
            </thead>
            <tbody>
              {rows.map((a) => {
                const on = isAppIntercepted(settings, a.key);
                const via = coveringApp(list, a.key);
                const action = toggleApp(config, a.key, a.name);
                return (
                  <tr key={a.key} onContextMenu={(e) => menu.open(e, rowMenu(a))}>
                    <td className="ellipsis" title={a.key}>
                      {a.name}
                    </td>
                    <td className="c-app-place muted ellipsis">{appPlace(a)}</td>
                    <td className="c-host-state">
                      <span className={`tag ${on ? 'tag-ok' : ''}`}>{on ? 'intercepted' : 'not intercepted'}</span>
                      {via && via.toLowerCase() !== a.key.toLowerCase() && <span className="muted small"> via {via}</span>}
                    </td>
                    <td className="c-num">{a.intercepted || ''}</td>
                    <td className="c-num muted">{a.tunnelled || ''}</td>
                    <td className="c-num muted">{ago(a.lastSeen)}</td>
                    <td className="c-host-actions">
                      <button className={on ? '' : 'primary'} disabled={saving} title={action.title} onClick={() => onSave(action.next)}>
                        {action.label}
                      </button>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
      {menu.element}
    </section>
  );
}
