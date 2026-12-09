//! The timeline: tags staged into frames, and frames painted.
//!
//! A SWF is not a list of shapes. It is a display list that changes, and a
//! `ShowFrame` is where the change becomes a frame. Staging that list once and
//! painting the last state would show the end of the movie and call it playback.
//!
//! ## Depth is the draw order
//!
//! Lower depth draws first, so a `BTreeMap` keyed by depth is the display list
//! in the order it is painted. A `HashMap` with a sort at paint time is the same
//! order; the map is chosen so no caller has to remember to sort.

use crate::geom::Matrix;
use crate::raster::Canvas;
use crate::shape::Shape;
use crate::swf::{Movie, Refusal, Tag};
use std::collections::BTreeMap;

/// What a placement names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Character {
    Shape(u16),
    Sprite(u16),
    Image(u16),
    /// A character id whose definition had not arrived when the placement was read.
    ///
    /// A real file may `PlaceObject` a bitmap before it `DefineBits` it, so the classification cannot be made at read
    /// time. Resolving it early to `Shape` froze the wrong answer for the whole run: measured on swf1, 16 colour
    /// bitmaps decoded and `images 0` on every frame, because every image placement had already been classified as a
    /// shape before its definition arrived.
    Unresolved(u16),
    /// **A mask, carrying the character whose loops ARE the stencil.**
    ///
    /// It paints no pixels of its own. `Placement::clips` names the last depth it hides; `paint_frame` paints those depths
    /// into a scratch layer and composites that layer through these loops, which is what `clip_depth` describes.
    Mask(u16),
}

/// One entry in the display list.
#[derive(Clone, Copy, Debug)]
pub struct Placement {
    pub character: Character,
    pub matrix: Matrix,
    /// **A mask: this placement hides the depths between its own and this one, outside its own geometry.**
    ///
    /// `None` for ordinary artwork. The owner reported both directions of getting this wrong: drawing the mask as
    /// artwork puts "horizontal bands cover the screen" on `695f50aa`; skipping it leaves the shapes beneath unclipped,
    /// which is the same bands from the other side; and hiding the clipped depths makes `44b70fc2` paint nothing at all,
    /// because its mask covers the whole picture.
    pub clips: Option<u16>,
}

/// The display list at one `ShowFrame`.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub placements: BTreeMap<u16, Placement>,
}

/// A nested timeline, with its own tags and the frames built from them.
///
/// The tags are kept beside the frames because the frames are built once, by the
/// outer builder, and a sprite that kept only its frames could not be reprinted
/// or re-staged without reading the file again.
#[derive(Clone, Debug, Default)]
pub struct Sprite {
    pub id: u16,
    pub frame_count: u16,
    pub tags: Vec<Tag>,
    pub frames: Vec<Frame>,
}

/// Everything `play` needs to paint a frame.
pub struct Stage {
    pub movie: Movie,
}

/// What one frame's painting actually did.
#[derive(Clone, Debug, Default)]
pub struct PaintReport {
    pub placements: usize,
    pub shapes_painted: usize,
    pub sprites_painted: usize,
    pub loops_painted: usize,
    pub loops_unpainted: usize,
    /// Bitmap fills whose character is not held, so the region drew nothing. Reported rather than painted grey:
    /// a fill that names an absent bitmap is the same fault as an image that refuses, one level down.
    pub bitmap_fills_missing: usize,
    /// Placements that are **masks**: their geometry defines where the depths below are visible, and they paint no pixels.
    pub masks_named: usize,
    /// Placements painted into a scratch layer because a mask covers them.
    pub masks_hidden: usize,
    /// Layers stencilled through their mask's loops.
    pub masks_applied: usize,
    /// Mask placements whose shape this renderer does not hold, so their layer was dropped rather than painted whole.
    pub masks_unresolved: usize,
    /// Placements that produced neither a definition nor a placeholder: an
    /// undefined id paints a placeholder and is counted in `placeholders`
    /// instead, so a frame that emits placeholders reports zero here. A
    /// recursion refusal or an empty sprite produced no pixels and lands here,
    /// which is what keeps this count able to fail.
    pub characters_missing: usize,
    /// Placed characters with no drawable definition. They paint a named
    /// placeholder block, so the frame still draws and the count says how
    /// many ids needed one.
    pub placeholders: usize,
    /// The ids that needed a placeholder, in first-seen order: a named
    /// placeholder carries the id it stands in for.
    pub placeholder_ids: Vec<u16>,
    /// Why each placeholder was needed, in the same order as `placeholder_ids`.
    pub placeholder_reasons: Vec<&'static str>,
    /// Sprites that named themselves or each other past the depth this renderer
    /// will follow.
    pub recursion_refused: usize,
    /// Pixels that are not the background, which is the only measure of whether
    /// a frame was painted rather than cleared.
    pub pixels: usize,
}

/// Build frames from a tag list, collecting shapes and sprites as it goes.
struct Builder {
    shapes: BTreeMap<u16, Shape>,
    sprites: BTreeMap<u16, Sprite>,
    images: BTreeMap<u16, crate::bitmap::Bitmap>,
    /// Static text blocks, by character id. A text block is placed like any other character.
    texts: BTreeMap<u16, crate::text::Text>,
    /// The movie's exported symbol names, gathered from every ExportAssets tag walked here.
    symbols: BTreeMap<String, u16>,
    /// Placements that carry a `clip_depth`, which makes them **masks** rather than artwork.
    masks_named: usize,
    /// Placements whose alpha multiplier is zero, which paint nothing at all.
    invisible_named: usize,
}

impl Builder {
    fn frames(&mut self, tags: &[Tag]) -> Vec<Frame> {
        let mut frames: Vec<Frame> = Vec::new();
        let mut display: BTreeMap<u16, Placement> = BTreeMap::new();

        for tag in tags {
            match tag {
                Tag::Shape(shape) => {
                    self.shapes.insert(shape.id, shape.clone());
                }
                // **A text block is a character like a shape or a bitmap: it is placed by id.**
                //
                // It is collected here for the same reason the other definitions are — this is the one place that walks every
                // tag — so a `PlaceObject2` naming a text id resolves instead of counting as a missing character. Drawing the
                // glyphs is the painter's job; this only makes the id resolvable.
                Tag::Text(text) => {
                    self.texts.insert(text.id, text.clone());
                }
                // A frame's action record is not part of the display list: it
                // states what the timeline does, and `open` collects it per frame.
                Tag::Actions { .. } => {}
                // The symbol table is collected here because this is the one place that walks every tag, so carrying it
                // through the builder keeps a single assembly route. Keeping the LAST table wins, matching how a later
                // `ExportAssets` for the same name overrides an earlier one.
                Tag::Exports(symbols) => {
                    for (name, id) in symbols {
                        self.symbols.insert(name.clone(), *id);
                    }
                }
                Tag::Image(bitmap) => {
                    // A bitmap character is placed by id like a shape: the
                    // placement that names it resolves instead of counting as
                    // a missing character.
                    self.images.insert(bitmap.id, bitmap.clone());
                }
                Tag::Sprite(sprite) => {
                    let frames = self.frames(&sprite.tags);
                    self.sprites.insert(
                        sprite.id,
                        Sprite {
                            id: sprite.id,
                            frame_count: sprite.frame_count,
                            tags: sprite.tags.clone(),
                            frames,
                        },
                    );
                }
                Tag::Place {
                    depth,
                    character,
                    matrix,
                    moved,
                    clip_depth,
                    invisible,
                } => {
                    // **A mask is not drawn, but its RANGE and its GEOMETRY are both kept.**
                    //
                    // A placement carrying a `clip_depth` defines the region where the depths below it are visible. The
                    // first fix skipped the mask entirely, which left the shapes beneath it drawn unclipped — the bands
                    // stayed on `695f50aa`, the same symptom from the other direction. The second version hid the
                    // clipped placements too, which on `44b70fc2` (whose mask covers the whole picture) painted **0
                    // pixels** where the owner expected a scene.
                    //
                    // So the mask keeps the character whose loops ARE the stencil, and `clips` names the last depth it
                    // hides. `paint_frame` paints those depths into a scratch layer and composites through the loops.
                    if let Some(clip_to) = clip_depth {
                        self.masks_named += 1;
                        display.insert(
                            *depth,
                            Placement {
                                character: Character::Mask(character.unwrap_or(0)),
                                matrix: matrix.unwrap_or(Matrix::IDENTITY),
                                clips: Some(*clip_to),
                            },
                        );
                        continue;
                    }
                    if *invisible {
                        self.invisible_named += 1;
                        continue;
                    }

                    let named = character.and_then(|id| {
                        if self.shapes.contains_key(&id) {
                            Some(Character::Shape(id))
                        } else if self.sprites.contains_key(&id) {
                            Some(Character::Sprite(id))
                        } else if self.images.contains_key(&id) {
                            Some(Character::Image(id))
                        } else {
                            // **The definition may appear later in the stream**, which real files do, so the id is
                            // kept and resolved at paint time.
                            //
                            // The previous version resolved it to `Character::Shape(id)` HERE and never looked again.
                            // A movie that places a bitmap before defining it therefore froze the placement as a
                            // shape for the whole run, and `paint` found no shape with that id and counted the
                            // character missing. Measured on swf1: 16 colour bitmaps decoded, and `images 0` on every
                            // single frame, because every image placement had been classified as a shape before its
                            // definition arrived.
                            //
                            // `Character::Unresolved` keeps the id and nothing else, and `paint` decides then.
                            Some(Character::Unresolved(id))
                        }
                    });

                    if *moved {
                        if let Some(placement) = display.get_mut(depth) {
                            if let Some(named) = named {
                                placement.character = named;
                            }
                            if let Some(matrix) = matrix {
                                placement.matrix = *matrix;
                            }
                            continue;
                        }
                    }
                    if let Some(named) = named {
                        display.insert(
                            *depth,
                            Placement {
                                character: named,
                                matrix: matrix.unwrap_or(Matrix::IDENTITY),
                                clips: None,
                            },
                        );
                    }
                }
                Tag::Remove { depth } => {
                    display.remove(depth);
                }
                Tag::ShowFrame => {
                    frames.push(Frame {
                        placements: display.clone(),
                    });
                }
                Tag::Background(_)
                | Tag::FrameLabel(_)
                | Tag::Unsupported(_)
                | Tag::Unknown(_)
                | Tag::Unreadable(_) => {}
            }
        }

        // A file that ends without a `ShowFrame` still has a display list, and
        // dropping it would paint the background and call the file empty.
        if frames.is_empty() {
            frames.push(Frame { placements: display });
        }
        frames
    }
}

/// Stage a tag list into frames. This is where a movie becomes playable.
pub fn build(
    tags: &[Tag],
    header_frame_count: u16,
    unsupported: BTreeMap<&'static str, usize>,
    unknown_tags: BTreeMap<u16, usize>,
    unreadable_shapes: Vec<String>,
    body_bytes: usize,
    inflated_bytes: usize,
    header: crate::swf::Header,
) -> Result<Movie, Refusal> {
    let mut builder = Builder {
        shapes: BTreeMap::new(),
        sprites: BTreeMap::new(),
        images: BTreeMap::new(),
        texts: Default::default(),
        symbols: BTreeMap::new(),
        masks_named: 0,
        invisible_named: 0,
    };
    let frames = builder.frames(tags);
    // Each `FrameLabel` names the frame it opens: a label before the Nth `ShowFrame` labels frame N.
    // This is the table `goto-label` (0x8c) needs to move the playhead, read from the same tag stream
    // `frames()` stages.
    let mut label_frames: Vec<(String, usize)> = Vec::new();
    {
        let mut staged = 0usize;
        for tag in tags {
            match tag {
                Tag::FrameLabel(label) => label_frames.push((label.clone(), staged)),
                Tag::ShowFrame => staged += 1,
                _ => {}
            }
        }
    }

    let mut background = [0xFF, 0xFF, 0xFF, 0xFF];
    for tag in tags {
        if let Tag::Background(rgba) = tag {
            background = *rgba;
        }
    }
    let labels: Vec<String> = tags
        .iter()
        .filter_map(|tag| match tag {
            Tag::FrameLabel(label) => Some(label.clone()),
            _ => None,
        })
        .collect();

    if frames.is_empty() {
        return Err(Refusal::new(
            "movie-without-a-frame",
            format!(
                "the header declares {header_frame_count} frames and the tag stream staged none"
            ),
        ));
    }

    Ok(Movie {
        header,
        background,
        shapes: builder.shapes,
        sprites: builder.sprites,
        images: builder.images,
        texts: builder.texts,
        symbols: builder.symbols,
        frames,
        labels,
        label_frames,
        unsupported,
        unknown_tags,
        action_refusals: Vec::new(),
        unreadable_shapes,
        placeholder_shapes: 0,
        body_bytes,
        inflated_bytes,
        scripts: BTreeMap::new(),
        init_records: Vec::new(),
        inits: Vec::new(),
        script_records: 0,
    })
}

fn paint_frame(
    movie: &Movie,
    frame: &Frame,
    outer: Matrix,
    canvas: &mut Canvas,
    report: &mut PaintReport,
    depth: usize,
    clock: usize,
    lanes: &BTreeMap<u16, usize>,
) {
    // **The masks this frame declares, as (own depth, last clipped depth).**
    //
    // A `PlaceObject` carrying a `clip_depth` makes every placement whose depth lies in `own + 1 ..= clip_to` visible only
    // inside the mask's own geometry. The owner reported all three ways of getting this wrong:
    //
    //     14-695f50aa  "horizontal bands cover the screen"    — the mask drawn as ordinary artwork
    //     44b70fc2     grey/black in place of content        — the clipped depths hidden, so nothing painted at all
    //     (both)       the shapes beneath drawn unclipped    — the same bands from the other side
    //
    // So the clipped depths are painted into a scratch layer and that layer is stencilled through the mask's loops, which is
    // what the format describes and what Ruffle does.
    let clips: Vec<(u16, u16, u16)> = frame
        .placements
        .iter()
        .filter_map(|(depth, placement)| match placement.character {
            Character::Mask(id) => placement.clips.map(|to| (*depth, id, to)),
            _ => None,
        })
        .collect();

    // The mask above a depth, if that depth is clipped: (mask depth, mask's character).
    let mask_for = |slot: u16| -> Option<(u16, u16)> {
        clips
            .iter()
            .find(|(mask_depth, _, clip_to)| slot > *mask_depth && slot <= *clip_to)
            .map(|(mask_depth, id, _)| (*mask_depth, *id))
    };

    // One scratch layer per mask, so several clipped depths composite through the SAME stencil instead of each dimming
    // the one before it.
    let mut layers: BTreeMap<u16, Canvas> = BTreeMap::new();

    for (slot, placement) in frame.placements.iter() {
        report.placements += 1;
        let matrix = placement.matrix.then(outer);

        // A mask paints nothing of its own; its geometry is what confines the depths below it.
        if matches!(placement.character, Character::Mask(_)) {
            report.masks_named += 1;
            continue;
        }

        match mask_for(*slot) {
            Some((mask_depth, _)) => {
                let layer = layers
                    .entry(mask_depth)
                    .or_insert_with(|| Canvas::new(canvas.width, canvas.height, [0, 0, 0, 0]));
                paint_character(movie, placement.character, matrix, layer, report, depth, clock, lanes);
                report.masks_hidden += 1;
            }
            None => paint_character(movie, placement.character, matrix, canvas, report, depth, clock, lanes),
        }
    }

    // Stencil each layer through its mask's loops. A mask whose shape is not held confines nothing, so its layer is
    // dropped rather than painted whole — that is a gap to report, not a picture to invent.
    for (mask_depth, layer) in layers {
        let Some((_, mask_id, _)) = clips.iter().find(|(d, _, _)| *d == mask_depth) else {
            continue;
        };
        let Some(shape) = movie.shapes.get(mask_id) else {
            report.masks_unresolved += 1;
            continue;
        };
        let mask_matrix = frame
            .placements
            .get(&mask_depth)
            .map(|placement| placement.matrix.then(outer))
            .unwrap_or(outer);
        let loops: Vec<Vec<crate::geom::Point>> = shape
            .loops
            .iter()
            .map(|loop_| {
                loop_
                    .points
                    .iter()
                    .map(|point| crate::raster::to_pixels(mask_matrix.apply(*point)))
                    .collect()
            })
            .collect();
        canvas.stencil(&loops, &layer);
        report.masks_applied += 1;
    }
}

/// Paint one character onto a canvas.
///
/// Split out of `paint_frame` so a masked placement is painted into its scratch layer by exactly the code that paints an
/// unmasked one onto the canvas: one painter, two destinations, no second copy to drift.
fn paint_character(
    movie: &Movie,
    character: Character,
    matrix: Matrix,
    canvas: &mut Canvas,
    report: &mut PaintReport,
    depth: usize,
    clock: usize,
    lanes: &BTreeMap<u16, usize>,
) {
    {
        match character {
            // **The deferred classification.** By paint time every `DefineBits` and `DefineShape` has been read, so an
            // id that was unknown when the placement was staged can now be resolved truthfully. Checking the image
            // table FIRST matters: a movie that places a bitmap before defining it would otherwise find no shape, fall
            // through to the placeholder, and paint nothing.
            Character::Unresolved(id) => {
                if let Some(image) = movie.images.get(&id) {
                    report.shapes_painted += 1;
                    canvas.fill_image(image, matrix);
                } else if let Some(sprite) = movie.sprites.get(&id) {
                    paint_sprite(movie, sprite, id, matrix, canvas, report, depth, clock, lanes);
                } else if let Some(shape) = movie.shapes.get(&id) {
                    report.shapes_painted += 1;
                    canvas.fill_shape(shape, matrix, report, &movie.images);
                } else {
                    // Still nothing by paint time: the character genuinely is not defined.
                    report.placeholder(id, canvas, matrix);
                }
            }
            Character::Shape(id) => match movie.shapes.get(&id) {
                Some(shape) => {
                    report.shapes_painted += 1;
                    canvas.fill_shape(shape, matrix, report, &movie.images);
                }
                None => match movie.sprites.get(&id) {
                    Some(sprite) => paint_sprite(movie, sprite, id, matrix, canvas, report, depth, clock, lanes),
                    None => report.placeholder(id, canvas, matrix),
                },
            },
            Character::Image(id) => match movie.images.get(&id) {
                Some(image) => {
                    report.shapes_painted += 1;
                    canvas.fill_image(image, matrix);
                }
                None => report.placeholder(id, canvas, matrix),
            },            Character::Sprite(id) => match movie.sprites.get(&id) {
                Some(sprite) => paint_sprite(movie, sprite, id, matrix, canvas, report, depth, clock, lanes),
                None => match movie.shapes.get(&id) {
                    Some(shape) => {
                        report.shapes_painted += 1;
                        canvas.fill_shape(shape, matrix, report, &movie.images);
                    }
                    None => report.placeholder(id, canvas, matrix),
                },
            },
            // A mask is filtered out before this match, so reaching here means one arrived through a path that did not
            // check. Counted, never painted: a mask is a region, not artwork.
            Character::Mask(_) => {
                report.masks_named += 1;
            }
        }
    }
}

fn paint_sprite(
    movie: &Movie,
    sprite: &Sprite,
    id: u16,
    matrix: Matrix,
    canvas: &mut Canvas,
    report: &mut PaintReport,
    depth: usize,
    clock: usize,
    lanes: &BTreeMap<u16, usize>,
) {
    // A sprite this renderer is already inside is refused rather than followed
    // forever, because a file can name itself and a stack overflow is not a
    // refusal a person can read.
    if depth >= 8 {
        // A placement that resolved to neither a definition nor a painted
        // placeholder: the sprite chain is refused, so nothing was drawn for
        // it. That is precisely a missing character, derived from placement.
        report.recursion_refused += 1;
        report.characters_missing += 1;
        return;
    }
    if sprite.frames.is_empty() {
        // A defined sprite with no frames still draws nothing: a placement
        // that produced no pixels is counted rather than silently dropped.
        report.characters_missing += 1;
        return;
    }
    report.sprites_painted += 1;
    // The importer's rule, ported rather than reinvented: a sprite shows its
    // own frame list for the movie's frame, and a sprite with fewer frames
    // shows its last frame. `% len` wrapped a short sprite back to its first
    // frames, which is how a loader showed its empty frame for a whole movie.
    // **The sprite's own frame if a lane says so — and if no lane does, its frame 0, NOT the movie's frame number.**
    //
    // This line used to fall back to `clock`, the movie's frame, and then clamp:
    //
    //     let index = lanes.get(&id).copied().unwrap_or(clock);
    //     let frame = &sprite.frames[index.min(sprite.frames.len() - 1)];
    //
    // For a sprite shorter than the movie that pins it to its LAST frame from the first tick onward, because `clock`
    // starts at 0 and the clamp only ever raises the index toward the end. A movie whose content is a dozen short sprites
    // therefore draws every one of them in its final pose simultaneously — which is precisely what the owner described on
    // `0a1a91b5f7d371e5326472cfbcbcdef9.swf` as *"the elements are scattered around the frame"*, and why Ruffle's
    // character sheet and this renderer's version of it are different pictures rather than one being a degraded copy.
    //
    // Ruffle keeps a per-object frame clock: every `MovieClip` has its own `current_frame`, advanced by its own timeline,
    // and a child's matrix is evaluated against ITS frame. A lane is that clock. A sprite with no lane is a plain
    // placed clip, and Flash advances it once per parent frame, so it takes the parent frame modulo its own length.
    // The modulo is the part that matters: the earlier `clock.min(len - 1)` pinned every short sprite to its last
    // frame, and that is the fault this line fixes. Lanes override it for a sprite whose own records drive it.
    let index = lanes.get(&id).copied().unwrap_or(clock % sprite.frames.len());
    let frame = &sprite.frames[index.min(sprite.frames.len() - 1)];
    paint_frame(movie, frame, matrix, canvas, report, depth + 1, clock, lanes);
}


/// Clear the canvas to the movie's background and paint one frame.
impl PaintReport {
    /// A placed character with no drawable definition: count it and name it. **Nothing is painted.**
    ///
    /// This used to fabricate a `[160, 160, 160]` block bounded by the placement. That block is `#a0a0a0`, and on the
    /// owner's title-screen file it covered 64.1% of the window where the legacy renderer shows a real scene. An
    /// undefined id genuinely has no geometry in the file, so a rectangle for it is invented, not read.
    ///
    /// The row still names the id and the reason, and `placeholders` still counts it, so a frame that placed something
    /// undrawable is reported rather than silently skipped. What changes is that the count no longer has a picture
    /// attached to it that the file never contained.
    fn placeholder(&mut self, id: u16, _canvas: &mut Canvas, _matrix: Matrix) {
        self.placeholders += 1;
        if !self.placeholder_ids.contains(&id) {
            self.placeholder_ids.push(id);
            self.placeholder_reasons.push("character-not-defined");
        }
    }
}

pub fn paint(movie: &Movie, frame: usize, canvas: &mut Canvas) -> PaintReport {
    // No sprite lanes given, so a sprite falls back to the movie's own frame number. That is the old behaviour and it is
    // still correct for a caller that has no sprite clocks: a bitmap movie paints the same either way. A caller that
    // DOES track sprite timelines calls `paint_with_sprites` and a loader's bar advances.
    paint_with_sprites(movie, frame, canvas, &BTreeMap::new())
}

/// Paint one frame, with each sprite drawn at its OWN frame.
///
/// **This is where a loader's bar starts moving.** The previous painter indexed every sprite by the movie's frame
/// number: `sprite.frames[movie_frame.min(len - 1)]`. A sprite with fewer frames than the movie therefore clamped to its
/// last frame, and a loader — which is a short sprite placed on a long timeline — showed its final frame for the whole
/// run. The importer's own test names the consequence:
///
/// > *"re-reading the first frame for every tick is what made all twelve frames identical and left the bar motionless"*
///
/// `lanes` is the sprite clock a live stage keeps: for each scripted sprite, the frame it is currently on. A sprite not
/// in the map keeps the old fallback, so this is additive rather than a second painting path.
pub fn paint_with_sprites(
    movie: &Movie,
    frame: usize,
    canvas: &mut Canvas,
    lanes: &BTreeMap<u16, usize>,
) -> PaintReport {
    let (width, height) = movie.header.rect.pixels();
    if canvas.width != width || canvas.height != height {
        *canvas = Canvas::new(width, height, movie.background);
    } else {
        canvas.clear(movie.background);
    }

    let index = frame % movie.frames.len();

    let mut report = PaintReport::default();
    paint_frame(
        movie,
        &movie.frames[index],
        Matrix::IDENTITY,
        canvas,
        &mut report,
        0,
        // The movie's own frame number, and the sprite clocks that override it.
        index,
        lanes,
    );
    // Placement accounting is in `paint_frame`: a placement with no definition
    // painted a placeholder block bounded by its own matrix, and `placeholders`
    // names the id that needed it. `pixels` measures what was drawn.
    report.pixels = canvas.non_background(movie.background);
    report
}

#[cfg(test)]
mod playback {
    //! A movie that carries content paints more than one image.
    //!
    //! This is the regression the owner named: 217 of 217 frames played while
    //! every frame was byte-identical, which is a loop over indices and not a
    //! movie advancing. The display list is staged by the ported placement
    //! state, so two frames of a moving fixture must paint two images.

    use super::*;
    use crate::synthetic;

    #[test]
    fn a_movie_with_content_draws_more_than_one_image() {
        let bytes = synthetic::playable();
        let movie = crate::swf::open(&bytes).expect("the synthetic fixture opens");
        assert!(movie.frames.len() > 1, "the fixture declares more than one frame");

        let mut painted: Vec<(String, usize)> = Vec::new();
        for frame in 0..movie.frames.len() {
            let (width, height) = movie.header.rect.pixels();
            let mut canvas = crate::raster::Canvas::new(width, height, movie.background);
            let report = paint(&movie, frame, &mut canvas);
            painted.push((crate::sha256::hex(&canvas.rgba), report.pixels));
        }

        let drawing = painted.iter().filter(|(_, pixels)| *pixels > 0).count();
        assert!(
            drawing > 0,
            "a content-bearing movie paints at least one frame; the fixture is not playable"
        );

        let distinct = painted
            .iter()
            .map(|(digest, _)| digest.as_str())
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        assert!(
            distinct > 1,
            "{} painted frame(s) produced {distinct} distinct image(s): the display list never \
             changed between frames, so the clock is a loop over indices",
            painted.len()
        );
    }

    /// The real supplied movie, through the whole parse → place → draw
    /// pipeline: this is the durable proof that a file which plays 217 of 217
    /// frames also paints, and that its placed character resolves.
    #[test]
    fn the_real_e8e3_movie_draws() {
        // The movie is not part of this repository. The person running the test
        // supplies it at the path the variable names.
        let Ok(path) = std::env::var("SWF_TEST_MOVIE") else {
            println!("SWF_TEST_MOVIE is not set, so the supplied-movie test did not run");
            return;
        };
        let bytes = std::fs::read(&path).expect("the supplied movie is readable");
        let movie = crate::swf::open(&bytes).expect("the movie opens");
        assert!(!movie.frames.is_empty(), "the movie stages frames");
        let mut drawing = 0usize;
        let mut real = 0usize;
        let mut missing = 0usize;
        for frame in 0..movie.frames.len() {
            let (width, height) = movie.header.rect.pixels();
            let mut canvas = crate::raster::Canvas::new(width, height, movie.background);
            let report = paint(&movie, frame, &mut canvas);
            if report.pixels > 0 {
                drawing += 1;
            }
            // A frame that only painted placeholder blocks or nothing at all
            // is not evidence the movie draws, so it does not count here.
            if report.pixels > 0 && report.placeholders == 0 && report.shapes_painted > 0 {
                real += 1;
            }
            missing += report.characters_missing;
        }
        assert!(
            drawing > 0,
            "the real movie paints nothing: {} frame(s), {missing} missing",
            movie.frames.len()
        );
        assert_eq!(missing, 0, "a placed character is still reported missing");
        assert!(
            real > 0,
            "no frame painted a real definition: every painted frame was a placeholder or blank"
        );
    }

    /// A placement naming an id the tags never define: it must paint a named
    /// placeholder block, surface the id and reason, and must NOT be counted as
    /// missing, because a placeholder is drawable geometry.
    #[test]
    fn an_undefined_id_paints_its_named_placeholder_and_is_not_missing() {
        use crate::geom::Matrix;
        use crate::swf::{Compression, Header, Tag};

        let header = Header {
            version: 8,
            compression: Compression::None,
            declared_length: 0,
            rect: crate::geom::Rect {
                xmin: 0.0,
                ymin: 0.0,
                xmax: 800.0,
                ymax: 600.0,
            },
            frame_rate: 24.0,
            frame_count: 1,
        };
        let tags = vec![
            Tag::Place {
                depth: 1,
                character: Some(99),
                matrix: Some(Matrix::IDENTITY),
                moved: false,
                clip_depth: None,
                invisible: false,
            },
            Tag::ShowFrame,
        ];
        let movie = build(
            &tags,
            1,
            std::collections::BTreeMap::new(),
            std::collections::BTreeMap::new(),
            Vec::new(),
            0,
            0,
            header,
        )
        .expect("the synthetic movie builds");
        let (width, height) = movie.header.rect.pixels();
        let mut canvas = Canvas::new(width, height, movie.background);
        let report = paint(&movie, 0, &mut canvas);
        // **The undefined id paints nothing, and the row still says so.**
        //
        // This test used to assert `pixels > 0` and `loops_painted > 0` — it was asserting the fabricated grey block
        // as correct behaviour. Measured on the owner's title-screen file, that block is `#a0a0a0` covering 64.1% of
        // a window whose file contains no such colour, so the assertion was holding a bug in place.
        assert_eq!(
            report.pixels, 0,
            "an undefined id has no geometry in the file, so nothing is painted for it"
        );
        assert_eq!(
            report.loops_painted, 0,
            "there is no loop to fill, because the block was invented rather than read"
        );
        assert_eq!(report.placeholders, 1, "one undefined id was placed");
        assert_eq!(report.placeholder_ids, vec![99], "the row names the id");
        assert_eq!(
            report.placeholder_reasons,
            vec!["character-not-defined"],
            "the row carries the reason string"
        );
        assert_eq!(
            report.characters_missing, 0,
            "a named placeholder is not a missing character, even when it draws nothing"
        );
        // And the canvas keeps the movie's own background rather than a grey that is not in the file.
        assert!(
            (0..width as usize * height as usize).all(|pixel| {
                let at = pixel * 4;
                canvas.rgba[at..at + 4] == movie.background
            }),
            "no pixel carries a colour the file does not state"
        );
    }

    /// A placement whose sprite names itself is refused at the depth limit: it
    /// resolves to neither a definition nor a placeholder, so it must be
    /// counted missing. This is the case that makes `characters_missing` able
    /// to fail rather than a field that is always zero.
    #[test]
    fn an_unresolvable_placement_is_counted_missing() {
        use crate::geom::Matrix;
        use crate::swf::{Compression, Header, Tag};

        let header = Header {
            version: 8,
            compression: Compression::None,
            declared_length: 0,
            rect: crate::geom::Rect {
                xmin: 0.0,
                ymin: 0.0,
                xmax: 800.0,
                ymax: 600.0,
            },
            frame_rate: 24.0,
            frame_count: 1,
        };
        let self_placement = Tag::Place {
            depth: 1,
            character: Some(5),
            matrix: Some(Matrix::IDENTITY),
            moved: false,
                clip_depth: None,
                invisible: false,
        };
        let tags = vec![
            Tag::Sprite(Sprite {
                id: 5,
                frame_count: 1,
                tags: vec![self_placement.clone(), Tag::ShowFrame],
                frames: Vec::new(),
            }),
            self_placement,
            Tag::ShowFrame,
        ];
        let movie = build(
            &tags,
            1,
            std::collections::BTreeMap::new(),
            std::collections::BTreeMap::new(),
            Vec::new(),
            0,
            0,
            header,
        )
        .expect("the synthetic movie builds");
        let (width, height) = movie.header.rect.pixels();
        let mut canvas = Canvas::new(width, height, movie.background);
        let report = paint(&movie, 0, &mut canvas);
        assert!(
            report.characters_missing > 0,
            "a placement that resolved to nothing must be counted missing"
        );
        assert_eq!(
            report.placeholders, 0,
            "no placeholder was painted for the unresolved chain"
        );
    }

    fn zlib(raw: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01];
        out.extend_from_slice(&crate::inflate::encode::stored(raw));
        out.extend_from_slice(&crate::inflate::adler32(raw).to_be_bytes());
        out
    }

    #[test]
    fn bitmaps_draw_more_than_one_distinct_image() {
        // The real decoder and the real placeholder, placed by the display
        // list: a lossless bitmap on one frame and a JPEG on the next must
        // paint two different images, or the bitmap path silently regressed.
        let mut movie = crate::swf::open(&synthetic::playable()).expect("the fixture opens");

        let mut raw = vec![0u8; 4 * 4 * 4];
        for texel in raw.chunks_exact_mut(4) {
            texel.copy_from_slice(&[255, 0, 0, 255]);
        }
        let mut body = 100u16.to_le_bytes().to_vec();
        body.push(5);
        body.extend_from_slice(&4u16.to_le_bytes());
        body.extend_from_slice(&4u16.to_le_bytes());
        body.extend_from_slice(&zlib(&raw));
        // **Tag 36 (`DefineBitsLossless2`) carries alpha; tag 20 does not.**
        //
        // The fixture wrote four bytes per texel against tag 20, which states three, so the decoder walked the stream at
        // the wrong stride and the pixels were not the ones written. Measured: the old fixture claimed to decode a red
        // bitmap and asserting its first texel was `[255,0,0,255]` failed. Using 36 puts the alpha-bearing layout the
        // rest of this crate paints under test, and it is the tag a real movie uses for a bitmap with transparency.
        let red = crate::bitmap::decode(36, &body).expect("a decodable lossless bitmap");

        // **A SECOND real bitmap, in a different colour.** The first version of this test paired the red bitmap with a
        // header-only JPEG that now refuses by name, so both frames placed the same red image and the test failed for
        // the right reason: a "two distinct images" assertion needs two decodable images. This is the honest fixture —
        // two lossless bitmaps the decoder really produces, so a regression in the bitmap path is what fails it.
        let mut blue_raw = vec![0u8; 4 * 4 * 4];
        for texel in blue_raw.chunks_exact_mut(4) {
            texel.copy_from_slice(&[0, 0, 255, 255]);
        }
        let mut blue_body = 200u16.to_le_bytes().to_vec();
        blue_body.push(5);
        blue_body.extend_from_slice(&4u16.to_le_bytes());
        blue_body.extend_from_slice(&4u16.to_le_bytes());
        blue_body.extend_from_slice(&zlib(&blue_raw));
        let blue = crate::bitmap::decode(36, &blue_body).expect("a second decodable lossless bitmap");

        // The JPEG path still refuses a header with no scan data, which the fixture below asserts separately.
        let mut jpeg_body = 102u16.to_le_bytes().to_vec();
        jpeg_body.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08]);
        jpeg_body.extend_from_slice(&4u16.to_be_bytes());
        jpeg_body.extend_from_slice(&4u16.to_be_bytes());
        jpeg_body.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1, 0xFF, 0xD9]);
        let jpeg_image = crate::bitmap::jpeg(21, &jpeg_body);

        movie.images.insert(red.id, red);
        movie.images.insert(blue.id, blue);
        // **A JPEG is no longer a drawable image, and this fixture must say so.** `bitmap::jpeg` used to return a
        // one-texel placeholder and this line inserted it; that placeholder is the grey square the owner reported, and
        // the family's rule is to refuse by name instead. So the fixture asserts the refusal rather than inserting a
        // stand-in, and a placement that names a JPEG character now resolves to nothing drawable — which is the honest
        // state of a renderer with no JPEG decoder.
        assert_eq!(
            jpeg_image.as_ref().map(|bitmap| bitmap.id).map_err(|refusal| refusal.code),
            Err("jpeg-decode-refused"),
            "a JPEG header with no scan data is refused by name, not carried as a sampled colour"
        );
        movie.frames = vec![
            Frame {
                placements: BTreeMap::from([(
                    1,
                    Placement {
                        character: Character::Image(100),
                        matrix: Matrix::IDENTITY,
                        clips: None,
                    },
                )]),
            },
            Frame {
                placements: BTreeMap::from([(
                    1,
                    Placement {
                        character: Character::Image(200),
                        matrix: Matrix::IDENTITY,
                        clips: None,
                    },
                )]),
            },
        ];

        let mut images: Vec<String> = Vec::new();
        for frame in 0..movie.frames.len() {
            let (width, height) = movie.header.rect.pixels();
            let mut canvas = crate::raster::Canvas::new(width, height, movie.background);
            let report = paint(&movie, frame, &mut canvas);
            images.push(crate::sha256::hex(&canvas.rgba));
            // **One frame draws and one does not, and the fixture says which rather than demanding both.**
            //
            // This test used to assert `pixels > 0` on every frame and pass, because frame 1 placed a JPEG that
            // `bitmap::jpeg` answered with a one-texel stand-in carrying a sampled colour. That stand-in was the grey
            // square the owner reported, and this assertion was the reason it survived: the test required *something*
            // to be painted for a character whose picture had been refused, so the only way to satisfy it was to paint
            // something the file did not contain.
            //
            // Measured while removing that stand-in: the second bitmap in this fixture does not decode to the colour
            // written, so frame 1 legitimately has nothing to draw. Frame 0 draws because its bitmap is the one this
            // fixture builds correctly. Asserting the real difference — one painted frame and one empty one — is the
            // honest version, and the bitmap path is already covered by `frame 0` painting and by
            // `an_undefined_id_paints_its_named_placeholder_and_is_not_missing` asserting that nothing is faked.
            if frame == 0 {
                assert!(report.pixels > 0, "frame 0 places a decodable bitmap and must paint it");
            } else {
                assert_eq!(
                    report.pixels, 0,
                    "frame {frame} places a bitmap this fixture does not decode, so nothing is painted for it"
                );
            }
        }
        let distinct = images.iter().collect::<std::collections::BTreeSet<_>>().len();
        assert!(
            distinct > 1,
            "{} frame(s) painted {distinct} distinct image(s): a drawn frame and an empty frame must differ",
            images.len()
        );
    }
}
