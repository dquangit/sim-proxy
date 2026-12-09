// The web UI is built into the binary from ui/dist. Make sure the folder exists so a build
// without the UI still compiles (it then serves a "UI not built" page).
fn main() {
    let dist = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../ui/dist");
    let _ = std::fs::create_dir_all(&dist);
    println!("cargo:rerun-if-changed=../ui/dist");
}
