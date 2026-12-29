# sim-proxy

See what your app on the iOS simulator, Android emulator or phone is really saying to your backend, and change what the backend says back.

It's a small Mac app (about 10 MB) in the same family as Charles and Proxyman, made for one job: getting an app into the error, empty and slow states you need to test, without editing the app's code.

## What it does

- **Traffic**: every request, live, with headers, pretty JSON and timing. Filter it, export it as HAR, re-send any request.
- **Mock**: answer a request yourself. The backend is never called.
- **Rewrite**: let the real response through, but change a field, a header or the status, add a delay, or drop the connection.
- **Breakpoints**: pause a request or response, edit it by hand, then let it go. The app comes to the front when something pauses.
- **Hosts**: pick which hosts to intercept. Hosts that pin their certificates can go straight through, untouched.
- **Apps**: pick which apps to intercept, too. Turn on the Mac proxy for the simulator and your Mac browser keeps working, because sim-proxy only decrypts the apps you chose.
- **Right-click** anything (a request, a host, an app, a rule) for the shortcut you were about to go looking for.

## Install

Download the dmg from [Releases](https://github.com/dquangit/sim-proxy/releases) and drag sim-proxy to Applications. It isn't notarized, so Gatekeeper will sulk the first time. Open it anyway from System Settings → Privacy & Security, or run `xattr -dr com.apple.quarantine /Applications/sim-proxy.app`.

Prefer the terminal? The app is also the CLI:

```sh
ln -s /Applications/sim-proxy.app/Contents/MacOS/sim-proxy /usr/local/bin/sim-proxy
sim-proxy start      # proxy on :8080, UI on http://127.0.0.1:8899
sim-proxy restore    # put the Mac's proxy settings back if something went wrong
```

## Point a device at it

Open the **Setup** tab. It does each step in one click and shows the command it ran.

| Device | What Setup does |
| --- | --- |
| iOS simulator | Turns on the Mac proxy and installs the CA in the simulator |
| Android emulator | `adb reverse` + proxy setting; you tap through the CA install |
| Real phone on the same Wi-Fi | Shows a URL to open on the phone, which gives you the certificate and the steps |
| Flutter, anywhere | Gives you a debug-only snippet, because Flutter ignores the OS proxy |

## Mock something in 10 seconds

In **Traffic**, right-click a request and choose **Mock this response**. Edit the body, save, and pull to refresh in the app. That's it.

The rule starts with the request's query parameters filled in. Delete the ones you don't care about, especially timestamps and cache-busters like `_=1733812345`, or the rule only ever matches that one request. The rest must match, in any order:

```
Path:   /api/hotels/*/bookings
Query:  status=confirmed
```

`key` alone means "must be there", `!key` means "must not be", and values can use `*`. For anything weirder, start the path with `re:` and write a regex over the path and query.

## Things that will bite you (gently)

- **While the Mac proxy is on, your whole Mac goes through sim-proxy.** Quitting the app restores your previous settings, however you quit. If it ever crashes, the next launch cleans up, or run `sim-proxy restore`.
- **Some Macs ask for an administrator password** to change network settings. That's macOS asking, not sim-proxy. It never sees the password.
- **The Android proxy setting outlives sim-proxy.** Clear it in Setup, or the emulator will spend the rest of the day talking to nobody.
- **Rows marked `TLS ✕`** mean the app didn't trust the certificate: the CA isn't installed, or the host pins its certificate. Click **Stop intercepting** and move on.

Everything lives in `~/.sim-proxy/`: the CA, your rules and settings.

## Build it yourself

Needs Rust and Node.

```sh
npm install && npm --prefix ui install
npm test            # unit and proxy integration tests
npm run app         # run the desktop app from source
npm run app:dist    # build the dmg
```

`core/` is the proxy (Rust: tokio, hyper, rustls), `src-tauri/` the desktop app, `ui/` the React UI.

## Built with Claude

[Claude Code](https://claude.com/claude-code) wrote everything: the first TypeScript version, the rewrite in Rust and Tauri, the tests, and this README. I'm just the tester. I said what I wanted, poked at it on simulators, emulators and real phones, and reported back when it broke. — [dquangit](https://github.com/dquangit)

## License

MIT
