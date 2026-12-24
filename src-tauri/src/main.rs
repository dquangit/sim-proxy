// Desktop app: the same proxy and UI server as the `sim-proxy` command, in a window with a menu
// bar icon. Run with a command (`start`, `restore`, `ca`) it is the command-line tool instead.
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use sim_proxy_core::{
    config::save_config,
    devices::ios,
    events::{emit, Event},
    server::{self, Server, ServerOptions, StartError},
};
use tauri::{
    image::Image,
    menu::{AboutMetadata, CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu},
    tray::TrayIconBuilder,
    webview::{DownloadEvent, NewWindowResponse, PageLoadEvent},
    AppHandle, LogicalPosition, LogicalSize, Manager, RunEvent, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent, Wry,
};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt as _};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::broadcast::error::RecvError;

/// Run as the command-line tool when given one of its commands.
const CLI_COMMANDS: &[&str] = &["start", "restore", "ca", "--help", "-h"];
const WINDOW: &str = "main";
const TRAY: &str = "main";
/// Room left around a new window, so its edges never sit on the screen border.
const MARGIN: f64 = 0.9;

fn env_port(name: &str, default: u16) -> u16 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).filter(|p| *p != 0).unwrap_or(default)
}

/// Overridable for running next to the command-line version, e.g. SIM_PROXY_PORT=18080.
fn proxy_port() -> u16 {
    env_port("SIM_PROXY_PORT", 8080)
}
fn ui_port() -> u16 {
    env_port("SIM_PROXY_UI_PORT", 8899)
}

struct AppState {
    server: Server,
    mac_proxy_on: AtomicBool,
    /// What the tray menu last showed, to rebuild it only when something changed.
    shown_displays: AtomicUsize,
    quitting: AtomicBool,
    cleaned_up: AtomicBool,
}

fn state(app: &AppHandle) -> Option<Arc<AppState>> {
    app.try_state::<Arc<AppState>>().map(|s| s.inner().clone())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| CLI_COMMANDS.contains(&a.as_str())) {
        std::process::exit(sim_proxy_core::cli::main(args));
    }
    run_app();
}

fn run_app() {
    let app = tauri::Builder::default()
        // First, so a second launch just brings this one forward.
        .plugin(tauri_plugin_single_instance::init(|app, _, _| show_window(app, None)))
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(tauri_plugin_window_state::StateFlags::all() - tauri_plugin_window_state::StateFlags::VISIBLE)
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, None))
        .menu(app_menu)
        .on_menu_event(on_menu)
        .setup(|app| {
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move { startup(handle).await });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("sim-proxy could not start");

    app.run(|app, event| match event {
        // The dock icon reopens the window.
        RunEvent::Reopen { .. } => show_window(app, None),
        RunEvent::ExitRequested { api, .. } => {
            // Put the Mac proxy back and stop first; `quit` exits again once done.
            if state(app).is_some_and(|s| !s.cleaned_up.load(Ordering::SeqCst)) {
                api.prevent_exit();
                quit(app);
            }
        }
        // A quit macOS starts (Dock → Quit, logout, restart, Activity Monitor) skips ExitRequested
        // and ends the process right after this event, so restore here, before returning.
        RunEvent::Exit => restore_before_exit(app),
        _ => {}
    });
}

/// Put the Mac proxy back on the way out, blocking until done, unless `quit` already has.
fn restore_before_exit(app: &AppHandle) {
    let Some(s) = state(app) else { return };
    if s.cleaned_up.load(Ordering::SeqCst) {
        return;
    }
    tauri::async_runtime::block_on(async {
        if s.quitting.swap(true, Ordering::SeqCst) {
            // `quit` is already restoring, perhaps behind a password dialog: let it finish.
            for _ in 0..600 {
                if s.cleaned_up.load(Ordering::SeqCst) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            return;
        }
        if let Err(e) = ios::restore_if_ours(s.server.proxy.port()).await {
            eprintln!("[sim-proxy] could not restore the Mac proxy: {e}. Run `sim-proxy restore`.");
        }
        s.server.stop();
        s.cleaned_up.store(true, Ordering::SeqCst);
    });
}

// ---------- start and quit ----------

async fn startup(app: AppHandle) {
    let Some(server) = start_or_ask(&app).await else {
        app.exit(0);
        return;
    };

    // A crash while the Mac proxy was on leaves it pointing at a dead port. We now own the port,
    // so a Mac proxy that points here with a saved backup is left over: put it back.
    if server.proxy.port() == proxy_port() {
        if let Ok(restored) = ios::restore_if_ours(server.proxy.port()).await {
            if !restored.is_empty() {
                notify(&app, "Mac proxy restored", "sim-proxy last quit while the Mac proxy pointed at it. Your previous settings are back.");
            }
        }
    }

    let s = Arc::new(AppState {
        server,
        mac_proxy_on: AtomicBool::new(false),
        shown_displays: AtomicUsize::new(0),
        quitting: AtomicBool::new(false),
        cleaned_up: AtomicBool::new(false),
    });
    app.manage(s.clone());
    if let Err(e) = create_tray(&app) {
        eprintln!("[sim-proxy] could not create the menu bar icon: {e}");
    }
    show_window(&app, None);

    // Paused requests and settings changes show in the menu bar, and a pause brings the window forward.
    let mut rx = s.server.proxy.bus.subscribe();
    let a = app.clone();
    tauri::async_runtime::spawn(async move {
        // Pauses the window already came forward for, so one left waiting doesn't do it again.
        let mut shown: HashSet<String> = HashSet::new();
        loop {
            match rx.recv().await {
                Ok(Event::BreakpointAdded(p)) => {
                    update_tray(&a);
                    if shown.insert(p.id.clone()) {
                        show_paused(&a, &p.id);
                    }
                }
                Ok(Event::BreakpointRemoved { id }) => {
                    shown.remove(&id);
                    update_tray(&a);
                }
                Ok(Event::Config(_)) => update_tray(&a),
                Ok(_) => {}
                // A burst of traffic can push out events unread, a pause among them: skip the
                // rest and look at what is paused now.
                Err(RecvError::Lagged(_)) => {
                    rx = rx.resubscribe();
                    update_tray(&a);
                    let paused = s.server.proxy.breakpoints.list();
                    if let Some(p) = paused.iter().find(|p| !shown.contains(&p.id)) {
                        show_paused(&a, &p.id);
                    }
                    shown = paused.into_iter().map(|p| p.id).collect();
                }
                Err(RecvError::Closed) => break,
            }
        }
    });
    // The Setup tab can change the Mac proxy too, and screens come and go: keep the menu in step.
    let a = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            refresh(&a).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
    let a = app.clone();
    tauri::async_runtime::spawn(async move {
        use tokio::signal::unix::{signal, SignalKind};
        let (Ok(mut int), Ok(mut term)) = (signal(SignalKind::interrupt()), signal(SignalKind::terminate())) else { return };
        tokio::select! {
            _ = int.recv() => {}
            _ = term.recv() => {}
        }
        quit(&a);
    });
}

/// Start on the usual port; if it's taken (usually by the command-line version), ask what to do.
async fn start_or_ask(app: &AppHandle) -> Option<Server> {
    let mut port = proxy_port();
    loop {
        match server::start(ServerOptions { port, ui_port: ui_port(), ui_port_fallback: true }).await {
            Ok(s) => return Some(s),
            Err(StartError::PortInUse(_)) => {
                let detail = format!(
                    "Another sim-proxy is probably running, for example the command-line version. Quit it and choose Retry.\n\n\
                     Or start on a free port. Devices already set up for port {} would then need setting up again.",
                    proxy_port()
                );
                let a = app.clone();
                let choice = tokio::task::spawn_blocking(move || {
                    a.dialog()
                        .message(detail)
                        .title(format!("Port {port} is already in use"))
                        .kind(MessageDialogKind::Warning)
                        .buttons(MessageDialogButtons::YesNoCancelCustom("Retry".into(), "Use a free port".into(), "Quit".into()))
                        .blocking_show_with_result()
                })
                .await
                .ok()?;
                match choice {
                    MessageDialogResult::Custom(c) if c == "Retry" => {}
                    MessageDialogResult::Custom(c) if c == "Use a free port" => port = 0,
                    MessageDialogResult::Yes => {}
                    MessageDialogResult::No => port = 0,
                    _ => return None,
                }
            }
            Err(e) => {
                let a = app.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    a.dialog().message(e.to_string()).title("sim-proxy could not start").kind(MessageDialogKind::Error).blocking_show()
                })
                .await;
                return None;
            }
        }
    }
}

const TRY_AGAIN: &str = "Try Again";
const KEEP_RUNNING: &str = "Keep Running";
const QUIT_ANYWAY: &str = "Quit Anyway";

/// Put the Mac proxy back if it still points at us, stop, and exit. Safe to call more than once.
fn quit(app: &AppHandle) {
    let Some(s) = state(app) else {
        app.exit(0);
        return;
    };
    if s.quitting.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // The restore can fail, e.g. when the administrator password dialog is cancelled. Quitting
        // then would leave the Mac pointing at a proxy that is gone, with no internet.
        while let Err(e) = ios::restore_if_ours(s.server.proxy.port()).await {
            let a = app.clone();
            let choice = tokio::task::spawn_blocking(move || {
                a.dialog()
                    .message(format!(
                        "The Mac still sends its web traffic to sim-proxy. If sim-proxy quits now, this Mac has no internet \
                         until the proxy is turned off (`sim-proxy restore`, or System Settings → Network → Details → Proxies).\n\n{e}"
                    ))
                    .title("Could not restore the Mac proxy")
                    .kind(MessageDialogKind::Warning)
                    .buttons(MessageDialogButtons::YesNoCancelCustom(TRY_AGAIN.into(), KEEP_RUNNING.into(), QUIT_ANYWAY.into()))
                    .blocking_show_with_result()
            })
            .await;
            match choice {
                Ok(MessageDialogResult::Yes) => continue,
                Ok(MessageDialogResult::Custom(c)) if c == TRY_AGAIN => continue,
                Ok(MessageDialogResult::No) => {
                    s.quitting.store(false, Ordering::SeqCst);
                    return;
                }
                Ok(MessageDialogResult::Custom(c)) if c == KEEP_RUNNING => {
                    s.quitting.store(false, Ordering::SeqCst);
                    return;
                }
                _ => break,
            }
        }
        s.server.stop();
        s.cleaned_up.store(true, Ordering::SeqCst);
        app.exit(0);
    });
}

// ---------- window ----------

fn open_external(url: &str) {
    let _ = std::process::Command::new("open").arg(url).spawn();
}

/// A size that fits the screen under the pointer, leaving room to grab the edges.
fn initial_size(app: &AppHandle) -> (f64, f64) {
    let monitor = app
        .cursor_position()
        .ok()
        .and_then(|p| app.monitor_from_point(p.x, p.y).ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    let Some(m) = monitor else { return (1440.0, 900.0) };
    let scale = m.scale_factor();
    let area = m.work_area().size;
    ((area.width as f64 / scale * MARGIN).min(1440.0), (area.height as f64 / scale * MARGIN).min(900.0))
}

fn show_window(app: &AppHandle, tab: Option<&str>) {
    let Some(s) = state(app) else { return };
    #[cfg(target_os = "macos")]
    let _ = app.set_activation_policy(tauri::ActivationPolicy::Regular);
    if let Some(w) = app.get_webview_window(WINDOW) {
        if let Some(tab) = tab {
            let _ = w.eval(format!("location.hash = {}", serde_json::to_string(tab).unwrap()));
        }
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let origin = s.server.url.clone();
    let url = format!("{}/{}", origin, tab.map(|t| format!("#{t}")).unwrap_or_default());
    let (width, height) = initial_size(app);
    let built = WebviewWindowBuilder::new(app, WINDOW, WebviewUrl::External(url.parse().expect("server URL")))
        .title("sim-proxy")
        .inner_size(width, height)
        .min_inner_size(900.0, 520.0)
        .center()
        .visible(false)
        // Links that leave the UI open in the browser.
        .on_navigation(move |u| {
            let ours = u.as_str().starts_with(&origin);
            if !ours {
                open_external(u.as_str());
            }
            ours
        })
        .on_new_window(|u, _| {
            open_external(u.as_str());
            NewWindowResponse::Deny
        })
        .on_download(on_download)
        // Shown once the UI has loaded, so it doesn't flash an empty window.
        .on_page_load(|w, payload| {
            if payload.event() == PageLoadEvent::Finished && !w.is_visible().unwrap_or(true) {
                let _ = w.show();
                let _ = w.set_focus();
            }
        })
        .build();
    match built {
        Ok(w) => {
            let handle = app.clone();
            let win = w.clone();
            // Closing the window keeps sim-proxy running in the menu bar, like other proxy tools.
            w.on_window_event(move |event| {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = win.hide();
                    #[cfg(target_os = "macos")]
                    let _ = handle.set_activation_policy(tauri::ActivationPolicy::Accessory);
                }
            });
        }
        Err(e) => eprintln!("[sim-proxy] could not open the window: {e}"),
    }
}

/// Bring the window forward on this pause, unless it already is: then leave the tab and selection alone.
fn show_paused(app: &AppHandle, id: &str) {
    if app.get_webview_window(WINDOW).is_some_and(|w| w.is_focused().unwrap_or(false)) {
        return;
    }
    show_window(app, Some(&format!("breakpoints/{id}")));
}

/// Downloads (HAR export, the CA) go to ~/Downloads, without replacing a file already there.
fn on_download(_: tauri::Webview<Wry>, event: DownloadEvent<'_>) -> bool {
    if let DownloadEvent::Requested { url, destination } = event {
        let name = destination
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .or_else(|| url.path_segments().and_then(|mut s| s.next_back()).map(str::to_string))
            .unwrap_or_else(|| "download".into());
        let dir = sim_proxy_core::paths::user_home().join("Downloads");
        *destination = unique_path(&dir, &name);
    }
    true
}

fn unique_path(dir: &std::path::Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    (1..).map(|i| dir.join(format!("{stem} ({i}){ext}"))).find(|p| !p.exists()).expect("a free name")
}

/// Move the window to the next screen, fitted and centred. Dragging a window across screens can
/// fail on some macOS versions; this always works.
fn move_to_next_display(win: &WebviewWindow) {
    let Ok(mut monitors) = win.available_monitors() else { return };
    if monitors.len() < 2 {
        return;
    }
    monitors.sort_by_key(|m| (m.position().x, m.position().y));
    let current = win.current_monitor().ok().flatten();
    let index = current.and_then(|c| monitors.iter().position(|m| m.position() == c.position() && m.size() == c.size())).unwrap_or(0);
    let next = &monitors[(index + 1) % monitors.len()];
    if win.is_fullscreen().unwrap_or(false) {
        let _ = win.set_fullscreen(false);
    }
    let maximized = win.is_maximized().unwrap_or(false);
    if maximized {
        let _ = win.unmaximize();
    }
    let scale = win.scale_factor().unwrap_or(1.0);
    let size = win.outer_size().map(|s| s.to_logical::<f64>(scale)).unwrap_or(LogicalSize::new(1200.0, 800.0));
    let ns = next.scale_factor();
    let area = next.work_area();
    let (ax, ay) = (area.position.x as f64 / ns, area.position.y as f64 / ns);
    let (aw, ah) = (area.size.width as f64 / ns, area.size.height as f64 / ns);
    let width = if size.width > aw { aw * MARGIN } else { size.width };
    let height = if size.height > ah { ah * MARGIN } else { size.height };
    let _ = win.set_size(LogicalSize::new(width, height));
    let _ = win.set_position(LogicalPosition::new(ax + (aw - width) / 2.0, ay + (ah - height) / 2.0));
    if maximized {
        let _ = win.maximize();
    }
}

fn move_window_to_other_screen(app: &AppHandle) {
    show_window(app, None);
    if let Some(w) = app.get_webview_window(WINDOW) {
        move_to_next_display(&w);
    }
}

// ---------- menus ----------

/// The standard menus, plus a way to move the window between screens without dragging it.
fn app_menu(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let sep = || PredefinedMenuItem::separator(app);
    let about = AboutMetadata {
        name: Some("sim-proxy".into()),
        version: Some(app.package_info().version.to_string()),
        comments: Some("Inspect and edit simulator, emulator and phone traffic.".into()),
        ..Default::default()
    };
    let app_menu = Submenu::with_items(
        app,
        "sim-proxy",
        true,
        &[
            &PredefinedMenuItem::about(app, Some("About sim-proxy"), Some(about))?,
            &sep()?,
            &PredefinedMenuItem::services(app, None)?,
            &sep()?,
            &PredefinedMenuItem::hide(app, None)?,
            &PredefinedMenuItem::hide_others(app, None)?,
            &PredefinedMenuItem::show_all(app, None)?,
            &sep()?,
            &MenuItem::with_id(app, "quit", "Quit sim-proxy", true, Some("CmdOrCtrl+Q"))?,
        ],
    )?;
    let edit = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(app, None)?,
            &PredefinedMenuItem::redo(app, None)?,
            &sep()?,
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &PredefinedMenuItem::select_all(app, None)?,
        ],
    )?;
    let view = Submenu::with_items(
        app,
        "View",
        true,
        &[&MenuItem::with_id(app, "reload", "Reload", true, Some("CmdOrCtrl+R"))?, &sep()?, &PredefinedMenuItem::fullscreen(app, None)?],
    )?;
    let window = Submenu::with_items(
        app,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(app, None)?,
            &PredefinedMenuItem::maximize(app, Some("Zoom"))?,
            &sep()?,
            &MenuItem::with_id(app, "move-screen", "Move to Other Screen", true, Some("Ctrl+Alt+Cmd+Right"))?,
            &sep()?,
            &PredefinedMenuItem::close_window(app, None)?,
        ],
    )?;
    Menu::with_items(app, &[&app_menu, &edit, &view, &window])
}

fn tray_menu(app: &AppHandle, s: &AppState) -> tauri::Result<Menu<Wry>> {
    let proxy = &s.server.proxy;
    let paused = proxy.breakpoints.list().len();
    let displays = app.available_monitors().map(|m| m.len()).unwrap_or(1);
    let autostart = app.autolaunch().is_enabled().unwrap_or(false);
    let sep = || PredefinedMenuItem::separator(app);
    let paused_label = match paused {
        0 => "No paused requests".to_string(),
        1 => "1 paused request…".to_string(),
        n => format!("{n} paused requests…"),
    };
    Menu::with_items(
        app,
        &[
            &MenuItem::with_id(app, "port", format!("Proxy on 127.0.0.1:{}", proxy.port()), false, None::<&str>)?,
            &CheckMenuItem::with_id(app, "mac-proxy", "Route the Mac (and iOS Simulator) through sim-proxy", true, s.mac_proxy_on.load(Ordering::SeqCst), None::<&str>)?,
            &CheckMenuItem::with_id(app, "no-cache", "Disable cache", true, proxy.config().no_cache, None::<&str>)?,
            &sep()?,
            &MenuItem::with_id(app, "paused", paused_label, paused > 0, None::<&str>)?,
            &MenuItem::with_id(app, "resume-all", "Resume all", paused > 0, None::<&str>)?,
            &MenuItem::with_id(app, "clear", "Clear traffic", true, None::<&str>)?,
            &sep()?,
            &MenuItem::with_id(app, "open", "Open sim-proxy", true, Some("CmdOrCtrl+O"))?,
            &MenuItem::with_id(app, "move-screen", "Move Window to Other Screen", displays > 1, None::<&str>)?,
            &MenuItem::with_id(app, "browser", "Open in browser", true, None::<&str>)?,
            // Only an installed app can start at login; a development build would register the wrong path.
            &CheckMenuItem::with_id(app, "autostart", "Start at login", !cfg!(debug_assertions), autostart, None::<&str>)?,
            &sep()?,
            &MenuItem::with_id(app, "quit", "Quit sim-proxy", true, Some("CmdOrCtrl+Q"))?,
        ],
    )
}

fn create_tray(app: &AppHandle) -> tauri::Result<()> {
    let s = state(app).expect("started");
    let icon = Image::from_bytes(include_bytes!("../../assets/trayTemplate@2x.png"))?;
    TrayIconBuilder::with_id(TRAY)
        .icon_templated(icon)
        .tooltip(format!("sim-proxy on 127.0.0.1:{}", s.server.proxy.port()))
        .menu(&tray_menu(app, &s)?)
        .show_menu_on_left_click(true)
        .build(app)?;
    Ok(())
}

fn update_tray(app: &AppHandle) {
    let (Some(s), Some(tray)) = (state(app), app.tray_by_id(TRAY)) else { return };
    let paused = s.server.proxy.breakpoints.list().len();
    let _ = tray.set_title(if paused > 0 { Some(format!(" {paused}")) } else { None });
    let tip = if paused > 0 { format!("sim-proxy: {paused} paused") } else { format!("sim-proxy on 127.0.0.1:{}", s.server.proxy.port()) };
    let _ = tray.set_tooltip(Some(tip));
    if let Ok(menu) = tray_menu(app, &s) {
        let _ = tray.set_menu(Some(menu));
    }
}

/// Check the Mac proxy and the screens; rebuild the menu only if either changed.
async fn refresh(app: &AppHandle) {
    let Some(s) = state(app) else { return };
    let on = ios::system_proxy_status(s.server.proxy.port()).await.map(|st| st.enabled).unwrap_or(false);
    let displays = app.available_monitors().map(|m| m.len()).unwrap_or(1);
    let changed = s.mac_proxy_on.swap(on, Ordering::SeqCst) != on;
    if changed | (s.shown_displays.swap(displays, Ordering::SeqCst) != displays) {
        update_tray(app);
    }
}

fn on_menu(app: &AppHandle, event: MenuEvent) {
    let Some(s) = state(app) else {
        if event.id().as_ref() == "quit" {
            app.exit(0);
        }
        return;
    };
    let proxy = s.server.proxy.clone();
    match event.id().as_ref() {
        "quit" => quit(app),
        "open" => show_window(app, None),
        "reload" => {
            if let Some(w) = app.get_webview_window(WINDOW) {
                let _ = w.eval("location.reload()");
            }
        }
        "move-screen" => move_window_to_other_screen(app),
        "paused" => show_window(app, Some("breakpoints")),
        "resume-all" => proxy.breakpoints.resume_all(),
        "clear" => proxy.flows.clear(),
        "browser" => open_external(&s.server.url),
        "no-cache" => {
            // Saved, and announced so every open UI updates.
            let mut config = proxy.config();
            config.no_cache = !config.no_cache;
            if let Err(e) = save_config(&config) {
                error_dialog(app, "Could not change Disable cache", &e.to_string());
            }
            proxy.set_config(config.clone());
            emit(&proxy.bus, Event::Config(config));
        }
        "mac-proxy" => {
            let app = app.clone();
            let on = !s.mac_proxy_on.load(Ordering::SeqCst);
            tauri::async_runtime::spawn(async move {
                let result = if on { ios::enable_system_proxy(proxy.port()).await } else { ios::restore_system_proxy().await };
                if let Err(e) = result {
                    error_dialog(&app, "Could not change the Mac proxy", &e);
                }
                s.mac_proxy_on.store(!on, Ordering::SeqCst);
                refresh(&app).await;
                update_tray(&app);
            });
        }
        "autostart" => {
            let launcher = app.autolaunch();
            let result = if launcher.is_enabled().unwrap_or(false) { launcher.disable() } else { launcher.enable() };
            if let Err(e) = result {
                error_dialog(app, "Could not change Start at login", &e.to_string());
            }
            update_tray(app);
        }
        _ => {}
    }
}

fn error_dialog(app: &AppHandle, title: &str, message: &str) {
    app.dialog().message(message).title(title).kind(MessageDialogKind::Error).show(|_| {});
}

// ---------- notifications ----------

fn notify(app: &AppHandle, title: &str, body: &str) {
    let _ = app.notification().builder().title(title).body(body).show();
}
