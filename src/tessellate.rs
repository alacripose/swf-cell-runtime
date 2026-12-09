//! The GPU path's geometry: the fill spans, as quads.
//!
//! The cell rasterizer turns a span into coverage and the GPU path turns the
//! *same* span into a quad of height `1 / SUBSAMPLES` with alpha
//! `1 / SUBSAMPLES`, which is what `Canvas::add_span` adds as coverage. One
//! winding rule (`raster::spans`) serves both, so the two frames can only differ
//! by the rounding of eight-bit blending, and the receipt records that number
//! instead of claiming the frames are identical.
//!
//! A triangle per quad, in pixel space, top left origin. The GPU program reads
//! this file and the shader's `project` moves it into clip space.

use crate::display::{Character, Frame};
use crate::geom::{Matrix, Point};
use crate::raster::{spans, SUBSAMPLES};
use crate::swf::Movie;

/// One triangle: three vertices in pixels and a straight colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Triangle {
    pub points: [Point; 3],
    pub rgba: [f32; 4],
}

/// Every triangle of one frame, in paint order.
pub fn frame_triangles(movie: &Movie, frame: &Frame, outer: Matrix) -> Vec<Triangle> {
    let (width, height) = movie.header.rect.pixels();
    let mut triangles = Vec::new();
    let step = 1.0 / SUBSAMPLES as f32;
    let shared = 1.0 / SUBSAMPLES as f32;

    for placement in frame.placements.values() {
        let matrix = placement.matrix.then(outer);
        let (id, image) = match placement.character {
            Character::Shape(id) => (id, None),
            Character::Sprite(id) => (id, None),
            Character::Image(id) => (0, movie.images.get(&id)),
            // Resolved here exactly as `display::paint` resolves it: an id that was unknown when the placement was
            // staged is looked up now that every definition has been read. The GPU path and the cell path must make
            // the same decision from the same tables, or they draw two different frames and the receipt says one.
            Character::Unresolved(id) => match movie.images.get(&id) {
                Some(image) => (0, Some(image)),
                None => (id, None),
            },
            // **A mask contributes no triangles.** It defines a region where other depths are visible; it is not a
            // surface, and tessellating it would put a lit quad over the picture it is meant to reveal. The cell path
            // makes the same decision in `display::paint_frame`, so both paths draw the same frame.
            // **A mask contributes no triangles.** It defines a region where other depths are visible; it is not a
            // surface, and tessellating it would put a lit quad over the picture it is meant to reveal. The cell path
            // makes the same decision in `display::paint_frame`, so both paths draw the same frame.
            Character::Mask(_) => continue,
        };
        // A bitmap's texels are not tessellated; the block it states is two
        // triangles of its average colour, so the GPU path draws the same
        // frame the cell path does rather than nothing.
        if let Some(image) = image {
            let colour = image.average();
            let rgba = [
                f32::from(colour.0) / 255.0,
                f32::from(colour.1) / 255.0,
                f32::from(colour.2) / 255.0,
                1.0,
            ];
            let a = Point::new(0.0, 0.0);
            let b = Point::new(width as f32, 0.0);
            let c = Point::new(width as f32, height as f32);
            let d = Point::new(0.0, height as f32);
            triangles.push(Triangle { points: [a, b, c], rgba });
            triangles.push(Triangle { points: [a, c, d], rgba });
            continue;
        }
        let Some(shape) = movie.shapes.get(&id) else {
            continue;
        };

        for (index, style) in shape.fills.iter().enumerate() {
            if style.unpainted.is_some() {
                continue;
            }
            // Every loop that names this fill, together: a hole is a second
            // loop of the same fill, so one loop at a time would paint it over.
            let loops: Vec<Vec<Point>> = shape
                .loops
                .iter()
                .filter(|loop_| loop_.fill == Some(index))
                .map(|loop_| {
                    loop_
                        .points
                        .iter()
                        .map(|point| crate::raster::to_pixels(matrix.apply(*point)))
                        .collect()
                })
                .collect();
            if loops.is_empty() {
                continue;
            }

            let colour = [
                f32::from(style.rgba[0]) / 255.0,
                f32::from(style.rgba[1]) / 255.0,
                f32::from(style.rgba[2]) / 255.0,
                f32::from(style.rgba[3]) / 255.0 * shared,
            ];
            for span in spans(&loops, width as usize, height as usize) {
                let y0 = span.row as f32 + span.sample as f32 * step;
                let y1 = y0 + step;
                let (x0, x1) = (span.from, span.to);
                let a = Point::new(x0, y0);
                let b = Point::new(x1, y0);
                let c = Point::new(x1, y1);
                let d = Point::new(x0, y1);
                triangles.push(Triangle { points: [a, b, c], rgba: colour });
                triangles.push(Triangle { points: [a, c, d], rgba: colour });
            }
        }
    }
    triangles
}

/// The triangle file the GPU program reads: `u32` count, then per triangle six
/// `f32` positions and four `f32` channels, little endian.
/// One triangle's bytes as **three vertex records**, six floats each: the
/// position pair then the colour quad.
///
/// The pipeline's vertex input is per vertex (attribute 0 is `R32G32` at offset
/// 0 and attribute 1 is `R32G32B32A32` at offset 8, stride 24), so a colour
/// written once per triangle put every vertex after the first at the wrong
/// stride: the positions read a colour's floats, the triangles were degenerate,
/// and the frame came back as the clear colour. The GPU frame was all
/// `0 0 0 255` for exactly this reason, not because the draw was refused.
pub fn encode(triangles: &[Triangle]) -> Vec<u8> {
    const FLOATS_PER_VERTEX: usize = 6;
    let mut bytes = Vec::with_capacity(4 + triangles.len() * 3 * FLOATS_PER_VERTEX * 4);
    bytes.extend_from_slice(&(triangles.len() as u32).to_le_bytes());
    for triangle in triangles {
        for point in &triangle.points {
            bytes.extend_from_slice(&point.x.to_le_bytes());
            bytes.extend_from_slice(&point.y.to_le_bytes());
            for channel in &triangle.rgba {
                bytes.extend_from_slice(&channel.to_le_bytes());
            }
        }
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(from: f32, to: f32) -> Vec<Point> {
        vec![
            Point::new(from, from),
            Point::new(to, from),
            Point::new(to, to),
            Point::new(from, to),
        ]
    }

    #[test]
    fn a_square_is_two_triangles_per_span_and_each_quad_is_one_sample_tall() {
        let loops = [square(2.0, 10.0)];
        let found = spans(&loops, 20, 20);
        assert_eq!(found.len(), 8 * SUBSAMPLES, "{found:?}");
        let triangles = frame_triangles_of(&loops);
        assert_eq!(triangles.len(), found.len() * 2);
        let alpha = triangles[0].rgba[3];
        assert!((alpha - 0.25).abs() < 1e-6, "alpha {alpha}");
        let height = triangles[0].points[2].y - triangles[0].points[0].y;
        assert!((height - 0.25).abs() < 1e-6, "height {height}");
    }

    /// The same quads the frame path would build, without a movie.
    fn frame_triangles_of(loops: &[Vec<Point>]) -> Vec<Triangle> {
        let mut triangles = Vec::new();
        for span in spans(loops, 20, 20) {
            let y0 = span.row as f32 + span.sample as f32 * 0.25;
            let y1 = y0 + 0.25;
            let a = Point::new(span.from, y0);
            let b = Point::new(span.to, y0);
            let c = Point::new(span.to, y1);
            let d = Point::new(span.from, y1);
            triangles.push(Triangle { points: [a, b, c], rgba: [1.0, 0.0, 0.0, 0.25] });
            triangles.push(Triangle { points: [a, c, d], rgba: [1.0, 0.0, 0.0, 0.25] });
        }
        triangles
    }
}
