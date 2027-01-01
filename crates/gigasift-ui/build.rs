use embed_manifest::{
    embed_manifest,
    manifest::{DpiAwareness, ExecutionLevel, Setting, SupportedOS},
    new_manifest,
};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        let manifest = new_manifest("Franz-89.Gigasift.UI")
            .dpi_awareness(DpiAwareness::PerMonitorV2)
            .requested_execution_level(ExecutionLevel::AsInvoker)
            .supported_os(SupportedOS::Windows10..=SupportedOS::Windows10)
            .long_path_aware(Setting::Enabled);
        embed_manifest(manifest).expect("failed to embed the Gigasift UI manifest");
        embed_identity("gigasift-ui", "Gigasift");
    }
}

/// Gives the program its icon, its version, its name and its description, which Windows shows.
fn embed_identity(name: &str, description: &str) {
    println!("cargo:rerun-if-changed=../../assets/program.rc");
    println!("cargo:rerun-if-changed=../../assets/gigasift.ico");
    let version = std::env::var("CARGO_PKG_VERSION").expect("cargo sets CARGO_PKG_VERSION");
    let numbers: Vec<&str> = version
        .split(['.', '-', '+'])
        .take(3)
        .chain(["0"])
        .collect();
    embed_resource::compile(
        "../../assets/program.rc",
        [
            format!("VERSION_NUMBERS={}", numbers.join(",")),
            format!("VERSION_TEXT=\"{version}\""),
            format!("PROGRAM_NAME=\"{name}\""),
            format!("PROGRAM_FILE=\"{name}.exe\""),
            format!("PROGRAM_DESCRIPTION=\"{description}\""),
        ],
    )
    .manifest_required()
    .expect("failed to embed the icon and the version of the program");
}
