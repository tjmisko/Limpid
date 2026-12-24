//! Put the icon and the name Windows shows into the program.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/limpid.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    winresource::WindowsResource::new()
        .set_icon("../../assets/limpid.ico")
        .set("ProductName", "Limpid")
        .set("FileDescription", "Limpid")
        .compile()
        .expect("the Windows resource compiler (rc.exe or windres) runs");
}
