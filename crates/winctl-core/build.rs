fn main() {
    println!("cargo:rerun-if-changed=c/winevent_pump.c");
    cc::Build::new()
        .file("c/winevent_pump.c")
        .warnings(true)
        .compile("winctl_winevent");
    println!("cargo:rustc-link-lib=user32");
}
