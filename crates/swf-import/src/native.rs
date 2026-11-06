//! **The stage at its own resolution**: one RGBA pixel per stage pixel.
//!
//! A cell is eight by sixteen pixels and one colour - a text row's unit, not a picture's. A movie
//! that draws vector art states contours, and this module rasterises those contours a pixel at a
//! time, in the definition's own colour and through the placement's own affine transform, so the
//! frame the package carries is the file's geometry at full resolution.

/// The character id a frame's own raster travels under. It is above the id space a definition uses,
/// and identical in every frame: a block belongs to the frame that carries it.
pub const NATIVE_ID: u16 = 65_000;

/// One frame's picture at the stage's own size.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Native {
    pub width: u32,
    pub height: u32,
    /// Row-major, `width * height` entries, each `[red, green, blue, alpha]`.
    pub pixels: Vec<[u8; 4]>,
    /// Pixels the walk painted; zero means the frame drew nothing at this resolution.
    pub painted: usize,
    /// The movie's own page, kept as its own layer: however late the file states it, it is the
    /// backdrop and never paints over art.
    pub backing: Vec<[u8; 4]>,
    /// Pixels an art region painted. The page is not art, so a frame whose count is zero carries a
    /// backdrop and no picture.
    pub art: usize,
    /// Pixels the movie's own stage-wide page accounts for. A frame whose count is only this one
    /// carried a backdrop and no art, which is not a picture.
    pub page: usize,
}

impl Native {
    /// A blank stage of `width` by `height` pixels.
    pub fn blank(width: u32, height: u32) -> Native {
        Native {
            width,
            height,
            pixels: vec![[0, 0, 0, 0]; (width * height) as usize],
            backing: vec![[0, 0, 0, 0]; (width * height) as usize],
            painted: 0,
            art: 0,
            page: 0,
        }
    }

    /// The stage-wide page: one colour over the whole frame, painted before everything else.
    pub fn fill_page(&mut self, rgb: (u8, u8, u8)) {
        for pixel in self.backing.iter_mut() {
            *pixel = [rgb.0, rgb.1, rgb.2, 255];
        }
        self.page = (self.width * self.height) as usize;
        self.painted += self.page;
    }

    /// Paint one region's contours, a span at a time, a pixel at a time. Later paint wins, which is
    /// the display list's own order: a shape drawn after another is on top of it.
    pub fn paint(
        &mut self,
        contours: &[Vec<(f64, f64)>],
        solid: Option<(u8, u8, u8)>,
        sample: &dyn Fn(f64, f64) -> Option<(u8, u8, u8)>,
    ) -> usize {
        let Some((_min_x, min_y, _max_x, max_y)) = extent(contours) else {
            return 0;
        };
        let y0 = min_y.floor().max(0.0) as i64;
        let y1 = max_y.ceil().min(self.height as f64) as i64;
        let mut crossings: Vec<f64> = Vec::new();
        let mut painted = 0usize;
        for y in y0..y1 {
            let line = y as f64 + 0.5;
            crossings.clear();
            for contour in contours {
                let count = contour.len();
                if count < 2 {
                    continue;
                }
                for index in 0..count {
                    let (ax, ay) = contour[index];
                    let (bx, by) = contour[(index + 1) % count];
                    if (ay <= line) != (by <= line) {
                        let t = (line - ay) / (by - ay);
                        crossings.push(ax + t * (bx - ax));
                    }
                }
            }
            if crossings.len() < 2 {
                continue;
            }
            crossings.sort_by(|left, right| {
                left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal)
            });
            for pair in crossings.chunks(2) {
                if pair.len() < 2 {
                    break;
                }
                let start = (pair[0] - 0.5).ceil().max(0.0) as i64;
                let end = (pair[1] - 0.5).ceil().min(self.width as f64) as i64;
                for x in start.max(0)..end {
                    if x >= self.width as i64 {
                        continue;
                    }
                    let colour = match solid {
                        Some(rgb) => Some(rgb),
                        None => sample(x as f64 + 0.5, line),
                    };
                    let Some(rgb) = colour else { continue };
                    let index = (y as u32 * self.width + x as u32) as usize;
                    self.pixels[index] = [rgb.0, rgb.1, rgb.2, 255];
                    painted += 1;
                }
            }
        }
        self.painted += painted;
        self.art += painted;
        painted
    }
}

impl Native {
    /// **The page is behind the art.** A pixel no art region reached takes the page's colour; the
    /// file may state its page last in depth order and it is still the backdrop.
    pub fn compose(&mut self) {
        if self.page == 0 {
            return;
        }
        for (pixel, back) in self.pixels.iter_mut().zip(self.backing.iter()) {
            if pixel[3] == 0 {
                *pixel = *back;
            }
        }
    }
}

/// The extent of a set of contours, in the frame's own pixels.
pub fn extent(contours: &[Vec<(f64, f64)>]) -> Option<(f64, f64, f64, f64)> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for contour in contours {
        for (x, y) in contour {
            min_x = min_x.min(*x);
            min_y = min_y.min(*y);
            max_x = max_x.max(*x);
            max_y = max_y.max(*y);
        }
    }
    if min_x.is_finite() {
        Some((min_x, min_y, max_x, max_y))
    } else {
        None
    }
}
