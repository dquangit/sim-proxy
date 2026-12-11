//! sim-proxy's core: the intercepting proxy, rules, breakpoints, recorded traffic, the
//! REST/WebSocket API the UI talks to, and the device setup helpers. The desktop app and the
//! `sim-proxy` command both run [`server::start`].

pub mod api;
pub mod apps;
pub mod breakpoints;
pub mod ca;
pub mod cache;
pub mod certpage;
pub mod cli;
pub mod config;
pub mod devices;
pub mod events;
pub mod flows;
pub mod headers;
pub mod hosts;
pub mod paths;
pub mod proxy;
pub mod replay;
pub mod rules;
pub mod server;
pub mod url;

/// A Mac app started from Finder may keep only 256 files open, and with the Mac proxy on, every
/// app's connections pass through sim-proxy at two sockets each. Raise the soft limit as far as
/// macOS allows (10240 per process), so busy browsers don't run sim-proxy out of sockets.
pub fn raise_fd_limit() {
    const WANTED: libc::rlim_t = 10240;
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: getrlimit and setrlimit only read and write the struct passed to them.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 || limit.rlim_cur >= WANTED.min(limit.rlim_max) {
            return;
        }
        let old = limit.rlim_cur;
        limit.rlim_cur = WANTED.min(limit.rlim_max);
        if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
            eprintln!("[sim-proxy] could not raise the open-file limit from {old}: {}", std::io::Error::last_os_error());
        }
    }
}

/// Milliseconds since the Unix epoch, the time format the UI expects.
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    #[test]
    fn raises_the_open_file_limit_and_never_lowers_it() {
        let read = || {
            let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            // SAFETY: getrlimit only writes the struct.
            assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) }, 0);
            l
        };
        let before = read();
        super::raise_fd_limit();
        let after = read();
        assert!(after.rlim_cur >= before.rlim_cur);
        assert!(after.rlim_cur >= 10240.min(after.rlim_max));
    }
}
