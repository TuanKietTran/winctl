fn main() {
    println!("cargo:rerun-if-changed=c/winevent_pump.c");
    println!("cargo:rerun-if-changed=c/hw_native.c");
    cc::Build::new()
        .file("c/winevent_pump.c")
        .file("c/hw_native.c")
        .warnings(true)
        .compile("winctl_native");
    for lib in [
        "user32", "gdi32", "dxva2", "wlanapi", "iphlpapi", "ws2_32", "setupapi", "bcrypt",
        "crypt32",
    ] {
        println!("cargo:rustc-link-lib={lib}");
    }
}
