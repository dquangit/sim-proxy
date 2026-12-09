// Mirrors src/hosts.ts: which hosts sim-proxy intercepts, and how to change that.
import type { Config } from './types';

type Tls = Config['tls'];

/** `*` matches any run of characters, dots included. */
export function hostPatternMatches(pattern: string, host: string): boolean {
  const p = pattern.trim().toLowerCase();
  if (!p) return false;
  const source = p
    .split('*')
    .map((part) => part.replace(/[.+?^${}()|[\]\\]/g, '\\$&'))
    .join('.*');
  return new RegExp(`^${source}$`).test(host.toLowerCase());
}

export const coveringPattern = (patterns: string[], host: string) => patterns.find((p) => hostPatternMatches(p, host));

/** The list that decides the current mode: hosts to intercept, or hosts to leave alone. */
export const activeList = (tls: Tls) => (tls.mode === 'only' ? tls.interceptOnly : tls.passthrough);

export function isIntercepted(tls: Tls, host: string): boolean {
  return tls.mode === 'only' ? !!coveringPattern(tls.interceptOnly, host) : !coveringPattern(tls.passthrough, host);
}

const withList = (config: Config, list: string[]): Config => ({
  ...config,
  tls: config.tls.mode === 'only' ? { ...config.tls, interceptOnly: list } : { ...config.tls, passthrough: list },
});

export const addPattern = (config: Config, pattern: string): Config => {
  const p = pattern.trim().toLowerCase();
  const list = activeList(config.tls);
  return !p || list.includes(p) ? config : withList(config, [...list, p]);
};

export const removePattern = (config: Config, pattern: string): Config =>
  withList(
    config,
    activeList(config.tls).filter((p) => p !== pattern),
  );

/** `api.example.test` → `*.example.test`; undefined for a bare domain or an IP address. */
export function parentWildcard(host: string): string | undefined {
  if (/^[\d.]+$/.test(host) || host.includes(':')) return undefined;
  const labels = host.split('.');
  return labels.length > 2 ? `*.${labels.slice(1).join('.')}` : undefined;
}

export interface HostAction {
  label: string;
  title: string;
  next: Config;
}

/**
 * The one-click change that flips `host`: add it to the active list, or take out the entry
 * that covers it. When a wildcard covers it, that wildcard is what gets removed, and the label says so.
 */
export function toggleHost(config: Config, host: string): HostAction {
  const tls = config.tls;
  const verb = isIntercepted(tls, host) ? 'Stop intercepting' : 'Intercept';
  const covering = coveringPattern(activeList(tls), host);
  if (covering && covering !== host) {
    return {
      label: `Remove ${covering}`,
      title: `${verb} ${host}: ${host} is ${tls.mode === 'only' ? 'intercepted' : 'passed through'} because of ${covering}, so this removes ${covering}, which affects every host it covers.`,
      next: removePattern(config, covering),
    };
  }
  return { label: verb, title: `${verb} ${host}`, next: covering ? removePattern(config, covering) : addPattern(config, host) };
}

/** Short description of the current setting, for the Traffic toolbar. */
export function describeTls(tls: Tls): string {
  if (tls.mode === 'only') {
    const n = tls.interceptOnly.length;
    return n === 0 ? 'Intercepting nothing' : n <= 2 ? `Intercepting only ${tls.interceptOnly.join(', ')}` : `Intercepting only ${n} hosts`;
  }
  const n = tls.passthrough.length;
  return n === 0 ? 'Intercepting all hosts' : `Intercepting all but ${n} host${n === 1 ? '' : 's'}`;
}
