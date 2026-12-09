//! iOS simulators, and the Mac system proxy they use.
use serde::{Deserialize, Serialize};

use super::exec::{describe, run, run_maybe_as_admin, strings, AdminRunner, SystemRunner};
use crate::paths::proxy_backup_path;

#[derive(Clone, Debug, Serialize)]
pub struct Simulator {
    pub udid: String,
    pub name: String,
    pub runtime: String,
}

/// `com.apple.CoreSimulator.SimRuntime.iOS-27-2` → `iOS 27.2`.
fn runtime_name(id: &str) -> String {
    let name = id.trim_start_matches("com.apple.CoreSimulator.SimRuntime.").replace('-', " ");
    let re = regex::Regex::new(r" (\d+) (\d+)$").unwrap();
    re.replace(&name, " $1.$2").into_owned()
}

pub async fn list_booted_simulators() -> Result<Vec<Simulator>, String> {
    let out = run("xcrun", &strings(&["simctl", "list", "devices", "booted", "-j"])).await?;
    let json: serde_json::Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    let mut sims = vec![];
    if let Some(devices) = json.get("devices").and_then(|d| d.as_object()) {
        for (runtime, list) in devices {
            for d in list.as_array().into_iter().flatten() {
                sims.push(Simulator {
                    udid: d["udid"].as_str().unwrap_or_default().into(),
                    name: d["name"].as_str().unwrap_or_default().into(),
                    runtime: runtime_name(runtime),
                });
            }
        }
    }
    Ok(sims)
}

pub async fn install_ca_on_simulator(udid: &str, cert_path: &str) -> Result<String, String> {
    let args = strings(&["simctl", "keychain", udid, "add-root-cert", cert_path]);
    run("xcrun", &args).await?;
    Ok(describe("xcrun", &args))
}

// ---------- Mac system proxy (the iOS simulator uses it) ----------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ProxySetting {
    pub enabled: bool,
    pub server: String,
    pub port: u16,
}

#[derive(Serialize, Deserialize)]
struct Backup {
    service: String,
    web: ProxySetting,
    secure: ProxySetting,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemProxyStatus {
    pub service: String,
    pub enabled: bool,
    pub web: ProxySetting,
    pub secure: ProxySetting,
    pub has_backup: bool,
}

/// The network service (e.g. "Wi-Fi") behind the default route.
pub async fn active_network_service() -> Result<String, String> {
    let route = run("route", &strings(&["-n", "get", "default"])).await?;
    let device = regex::Regex::new(r"interface:\s*(\S+)").unwrap().captures(&route).map(|c| c[1].to_string());
    let order = run("networksetup", &strings(&["-listnetworkserviceorder"])).await?;
    let re = regex::Regex::new(r"(?m)^\(\d+\)\s*(.+)\n\(Hardware Port: .*?, Device: (\S*)\)").unwrap();
    for c in re.captures_iter(&order) {
        if Some(&c[2]) == device.as_deref() {
            return Ok(c[1].trim_start_matches('*').trim().to_string());
        }
    }
    Err(format!("No network service found for interface {}", device.unwrap_or_else(|| "(none)".into())))
}

pub fn parse_proxy_setting(out: &str) -> ProxySetting {
    let field = |name: &str| {
        out.lines().find_map(|l| l.strip_prefix(name).map(|v| v.trim().to_string())).unwrap_or_default()
    };
    ProxySetting { enabled: field("Enabled:") == "Yes", server: field("Server:"), port: field("Port:").parse().unwrap_or(0) }
}

async fn get_proxy(service: &str, kind: &str) -> Result<ProxySetting, String> {
    let out = run("networksetup", &[format!("-get{kind}proxy"), service.to_string()]).await?;
    Ok(parse_proxy_setting(&out))
}

fn points_at(p: &ProxySetting, port: u16) -> bool {
    p.enabled && (p.server == "127.0.0.1" || p.server == "localhost") && p.port == port
}

pub async fn system_proxy_status(port: u16) -> Result<SystemProxyStatus, String> {
    let service = active_network_service().await?;
    let (web, secure) = tokio::try_join!(get_proxy(&service, "web"), get_proxy(&service, "secureweb"))?;
    Ok(SystemProxyStatus { enabled: points_at(&web, port) && points_at(&secure, port), has_backup: proxy_backup_path().exists(), service, web, secure })
}

const NETWORKSETUP: &str = "/usr/sbin/networksetup";
const ENABLE_PROMPT: &str = "sim-proxy wants to point this Mac's web proxy at itself, so the iOS Simulator's traffic can be inspected.";
const RESTORE_PROMPT: &str = "sim-proxy wants to put your previous web proxy settings back.";

/// Point the Mac's HTTP and HTTPS proxy at sim-proxy, saving the previous settings first.
pub async fn enable_system_proxy(port: u16) -> Result<Vec<String>, String> {
    enable_system_proxy_with(port, &SystemRunner).await
}

pub async fn enable_system_proxy_with(port: u16, runner: &impl AdminRunner) -> Result<Vec<String>, String> {
    let service = active_network_service().await?;
    let created_backup = !proxy_backup_path().exists();
    if created_backup {
        let backup = Backup { web: get_proxy(&service, "web").await?, secure: get_proxy(&service, "secureweb").await?, service: service.clone() };
        std::fs::write(proxy_backup_path(), serde_json::to_string_pretty(&backup).unwrap()).map_err(|e| e.to_string())?;
    }
    let arg_lists: Vec<Vec<String>> =
        ["web", "secureweb"].iter().map(|k| vec![format!("-set{k}proxy"), service.clone(), "127.0.0.1".into(), port.to_string()]).collect();
    match run_maybe_as_admin("networksetup", NETWORKSETUP, &arg_lists, ENABLE_PROMPT, runner).await {
        Ok((commands, _)) => Ok(commands),
        Err(e) => {
            // Nothing changed, so a backup made just now would only confuse the next restore.
            if created_backup {
                let _ = std::fs::remove_file(proxy_backup_path());
            }
            Err(e)
        }
    }
}

/// Put back the proxy settings saved by `enable_system_proxy`. Safe to call when nothing was saved.
pub async fn restore_system_proxy() -> Result<Vec<String>, String> {
    restore_system_proxy_with(&SystemRunner).await
}

pub async fn restore_system_proxy_with(runner: &impl AdminRunner) -> Result<Vec<String>, String> {
    let Ok(saved) = std::fs::read_to_string(proxy_backup_path()) else { return Ok(vec![]) };
    let backup: Backup = serde_json::from_str(&saved).map_err(|e| format!("The saved proxy settings are unreadable: {e}"))?;
    let mut arg_lists = vec![];
    for (kind, prev) in [("web", &backup.web), ("secureweb", &backup.secure)] {
        if !prev.server.is_empty() {
            arg_lists.push(vec![format!("-set{kind}proxy"), backup.service.clone(), prev.server.clone(), prev.port.to_string()]);
        }
        if !prev.enabled {
            arg_lists.push(vec![format!("-set{kind}proxystate"), backup.service.clone(), "off".into()]);
        }
    }
    // On failure (e.g. a cancelled password prompt) the backup stays, so `sim-proxy restore` can retry.
    let (commands, _) = run_maybe_as_admin("networksetup", NETWORKSETUP, &arg_lists, RESTORE_PROMPT, runner).await?;
    let _ = std::fs::remove_file(proxy_backup_path());
    Ok(commands)
}

/// Put the Mac proxy back if it still points at `port` and a backup exists. Safe to call twice.
pub async fn restore_if_ours(port: u16) -> Result<Vec<String>, String> {
    match system_proxy_status(port).await {
        Ok(s) if s.enabled && s.has_backup => restore_system_proxy().await,
        _ => Ok(vec![]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_runtimes_and_reads_proxy_settings() {
        assert_eq!(runtime_name("com.apple.CoreSimulator.SimRuntime.iOS-27-2"), "iOS 27.2");
        let p = parse_proxy_setting("Enabled: Yes\nServer: 127.0.0.1\nPort: 8080\nAuthenticated Proxy Enabled: 0");
        assert_eq!(p, ProxySetting { enabled: true, server: "127.0.0.1".into(), port: 8080 });
        assert!(points_at(&p, 8080) && !points_at(&p, 9090));
    }
}
