//! **A demonstration, not only an assertion.** The generated package is parsed from disk, its
//! `texel` rows are painted into a picture through the same functions the window's plan uses, and the
//! drawn pixels are read back. `cargo test -p planet-client --test texel_draws -- --nocapture` prints
//! what travelled from package to picture.

use planet_client::{batch, draw, font, picture, texel, Palette};

fn frame_path(name: &str) -> std::path::PathBuf {
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    here.join("../../generated")
        .join(name)
        .join(format!("{name}.frame"))
}

fn distinct(picture: &picture::Picture) -> usize {
    let mut seen = std::collections::BTreeSet::new();
    for y in 0..picture.height {
        for x in 0..picture.width {
            if let Some(pixel) = picture.pixel(x, y) {
                seen.insert(pixel);
            }
        }
    }
    seen.len()
}

#[test]
fn swf4_bitmap_placements_reach_the_drawn_picture() {
    let path = frame_path("swf4");
    let document = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{} is unreadable: {error}", path.display()));
    let frame = planet_package::cellframe::CellFrame::parse(&document).unwrap_or_else(|refusals| {
        panic!("swf4 frame refused: {} {}", refusals.code(), refusals.message())
    });

    let ids: Vec<u16> = frame.texels.iter().map(|place| place.id).collect();
    assert_eq!(ids, vec![1348, 1353, 1358, 1362], "the four carried placements");
    assert!(
        frame.texels.iter().all(|place| place.cols > 0 && place.rows > 0),
        "every placement states a non-empty cell rectangle"
    );

    let raster = draw::raster_of("stage", &frame, 1, &Palette::declared()).unwrap_or_else(
        |refusals| panic!("raster refused: {} {}", refusals.code(), refusals.message()),
    );
    let mut image = picture::paint(&raster).unwrap_or_else(|refusals| {
        panic!("picture refused: {} {}", refusals.code(), refusals.message())
    });

    let before: Vec<[u8; 4]> = (0..image.height)
        .flat_map(|y| (0..image.width).map(move |x| (x, y)))
        .map(|(x, y)| image.pixel(x, y).unwrap_or([0, 0, 0, 0]))
        .collect();
    let colours_before = distinct(&image);

    let painted = texel::paint_cell_bitmaps(&mut image, &frame, font::CELL_W, font::CELL_H);
    let quads = batch::from_picture(&image);
    let drawn = quads.len();
    let changed = (0..image.height)
        .flat_map(|y| (0..image.width).map(move |x| (x, y)))
        .enumerate()
        .filter(|(index, (x, y))| {
            image.pixel(*x, *y).unwrap_or([0, 0, 0, 0]) != before[*index]
        })
        .count();

    println!("frame            {}", frame.id);
    println!("texel rows       {:?}", ids);
    println!("regions painted  {}", painted.regions);
    println!("pixels painted   {}", painted.pixels);
    println!("pixels changed   {changed}");
    println!("picture quads    {drawn}");
    println!("colours before   {colours_before}");
    println!("colours after    {}", distinct(&image));

    assert_eq!(painted.regions, 4, "all four carried placements must paint");
    assert!(painted.pixels > 0, "the painted pixels must be counted");
    assert!(changed > 0, "the bitmap's own pixels must reach the picture");
    assert!(drawn > 0, "the picture must become quads for the GPU path");
    assert!(
        distinct(&image) > colours_before,
        "the drawn picture must carry colours the cell fill did not"
    );
}

#[test]
fn swf1_white_field_is_the_files_own_content() {
    let path = frame_path("swf1");
    let document = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{} is unreadable: {error}", path.display()));
    let frame = planet_package::cellframe::CellFrame::parse(&document).unwrap_or_else(|refusals| {
        panic!("swf1 frame refused: {} {}", refusals.code(), refusals.message())
    });
    println!("swf1 colours {:?}", frame.colours);
    println!("swf1 texels  {}", frame.texels.len());
    assert!(frame.texels.is_empty(), "swf1 places no bitmap on this frame");
    assert_eq!(
        frame.colours.len(),
        1,
        "swf1 states exactly one colour, so its field is the file's own"
    );
    assert_eq!(
        frame.colours[0].1,
        (255, 255, 255),
        "the one colour is the white the file states"
    );
}
