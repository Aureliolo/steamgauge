fn main() {
    let windows_msvc = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|abi| abi == "msvc");
    // Tauri's manifest reaches binaries only, so library test programs would fail at load
    // without Common Controls 6. The linker embeds the manifest into every program instead.
    let windows = if windows_msvc {
        tauri_build::WindowsAttributes::new_without_app_manifest()
    } else {
        tauri_build::WindowsAttributes::new()
    };
    tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows))
        .expect("tauri-build");
    if windows_msvc {
        let manifest = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("windows-app-manifest.xml");
        println!("cargo::rerun-if-changed={}", manifest.display());
        println!("cargo::rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo::rustc-link-arg=/MANIFESTINPUT:{}",
            manifest.display()
        );
        // Hardware shadow stack. Not /DEPENDENTLOADFLAG:0x800: it would load the System32
        // DirectML.dll over the one the program ships.
        println!("cargo::rustc-link-arg-bins=/CETCOMPAT");
    }
}
