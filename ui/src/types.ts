// Shapes the server sends. Rule types mirror src/rules/types.ts.

export type Phase = 'request' | 'response';
export type HeaderMap = Record<string, string | string[] | undefined>;

export interface Match {
  method?: string;
  host?: string;
  path?: string;
  /** `key=value` (value is a glob), `key`, `!key` or `!key=value`, joined by `&`. Order doesn't matter. */
  query?: string;
}

interface BaseRule {
  id: string;
  name: string;
  enabled: boolean;
  match: Match;
}

export interface MockRule extends BaseRule {
  type: 'mock';
  status: number;
  headers: Record<string, string>;
  body: string;
  bodyFile?: string;
  delayMs?: number;
}

export type RewriteAction =
  | { type: 'jsonEdit'; original: unknown; edited: unknown }
  | { type: 'headersEdit'; original: HeaderMap; edited: HeaderMap }
  | { type: 'setHeader'; name: string; value: string }
  | { type: 'removeHeader'; name: string }
  | { type: 'setStatus'; status: number }
  | { type: 'jsonSet'; path: string; value: unknown }
  | { type: 'jsonDelete'; path: string }
  | { type: 'replaceText'; find: string; replace: string }
  | { type: 'setBody'; body: string }
  | { type: 'delay'; ms: number }
  | { type: 'fail'; kind: 'reset' | 'close' };

export interface RewriteRule extends BaseRule {
  type: 'rewrite';
  phase: Phase;
  actions: RewriteAction[];
}

export interface BreakpointRule extends BaseRule {
  type: 'breakpoint';
  phases: Phase[];
}

export type Rule = MockRule | RewriteRule | BreakpointRule;

export type FlowState = 'pending' | 'paused' | 'done' | 'aborted' | 'tls-error';

export interface FlowSummary {
  id: string;
  startedAt: number;
  durationMs?: number;
  method: string;
  url: string;
  host: string;
  path: string;
  status?: number;
  state: FlowState;
  error?: string;
  contentType?: string;
  size?: number;
  /** The app that sent it, when sim-proxy could tell. */
  app?: ClientApp;
  tags: string[];
}

export interface BodyView {
  encoding: 'utf8' | 'base64';
  text: string;
  size: number;
}

export interface MessageView {
  headers: HeaderMap;
  body: BodyView;
}

export interface ResponseView extends MessageView {
  statusCode: number;
  statusMessage?: string;
}

export interface FlowDetail extends FlowSummary {
  httpVersion?: string;
  clientIp?: string;
  request?: MessageView;
  requestSent?: MessageView;
  response?: ResponseView;
  responseOriginal?: ResponseView;
}

export interface PendingBreakpoint {
  id: string;
  flowId: string;
  phase: Phase;
  createdAt: number;
  method: string;
  url: string;
  message: { method?: string; url?: string; statusCode?: number; headers: HeaderMap; body: BodyView };
}

export interface EditedMessage {
  method?: string;
  url?: string;
  statusCode?: number;
  headers: HeaderMap;
  /** Left out when it wasn't edited: the original bytes are then kept. */
  body?: string;
  bodyBase64?: boolean;
}

export type Decision = { action: 'resume'; message?: EditedMessage } | { action: 'abort' } | { action: 'reply'; message: EditedMessage };

export interface ComposeDraft {
  method: string;
  url: string;
  headers: string;
  body: string;
}

export interface Config {
  tls: { mode: 'all' | 'only'; passthrough: string[]; interceptOnly: string[] };
  /** App keys; `*` matches anything. A request is intercepted only when its app and its host both are. */
  apps: { mode: 'all' | 'only'; except: string[]; only: string[] };
  noCache: boolean;
}

export type AppKind = 'simulator' | 'mac' | 'android' | 'device' | 'unknown';

export interface ClientApp {
  /** `simulator:MyApp`, `mac:Firefox`, `android:adb`, `device:192.168.1.23`. */
  key: string;
  name: string;
  kind: AppKind;
  /** The simulator's device name, when known. */
  detail?: string | null;
}

export interface AppInfo extends ClientApp {
  firstSeen: number;
  lastSeen: number;
  /** Requests decrypted and recorded. */
  intercepted: number;
  /** Connections passed through without decrypting. */
  tunnelled: number;
}

export interface HostInfo {
  host: string;
  firstSeen: number;
  lastSeen: number;
  /** Requests decrypted and recorded. */
  intercepted: number;
  /** Connections passed through without decrypting. */
  tunnelled: number;
  tlsErrors: number;
}

export interface Status {
  proxyPort: number;
  uiPort: number;
  caPath: string;
  lanAddresses: string[];
  config: Config;
}

export interface ProxySetting {
  enabled: boolean;
  server: string;
  port: number;
}

export interface Devices {
  simulators: { udid: string; name: string; runtime: string }[];
  android: { serial: string; state: string; model?: string; emulator: boolean; proxy?: string }[];
  systemProxy: { service: string; enabled: boolean; web: ProxySetting; secure: ProxySetting; hasBackup: boolean } | { error: string };
}
