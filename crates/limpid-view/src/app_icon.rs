//! The application icon, painted from `assets/limpid.svg` in the forms macOS
//! and Windows want. Linux uses the SVG itself.

use tiny_skia::{Pixmap, Transform};

const SVG: &str = include_str!("../../../assets/limpid.svg");

/// How much of the canvas a macOS icon fills: 824 of 1024 pixels, the
/// margin the other icons in the Dock have.
const MACOS_FILL: f32 = 824.0 / 1024.0;

/// The PNG entries of an `.icns` file: type and size in pixels. Some sizes
/// appear twice, as a plain icon and as the double-density form of a smaller.
const ICNS_ENTRIES: [(&[u8; 4], u32); 8] = [
    (b"ic11", 32),
    (b"ic12", 64),
    (b"ic07", 128),
    (b"ic13", 256),
    (b"ic08", 256),
    (b"ic14", 512),
    (b"ic09", 512),
    (b"ic10", 1024),
];

/// The sizes Windows asks for, from the title bar to Explorer's largest view,
/// with the steps between for scaled displays.
pub const ICO_SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

/// The icon `size` pixels square, filling `fill` of the width.
fn render(size: u32, fill: f32) -> Pixmap {
    let tree = usvg::Tree::from_str(SVG, &usvg::Options::default()).expect("the icon is valid SVG");
    let mut pixmap = Pixmap::new(size, size).expect("icon sizes are not zero");
    let scale = size as f32 * fill / tree.size().width();
    let margin = size as f32 * (1.0 - fill) / 2.0;
    let transform = Transform::from_scale(scale, scale).post_translate(margin, margin);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    pixmap
}

fn png(size: u32, fill: f32) -> Vec<u8> {
    render(size, fill)
        .encode_png()
        .expect("a painted icon encodes")
}

/// The icon as macOS shows it, as a PNG.
pub fn macos_png(size: u32) -> Vec<u8> {
    png(size, MACOS_FILL)
}

/// `limpid.icns`, the icon of an application bundle.
pub fn icns() -> Vec<u8> {
    let mut body = Vec::new();
    for (kind, size) in ICNS_ENTRIES {
        let image = macos_png(size);
        body.extend_from_slice(kind);
        body.extend_from_slice(&(image.len() as u32 + 8).to_be_bytes());
        body.extend_from_slice(&image);
    }
    let mut file = b"icns".to_vec();
    file.extend_from_slice(&(body.len() as u32 + 8).to_be_bytes());
    file.extend_from_slice(&body);
    file
}

/// `assets/limpid.ico`, which the build puts in the Windows programs.
/// `cargo run -p limpid-view --example write_ico` writes it again.
pub fn ico() -> Vec<u8> {
    const HEADER: usize = 6;
    const ENTRY: usize = 16;
    let images = ICO_SIZES.map(|size| (size, png(size, 1.0)));
    let mut file = Vec::new();
    for field in [0u16, 1, images.len() as u16] {
        file.extend_from_slice(&field.to_le_bytes());
    }
    let mut offset = HEADER + ENTRY * images.len();
    for (size, image) in &images {
        // A side of 256 is written as 0.
        let side = u8::try_from(*size).unwrap_or(0);
        file.extend_from_slice(&[side, side, 0, 0]);
        file.extend_from_slice(&1u16.to_le_bytes());
        file.extend_from_slice(&32u16.to_le_bytes());
        file.extend_from_slice(&(image.len() as u32).to_le_bytes());
        file.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += image.len();
    }
    for (_, image) in &images {
        file.extend_from_slice(image);
    }
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMITTED_ICO: &[u8] = include_bytes!("../../../assets/limpid.ico");

    fn number(bytes: &[u8]) -> usize {
        u32::from_le_bytes(bytes.try_into().unwrap()) as usize
    }

    #[test]
    fn should_match_the_svg_when_the_committed_ico_is_decoded() {
        let count = u16::from_le_bytes([COMMITTED_ICO[4], COMMITTED_ICO[5]]) as usize;
        assert_eq!(count, ICO_SIZES.len());
        for (index, size) in ICO_SIZES.into_iter().enumerate() {
            let entry = &COMMITTED_ICO[6 + 16 * index..][..16];
            assert_eq!(u32::from(entry[0]), size % 256);
            let (length, offset) = (number(&entry[8..12]), number(&entry[12..16]));
            let drawn = Pixmap::decode_png(&COMMITTED_ICO[offset..offset + length]).unwrap();
            assert_eq!((drawn.width(), drawn.height()), (size, size));
            // Processors may round an edge pixel differently.
            let furthest = drawn
                .data()
                .iter()
                .zip(render(size, 1.0).data())
                .map(|(a, b)| a.abs_diff(*b))
                .max();
            assert!(
                furthest <= Some(4),
                "assets/limpid.ico is not the icon in assets/limpid.svg at {size} pixels; \
                 run: cargo run -p limpid-view --example write_ico"
            );
        }
    }

    #[test]
    fn should_hold_every_size_when_the_icns_is_read_back() {
        let file = icns();
        assert_eq!(&file[..4], b"icns");
        let length = |at: usize| u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!(length(4), file.len());
        let mut at = 8;
        for (kind, size) in ICNS_ENTRIES {
            assert_eq!(&file[at..at + 4], kind);
            let end = at + length(at + 4);
            let drawn = Pixmap::decode_png(&file[at + 8..end]).unwrap();
            assert_eq!(drawn.width(), size);
            at = end;
        }
        assert_eq!(at, file.len());
    }

    #[test]
    fn should_leave_a_margin_when_painted_for_macos_and_none_for_windows() {
        let middle_of_left_edge = |pixmap: &Pixmap, x| pixmap.pixel(x, 512).unwrap().alpha();
        let macos = render(1024, MACOS_FILL);
        assert_eq!(middle_of_left_edge(&macos, 98), 0);
        assert_eq!(middle_of_left_edge(&macos, 102), 255);
        assert_eq!(middle_of_left_edge(&render(1024, 1.0), 0), 255);
    }
}
