//! Android emulators and devices, through adb.
use std::path::PathBuf;

use serde::Serialize;

use super::exec::{describe, run, strings};
use crate::paths::user_home;

#[derive(Clone, Debug, Serialize)]
pub struct AndroidDevice {
    pub serial: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub emulator: bool,
}

fn adb_path() -> String {
    let roots = [std::env::var_os("ANDROID_HOME").map(PathBuf::from), std::env::var_os("ANDROID_SDK_ROOT").map(PathBuf::from), Some(user_home().join("Library/Android/sdk"))];
    roots
        .into_iter()
        .flatten()
        .map(|r| r.join("platform-tools/adb"))
        .find(|p| p.exists())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "adb".into())
}

async fn adb(serial: Option<&str>, args: &[String], log: Option<&mut Vec<String>>) -> Result<String, String> {
    let full: Vec<String> = match serial {
        Some(s) => [vec!["-s".to_string(), s.to_string()], args.to_vec()].concat(),
        None => args.to_vec(),
    };
    let out = run(&adb_path(), &full).await?;
    if let Some(log) = log {
        log.push(describe("adb", &full));
    }
    Ok(out)
}

pub async fn list_android_devices() -> Vec<AndroidDevice> {
    let Ok(out) = adb(None, &strings(&["devices", "-l"]), None).await else { return vec![] };
    out.lines()
        .skip(1)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|line| {
            let mut parts = line.split_whitespace();
            let serial = parts.next().unwrap_or_default().to_string();
            let state = parts.next().unwrap_or_default().to_string();
            let model = line.split_whitespace().find_map(|p| p.strip_prefix("model:")).map(|m| m.replace('_', " "));
            AndroidDevice { emulator: serial.starts_with("emulator-"), serial, state, model }
        })
        .collect()
}

pub async fn android_proxy(serial: &str) -> Option<String> {
    let value = adb(Some(serial), &strings(&["shell", "settings", "get", "global", "http_proxy"]), None).await.ok()?;
    (!value.is_empty() && value != "null" && value != ":0").then_some(value)
}

/// Route the device's traffic to sim-proxy through `adb reverse`, so 127.0.0.1 on the device is the Mac.
pub async fn set_android_proxy(serial: &str, port: u16) -> Result<Vec<String>, String> {
    let mut log = vec![];
    adb(Some(serial), &strings(&["reverse", &format!("tcp:{port}"), &format!("tcp:{port}")]), Some(&mut log)).await?;
    adb(Some(serial), &strings(&["shell", "settings", "put", "global", "http_proxy", &format!("127.0.0.1:{port}")]), Some(&mut log)).await?;
    Ok(log)
}

pub async fn clear_android_proxy(serial: &str, port: u16) -> Result<Vec<String>, String> {
    let mut log = vec![];
    adb(Some(serial), &strings(&["shell", "settings", "put", "global", "http_proxy", ":0"]), Some(&mut log)).await?;
    let _ = adb(Some(serial), &strings(&["reverse", "--remove", &format!("tcp:{port}")]), Some(&mut log)).await;
    Ok(log)
}

/// Copy the CA to Downloads and open Security settings, where the user installs it as a CA certificate.
pub async fn push_ca_to_android(serial: &str, cert_path: &str) -> Result<Vec<String>, String> {
    let mut log = vec![];
    adb(Some(serial), &strings(&["push", cert_path, "/sdcard/Download/sim-proxy-ca.crt"]), Some(&mut log)).await?;
    adb(Some(serial), &strings(&["shell", "am", "start", "-a", "android.settings.SECURITY_SETTINGS"]), Some(&mut log)).await?;
    Ok(log)
}
