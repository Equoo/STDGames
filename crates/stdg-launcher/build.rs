//! Rebuilds the launcher when the build-time server address changes.

fn main() {
    // `server::BUILD_DEFAULT` is `option_env!("STDG_SERVER_URL")`.
    println!("cargo:rerun-if-env-changed=STDG_SERVER_URL");
}
