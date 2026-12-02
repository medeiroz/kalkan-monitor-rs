fn main() {
    slint_build::compile("ui/app.slint").expect("failed to compile the .slint");
    app_version();
    delay_load();

    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=../../assets/icons/kalkan-monitor.ico");
        winresource::WindowsResource::new()
            .set_icon("../../assets/icons/kalkan-monitor.ico")
            .compile()
            .expect("failed to embed the Windows icon");
    }
}

/// Lets the program know it is a release build (`option_env!("APP_VERSION")`):
/// the release workflow sets `APP_VERSION`. Without it (a local build) the
/// auto-updater stays off.
fn app_version() {
    println!("cargo:rerun-if-env-changed=APP_VERSION");
    if let Some(v) = std::env::var("APP_VERSION").ok().filter(|v| !v.is_empty()) {
        println!("cargo:rustc-env=APP_VERSION={v}");
    }
}

/// WinHTTP and CNG are only used by the short-lived `--update` process: loading
/// them on first call keeps them out of the tray process. Only the MSVC linker
/// knows `/DELAYLOAD`.
fn delay_load() {
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if !(windows && msvc) {
        return;
    }
    println!("cargo:rustc-link-lib=delayimp");
    println!("cargo:rustc-link-arg-bins=/DELAYLOAD:winhttp.dll");
    println!("cargo:rustc-link-arg-bins=/DELAYLOAD:bcrypt.dll");
}
