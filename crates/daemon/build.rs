fn main() {
    println!("cargo:rerun-if-changed=resources");
    println!("cargo:rerun-if-changed=ui");
    let target = std::env::var("CARGO_CFG_TARGET_OS");
    let style = match target.as_deref() {
        Ok("windows") => Some("fluent"),
        Ok("macos") => Some("cupertino"),
        _ => None,
    };
    if let Some(style) = style {
        let compiler = slint_build::CompilerConfiguration::new()
            .with_style(style.into())
            .with_edition((1, 19));
        slint_build::compile_with_config("ui/main.slint", compiler).expect("compile RookieClip UI");
    }
    if target.as_deref() == Ok("windows") {
        embed_resource::compile(
            "resources/rookieclip.rc",
            embed_resource::ParamsIncludeDirs(["resources"]),
        )
        .manifest_required()
        .expect("embed the Windows icon and visual styles manifest");
    }
    if target.as_deref() == Ok("macos") {
        let desktop_source = "src/desktop/macos/desktop.m";
        println!("cargo:rerun-if-changed=src/desktop/macos/resident.inc");
        println!("cargo:rerun-if-changed=src/desktop/macos/resident.h");
        let update_source = "src/desktop/macos/updates.m";
        println!("cargo:rerun-if-changed={desktop_source}");
        println!("cargo:rerun-if-changed={update_source}");
        println!("cargo:rerun-if-changed=src/desktop/macos/paste_ipc.h");
        cc::Build::new()
            .files([desktop_source, update_source])
            .cargo_metadata(false)
            .flag("-fobjc-arc")
            .compile("rookieclip_macos_desktop");
        println!(
            "cargo:rustc-link-search=native={}",
            std::env::var("OUT_DIR").expect("Cargo build output directory")
        );
    }
}
