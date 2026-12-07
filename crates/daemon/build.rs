fn main() {
    println!("cargo:rerun-if-changed=resources");
    println!("cargo:rerun-if-changed=ui");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let compiler = slint_build::CompilerConfiguration::new()
            .with_style("fluent".into())
            .with_edition((1, 19));
        slint_build::compile_with_config("ui/main.slint", compiler).expect("compile RookieClip UI");
        embed_resource::compile(
            "resources/rookieclip.rc",
            embed_resource::ParamsIncludeDirs(["resources"]),
        )
        .manifest_required()
        .expect("embed the Windows icon and visual styles manifest");
    }
}
