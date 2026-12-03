fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let macos = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos");
    if !macos || std::env::var_os("CARGO_FEATURE_COREML").is_none() {
        return;
    }
    let output = std::process::Command::new("xcrun")
        .args(["clang", "-print-resource-dir"])
        .output()
        .expect("xcrun runs on the machine that builds for macOS");
    assert!(
        output.status.success(),
        "xcrun clang -print-resource-dir failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let resources = String::from_utf8(output.stdout).expect("a path clang printed");
    let runtime = std::path::Path::new(resources.trim())
        .join("lib")
        .join("darwin");
    assert!(
        runtime.join("libclang_rt.osx.a").is_file(),
        "clang's runtime library is not in {}",
        runtime.display()
    );
    // ONNX Runtime's CoreML provider uses `@available`, which clang compiles to a call into its
    // runtime library. rustc links Apple targets without the default compiler libraries, so it is
    // named here or linking fails on ___isPlatformVersionAtLeast.
    println!("cargo::rustc-link-search=native={}", runtime.display());
    println!("cargo::rustc-link-lib=static=clang_rt.osx");
}
