//! Running device and system commands, without a shell, and asking for an administrator
//! password when macOS refuses a network change.
use std::{future::Future, time::Duration};

use tokio::process::Command;

/// Run a command; returns trimmed stdout. Errors include stderr.
pub async fn run(cmd: &str, args: &[String]) -> Result<String, String> {
    run_with_timeout(cmd, args, Duration::from_secs(30)).await
}

async fn run_with_timeout(cmd: &str, args: &[String], timeout: Duration) -> Result<String, String> {
    let fail = |detail: String| format!("{cmd} {} failed: {}", args.join(" "), detail.trim());
    let child = Command::new(cmd).args(args).kill_on_drop(true).output();
    let out = match tokio::time::timeout(timeout, child).await {
        Err(_) => return Err(fail("timed out".into())),
        Ok(Err(e)) => return Err(fail(e.to_string())),
        Ok(Ok(out)) => out,
    };
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let detail = if stderr.trim().is_empty() { String::from_utf8_lossy(&out.stdout).into_owned() } else { stderr };
        Err(fail(if detail.trim().is_empty() { format!("exit status {}", out.status) } else { detail }))
    }
}

/// The command line shown in the UI next to each action.
pub fn describe(cmd: &str, args: &[String]) -> String {
    std::iter::once(cmd.to_string())
        .chain(args.iter().map(|a| if a.contains([' ', '\t', '"', '\'']) { serde_json::to_string(a).unwrap() } else { a.clone() }))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

/// macOS refuses network changes from non-admin accounts, or from any account when
/// "Require an administrator password to access system-wide settings" is on.
pub fn needs_admin(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    e.contains("requires admin privileges") || e.contains("must be run as root") || e.contains("not authorized") || e.contains("not authorised")
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn apple_script_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// One shell line running every command in order, each argument quoted.
pub fn shell_command(cmd_path: &str, arg_lists: &[Vec<String>]) -> String {
    arg_lists
        .iter()
        .map(|args| std::iter::once(cmd_path).chain(args.iter().map(String::as_str)).map(shell_quote).collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join(" && ")
}

/// AppleScript that runs every command in one shell, behind the macOS administrator password dialog.
pub fn admin_script(cmd_path: &str, arg_lists: &[Vec<String>], prompt: &str) -> String {
    format!(
        "do shell script {} with prompt {} with administrator privileges",
        apple_script_string(&shell_command(cmd_path, arg_lists)),
        apple_script_string(prompt)
    )
}

pub trait AdminRunner {
    fn run(&self, cmd: &str, args: &[String]) -> impl Future<Output = Result<String, String>> + Send;
    fn osascript(&self, script: &str) -> impl Future<Output = Result<String, String>> + Send;
}

pub struct SystemRunner;

impl AdminRunner for SystemRunner {
    async fn run(&self, cmd: &str, args: &[String]) -> Result<String, String> {
        run(cmd, args).await
    }

    async fn osascript(&self, script: &str) -> Result<String, String> {
        // Long timeout: it waits for the person to type their password.
        match run_with_timeout("osascript", &["-e".to_string(), script.to_string()], Duration::from_secs(300)).await {
            Ok(out) => Ok(out),
            Err(e) if e.contains("-128") || e.to_ascii_lowercase().contains("user cancel") => {
                Err("The administrator password prompt was cancelled, so nothing was changed.".into())
            }
            Err(e) => Err(format!("Running as administrator failed: {e}")),
        }
    }
}

/// Run each command in turn. If macOS says one needs an administrator, run them all again as
/// one batch behind the password dialog, so the person is asked once. The commands must be safe
/// to repeat. Returns the command lines run, for the UI.
pub async fn run_maybe_as_admin(
    cmd: &str,
    cmd_path: &str,
    arg_lists: &[Vec<String>],
    prompt: &str,
    runner: &impl AdminRunner,
) -> Result<(Vec<String>, bool), String> {
    let mut failure = None;
    for args in arg_lists {
        if let Err(e) = runner.run(cmd, args).await {
            failure = Some(e);
            break;
        }
    }
    match failure {
        None => Ok((arg_lists.iter().map(|a| describe(cmd, a)).collect(), false)),
        Some(e) if !needs_admin(&e) => Err(e),
        Some(e) => {
            eprintln!("[sim-proxy] {e}; asking for an administrator password");
            runner.osascript(&admin_script(cmd_path, arg_lists, prompt)).await?;
            Ok((arg_lists.iter().map(|a| format!("{}   (as administrator)", describe(cmd, a))).collect(), true))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Fake {
        fail_with: Option<&'static str>,
        ran: Mutex<Vec<String>>,
        scripts: Mutex<Vec<String>>,
    }

    impl Fake {
        fn new(fail_with: Option<&'static str>) -> Self {
            Self { fail_with, ran: Mutex::new(vec![]), scripts: Mutex::new(vec![]) }
        }
    }

    impl AdminRunner for Fake {
        async fn run(&self, cmd: &str, args: &[String]) -> Result<String, String> {
            self.ran.lock().unwrap().push(describe(cmd, args));
            self.fail_with.map_or(Ok(String::new()), |e| Err(e.to_string()))
        }
        async fn osascript(&self, script: &str) -> Result<String, String> {
            self.scripts.lock().unwrap().push(script.to_string());
            Ok(String::new())
        }
    }

    fn lists() -> Vec<Vec<String>> {
        vec![strings(&["-setwebproxy", "Wi-Fi", "127.0.0.1", "8080"]), strings(&["-setsecurewebproxy", "Wi-Fi", "127.0.0.1", "8080"])]
    }

    #[tokio::test]
    async fn runs_directly_when_allowed() {
        let fake = Fake::new(None);
        let (cmds, admin) = run_maybe_as_admin("networksetup", "/usr/sbin/networksetup", &lists(), "why", &fake).await.unwrap();
        assert!(!admin);
        assert_eq!(cmds, ["networksetup -setwebproxy Wi-Fi 127.0.0.1 8080", "networksetup -setsecurewebproxy Wi-Fi 127.0.0.1 8080"]);
        assert!(fake.scripts.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn asks_for_the_password_once_for_every_command() {
        let fake = Fake::new(Some("networksetup failed: ** Error: Command requires admin privileges."));
        let (cmds, admin) = run_maybe_as_admin("networksetup", "/usr/sbin/networksetup", &lists(), "why", &fake).await.unwrap();
        assert!(admin);
        assert!(cmds.iter().all(|c| c.ends_with("(as administrator)")));
        let scripts = fake.scripts.lock().unwrap();
        assert_eq!(scripts.len(), 1);
        assert!(scripts[0].contains("'/usr/sbin/networksetup' '-setwebproxy'") && scripts[0].contains(" && "));
        assert!(scripts[0].ends_with("with prompt \"why\" with administrator privileges"));
    }

    #[tokio::test]
    async fn passes_other_errors_through() {
        let fake = Fake::new(Some("networksetup failed: no such service"));
        let err = run_maybe_as_admin("networksetup", "/usr/sbin/networksetup", &lists(), "why", &fake).await.unwrap_err();
        assert!(err.contains("no such service"));
        assert!(fake.scripts.lock().unwrap().is_empty());
    }

    #[test]
    fn recognises_admin_errors() {
        assert!(needs_admin("** Error: Command requires admin privileges."));
        assert!(needs_admin("must be run as root"));
        assert!(!needs_admin("no such file"));
    }

    #[tokio::test]
    async fn quotes_awkward_arguments_for_the_shell() {
        let dir = std::env::temp_dir().join(format!("sim-proxy-quote-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let printer = dir.join("print.sh");
        std::fs::write(&printer, "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done\n").unwrap();
        run("chmod", &strings(&["+x", printer.to_str().unwrap()])).await.unwrap();
        let nasty = r#"Wi-Fi 'home' "5G" \ $HOME `date`"#;
        let line = shell_command(printer.to_str().unwrap(), &[strings(&["-x", nasty])]);
        let out = run("/bin/sh", &strings(&["-c", &line])).await.unwrap();
        assert_eq!(out, format!("-x\n{nasty}"));
        let script = admin_script("/usr/sbin/networksetup", &[strings(&["-setwebproxy", nasty, "127.0.0.1", "8080"])], "Say \"hi\"");
        let compiled = dir.join("check.scpt");
        run("osacompile", &strings(&["-o", compiled.to_str().unwrap(), "-e", &script])).await.expect("the AppleScript compiles");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
