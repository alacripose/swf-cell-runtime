//! Texel painting: the package's carried RGBA blocks drawn into the picture.
//!
//! A bitmap fill's colour is not the bitmap. This module reads the `bitmap/<id>.*` artifacts a
//! frame carries, and draws those pixels into a [`Picture`] — one texel per pixel at unit scale, and
//! nearest-neighbour sampling when the placement's rect is a different size. Nothing here invents a
//! colour: a region whose character has no carried block is left as it was.

use planet_package::cellframe::CellFrame;
use planet_package::texels::Texels;


/// Every texel block a frame's artifact table carries, in artifact order.
pub fn texels_in(frame: &CellFrame) -> Vec<Texels> {
    frame
        .artifacts
        .iter()
        .filter(|artifact| artifact.path.starts_with("bitmap/"))
        .filter_map(|artifact| Texels::decode(&artifact.bytes).ok())
        .collect()
}

/// What a frame's texel rows cover: how many sprite regions, and how many opaque pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Painted {
    pub regions: usize,
    pub pixels: usize,
}

/// **How much of the picture a frame's texel rows cover, without writing a pixel.** The bake used to
/// copy every bitmap pixel into the picture so the batch could re-derive rectangles from it; the
/// bitmaps now travel to the GPU as textures, so the same sampling answers only "how many opaque
/// pixels does this placement cover" — the number the demonstration reports, at no picture cost.
pub fn coverage(frame: &CellFrame, cell_w: u32, cell_h: u32) -> Painted {
    let blocks = texels_in(frame);
    let mut out = Painted::default();
    for place in &frame.texels {
        let Some(block) = blocks.iter().find(|block| block.id == place.id) else {
            continue;
        };
        let (w, h) = (place.cols * cell_w, place.rows * cell_h);
        if w == 0 || h == 0 || block.width == 0 || block.height == 0 {
            continue;
        }
        let mut pixels = 0usize;
        for row in 0..h {
            for col in 0..w {
                let source_x = (col as u64 * block.width as u64 / w as u64) as u32;
                let source_y = (row as u64 * block.height as u64 / h as u64) as u32;
                match block.pixel(source_x, source_y) {
                    Some(pixel) if pixel[3] > 0 => pixels += 1,
                    _ => {}
                }
            }
        }
        if pixels > 0 {
            out.regions += 1;
            out.pixels += pixels;
        }
    }
    out
}

// The bake these tests belonged to is gone: bitmaps travel to the GPU as textures, so there is no
// picture-writing path left to unit test. `crates/planet-client/tests/texel_draws.rs` proves the
// coverage count and the four textured sprites against the generated swf4 package.
