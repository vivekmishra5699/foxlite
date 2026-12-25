//! Foxlite's WebKit hooks against the real WebKit: see
//! `src/webkit_probe.rs`. Opens no window and needs no network.

fn main() {
    #[cfg(all(debug_assertions, target_os = "macos"))]
    foxlite_lib::webkit_probe::run();
}
