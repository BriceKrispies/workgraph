//! Re-embed the built web UI whenever it changes.
//!
//! `ui.rs` embeds `web/dist` with `rust-embed`, which only knows the files that existed when this
//! crate was compiled. Without this script an incremental build made before `web/dist` exists, or
//! before it is rebuilt, keeps embedding the old files (or none). Asking cargo to watch the
//! directory makes it rebuild this crate whenever anything under it is added, changed or removed.

fn main() {
    println!("cargo:rerun-if-changed=../../web/dist");
}
