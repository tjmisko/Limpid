//! Write `assets/limpid.ico` from `assets/limpid.svg`. Run it after changing
//! the SVG: `cargo run -p limpid-view --example write_ico [FILE]`.

fn main() -> std::io::Result<()> {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/limpid.ico");
    let file = std::env::args().nth(1).unwrap_or_else(|| default.into());
    std::fs::write(file, limpid_view::app_icon::ico())
}
