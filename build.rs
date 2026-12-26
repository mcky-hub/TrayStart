//! Embed the Windows application manifest at build time.
//!
//! The default manifest from `embed-manifest` declares the Common
//! Controls v6 dependency (required for alpha-channel imagelist icons
//! and themed controls — without it the process falls back to
//! Common Controls v5 behaviour and icon transparency breaks),
//! Per-Monitor-V2 DPI awareness (matching the runtime
//! `SetProcessDpiAwarenessContext` call), long-path awareness and
//! as-invoker execution. Supported-OS is declared as Windows 10,
//! whose compatibility GUID also covers Windows 11.

use embed_manifest::manifest::{DpiAwareness, ExecutionLevel, SupportedOS};
use embed_manifest::{embed_manifest, new_manifest};

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let manifest = new_manifest("TrayStart.TrayStart")
            .supported_os(SupportedOS::Windows10..=SupportedOS::Windows10)
            .dpi_awareness(DpiAwareness::PerMonitorV2)
            .requested_execution_level(ExecutionLevel::AsInvoker);
        embed_manifest(manifest).expect("unable to embed manifest");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
