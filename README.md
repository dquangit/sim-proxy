# sim-proxy

Inspect and edit HTTP(S) traffic from the iOS simulator and Android emulator, on a Mac.

- **Hosts**: every host the device contacts, with a one-click switch to intercept it or let it straight through. Intercept everything except a list, or only a list (e.g. just your backend).
- **Traffic**: live list of requests, with the selected request's headers, bodies (pretty JSON) and timing below it (drag the divider between them), plus a filter and HAR export. Drag a column's edge in the header to resize it (double-click resets). ⌘-click or Shift-click selects several rows; with the list focused, ⌘A selects every visible row, ⌫ or Delete deletes the selection, and Esc clears it. Rows hidden by the filter are never deleted.
- **Breakpoints**: pause a matching request or response, edit it, then send it on, abort it, or answer it yourself.
- **Mock rules**: answer matching requests with a fixed status, headers and body, inline or from a file. The backend is never called.
- **Rewrite rules**: change real traffic as it passes: set or delete JSON fields, headers or status, replace text, add a delay, or drop the connection.
- **Compose / replay**: re-send a captured request, edited or not.

It is written in Rust (tokio, hyper, rustls), with a React UI and a [Tauri](https://tauri.app) desktop app. The app is about 10 MB.

## Install

Needs Rust (`brew install rust` or rustup) and Node, which builds the UI.

```sh
npm install && npm --prefix ui install
npm run build                       # target/release/sim-proxy, with the UI built in
cargo install --path core           # optional: puts `sim-proxy` on your PATH
```

The desktop app is also the command-line tool: `ln -s /Applications/sim-proxy.app/Contents/MacOS/sim-proxy /usr/local/bin/sim-proxy` gives you `sim-proxy start`, `restore` and `ca` without building anything.

## Desktop app

sim-proxy also runs as a Mac app, with the same proxy and UI plus a menu bar icon:

```sh
npm run app          # run it from source
npm run app:dist     # build target/release/bundle/dmg/sim-proxy_<version>_aarch64.dmg
```

- **Menu bar:** the icon shows the number of paused requests. Its menu switches the Mac proxy on and off, turns Disable cache on and off, resumes or opens paused requests, clears traffic, and turns on start at login (installed app only).
- **Window:** closing it keeps sim-proxy running in the menu bar. Click the dock or menu bar icon to reopen it.
- **Window placement:** the window reopens where you left it, on whichever screen. The first time, it opens on the screen with the pointer, at a size that fits it, with room around it to grab the edges.
- **Notifications:** a notification appears when a breakpoint pauses a request while the window is in the background. The menu bar icon's **paused requests…** item opens them.
- **Quitting** puts the Mac proxy back, as Ctrl-C does for the CLI, however the app is quit (⌘Q, the menu bar icon, the Dock, logout). On a Mac that needs an administrator password for network changes, quitting asks for it. If the restore fails or the password dialog is cancelled, sim-proxy offers Try Again, Keep Running or Quit Anyway, because quitting would leave the Mac without internet. If sim-proxy crashed while the Mac proxy pointed at it, the app restores your previous settings the next time it starts.
- **Ports and data:** the app uses ports 8080 and 8899 and the same `~/.sim-proxy/` folder as the CLI, so devices that trust the CA keep working. If the CLI is already on 8080, the app asks whether to retry or use a free port. `SIM_PROXY_PORT` and `SIM_PROXY_UI_PORT` override the ports.
- **Signing:** the build is ad-hoc signed, which is enough on the Mac that built it. To share it, sign it with an Apple Developer ID and notarize it: set `bundle.macOS.signingIdentity` in `src-tauri/tauri.conf.json`, and `APPLE_ID`, `APPLE_PASSWORD` and `APPLE_TEAM_ID` when building. Otherwise Gatekeeper blocks it on other Macs.

## Run

```sh
sim-proxy start                 # proxy on 127.0.0.1:8080, UI at http://127.0.0.1:8899
sim-proxy start --port 8888 --ui-port 9000 --no-open
sim-proxy restore               # put the Mac proxy settings back after a crash
sim-proxy ca                    # print the CA certificate path
```

In the UI, drag the divider between a list and its detail pane to resize them. The width is remembered per tab; double-click the divider to reset it.
A request's detail shows its request and response as **Tabs**, **Side by side** or **Stacked**, with a draggable divider between them in the last two. In Tabs, drag the body box's corner to make it taller. Headers fold away with the "Headers (n)" toggle.

Data lives in `~/.sim-proxy/`: the CA (`ca.pem`, `ca.key`), `rules.json` and `config.json`. The CA is created on first run and reused afterwards, so each device only needs to trust it once.

## Point a device at it

The **Setup** tab does these steps with one click each, and shows the exact command it ran.

| Target | Proxy | Trust the CA | App change |
| --- | --- | --- | --- |
| iOS simulator, native (URLSession) | Mac system proxy (simulators use it) | `xcrun simctl keychain <udid> add-root-cert ~/.sim-proxy/ca.pem` | none |
| Android, native (OkHttp) | `adb reverse` + `settings put global http_proxy 127.0.0.1:8080` | user CA, installed from Settings | debug `network_security_config` that trusts user CAs |
| Flutter, iOS or Android | `HttpOverrides` hook + `--dart-define=SIM_PROXY=127.0.0.1:8080` | the hook trusts the sim-proxy CA | one debug-only hook (snippet in Setup) |

Things to know:

- **Mac system proxy.** Turning it on saves your current settings, for example an existing Proxyman or Charles proxy. Turning it off, or stopping with Ctrl-C, restores them. Mac apps go through sim-proxy while it's on. Apple hosts are tunnelled untouched by default, because they pin their certificates. To keep the Mac's own traffic out of the list, switch the Hosts tab to "Only these hosts" and add your backend.
- **Administrator password.** Some Macs only let administrators change network settings: either the account isn't an admin, or "Require an administrator password to access system-wide settings" is on in System Settings → Privacy & Security → Advanced. On those Macs, `networksetup` fails with "Command requires admin privileges", and sim-proxy shows the macOS password dialog instead. You're asked once when the Mac proxy is turned on and once when it's restored, including on quit. sim-proxy never sees the password. If you cancel, nothing changes, and `sim-proxy restore` can retry the restore later. An account with no admin rights at all needs an administrator to type their password there.
- **Android proxy setting** stays on the device until you clear it, even after sim-proxy stops. Use "Clear proxy" in Setup, or `adb shell settings put global http_proxy :0`.
- **Flutter** ignores the OS proxy, and on Android it ignores user CAs, so it needs the hook.

### A real phone or tablet on the same Wi-Fi

1. On the device, open `http://<Mac address>:8080` in the browser. The Setup tab shows the address, e.g. `http://192.168.1.23:8080`. The page downloads the certificate (`.pem` for iPhone, `.crt` for Android) and lists the install steps. On iPhone, also turn on full trust in Settings → General → About → Certificate Trust Settings, or HTTPS fails.
2. Set the device's Wi-Fi proxy to Manual, with that address and port 8080.

Once the proxy is set, the same page is at `http://sim-proxy.cert`. The proxy answers both itself; they're never recorded, and only the public certificate is served. Flutter apps need `--dart-define=SIM_PROXY=<Mac address>:8080`.

If the device can't reach the Mac, allow incoming connections for sim-proxy in the macOS firewall, and check the network lets devices reach each other (guest and office Wi-Fi often don't). sim-proxy has no password, so anyone on the network can send traffic through it: use networks you trust. Turn the device's proxy off when you're done, or it has no internet once sim-proxy stops.

## Hosts

The **Hosts** tab decides which hosts sim-proxy decrypts, records and applies rules to:

- **Every host except…**: the default. List hosts that pin their certificates, so they go straight through.
- **Only these hosts**: list your backends, e.g. `*.your-backend.com`, and everything else goes straight through. Nothing else shows up in Traffic, and rules don't touch it.

`*` matches any characters, dots included: `*.example.com` covers `api.example.com` and `a.b.example.com`, but not `example.com`. The same choice applies to plain HTTP.

Below the list is every host seen since start, intercepted or not, with request, tunnel and TLS-failure counts. **Intercept** / **Stop intercepting** flips one host; **Intercept \*.domain** adds the whole domain. A flow's detail pane in Traffic has the same switch. Changes apply to new connections at once, with no restart. The setting is saved in `~/.sim-proxy/config.json`.

## Disable cache

Tick **Disable cache** in the Traffic toolbar, or in the menu bar menu of the desktop app, to make the app download everything fresh. It applies at once, with no restart:

- **Requests:** `If-None-Match` and `If-Modified-Since` are removed, so the server can't answer 304 Not Modified, and `Cache-Control: no-cache` is added.
- **Responses:** `ETag`, `Last-Modified`, `Expires` and `Age` are removed, and `Cache-Control: no-store` is set, so the app's HTTP cache keeps nothing to reuse.

It affects intercepted hosts only, and rewrite rules can still set their own caching headers. A response the app cached earlier and still considers fresh never reaches the proxy, so relaunch the app once after turning it on.

## Rules

Rules live in one ordered list:

- The first enabled **mock** that matches answers the request.
- Every matching **rewrite** applies, in order.
- The first matching **breakpoint** pauses the request or response.

A rule can match on any of:

- **Method**: exact match.
- **Host**: a glob, e.g. `*.example.com`.
- **Path**: a glob on the pathname, where `*` stays within one segment and `**` crosses segments. Or `re:<regex>` to match the pathname and query string together.

A rewrite's **Edit headers** action shows the headers as `name: value` lines. Change, add or delete lines, and only those changes are applied; every other header keeps its live value. **Edit JSON** does the same for the body. In Traffic, **Rewrite request…** and **Rewrite response…** fill both editors from the captured request or response.

**Edit JSON** shows the whole body as JSON. Change values where they are, and the change list underneath shows what will be applied. Only those changes are applied to each live response; every other field keeps the server's current value. Removed keys are deleted, added keys are merged in, and an array whose length you change is replaced whole. 

For single fields there are also path-based actions; JSON paths look like `data.items[0].name`.

The quickest way to make a rule is from the Traffic tab: select a request, then use **Mock this response**, **Rewrite…** or **Breakpoint**. Each one fills in the match for you.

## Troubleshooting

- **`TLS ✕` rows**: the client rejected sim-proxy's certificate. Either the CA isn't installed on that device (see Setup), or the app pins its certificates. For pinned hosts, click **Stop intercepting** in the flow's detail pane or in the Hosts tab. Or switch Hosts to "Only these hosts" and list just your backend.
- **Nothing shows up from a Flutter app**: check that the hook runs before the first request and that you passed `--dart-define=SIM_PROXY=...`.
- **The window won't drag to another screen**: macOS 27.2 and later sometimes refuses to start a title-bar drag. Use **Window → Move to Other Screen** (⌃⌥⌘→) or the menu bar icon's **Move Window to Other Screen**. The window reopens on that screen afterwards.
- **A paused request never finished**: breakpoints resume unchanged after 5 minutes. Most apps time out sooner, often after 60 seconds.

## Development

```sh
npm test                      # cargo test: unit tests + proxy integration tests
npm run typecheck             # UI typecheck + clippy
npm run dev                   # build the UI, then run `sim-proxy start` from source
npm --prefix ui run dev       # UI with hot reload on Vite's port, talking to the server on 8899
```

Layout:

- `core/`: the proxy, rules, breakpoints, device helpers, REST/WebSocket API and the `sim-proxy` command. The built UI is compiled into the binary.
- `src-tauri/`: the desktop app (window, menu bar icon, notifications). Run with a command (`start`, `restore`, `ca`) it acts as the command-line tool.
- `ui/`: the React UI.

## Built with Claude

The code was written by [Claude](https://www.anthropic.com/claude), Anthropic's AI model, working in [Claude Code](https://claude.com/claude-code) with [dquangit](https://github.com/dquangit). That covers the first TypeScript version and the rewrite in Rust and Tauri. dquangit decided what to build, tested it on simulators, emulators and real phones, and reviewed every change.

## License

MIT. See [LICENSE](LICENSE).
