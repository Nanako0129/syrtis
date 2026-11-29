//! Probe Cursor dashboard quota endpoints using local Cursor logins.
//!
//! ```text
//! cargo run -p tb_core_ffi --features cursor-quota-probe --bin cursor_quota_probe
//! cargo run -p tb_core_ffi --features cursor-quota-probe --bin cursor_quota_probe -- /path/to/state.vscdb
//! ```
//!
//! macOS may show a Keychain prompt for "Cursor Safe Storage" when a sealed
//! token is present. Output is redacted JSON (no token / cookie / key).

fn main() {
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("cursor_quota_probe: macOS only (Cursor Safe Storage Keychain).");
        std::process::exit(2);
    }
    #[cfg(target_os = "macos")]
    {
        let args: Vec<String> = std::env::args().collect();
        let code = tb_core_ffi::run_cursor_quota_probe(&args);
        std::process::exit(code);
    }
}
