//! **swf1, end to end inside the client.** The package's frame is parsed, rasterised, painted and
//! planned exactly as the window does it, and the result is asserted on the pixels rather than on the
//! document: a movie is playable when its own art reaches a planned frame.
//! `cargo test -p planet-client --test swf1_end_to_end -- --nocapture`

use planet_client::{batch, draw, font, picture, texel, Palette};

#[test]
fn swf1_plays_from_package_to_planned_frame() {
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let path = here.join("../../generated/swf1/swf1.frame");
    let document = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{} is unreadable: {error}", path.display()));
    let frame = planet_package::cellframe::CellFrame::parse(&document).unwrap_or_else(|refusals| {
        panic!("swf1 frame refused: {} {}", refusals.code(), refusals.message())
    });
    let palette = Palette::declared();
    let raster = draw::raster_of("stage", &frame, 1, &palette).unwrap_or_else(|refusals| {
        panic!("swf1 raster refused: {} {}", refusals.code(), refusals.message())
    });
    let image = picture::paint(&raster).unwrap_or_else(|refusals| {
        panic!("swf1 picture refused: {} {}", refusals.code(), refusals.message())
    });
    let planned = batch::plan(&raster).unwrap_or_else(|refusals| {
        panic!("swf1 plan refused: {} {}", refusals.code(), refusals.message())
    });
    let bitmaps = texel::texels_in(&frame);
    let sprites = batch::sprites(&frame, &bitmaps, font::CELL_W, font::CELL_H);
    let mut painted = 0usize;
    for y in 0..image.height {
        for x in 0..image.width {
            if image.pixel(x, y).map(|pixel| pixel[3] > 0).unwrap_or(false) {
                painted += 1;
            }
        }
    }
    println!(
        "swf1 {} cells {} picture {}x{} painted {} quads {} sprites {}",
        frame.id,
        raster.raster.cells.len(),
        image.width,
        image.height,
        painted,
        planned.quads.len(),
        sprites.len()
    );
    assert!(painted > 0, "the file's own field reaches the picture");
    assert!(!planned.quads.is_empty(), "the planned frame will draw something");
}
