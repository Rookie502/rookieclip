fn main() {
    println!("cargo:rerun-if-changed=src/macos.m");
    println!("cargo:rerun-if-changed=src/identity_macos.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("src/macos.m")
            .file("src/identity_macos.m")
            .flag("-fobjc-arc")
            .compile("rookieclip_macos");
        for framework in [
            "AppKit",
            "CoreGraphics",
            "Foundation",
            "ImageIO",
            "Security",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
