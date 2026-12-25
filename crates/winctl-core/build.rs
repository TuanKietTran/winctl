fn main() {
    println!("cargo:rerun-if-changed=c/winevent_pump.c");
    println!("cargo:rerun-if-changed=c/hw_native.c");
    println!("cargo:rerun-if-changed=c/overlay_native.c");
    println!("cargo:rerun-if-changed=c/indicator_native.c");
    cc::Build::new()
        .file("c/winevent_pump.c")
        .file("c/hw_native.c")
        .file("c/overlay_native.c")
        .file("c/indicator_native.c")
        .flag_if_supported("/utf-8")
        .warnings(true)
        .compile("winctl_native");
    for lib in [
        "user32", "gdi32", "dwmapi", "shell32", "comdlg32", "dxva2", "wlanapi", "iphlpapi",
        "ws2_32", "setupapi", "bcrypt", "crypt32",
    ] {
        println!("cargo:rustc-link-lib={lib}");
    }
}
