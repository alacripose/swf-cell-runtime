//! **What each carried frame of swf1 states**, read from the package the window mounts.
//!
//! The window's picture lane is only as good as the document it is handed: this test parses every
//! `frames/STAGE-*.frame` artifact of `generated/swf1/swf1.frame`, rasterises it at the window's own
//! `stage`, and prints the fills, the declared colours and the quads the plan produces. A frame that
//! carries art and a frame that carries a white page must not print the same numbers.

use planet_client::batch;
use planet_client::palette::Palette;
use planet_client::draw;
use planet_package::cellframe::CellFrame;

fn hex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).unwrap())
        .collect()
}

#[test]
fn each_carried_frame_states_its_own_drawing() {
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let path = here.join("../../generated/swf1/swf1.frame");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut seen: Vec<(String, usize, usize, usize, u64)> = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 3 || !parts[0].starts_with("frames/STAGE-") {
            continue;
        }
        let document = String::from_utf8(hex(parts[2])).unwrap();
        let frame = CellFrame::parse(&document)
            .unwrap_or_else(|refusals| panic!("{} refused: {} {}", parts[0], refusals.code(), refusals.message()));
        let palette = Palette::declared();
        let raster = draw::raster_of("stage", &frame, 1, &palette)
            .unwrap_or_else(|refusals| panic!("{} not drawn: {} {}", frame.id, refusals.code(), refusals.message()));
        let planned = batch::plan(&raster).unwrap();
        // A frame draws either as cell fills or as its own stage-resolution pixels; both are
        // drawings and both are counted, so neither representation is mistaken for an empty frame.
        let bitmaps = planet_client::texel::texels_in(&frame);
        let sprites = batch::sprites(&frame, &bitmaps, planet_client::font::CELL_W, planet_client::font::CELL_H);
        // **What the frame states, not how many rows it took.** Two frames can both carry one
        // stage-sized block; only the pixels say whether they are the same picture.
        let mut digest: u64 = 0xcbf2_9ce4_8422_2325;
        for block in &bitmaps {
            for pixel in &block.pixels {
                for byte in pixel {
                    digest ^= u64::from(*byte);
                    digest = digest.wrapping_mul(0x100_0000_01b3);
                }
            }
        }
        println!(
            "{} fills {} sprites {} colours {} quads {}",
            frame.id,
            frame.fills.len(),
            sprites.len(),
            frame.colours.len(),
            planned.quads.len()
        );
        seen.push((frame.id.clone(), frame.fills.len(), planned.quads.len(), sprites.len(), digest));
    }
    // The bound frame is the package body itself; the other eleven travel as artifacts.
    assert_eq!(seen.len(), 11, "eleven timeline artifacts beside the bound frame");
    let art: Vec<&(String, usize, usize, usize, u64)> = seen
        .iter()
        .filter(|row| row.1 > 100 || row.3 > 0)
        .collect();
    assert!(!art.is_empty(), "at least one carried frame states a drawing: {seen:?}");
    let distinct: std::collections::BTreeSet<u64> = seen.iter().map(|row| row.4).collect();
    assert!(
        distinct.len() > 1,
        "the frames do not all state the same picture: {:?}",
        seen.iter().map(|row| (&row.0, row.1, row.2, row.3)).collect::<Vec<_>>()
    );
}
