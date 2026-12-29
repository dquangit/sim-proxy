import { Activity, useCallback, useEffect, useState, type ReactNode } from 'react';
import { api, useLive } from './api';
import { Breakpoints } from './views/Breakpoints';
import { Composer } from './views/Composer';
import { Hosts } from './views/Hosts';
import { Rules } from './views/Rules';
import { Setup } from './views/Setup';
import { Traffic } from './views/Traffic';
import type { ComposeDraft, Config, Rule } from './types';

type Tab = 'traffic' | 'hosts' | 'breakpoints' | 'rules' | 'compose' | 'setup';
const TABS: Tab[] = ['traffic', 'hosts', 'breakpoints', 'rules', 'compose', 'setup'];
const tabFromHash = (): Tab => (TABS.find((t) => `#${t}` === location.hash.split('/')[0]) ?? 'traffic');
/** The Mac app opens `#breakpoints/<id>` when that request or response pauses. */
const pauseFromHash = () => location.hash.match(/^#breakpoints\/(.+)/)?.[1];

export function App() {
  const live = useLive();
  const [tab, setTabState] = useState<Tab>(tabFromHash);
  // Keep the tab in the URL, so it survives a reload and can be bookmarked.
  const setTab = useCallback((t: Tab) => {
    setTabState(t);
    history.replaceState(null, '', `#${t}`);
  }, []);
  const [selectedPause, setSelectedPause] = useState(pauseFromHash);
  useEffect(() => {
    const onHash = () => {
      setTabState(tabFromHash());
      const pause = pauseFromHash();
      if (pause) setSelectedPause(pause);
    };
    window.addEventListener('hashchange', onHash);
    return () => window.removeEventListener('hashchange', onHash);
  }, []);
  const [selectedRule, setSelectedRule] = useState<string>();
  const [draft, setDraft] = useState<ComposeDraft>({ method: 'GET', url: 'https://', headers: '', body: '' });
  // Counts drafts started from Traffic, so the last one's response isn't shown next to a new request.
  const [draftCount, setDraftCount] = useState(0);
  const [error, setError] = useState<string>();

  /** Resolves to whether they were saved. */
  const saveRules = useCallback(async (rules: Rule[]) => {
    try {
      await api('/api/rules', { method: 'PUT', body: rules });
      setError(undefined);
      return true;
    } catch (e: any) {
      setError(`Could not save rules: ${e.message}`);
      return false;
    }
  }, []);

  const [savingConfig, setSavingConfig] = useState(false);
  const saveConfig = useCallback(async (config: Config) => {
    setSavingConfig(true);
    try {
      await api('/api/config', { method: 'PUT', body: config });
      setError(undefined);
    } catch (e: any) {
      setError(`Could not change what's intercepted: ${e.message}`);
    } finally {
      setSavingConfig(false);
    }
  }, []);

  const addRule = useCallback(
    (rule: Rule) => {
      saveRules([rule, ...live.rules]);
      setSelectedRule(rule.id);
      setTab('rules');
    },
    [live.rules, saveRules],
  );

  // Jump to the breakpoint queue when something pauses and nothing was paused before.
  const pausedCount = live.breakpoints.length;
  const [lastPaused, setLastPaused] = useState(0);
  useEffect(() => {
    if (pausedCount > 0 && lastPaused === 0) setTab('breakpoints');
    setLastPaused(pausedCount);
  }, [pausedCount]); // eslint-disable-line react-hooks/exhaustive-deps

  const tabs: [Tab, string][] = [
    ['traffic', 'Traffic'],
    ['hosts', 'Hosts'],
    ['breakpoints', pausedCount ? `Breakpoints (${pausedCount})` : 'Breakpoints'],
    ['rules', `Rules${live.rules.length ? ` (${live.rules.filter((r) => r.enabled).length}/${live.rules.length})` : ''}`],
    ['compose', 'Compose'],
    ['setup', 'Setup'],
  ];

  // Every tab stays around while hidden, so a jump to a breakpoint doesn't lose a filter, a half-typed rule or a response.
  const pane = (id: Tab, view: ReactNode) => <Activity mode={tab === id ? 'visible' : 'hidden'}>{view}</Activity>;

  return (
    <div className="app">
      <header className="topbar">
        <span className="brand">sim-proxy</span>
        <nav>
          {tabs.map(([id, label]) => (
            <button key={id} className={`tab ${tab === id ? 'active' : ''} ${id === 'breakpoints' && pausedCount ? 'alert' : ''}`} onClick={() => setTab(id)}>
              {label}
            </button>
          ))}
        </nav>
        <span className={`conn ${live.connected ? 'ok' : 'down'}`} title={live.connected ? 'Connected to sim-proxy' : 'Reconnecting…'}>
          {live.connected ? '● live' : '○ offline'}
        </span>
      </header>
      {error && (
        <div className="banner error" onClick={() => setError(undefined)}>
          {error}
        </div>
      )}
      <main>
        {pane(
          'traffic',
          <Traffic
            flows={live.flows}
            config={live.config}
            savingConfig={savingConfig}
            onSaveConfig={saveConfig}
            onOpenHosts={() => setTab('hosts')}
            onAddRule={addRule}
            onCompose={(d) => {
              setDraft(d);
              setDraftCount((n) => n + 1);
              setTab('compose');
            }}
          />,
        )}
        {pane('hosts', <Hosts config={live.config} hosts={live.hosts} apps={live.apps} saving={savingConfig} onSave={saveConfig} />)}
        {pane('breakpoints', <Breakpoints pending={live.breakpoints} selectedId={selectedPause} onSelect={setSelectedPause} />)}
        {pane('rules', <Rules rules={live.rules} save={saveRules} selected={selectedRule} onSelect={setSelectedRule} />)}
        {pane('compose', <Composer key={draftCount} draft={draft} onChange={setDraft} />)}
        {pane('setup', <Setup onOpenHosts={() => setTab('hosts')} />)}
      </main>
    </div>
  );
}
