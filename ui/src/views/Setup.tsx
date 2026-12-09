import { useCallback, useEffect, useState } from 'react';
import { api } from '../api';
import type { Devices, Status } from '../types';

function Code({ children }: { children: string }) {
  return (
    <div className="snippet">
      <button className="link copy" onClick={() => navigator.clipboard.writeText(children)}>
        Copy
      </button>
      <pre className="code">{children}</pre>
    </div>
  );
}

const flutterSnippet = (port: number) => `// lib/sim_proxy.dart: route Dart's HttpClient (and Dio's default adapter) through sim-proxy in debug builds.
import 'dart:io';
import 'package:flutter/foundation.dart';

const _simProxy = String.fromEnvironment('SIM_PROXY'); // e.g. 127.0.0.1:${port}

void installSimProxy() {
  if (!kDebugMode || _simProxy.isEmpty) return;
  HttpOverrides.global = _SimProxyHttpOverrides();
}

class _SimProxyHttpOverrides extends HttpOverrides {
  @override
  HttpClient createHttpClient(SecurityContext? context) {
    final client = super.createHttpClient(context);
    client.findProxy = (_) => 'PROXY $_simProxy';
    // Trust only certificates issued by the sim-proxy CA, nothing else.
    client.badCertificateCallback = (cert, host, port) => cert.issuer.contains('sim-proxy CA');
    return client;
  }
}

// main.dart
void main() {
  installSimProxy();
  runApp(const MyApp());
}`;

const nscSnippet = `<!-- android/app/src/debug/res/xml/network_security_config.xml -->
<network-security-config>
  <debug-overrides>
    <trust-anchors>
      <certificates src="user" />
      <certificates src="system" />
    </trust-anchors>
  </debug-overrides>
</network-security-config>

<!-- AndroidManifest.xml, on <application> -->
android:networkSecurityConfig="@xml/network_security_config"`;

export function Setup({ onOpenHosts }: { onOpenHosts: () => void }) {
  const [status, setStatus] = useState<Status>();
  const [devices, setDevices] = useState<Devices>();
  const [log, setLog] = useState<{ ok: boolean; text: string }[]>([]);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    const [s, d] = await Promise.all([api<Status>('/api/status'), api<Devices>('/api/devices')]);
    setStatus(s);
    setDevices(d);
  }, []);
  useEffect(() => {
    refresh();
  }, [refresh]);

  const run = async (path: string, body: unknown = {}) => {
    setBusy(true);
    try {
      const r = await api<{ commands: string[] }>(path, { body });
      setLog((l) => [...r.commands.map((text) => ({ ok: true, text: `$ ${text}` })), ...l].slice(0, 30));
    } catch (e: any) {
      setLog((l) => [{ ok: false, text: e.message }, ...l].slice(0, 30));
    } finally {
      setBusy(false);
      refresh();
    }
  };

  if (!status || !devices) return <div className="empty muted">Loading…</div>;
  const port = status.proxyPort;
  const sp = 'error' in devices.systemProxy ? undefined : devices.systemProxy;

  return (
    <div className="setup">
      <div className="setup-col">
        <section className="card">
          <h3>Proxy</h3>
          <p>
            Listening on <code>127.0.0.1:{port}</code>
            {status.lanAddresses.length > 0 && (
              <>
                {' '}
                (LAN: {status.lanAddresses.map((a) => <code key={a}>{a}:{port} </code>)})
              </>
            )}
          </p>
          <p>
            CA certificate: <code>{status.caPath}</code> · <a href="/api/ca.pem">Download</a>
          </p>
          <button onClick={refresh} disabled={busy}>
            Refresh devices
          </button>
        </section>

        <section className="card">
          <h3>iOS simulator</h3>
          <p className="muted small">The simulator uses the Mac's proxy settings, and trusts certificates added to its own keychain.</p>
          <h4>1. Mac proxy</h4>
          {sp ? (
            <>
              <p>
                {sp.service}: HTTP {sp.web.enabled ? `${sp.web.server}:${sp.web.port}` : 'off'} · HTTPS {sp.secure.enabled ? `${sp.secure.server}:${sp.secure.port}` : 'off'}{' '}
                {sp.enabled && <span className="tag tag-ok">using sim-proxy</span>}
              </p>
              {sp.enabled ? (
                <button disabled={busy} onClick={() => run('/api/system-proxy', { enabled: false })}>
                  Turn off and restore previous settings
                </button>
              ) : (
                <button className="primary" disabled={busy} onClick={() => run('/api/system-proxy', { enabled: true })}>
                  Point the Mac proxy at sim-proxy
                </button>
              )}
              <p className="muted small">
                While it's on, the Mac's own apps go through sim-proxy too. Hosts that aren't intercepted (see the Hosts tab) go straight through untouched. Quitting sim-proxy with Ctrl-C restores
                the previous settings. After a crash, run <code>sim-proxy restore</code>. If this Mac only lets administrators change network settings, macOS asks for
                an administrator password when the proxy is turned on and again when it's restored.
              </p>
            </>
          ) : (
            <p className="banner error">{'error' in devices.systemProxy && devices.systemProxy.error}</p>
          )}
          <h4>2. Trust the CA</h4>
          {devices.simulators.length ? (
            <ul className="plain-list devices">
              {devices.simulators.map((s) => (
                <li key={s.udid}>
                  <span className="grow">
                    {s.name} <span className="muted small">{s.runtime}</span>
                  </span>
                  <button disabled={busy} onClick={() => run(`/api/devices/ios/${s.udid}/install-ca`)}>
                    Install CA
                  </button>
                </li>
              ))}
            </ul>
          ) : (
            <p className="muted">No booted simulator.</p>
          )}
          <p className="muted small">Installing again is harmless. Relaunch the app afterwards. Native URLSession apps then work with no code changes.</p>
        </section>

        <section className="card">
          <h3>Android emulator / device</h3>
          {devices.android.length ? (
            <ul className="plain-list devices">
              {devices.android.map((d) => (
                <li key={d.serial}>
                  <span className="grow">
                    {d.model ?? d.serial} <span className="muted small">{d.serial}</span>
                    {d.proxy && <span className="tag tag-ok">proxy {d.proxy}</span>}
                    {d.state !== 'device' && <span className="tag tag-warn">{d.state}</span>}
                  </span>
                  {d.proxy ? (
                    <button disabled={busy} onClick={() => run(`/api/devices/android/${d.serial}/proxy`, { enabled: false })}>
                      Clear proxy
                    </button>
                  ) : (
                    <button className="primary" disabled={busy || d.state !== 'device'} onClick={() => run(`/api/devices/android/${d.serial}/proxy`, { enabled: true })}>
                      Set proxy
                    </button>
                  )}
                  <button disabled={busy || d.state !== 'device'} onClick={() => run(`/api/devices/android/${d.serial}/push-ca`)}>
                    Push CA
                  </button>
                </li>
              ))}
            </ul>
          ) : (
            <p className="muted">No device found by adb.</p>
          )}
          <p className="muted small">
            "Set proxy" runs <code>adb reverse</code>, so <code>127.0.0.1:{port}</code> on the device reaches this Mac. The setting stays until you clear it, even after
            sim-proxy quits. Clear it when you're done, or the device has no network.
          </p>
          <p className="muted small">
            "Push CA" copies the certificate to Downloads and opens Settings. Go to Security → Encryption &amp; credentials → Install a certificate → CA certificate and pick{' '}
            <code>sim-proxy-ca.crt</code>. Native (OkHttp) apps only trust user CAs in debug builds with this config:
          </p>
          <Code>{nscSnippet}</Code>
        </section>
      </div>

      <div className="setup-col">
        <section className="card">
          <h3>Phone or tablet on the same Wi-Fi</h3>
          {status.lanAddresses.length === 0 ? (
            <p className="muted">This Mac isn't on a network, so nothing else can reach it.</p>
          ) : (
            <>
              <ol className="steps">
                <li>
                  On the device, open {status.lanAddresses.map((a, i) => (
                    <span key={a}>
                      {i > 0 && ' or '}
                      <code>http://{a}:{port}</code>
                    </span>
                  ))}{' '}
                  in the browser and install the certificate. The page has the steps for iPhone and Android.
                </li>
                <li>
                  Set the device's Wi-Fi proxy to <b>Manual</b>: server <code>{status.lanAddresses[0]}</code>, port <code>{port}</code>.
                </li>
              </ol>
              <p className="muted small">
                Once the proxy is set, the page is also at <code>http://sim-proxy.cert</code>. If the device can't open it, allow incoming connections for sim-proxy in
                macOS's firewall, and check the network lets devices reach each other (guest and office Wi-Fi often don't). sim-proxy has no password: anyone on this
                network can send traffic through it, so use networks you trust. Turn the device's proxy off when you're done, or it has no internet once sim-proxy stops.
              </p>
            </>
          )}
        </section>

        <section className="card">
          <h3>Flutter apps (iOS and Android)</h3>
          <p className="muted small">
            Dart's HttpClient ignores the OS proxy, and on Android it ignores user CAs. Add this debug-only hook once, then run with the define:
          </p>
          <Code>{flutterSnippet(port)}</Code>
          <Code>{`flutter run --dart-define=SIM_PROXY=127.0.0.1:${port}   # iOS simulator, or Android with "Set proxy" (adb reverse)
flutter run --dart-define=SIM_PROXY=10.0.2.2:${port}    # Android emulator without adb reverse`}</Code>
        </section>

        <section className="card">
          <h3>Which hosts are intercepted</h3>
          <p className="muted small">
            Pick the hosts to decrypt and record, for example only your backend, in the Hosts tab. It lists every host the device contacts, with a one-click
            switch for each.
          </p>
          <button onClick={onOpenHosts}>Open Hosts</button>
        </section>

        {log.length > 0 && (
          <section className="card">
            <h3>Commands run</h3>
            <pre className="code log">
              {log.map((l, i) => (
                <div key={i} className={l.ok ? '' : 'bad'}>
                  {l.text}
                </div>
              ))}
            </pre>
          </section>
        )}
      </div>
    </div>
  );
}
