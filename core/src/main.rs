// The `sim-proxy` command: the same proxy and UI server as the desktop app, without a window.
fn main() {
    std::process::exit(sim_proxy_core::cli::main(std::env::args().skip(1).collect()));
}
