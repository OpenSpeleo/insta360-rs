fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=INSTA360_EDITABLE_FFMPEG_LIB");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // Wheel repair replaces short @rpath dependencies with longer
        // @loader_path/.dylibs paths. Reserve room in the Mach-O load commands.
        println!("cargo:rustc-link-arg-cdylib=-Wl,-headerpad_max_install_names");
        if let Ok(directory) = std::env::var("INSTA360_EDITABLE_FFMPEG_LIB") {
            // dyld resolves the prepared SDK's @rpath install names at import.
            // Pass the path separately so spaces and commas remain literal.
            for arg in ["-Xlinker", "-rpath", "-Xlinker", &directory] {
                println!("cargo:rustc-link-arg-cdylib={arg}");
            }
        }
    }
}
