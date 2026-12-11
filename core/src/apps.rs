//! Which app opened a connection, and every app the proxy has seen.
//!
//! A connection from this Mac (the iOS simulator, Mac apps, and Android through `adb reverse`)
//! is traced to the process that owns its socket, then to the app that process belongs to.
//! A connection from another address is a device on the network, known only by its address.
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::{
    config::{AppsConfig, AppsMode},
    events::{emit, Bus, Event},
    hosts::host_pattern_matches,
    now_ms,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppKind {
    Simulator,
    Mac,
    Android,
    Device,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientApp {
    /// What the settings store: `simulator:MyApp`, `mac:Firefox`, `android:adb`, `device:192.168.1.23`.
    pub key: String,
    pub name: String,
    pub kind: AppKind,
    /// Where it runs, when known: the simulator's device name.
    pub detail: Option<String>,
}

impl ClientApp {
    fn new(kind: AppKind, name: &str, detail: Option<String>) -> Self {
        let prefix = match kind {
            AppKind::Simulator => "simulator",
            AppKind::Mac => "mac",
            AppKind::Android => "android",
            AppKind::Device => "device",
            AppKind::Unknown => "unknown",
        };
        ClientApp { key: format!("{prefix}:{name}"), name: name.to_string(), kind, detail }
    }

    pub fn device(ip: IpAddr) -> Self {
        Self::new(AppKind::Device, &ip.to_canonical().to_string(), None)
    }

    pub fn unknown() -> Self {
        Self::new(AppKind::Unknown, "unknown", None)
    }
}

/// Whether the apps setting lets `app` be intercepted.
pub fn app_allowed(apps: &AppsConfig, app: Option<&ClientApp>) -> bool {
    let listed = |list: &[String], app: &ClientApp| list.iter().any(|p| host_pattern_matches(p, &app.key));
    match (apps.mode, app) {
        (_, None) => true,
        (AppsMode::All, Some(app)) => !listed(&apps.except, app),
        (AppsMode::Only, Some(app)) => listed(&apps.only, app),
    }
}

// ---------- telling apps apart by their executable's path ----------

const SIMULATOR_MARKERS: [&str; 3] = ["/CoreSimulator/Devices/", "/CoreSimulator/Profiles/Runtimes/", "SimulatorRuntime"];

pub fn is_simulator_path(path: &str) -> bool {
    SIMULATOR_MARKERS.iter().any(|m| path.contains(m))
}

/// The outermost `Name.app` in `path`, so an app's helpers and extensions count as the app.
fn outer_app(path: &str) -> Option<&str> {
    path.split('/').find_map(|c| c.strip_suffix(".app")).filter(|n| !n.is_empty())
}

fn exe_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The simulator's UDID, for a process installed on one simulator device.
fn simulator_udid(path: &str) -> Option<&str> {
    let rest = path.split("/CoreSimulator/Devices/").nth(1)?;
    rest.split('/').next().filter(|u| u.len() == 36)
}

/// What the process at `path` is. `responsible` is the path of the app macOS holds responsible
/// for it, which turns a shared helper (WebKit's networking process, `nsurlsessiond`) into the
/// app it works for. `device_name` names a simulator by UDID.
pub fn classify(path: &str, responsible: Option<&str>, device_name: &dyn Fn(&str) -> Option<String>) -> ClientApp {
    let responsible = responsible.filter(|r| *r != path);
    if is_simulator_path(path) {
        let detail = simulator_udid(path).and_then(device_name);
        if let Some(app) = outer_app(path) {
            return ClientApp::new(AppKind::Simulator, app, detail);
        }
        if let Some(r) = responsible.filter(|r| is_simulator_path(r)) {
            if let Some(app) = outer_app(r) {
                return ClientApp::new(AppKind::Simulator, app, simulator_udid(r).and_then(device_name).or(detail));
            }
        }
        return ClientApp::new(AppKind::Simulator, exe_name(path), detail);
    }
    if exe_name(path) == "adb" {
        return ClientApp::new(AppKind::Android, "adb", Some("via adb".into()));
    }
    if let Some(app) = outer_app(path) {
        return ClientApp::new(AppKind::Mac, app, None);
    }
    if let Some(r) = responsible {
        if is_simulator_path(r) || outer_app(r).is_some() {
            return classify(r, None, device_name);
        }
    }
    ClientApp::new(AppKind::Mac, exe_name(path), None)
}

/// A simulator's name ("iPhone 16 Pro"), read from its `device.plist`.
fn simulator_name(udid: &str) -> Option<String> {
    let file = dirs_home()?.join("Library/Developer/CoreSimulator/Devices").join(udid).join("device.plist");
    let text = std::fs::read_to_string(file).ok()?;
    let after = text.split("<key>name</key>").nth(1)?;
    let value = after.split("<string>").nth(1)?.split("</string>").next()?;
    Some(value.trim().to_string()).filter(|v| !v.is_empty())
}

fn dirs_home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").map(std::path::PathBuf::from)
}

// ---------- finding the process behind a local connection ----------

#[cfg(target_os = "macos")]
mod process {
    use libproc::libproc::{
        file_info::{pidfdinfo, ListFDs, ProcFDType},
        net_info::{SocketFDInfo, SocketInfoKind},
        proc_pid::{listpidinfo, pidpath},
    };

    pub fn all_pids() -> Vec<i32> {
        libproc::processes::pids_by_type(libproc::processes::ProcFilter::All).unwrap_or_default().into_iter().filter(|p| *p > 0).map(|p| p as i32).collect()
    }

    /// The local ports of `pid`'s TCP sockets connected to `remote_port`.
    pub fn ports_connected_to(pid: i32, remote_port: u16) -> Vec<u16> {
        let mut max = 1024;
        let fds = loop {
            match listpidinfo::<ListFDs>(pid, max) {
                Ok(fds) if fds.len() == max && max < 65536 => max *= 4,
                Ok(fds) => break fds,
                Err(_) => return vec![],
            }
        };
        fds.iter()
            .filter(|fd| matches!(ProcFDType::from(fd.proc_fdtype), ProcFDType::Socket))
            .filter_map(|fd| pidfdinfo::<SocketFDInfo>(pid, fd.proc_fd).ok())
            .filter(|s| matches!(SocketInfoKind::from(s.psi.soi_kind), SocketInfoKind::Tcp))
            .filter_map(|s| {
                // SAFETY: soi_kind says this union holds TCP socket info.
                let tcp = unsafe { s.psi.soi_proto.pri_tcp };
                let port = |p: i32| u16::from_be(p as u16);
                (port(tcp.tcpsi_ini.insi_fport) == remote_port).then(|| port(tcp.tcpsi_ini.insi_lport))
            })
            .collect()
    }

    pub fn path(pid: i32) -> Option<String> {
        pidpath(pid).ok().filter(|p| !p.is_empty())
    }

    /// The process macOS holds responsible for `pid`: the app a helper or XPC service works for.
    pub fn responsible(pid: i32) -> Option<i32> {
        type Responsible = unsafe extern "C" fn(libc::pid_t) -> libc::pid_t;
        static FUNC: std::sync::OnceLock<Option<Responsible>> = std::sync::OnceLock::new();
        let func = FUNC.get_or_init(|| {
            // SAFETY: looking up a symbol by a NUL-terminated name; a null result means it's missing.
            let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"responsibility_get_pid_responsible_for_pid".as_ptr()) };
            // SAFETY: the symbol, when present, has this signature in every macOS since 10.14.
            (!sym.is_null()).then(|| unsafe { std::mem::transmute::<*mut libc::c_void, Responsible>(sym) })
        });
        // SAFETY: the function only reads its argument.
        func.and_then(|f| Some(unsafe { f(pid) }).filter(|r| *r > 0 && *r != pid))
    }
}

#[cfg(not(target_os = "macos"))]
mod process {
    pub fn all_pids() -> Vec<i32> {
        vec![]
    }
    pub fn ports_connected_to(_pid: i32, _remote_port: u16) -> Vec<u16> {
        vec![]
    }
    pub fn path(_pid: i32) -> Option<String> {
        None
    }
    pub fn responsible(_pid: i32) -> Option<i32> {
        None
    }
}

const PORT_TTL: Duration = Duration::from_secs(10);
const APP_TTL: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Cache {
    /// Client port → owning pid, from the last scans.
    ports: HashMap<u16, (i32, Instant)>,
    /// Pids that owned connections before: scanned first, since apps keep reconnecting.
    recent: Vec<i32>,
    apps: HashMap<i32, (ClientApp, Instant)>,
}

/// Traces local connections to apps. One scan records every connection to the proxy, so a
/// burst of new connections costs one scan, and pids found before are checked first.
#[derive(Default)]
pub struct AppResolver {
    cache: Mutex<Cache>,
}

impl AppResolver {
    pub async fn identify(self: &Arc<Self>, peer: SocketAddr, proxy_port: u16) -> ClientApp {
        let ip = peer.ip().to_canonical();
        if !ip.is_loopback() {
            return ClientApp::device(ip);
        }
        let me = self.clone();
        tokio::task::spawn_blocking(move || me.identify_local(peer.port(), proxy_port)).await.unwrap_or_else(|_| ClientApp::unknown())
    }

    fn identify_local(&self, client_port: u16, proxy_port: u16) -> ClientApp {
        let mut cache = self.cache.lock().unwrap();
        let Some(pid) = find_pid(&mut cache, client_port, proxy_port) else { return ClientApp::unknown() };
        if let Some((app, at)) = cache.apps.get(&pid) {
            if at.elapsed() < APP_TTL {
                return app.clone();
            }
        }
        let Some(path) = process::path(pid) else { return ClientApp::unknown() };
        let responsible = process::responsible(pid).and_then(process::path);
        let app = classify(&path, responsible.as_deref(), &simulator_name);
        cache.apps.insert(pid, (app.clone(), Instant::now()));
        app
    }
}

fn find_pid(cache: &mut Cache, client_port: u16, proxy_port: u16) -> Option<i32> {
    let now = Instant::now();
    cache.ports.retain(|_, (_, at)| now.duration_since(*at) < PORT_TTL);
    if let Some((pid, _)) = cache.ports.get(&client_port) {
        return Some(*pid);
    }
    let scan = |pids: &[i32], cache: &mut Cache| {
        for &pid in pids {
            for port in process::ports_connected_to(pid, proxy_port) {
                cache.ports.insert(port, (pid, now));
            }
        }
        cache.ports.get(&client_port).map(|(pid, _)| *pid)
    };
    let recent = cache.recent.clone();
    let found = scan(&recent, cache).or_else(|| scan(&process::all_pids(), cache))?;
    cache.recent.retain(|p| *p != found);
    cache.recent.insert(0, found);
    cache.recent.truncate(32);
    Some(found)
}

// ---------- every app seen ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppOutcome {
    Intercepted,
    Tunnelled,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    #[serde(flatten)]
    pub app: ClientApp,
    pub first_seen: i64,
    pub last_seen: i64,
    pub intercepted: u64,
    pub tunnelled: u64,
}

/// Every app seen, most recently seen last, so the UI can offer to change which are intercepted.
pub struct AppStore {
    apps: Mutex<IndexMap<String, AppInfo>>,
    limit: usize,
    bus: Bus,
}

impl AppStore {
    pub fn new(limit: usize, bus: Bus) -> Self {
        Self { apps: Mutex::new(IndexMap::new()), limit, bus }
    }

    pub fn see(&self, app: &ClientApp, outcome: AppOutcome) {
        let now = now_ms();
        let info = {
            let mut apps = self.apps.lock().unwrap();
            let mut info = apps.shift_remove(&app.key).unwrap_or(AppInfo { app: app.clone(), first_seen: now, last_seen: now, intercepted: 0, tunnelled: 0 });
            info.app = app.clone();
            info.last_seen = now;
            match outcome {
                AppOutcome::Intercepted => info.intercepted += 1,
                AppOutcome::Tunnelled => info.tunnelled += 1,
            }
            apps.insert(app.key.clone(), info.clone());
            if apps.len() > self.limit {
                apps.shift_remove_index(0);
            }
            info
        };
        emit(&self.bus, Event::AppChanged(info));
    }

    pub fn list(&self) -> Vec<AppInfo> {
        self.apps.lock().unwrap().values().cloned().collect()
    }

    pub fn clear(&self) {
        self.apps.lock().unwrap().clear();
        emit(&self.bus, Event::AppsCleared);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(_: &str) -> Option<String> {
        Some("iPhone 18 Pro".into())
    }

    const SIM_APP: &str = "/Users/a/Library/Developer/CoreSimulator/Devices/F4C58187-53E0-4167-A2B8-EFF8030C7269/data/Containers/Bundle/Application/EC6DC758-BB88-442F-832B-ED97033587EB/Bookings DEV.app/Bookings DEV";
    const SIM_RUNTIME: &str = "/private/var/run/com.apple.security.cryptexd/mnt/com.apple.iPhoneOS.SimulatorRuntime-v24/Library/Developer/CoreSimulator/Profiles/Runtimes/iOS 27.2.simruntime/Contents/Resources/RuntimeRoot";

    #[test]
    fn names_simulator_apps_with_their_device() {
        let app = classify(SIM_APP, None, &named);
        assert_eq!((app.key.as_str(), app.kind, app.detail.as_deref()), ("simulator:Bookings DEV", AppKind::Simulator, Some("iPhone 18 Pro")));
        let ext = SIM_APP.replace("Bookings DEV.app/Bookings DEV", "Bookings DEV.app/PlugIns/Widget.appex/Widget");
        assert_eq!(classify(&ext, None, &named).key, "simulator:Bookings DEV");
        let safari = format!("{SIM_RUNTIME}/Applications/MobileSafari.app/MobileSafari");
        assert_eq!(classify(&safari, None, &named).key, "simulator:MobileSafari");
    }

    #[test]
    fn gives_simulator_helpers_to_the_app_they_work_for() {
        let helper = format!("{SIM_RUNTIME}/usr/libexec/nsurlsessiond");
        assert_eq!(classify(&helper, Some(SIM_APP), &named).key, "simulator:Bookings DEV");
        assert_eq!(classify(&helper, None, &named).key, "simulator:nsurlsessiond");
        assert_eq!(classify(&helper, Some("/sbin/launchd"), &named).key, "simulator:nsurlsessiond");
    }

    #[test]
    fn names_mac_apps_by_their_outermost_bundle() {
        assert_eq!(classify("/Applications/Firefox.app/Contents/MacOS/firefox", None, &named).key, "mac:Firefox");
        let helper = "/Applications/Slack.app/Contents/Frameworks/Slack Helper.app/Contents/MacOS/Slack Helper";
        assert_eq!(classify(helper, None, &named).key, "mac:Slack");
        let webkit = "/System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.Networking.xpc/Contents/MacOS/com.apple.WebKit.Networking";
        assert_eq!(classify(webkit, Some("/Applications/Safari.app/Contents/MacOS/Safari"), &named).key, "mac:Safari");
        assert_eq!(classify("/usr/bin/curl", Some("/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal"), &named).key, "mac:Terminal");
        assert_eq!(classify("/usr/bin/curl", None, &named).key, "mac:curl");
    }

    #[test]
    fn names_adb_and_network_devices() {
        let adb = classify("/Users/a/Library/Android/sdk/platform-tools/adb", None, &named);
        assert_eq!((adb.key.as_str(), adb.kind), ("android:adb", AppKind::Android));
        assert_eq!(ClientApp::device("::ffff:192.168.1.23".parse().unwrap()).key, "device:192.168.1.23");
    }

    #[test]
    fn filters_by_app_only_when_asked() {
        let firefox = classify("/Applications/Firefox.app/Contents/MacOS/firefox", None, &named);
        let sim = classify(SIM_APP, None, &named);
        let all = AppsConfig::default();
        assert!(app_allowed(&all, Some(&firefox)));
        let except = AppsConfig { except: vec!["mac:Firefox".into()], ..AppsConfig::default() };
        assert!(!app_allowed(&except, Some(&firefox)));
        assert!(app_allowed(&except, Some(&sim)));
        let only = AppsConfig { mode: AppsMode::Only, only: vec!["simulator:*".into()], ..AppsConfig::default() };
        assert!(app_allowed(&only, Some(&sim)));
        assert!(!app_allowed(&only, Some(&firefox)));
        assert!(app_allowed(&only, None), "replays have no app");
        let one = AppsConfig { mode: AppsMode::Only, only: vec!["Simulator:Bookings DEV".into()], ..AppsConfig::default() };
        assert!(app_allowed(&one, Some(&sim)), "case doesn't matter");
    }

    #[test]
    fn finds_the_process_behind_a_local_connection() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let client_port = client.local_addr().unwrap().port();
        let mut cache = Cache::default();
        let started = Instant::now();
        assert_eq!(find_pid(&mut cache, client_port, port), Some(std::process::id() as i32));
        let first = started.elapsed();
        let resolver = AppResolver::default();
        let app = resolver.identify_local(client_port, port);
        assert_ne!(app.kind, AppKind::Unknown, "{app:?}");
        let started = Instant::now();
        assert_eq!(resolver.identify_local(client_port, port), app);
        eprintln!("full scan {first:?}, cached {:?}, app {app:?}", started.elapsed());
        assert_eq!(find_pid(&mut cache, 1, port), None);
    }
}

