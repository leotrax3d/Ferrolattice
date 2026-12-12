fn main() {
    // Translations are compiled into the binary, so no .mo files have to be
    // installed and the same build works on Windows and Linux. The language is
    // picked from the system locale at startup (English is the source language).
    let config = slint_build::CompilerConfiguration::new().with_bundled_translations("lang");
    slint_build::compile_with_config("ui/main.slint", config).expect("Slint build failed");
}
