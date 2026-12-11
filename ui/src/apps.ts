// Mirrors core/src/apps.rs: which apps sim-proxy intercepts, and how to change that.
import { hostPatternMatches } from './hosts';
import type { ClientApp, Config } from './types';

type Apps = Config['apps'];

/** The entry in `list` that covers `key`, if any. `*` matches anything, case ignored. */
export const coveringApp = (list: string[], key: string) => list.find((p) => hostPatternMatches(p, key));

/** The list that decides the current mode: apps to intercept, or apps to leave alone. */
export const activeAppList = (apps: Apps) => (apps.mode === 'only' ? apps.only : apps.except);

export function isAppIntercepted(apps: Apps, key: string): boolean {
  return apps.mode === 'only' ? !!coveringApp(apps.only, key) : !coveringApp(apps.except, key);
}

const withList = (config: Config, list: string[]): Config => ({
  ...config,
  apps: config.apps.mode === 'only' ? { ...config.apps, only: list } : { ...config.apps, except: list },
});

export const addApp = (config: Config, key: string): Config => {
  const list = activeAppList(config.apps);
  return !key.trim() || list.some((p) => p.toLowerCase() === key.trim().toLowerCase()) ? config : withList(config, [...list, key.trim()]);
};

export const removeApp = (config: Config, entry: string): Config =>
  withList(
    config,
    activeAppList(config.apps).filter((p) => p !== entry),
  );

export interface AppAction {
  label: string;
  title: string;
  next: Config;
}

/** The one-click change that flips the app `key`, like `toggleHost` does for hosts. */
export function toggleApp(config: Config, key: string, name = key): AppAction {
  const apps = config.apps;
  const verb = isAppIntercepted(apps, key) ? 'Stop intercepting' : 'Intercept';
  const covering = coveringApp(activeAppList(apps), key);
  if (covering && covering.toLowerCase() !== key.toLowerCase()) {
    return {
      label: `Remove ${covering}`,
      title: `${verb} ${name}: it's ${apps.mode === 'only' ? 'intercepted' : 'passed through'} because of ${covering}, so this removes ${covering}, which affects every app it covers.`,
      next: removeApp(config, covering),
    };
  }
  return { label: verb, title: `${verb} ${name}`, next: covering ? removeApp(config, covering) : addApp(config, key) };
}

/** Where an app runs, for lists: "Simulator · iPhone 16 Pro", "Mac", "Android via adb". */
export function appPlace(app: Pick<ClientApp, 'kind' | 'detail'>): string {
  switch (app.kind) {
    case 'simulator':
      return app.detail ? `Simulator · ${app.detail}` : 'Simulator';
    case 'mac':
      return 'Mac';
    case 'android':
      return 'Android via adb';
    case 'device':
      return 'Device on the network';
    default:
      return 'Unknown';
  }
}

/** A short description of the app setting for the Traffic toolbar, or nothing when every app is intercepted. */
export function describeApps(apps: Apps): string | undefined {
  const name = (k: string) => k.replace(/^[a-z]+:/, '');
  if (apps.mode === 'only') {
    const n = apps.only.length;
    return n === 0 ? 'no apps' : n <= 2 ? `only ${apps.only.map(name).join(', ')}` : `only ${n} apps`;
  }
  const n = apps.except.length;
  return n === 0 ? undefined : n <= 2 ? `every app but ${apps.except.map(name).join(', ')}` : `every app but ${n}`;
}
