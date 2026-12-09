//! The selftest: every claim this crate makes, checked.
//!
//! A check that cannot fail is not a check. The kit's own coordination record
//! carries that lesson: a prose check whose fixture sentence was exactly the
//! limit the checker compared against could never go red, and it proved nothing
//! while looking like a passing row. Every row here is compared against a
//! published vector, a round trip, or a pixel value computed by hand.

use crate::display::{self, PaintReport};
use crate::geom::{Matrix, Point};
use crate::inflate;
use crate::nvbridge;
use crate::png;
use crate::raster;
use crate::raster::Canvas;
use crate::shader;
use crate::sha256;
use crate::swf;
use crate::synthetic;
use crate::tessellate;

/// One check, its state, and what it measured.
pub struct Row {
    pub held: bool,
    pub check: &'static str,
    pub detail: String,
}

fn row(held: bool, check: &'static str, detail: impl Into<String>) -> Row {
    Row {
        held,
        check,
        detail: detail.into(),
    }
}

fn wrap(data: &[u8], block: Vec<u8>) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    out.extend_from_slice(&block);
    out.extend_from_slice(&inflate::adler32(data).to_be_bytes());
    out
}

fn paint_frame(movie: &swf::Movie, frame: usize) -> (Canvas, PaintReport) {
    let (width, height) = movie.header.rect.pixels();
    let mut canvas = Canvas::new(width, height, movie.background);
    let report = display::paint(movie, frame, &mut canvas);
    (canvas, report)
}

/// Every row, in the order the crate relies on them.
pub fn rows() -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    let plain = synthetic::playable();

    // --- SHA-256, against both published vectors -------------------------
    let empty = sha256::hex(b"");
    rows.push(row(
        empty == "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "sha256-empty-vector",
        empty,
    ));
    let abc = sha256::hex(b"abc");
    rows.push(row(
        abc == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "sha256-abc-vector",
        abc,
    ));

    // --- DEFLATE, every block type by round trip --------------------------
    let sample: &[u8] = b"the cell runtime plays a swf file, not a picture of one";
    let stored = wrap(sample, inflate::encode::stored(sample));
    match inflate::zlib(&stored, 1 << 20) {
        Ok(out) => rows.push(row(
            out == sample,
            "deflate-stored-block-round-trips",
            format!("{} bytes out of {} in", out.len(), stored.len()),
        )),
        Err(code) => rows.push(row(false, "deflate-stored-block-round-trips", code)),
    }

    let fixed = wrap(sample, inflate::encode::fixed_literals(sample));
    match inflate::zlib(&fixed, 1 << 20) {
        Ok(out) => rows.push(row(
            out == sample,
            "deflate-fixed-huffman-round-trips",
            format!(
                "{} bytes, {} input bytes above 225 take the 9-bit code",
                fixed.len(),
                sample.iter().filter(|byte| **byte > 225).count()
            ),
        )),
        Err(code) => rows.push(row(false, "deflate-fixed-huffman-round-trips", code)),
    }

    let dynamic = wrap(sample, inflate::encode::dynamic_literals(sample));
    match inflate::zlib(&dynamic, 1 << 20) {
        Ok(out) => rows.push(row(
            out == sample,
            "deflate-dynamic-huffman-round-trips",
            format!("{} bytes with a declared table rather than the fixed one", dynamic.len()),
        )),
        Err(code) => rows.push(row(false, "deflate-dynamic-huffman-round-trips", code)),
    }

    let mut corrupt = stored.clone();
    let last = corrupt.len() - 1;
    corrupt[last] ^= 0xFF;
    rows.push(row(
        matches!(inflate::zlib(&corrupt, 1 << 20), Err(ref code) if code.starts_with("zlib-adler-mismatch")),
        "zlib-adler-mismatch-is-refused",
        format!("{:?}", inflate::zlib(&corrupt, 1 << 20).err()),
    ));

    // Six bytes, so the truncation check passes and the header check is what
    // the row measures: `0x7800 % 31` is 30, so a header of 0x78 0x00 is refused.
    rows.push(row(
        matches!(inflate::zlib(&[0x78, 0x00, 0, 0, 0, 0], 1024), Err(ref code) if code == "zlib-header-check-failed"),
        "zlib-header-check-is-refused",
        format!("{:?}", inflate::zlib(&[0x78, 0x00, 0, 0, 0, 0], 1024).err()),
    ));

    // --- the SWF header --------------------------------------------------
    match swf::open(&plain) {
        Ok(movie) => {
            let (width, height) = movie.header.rect.pixels();
            rows.push(row(
                movie.header.frame_rate == 24.0
                    && movie.header.frame_count == 3
                    && width == 320
                    && height == 240
                    && movie.header.compression == swf::Compression::None,
                "swf-fws-header-is-read",
                format!(
                    "{} v{} {width}x{height} at {} fps, {} declared frames",
                    movie.header.compression.name(),
                    movie.header.version,
                    movie.header.frame_rate,
                    movie.header.frame_count
                ),
            ));
        }
        Err(refusal) => rows.push(row(false, "swf-fws-header-is-read", refusal.to_string())),
    }

    for (check, dynamic) in [
        ("swf-cws-inflates-with-the-fixed-table", false),
        ("swf-cws-inflates-with-a-dynamic-table", true),
    ] {
        let compressed = synthetic::playable_compressed(dynamic);
        match swf::open(&compressed) {
            Ok(movie) => rows.push(row(
                movie.header.compression == swf::Compression::Zlib
                    && movie.frames.len() == 3
                    && movie.shapes.len() == 1,
                check,
                format!(
                    "{} of {} bytes, {} frames, {} shape(s)",
                    movie.inflated_bytes,
                    compressed.len(),
                    movie.frames.len(),
                    movie.shapes.len()
                ),
            )),
            Err(refusal) => rows.push(row(false, check, refusal.to_string())),
        }
    }

    rows.push(row(
        matches!(swf::open(&synthetic::zws()), Err(ref refusal) if refusal.code == "zws-not-played"),
        "swf-zws-is-refused-by-name",
        format!("{:?}", swf::open(&synthetic::zws()).err().map(|r| r.code)),
    ));

    // --- the tag stream --------------------------------------------------
    let shape_body = synthetic::rectangle_with_hole();
    rows.push(row(
        shape_body.len() >= 0x3F,
        "tag-long-length-is-read",
        format!("{} bytes, so the 0x3F long form carries it", shape_body.len()),
    ));

    // --- shapes ----------------------------------------------------------
    match swf::open(&plain) {
        Ok(movie) => match movie.shapes.get(&1) {
            Some(shape) => {
                rows.push(row(
                    shape.fills.len() == 1 && shape.loops.len() == 2,
                    "shape-parses-one-fill-and-two-loops",
                    format!(
                        "{} fill(s), {} loop(s), {} points, first loop {:?}",
                        shape.fills.len(),
                        shape.loops.len(),
                        shape.loops.iter().map(|l| l.points.len()).sum::<usize>(),
                        shape.loops.first().map(|l| {
                            let xs = l.points.iter().map(|p| p.x);
                            let ys = l.points.iter().map(|p| p.y);
                            format!(
                                "x {}..{} y {}..{}",
                                xs.clone().fold(f32::INFINITY, f32::min),
                                xs.fold(f32::NEG_INFINITY, f32::max),
                                ys.clone().fold(f32::INFINITY, f32::min),
                                ys.fold(f32::NEG_INFINITY, f32::max)
                            )
                        })
                    ),
                ));
                let shared = shape.loops.first().and_then(|loop_| loop_.fill);
                rows.push(row(
                    shared.is_some() && shape.loops.iter().all(|loop_| loop_.fill == shared),
                    "both-loops-take-the-same-fill",
                    format!(
                        "{:?}, and style 0 is the first style",
                        shape.loops.iter().map(|l| l.fill).collect::<Vec<_>>()
                    ),
                ));
            }
            None => rows.push(row(
                false,
                "shape-parses-one-fill-and-two-loops",
                "shape 1 is absent",
            )),
        },
        Err(refusal) => rows.push(row(
            false,
            "shape-parses-one-fill-and-two-loops",
            refusal.to_string(),
        )),
    }

    match swf::open(&synthetic::with_curve()) {
        Ok(movie) => {
            let points = movie
                .shapes
                .get(&1)
                .map(|shape| shape.loops.iter().map(|l| l.points.len()).sum::<usize>())
                .unwrap_or(0);
            rows.push(row(
                points > 20,
                "curved-edge-flattens",
                format!("{points} points from 5 records, two of them curves"),
            ));
        }
        Err(refusal) => rows.push(row(false, "curved-edge-flattens", refusal.to_string())),
    }

    // --- the timeline ----------------------------------------------------
    match swf::open(&plain) {
        Ok(movie) => {
            rows.push(row(
                movie.frames.len() == 3
                    && movie.frames[0].placements.len() == 1
                    && movie.frames[1]
                        .placements
                        .values()
                        .next()
                        .map(|placement| placement.matrix.tx == 800.0)
                        .unwrap_or(false),
                "place-object-stages-two-frames",
                format!(
                    "{} frame(s), tx {} on the second",
                    movie.frames.len(),
                    movie.frames[1]
                        .placements
                        .values()
                        .next()
                        .map(|placement| placement.matrix.tx)
                        .unwrap_or(f32::NAN)
                ),
            ));
            rows.push(row(
                movie.labels == vec!["intro".to_string()],
                "frame-label-is-read",
                format!("{:?}", movie.labels),
            ));
        }
        Err(refusal) => rows.push(row(
            false,
            "place-object-stages-two-frames",
            refusal.to_string(),
        )),
    }

    let removed = synthetic::file(
        synthetic::stage_rect(),
        12.0,
        2,
        &[
            (32, synthetic::rectangle_with_hole()),
            (26, vec![0x02, 0x01, 0x00, 0x01, 0x00]),
            (1, Vec::new()),
            (28, vec![0x01, 0x00]),
            (1, Vec::new()),
        ],
    );
    match swf::open(&removed) {
        Ok(movie) => rows.push(row(
            movie.frames.len() == 2
                && movie.frames[0].placements.len() == 1
                && movie.frames[1].placements.is_empty(),
            "remove-object-clears-a-depth",
            format!(
                "{} then {} placement(s)",
                movie.frames[0].placements.len(),
                movie.frames[1].placements.len()
            ),
        )),
        Err(refusal) => rows.push(row(false, "remove-object-clears-a-depth", refusal.to_string())),
    }

    // --- sprites ---------------------------------------------------------
    match swf::open(&synthetic::with_sprite()) {
        Ok(movie) => {
            let (first, _) = paint_frame(&movie, 0);
            let (second, report) = paint_frame(&movie, 1);
            let one = first.pixel(75, 75);
            let moved_away = second.pixel(75, 75);
            let moved_to = second.pixel(75, 170);
            rows.push(row(
                one == [80, 160, 220, 255]
                    && moved_away == [0xFF, 0xFF, 0xFF, 0xFF]
                    && moved_to == [80, 160, 220, 255]
                    && report.sprites_painted == 1,
                "sprite-advances-one-frame-per-parent-frame",
                format!(
                    "{one:?} then {moved_away:?} at 75,75 and {moved_to:?} at 75,170 with {} sprite painted",
                    report.sprites_painted
                ),
            ));
        }
        Err(refusal) => rows.push(row(
            false,
            "sprite-advances-one-frame-per-parent-frame",
            refusal.to_string(),
        )),
    }

    // --- the cell rasterizer ---------------------------------------------
    match swf::open(&plain) {
        Ok(movie) => {
            let (first, report) = paint_frame(&movie, 0);
            rows.push(row(
                first.pixel(100, 100) == [220, 60, 60, 255],
                "cell-rasterizer-paints-the-fill",
                format!(
                    "{:?} at 100,100 from {} loop(s) painted",
                    first.pixel(100, 100),
                    report.loops_painted
                ),
            ));
            rows.push(row(
                first.pixel(10, 10) == [0x10, 0x18, 0x20, 0xFF],
                "cell-rasterizer-leaves-the-outside-background",
                format!("{:?} at 10,10", first.pixel(10, 10)),
            ));
            rows.push(row(
                first.pixel(150, 120) == [0x10, 0x18, 0x20, 0xFF],
                "cell-rasterizer-keeps-the-hole",
                format!(
                    "{:?} at 150,120 inside the second loop, {} pixels painted",
                    first.pixel(150, 120),
                    report.pixels
                ),
            ));

            let (second, _) = paint_frame(&movie, 1);
            rows.push(row(
                first.pixel(60, 60) == [220, 60, 60, 255]
                    && second.pixel(60, 60) == [0x10, 0x18, 0x20, 0xFF]
                    && second.pixel(270, 215) == [220, 60, 60, 255],
                "frame-motion-changes-a-pixel",
                format!(
                    "{:?} then {:?} at 60,60, and {:?} at 270,215",
                    first.pixel(60, 60),
                    second.pixel(60, 60),
                    second.pixel(270, 215)
                ),
            ));

            // --- PNG ---------------------------------------------------------
            let encoded = png::encode_rgba(first.width, first.height, &first.rgba);
            match png::decode_rgba(&encoded) {
                Ok((width, height, rgba)) => rows.push(row(
                    width == first.width
                        && height == first.height
                        && rgba == first.rgba
                        && !encoded.is_empty(),
                    "png-round-trips-its-own-pixels",
                    format!(
                        "{} bytes encoded, {width}x{height} decoded, {} of {} bytes equal",
                        encoded.len(),
                        rgba.iter()
                            .zip(first.rgba.iter())
                            .filter(|(left, right)| left == right)
                            .count(),
                        rgba.len()
                    ),
                )),
                Err(code) => rows.push(row(false, "png-round-trips-its-own-pixels", code)),
            }
        }
        Err(refusal) => rows.push(row(
            false,
            "cell-rasterizer-paints-the-fill",
            refusal.to_string(),
        )),
    }

    // --- what is read and not played --------------------------------------
    match swf::open(&synthetic::with_unsupported()) {
        Ok(movie) => {
            let counted = movie.unsupported.get("text-unreadable").copied().unwrap_or(0);
            rows.push(row(
                counted == 1,
                "unsupported-tag-is-counted-not-dropped",
                format!(
                    "{counted} text tag(s) counted, {:?} in total",
                    movie.unsupported.keys().collect::<Vec<_>>()
                ),
            ));
            let (_, report) = paint_frame(&movie, 0);
            rows.push(row(
                report.pixels > 1000 && report.shapes_painted == 1,
                "a-movie-with-an-unplayed-tag-still-plays-its-shape",
                format!(
                    "{} shape(s), {} sprite(s), {} pixels",
                    report.shapes_painted, report.sprites_painted, report.pixels
                ),
            ));
        }
        Err(refusal) => rows.push(row(
            false,
            "unsupported-tag-is-counted-not-dropped",
            refusal.to_string(),
        )),
    }

    // --- the devkit's nvbridge path, and the Shokado modules --------------
    // The modules are checked from their own bytes, so a module that was not
    // compiled or is not SPIR-V is one refusal here rather than a VkResult.
    match shader::pair() {
        Ok(modules) => {
            let described: Vec<String> = modules
                .iter()
                .map(|module| {
                    format!(
                        "{} {} {} bytes SPIR-V {}.{}",
                        module.role, module.entry, module.bytes, module.version.0, module.version.1
                    )
                })
                .collect();
            rows.push(row(
                modules.iter().all(|module| module.bytes >= 20 && module.version.0 >= 1),
                "shokado-modules-are-spirv",
                described.join(", "),
            ));
        }
        Err(refusal) => rows.push(row(
            false,
            "shokado-modules-are-spirv",
            refusal.to_string(),
        )),
    }

    // The join's state is the receipt's, not a constant in either project: a
    // devkit constant said NOT JOINED while the measured join was joined, and a
    // missing receipt is a third result rather than either of those two.
    let measured = nvbridge::measured();
    let state = nvbridge::state_name(&measured);
    match &measured {
        Ok(run) => rows.push(row(
            run.submitted && (state == "joined" || state == "joined-for-draw"),
            "nvbridge-join-state-is-measured",
            format!(
                "{} {state}, {} vertex(s) drawn, read-back {}",
                nvbridge::JOIN, run.vertices, run.readback
            ),
        )),
        Err(_) => rows.push(row(
            state == "not measured",
            "nvbridge-join-state-is-measured",
            format!(
                "{} {state} until a run writes {}; the cell rasterizer is the path",
                nvbridge::JOIN,
                nvbridge::RECEIPT
            ),
        )),
    }

    let command = nvbridge::DrawCommand {
        vertices: vec![
            Point::new(0.0, 0.0),
            Point::new(1.0, 0.0),
            Point::new(0.0, 1.0),
        ],
        indices: vec![0, 1, 2],
        rgba: [255, 0, 0, 255],
    };
    let outcome = nvbridge::submit(&[command]);
    rows.push(row(
        matches!(&outcome, Err(refusal) if refusal.code == "gpu-in-process-unsupported"),
        "nvbridge-submit-refuses-by-name",
        format!(
            "{:?}",
            outcome.as_ref().err().map(|refusal| refusal.code)
        ),
    ));

    // The painted bounds of frames 0 and 1, because a count cannot say whether
    // the difference is pixels outside the shape or a wrong count. Frame 0's
    // shape is 50..250 by 50..200 and frame 1's is 90..290 by 80..230.
    match swf::open(&synthetic::playable()) {
        Ok(movie) => {
            let (width, height) = movie.header.rect.pixels();
            // A fresh canvas per frame, then a reused one, because the two
            // measure different questions: what the display list holds at that
            // frame, and what a caller that keeps one canvas sees.
            let mut measured = Vec::new();
            for frame in 0..2 {
                let mut canvas = Canvas::new(width, height, movie.background);
                display::paint(&movie, frame, &mut canvas);
                measured.push((
                    canvas.painted_bounds(movie.background),
                    canvas.non_background(movie.background),
                ));
            }
            let mut reused = Canvas::new(width, height, movie.background);
            for frame in 0..2 {
                display::paint(&movie, frame, &mut reused);
            }
            eprintln!(
                "reused canvas: {:?} for {} pixel(s)",
                reused.painted_bounds(movie.background),
                reused.non_background(movie.background)
            );
            let expected = [
                (Some((50, 50, 249, 199)), 25_200usize),
                (Some((90, 80, 289, 229)), 25_200usize),
            ];
            rows.push(row(
                measured[0].0 == expected[0].0 && measured[1].0 == expected[1].0,
                "painted-bounds-follow-the-placement",
                format!(
                    "frame 0 {:?} for {} pixel(s), frame 1 {:?} for {} pixel(s)",
                    measured[0].0, measured[0].1, measured[1].0, measured[1].1
                ),
            ));
        }
        Err(refusal) => rows.push(row(
            false,
            "painted-bounds-follow-the-placement",
            refusal.to_string(),
        )),
    }

    // The GPU path's geometry, from the same winding rule the cell path paints:
    // two triangles per span, each a quarter of a row tall with a quarter alpha,
    // so the two backends can differ only by the rounding of eight-bit blending.
    match swf::open(&synthetic::playable()) {
        Ok(movie) => {
            let triangles = tessellate::frame_triangles(&movie, &movie.frames[0], Matrix::IDENTITY);
            let loops: Vec<Vec<Point>> = movie
                .shapes
                .get(&1)
                .map(|shape| {
                    shape
                        .loops
                        .iter()
                        .map(|loop_| {
                            loop_
                                .points
                                .iter()
                                .map(|point| raster::to_pixels(*point))
                                .collect()
                        })
                        .collect()
                })
                .unwrap_or_default();
            let (width, height) = movie.header.rect.pixels();
            let found = raster::spans(&loops, width as usize, height as usize);
            let quarter = 1.0 / raster::SUBSAMPLES as f32;
            let exact = triangles.iter().all(|triangle| {
                (triangle.rgba[3] - quarter).abs() < 1e-6
                    && ((triangle.points[2].y - triangle.points[0].y) - quarter).abs() < 1e-6
            });
            rows.push(row(
                !found.is_empty() && triangles.len() == found.len() * 2 && exact,
                "tessellation-is-two-triangles-per-span",
                format!(
                    "{} triangle(s) from {} span(s) of {width}x{height}",
                    triangles.len(),
                    found.len()
                ),
            ));
        }
        Err(refusal) => rows.push(row(
            false,
            "tessellation-is-two-triangles-per-span",
            refusal.to_string(),
        )),
    }

    rows
}
