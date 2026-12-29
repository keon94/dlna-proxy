//! Only the tray app needs something built: its window, and its icon on Windows.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "tray")]
    tray();
}

#[cfg(feature = "tray")]
fn tray() {
    slint_build::compile("ui/app.slint").expect("the window's design has an error");

    println!("cargo:rerun-if-changed=assets/dlna-proxy.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/dlna-proxy.ico");
        resource.set("ProductName", "DLNA Proxy");
        resource.set("FileDescription", "DLNA Proxy");
        if !cfg!(windows) {
            resource.set_windres_path("x86_64-w64-mingw32-windres");
            resource.set_ar_path("x86_64-w64-mingw32-ar");
        }
        resource.compile().expect("couldn't add the icon to the program");
    }
}
