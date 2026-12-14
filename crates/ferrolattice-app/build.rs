fn main() {
    // Support Android devices with 16 KiB memory pages, including with NDK r27.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo::rustc-link-arg-cdylib=-Wl,-z,max-page-size=16384");
    }
    // Translations are compiled into the binary, so no .mo files have to be
    // installed and the same build works on Windows and Linux. The language is
    // picked from the system locale at startup (English is the source language).
    // Fonts (ui/fonts) must be embedded as well, not referenced by path.
    let config = slint_build::CompilerConfiguration::new()
        .with_bundled_translations("lang")
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/main.slint", config).expect("Slint build failed");
}
