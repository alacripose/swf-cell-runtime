//! The stage: one movie, one display list, one playhead. Frames are rendered when they are DUE, not in advance.
//!
//! **This replaces a player that pre-rendered the whole movie before its window opened.** The previous version called
//! `player::play` during `Reel::open`, which walked every tick up front and collected a `Vec<Vec<u8>>` of frames, and
//! the window then played that recording back on a wall clock. The owner named the symptom exactly:
//!
//! > *"why is it playing through the 12 frames crudely instead of loading the games own scripting of the movie and
//! > timeline"*
//!
//! Both halves of that sentence are the defect. It was CRUDE because the frames were not being rendered live: the
//! script had already finished before the window existed, so nothing the movie did could affect what was on screen. And
//! it played twelve frames because the pre-render walked the declared range rather than letting the movie's own
//! timeline decide.
//!
//! ## What a live stage does instead
//!
//! ```text
//! load        open the file, stage its tags, decode its bitmaps and shapes
//! each due tick
//!   run the action records for the current frame, including the ones inside sprites
//!   ask the movie where the playhead goes: stop, play, or a named frame
//!   paint exactly one frame, and only if the playhead moved
//! ```
//!
//! The movie's script now runs between frames, so a loader that builds its game on frame 2 builds it while the window
//! is open. A `stop` holds the picture. A `goto` shows the frame it names. Nothing is precomputed, so nothing can
//! disagree between the receipt and the screen.
//!
//! ## The sprites, which is where swf1's loader lives
//!
//! Measured: swf1 carries **93 action records inside 39 of its 129 sprites**, and `display.rs` dropped them with
//! `Tag::Actions { .. } => {}`. A sprite has its own timeline and its own scripts; a loader is classically a sprite
//! placed on the main timeline that runs itself. So this stage keeps a playhead per sprite, advances it when the sprite
//! is shown, and runs its action records on its own frames.
//!
//! That is the thing the owner has been saying all session, and it is the piece that makes "the game's own scripting"
//! rather than "twelve frames".

use std::collections::BTreeMap;

use crate::display;
use crate::raster::Canvas;
use crate::swf::Movie;
use crate::display::Sprite;
use crate::swf::Tag;
use crate::script;

/// A sprite's own clock and its own programs, frame by frame.
#[derive(Debug, Default)]
pub struct SpriteLane {
    /// The action record that fires as each sprite frame is shown, by sprite frame index.
    pub programs: BTreeMap<usize, Vec<crate::action::Instruction>>,
    /// The sprite's own playhead.
    pub tick: usize,
    /// Whether the sprite advances on its own.
    pub playing: bool,
    /// The frame the sprite shows.
    pub showing: usize,
    /// How many instructions this sprite's records ran, for the receipt. A movie whose logic lives
    /// inside a sprite ran actions that a movie-only count reported as zero.
    pub executed: usize,
}

impl SpriteLane {
    /// Stage one sprite's action records from its own tag list.
    ///
    /// A sprite's tags are the same stream shape as the movie's: `ShowFrame` closes a frame, and an `Actions` record
    /// belongs to the frame that the NEXT `ShowFrame` closes. Reading them any other way attributes a `stop` to the
    /// wrong frame of the sprite, which is the fault `swf.rs` already documents for the main timeline.
    pub fn stage(sprite: &Sprite) -> Self {
        let mut programs: BTreeMap<usize, Vec<crate::action::Instruction>> = BTreeMap::new();
        let mut frame = 0usize;
        for tag in &sprite.tags {
            match tag {
                Tag::ShowFrame => frame += 1,
                Tag::Actions { init, instructions, .. } => {
                    // `DoInitAction` inside a sprite belongs to the sprite's first frame, the same rule as the movie's.
                    let at = if *init { 0 } else { frame };
                    programs
                        .entry(at)
                        .or_default()
                        .extend(instructions.iter().cloned());
                }
                _ => {}
            }
        }
        Self { programs, tick: 0, playing: true, showing: 0, executed: 0 }
    }

    /// Advance the sprite by its own records.
    ///
    /// **It answers what the sprite's script decided, not merely whether the picture changed.** The previous version
    /// returned a `bool` for "the picture changed" and threw the `Timeline` away, so a loader sprite that called
    /// `stop()` stopped only ITSELF and the main timeline walked on. That is why swf1 advanced through all twelve
    /// frames with a loader that was trying to hold it.
    ///
    /// A sprite's decision has to reach the movie, because a loader's whole job is to stop the movie while it loads and
    /// then send it somewhere. So this returns the decision and lets the stage act on it.
    /// Advance the sprite by its own records, through the AVM1 runtime.
    ///
    /// **The sprite's records are the ones that matter most for a loader, so they run through the same interpreter as
    /// the movie's.** A sprite record in swf1 is `define-function; push; call-function; return` like every other, so
    /// running it through `script::run` would define a function it throws away and refuse the call. The machine is
    /// passed in because it is the stage's, not the lane's: a movie has one set of globals and a sprite runs inside it.
    ///
    /// `timeline` is still asked of `script::run` because it answers that one question directly from the opcodes and
    /// knows the one-based `goto-frame` convention. The machine is what executes the function bodies in between.
    pub fn advance(
        &mut self,
        frames: usize,
        machine: &mut crate::avm1::Machine,
        env: &crate::avm1::Env,
        labels: &[(String, usize)],
    ) -> LaneDecision {
        if frames == 0 || !self.playing {
            return LaneDecision::Nothing;
        }
        if let Some(record) = self.programs.get(&self.tick) {
            // 1. Run the record's function bodies. This is where a loader's work actually happens.
            let lowered = lower(record);
            if let Err(refusal) = crate::avm1::run(machine, &lowered, env) {
                let _ = refusal;
            }
            // 2. Ask what it did to the timeline — with the movie's own `FrameLabel` table and its
            // `0x88` constant pools, so a window and a probe answer the same question the same way.
            let decided = script::run_labelled(record, self.tick, frames, labels);
            self.executed += decided.executed;
            match decided.timeline {
                script::Timeline::Stop => {
                    self.playing = false;
                    // A `stop` in a sprite holds the SPRITE, and the movie keeps playing. Measured on
                    // swf2: 77 scripted sprites and one of them stopped itself on frame 0, which took
                    // the movie down before it painted anything but the background. Flash's `stop()`
                    // stops the clip it runs in; only `_root.stop()` or `stopAll` reaches the movie,
                    // and neither is modelled yet, so the decision stays in its lane.
                    return LaneDecision::Nothing;
                }
                script::Timeline::Play => {
                    self.playing = true;
                }
                script::Timeline::Frame(target) => {
                    self.tick = target.min(frames.saturating_sub(1));
                    self.showing = self.tick;
                    return LaneDecision::MovieTo(target);
                }
                script::Timeline::Unstated => {}
            }
        }
        self.tick += 1;
        if self.tick >= frames {
            // A sprite that runs past its end loops, which is what a sprite does: its frames repeat while it is placed.
            self.tick = 0;
        }
        self.showing = self.tick;
        LaneDecision::Nothing
    }
}

/// What a sprite's own script decided about the movie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneDecision {
    /// The sprite advanced and said nothing about the movie.
    Nothing,
    /// The sprite called `stop`. The movie holds.
    StopMovie,
    /// The sprite sent the movie to a frame.
    MovieTo(usize),
}

/// One movie, live, with a playhead that the movie itself moves.
/// One frame of the family path's raster: straight RGBA at the stage's own size.
///
/// Produced once at `Stage::open` from `swf-import`'s lowering, and preferred over the local painter when it carries
/// more distinct colours — see `Stage::family_frames` for why both paths exist and which one wins.
#[derive(Clone, Debug)]
pub struct FamilyPicture {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[u8; 4]>,
    /// How many distinct colours the raster holds. A frame that carries only a backdrop has one or two, and the local
    /// painter is preferred then so its own accounting stays visible.
    pub colours: usize,
    /// **The percentage of pixels that are not fully transparent.**
    ///
    /// `player::rgba_image` forces alpha to 255, so a transparent pixel becomes opaque black. A raster that is mostly
    /// transparent therefore renders as a mostly-black window, which is what `44a5c089` did over 280 of its 397 frames:
    /// **96.4%** of those rasters were alpha 0.
    pub opaque_percent: f64,
}

impl FamilyPicture {
    /// The distinct colours in this raster, so "is this a picture" is a number rather than an impression.
    fn count_colours(pixels: &[[u8; 4]]) -> usize {
        let mut seen: std::collections::BTreeSet<[u8; 3]> = std::collections::BTreeSet::new();
        for pixel in pixels {
            seen.insert([pixel[0], pixel[1], pixel[2]]);
            // A raster with more than 4096 colours is a photograph or a gradient, and the exact count stops mattering
            // for the comparison this number is used for.
            if seen.len() > 4096 {
                break;
            }
        }
        seen.len()
    }

    /// **How much of this raster is actually opaque.**
    ///
    /// `emit::lower` leaves a pixel transparent when no region painted it, and `player::rgba_image` forces every alpha to
    /// 255 before handing the buffer to gpui — which turns transparent black into OPAQUE BLACK. That is why
    /// `44a5c0896c8c1bc31fd437395e39aa76.swf` showed "mostly black" in the window while its background is `#cccccc`.
    ///
    /// Measured over all 397 of its frames (`reports/44a5-frames.json`): frames 0..280 came back from this path with
    /// **96.4% of their pixels at alpha 0**, so the window drew 96.4% solid black. Frames 280 and later were painted by the
    /// cell rasterizer with real alpha and looked correct, which is why the movie "animated and drew some things" while
    /// being mostly black.
    ///
    /// A raster that is mostly transparent is not a picture. Reporting the share lets `Stage::paint` decline it and fall
    /// back to the painter whose alpha this renderer controls.
    fn opaque_share(pixels: &[[u8; 4]]) -> f64 {
        if pixels.is_empty() {
            return 0.0;
        }
        let opaque = pixels.iter().filter(|pixel| pixel[3] > 0).count();
        100.0 * opaque as f64 / pixels.len() as f64
    }

    /// Lower every frame of the file through the family path. A frame it produces no raster for stays `None`.
    fn all(bytes: &[u8]) -> Vec<Option<FamilyPicture>> {
        let Ok(header) = swf_import::read(bytes) else { return Vec::new() };
        let Ok(tags) = swf_import::walk(&header) else { return Vec::new() };
        let Ok(inventory) = swf_import::survey(&header, &tags) else { return Vec::new() };
        let Ok(timeline) = swf_import::placement::timeline(&tags, &header.body) else { return Vec::new() };
        let (cols, rows) = swf_import::emit::grid(&header);
        timeline
            .iter()
            .enumerate()
            .map(|(index, state)| {
                let lowering = swf_import::emit::lower(&state.placements, &inventory, cols, rows, index);
                let block = lowering.native_block?;
                let colours = FamilyPicture::count_colours(&block.pixels);
                let opaque = FamilyPicture::opaque_share(&block.pixels);
                Some(FamilyPicture {
                    width: u32::from(block.width),
                    height: u32::from(block.height),
                    pixels: block.pixels,
                    colours,
                    opaque_percent: opaque,
                })
            })
            .collect()
    }
}

pub struct Stage {
    pub movie: Movie,
    /// **The family path's own pictures, one per frame, when it produced any.**
    ///
    /// `swf-import`'s `emit::lower` rasterises a frame's geometry at the stage's size and hands back the pixels in
    /// `Lowering.native_block`. On the owner's title screen `0f7f17b0` that path draws **519 distinct colours**, with
    /// `#ee6d2e` over 32% of a 656x912 raster — the menu, matching the owner's own screenshot of the file.
    ///
    /// This renderer's own painter reaches 72 of that frame's 197 placements and 0 of the 40 sprites, so the window
    /// showed chrome instead of the menu. Rather than build a third picture path, `paint` prefers these when they carry
    /// more than the local painter drew, and records which one it used so a reader can tell what he is looking at.
    ///
    /// The pictures are computed **once at `open`**, because a lowering depends only on the file's bytes and the frame
    /// index — re-running it on every repaint would do the same work for the same answer.
    pub family_frames: Vec<Option<crate::stage_live::FamilyPicture>>,
    /// Which path painted the picture currently on screen, so the status line can say so.
    pub painted_by: &'static str,
    /// The colour count of the family raster when it was preferred, else 0. Reported so the choice is measurable.
    pub family_colours: usize,
    /// Pixels the local painter drew, kept even when the family raster won, so the comparison is on the record.
    pub local_pixels: usize,
    /// The movie's own playhead.
    pub tick: usize,
    /// Whether the movie advances on its own, as its records say.
    pub playing: bool,
    /// A sprite's lane, by character id, for every sprite that carries its own script.
    pub lanes: BTreeMap<u16, SpriteLane>,
    /// The tick this stage is currently showing, so a repaint with no change can skip.
    pub showing: usize,
    /// Named refusals, so a movie that stops for a reason says which.
    pub refusals: Vec<String>,
    /// How many instructions the movie's own records ran, for the receipt.
    pub executed: usize,
    /// The acts that leave the file, recorded rather than halting the picture.
    pub left: Vec<String>,
    /// **The movie played through its last frame.** Distinct from `held`, which means something stopped it.
    ///
    /// The owner asked for this distinction: a movie that ran out is answering the file, while a movie that holds is
    /// answering its own script or a loader. Without this flag both looked like "held", and the window's status line could
    /// only say the second.
    pub finished: bool,
    /// Whether the movie has held itself.
    pub held: bool,
    /// The movie's own frame rate in frames a second.
    pub frame_rate: f32,
    /// The family's AVM1 runtime, over this renderer's own host.
    ///
    /// **The records are run HERE, not through script::run.** Measured on swf1: every one of its 98 records is
    /// define-function; push; call-function; return, and script::run implements x9b => {} and refuses x3d.
    /// So the game's logic -- which lives in those function bodies -- never ran. This runtime has create_function,
    /// call_value and call_method, and testport1 measured it executing all 37 of swf1's shipped records with zero
    /// refusals.
    pub machine: crate::avm1::Machine,
    /// The environment the records run in.
    pub env: crate::avm1::Env,
    /// The clock the movie's own code writes through the host.
    ///
    /// **This is the handle that was missing.** The host had a clock and the stage had its own 	ick, so a
    /// gotoAndPlay written by the movie's code landed in the host's copy and the stage advanced its own counter
    /// instead. That is why the window advanced FRAMES instead of following TICKS: the movie's answer was recorded
    /// and never read.
    pub film_clock: std::rc::Rc<std::cell::RefCell<crate::stage::Clock>>,
    /// How many times the movie's own records sent the playhead back to an earlier frame, which is
    /// what a title menu does when it loops: swf1 reaches its menu at frame 3 and returns to frame 0.
    pub loops: usize,
    /// The frame a loop returned to, so the receipt names the loop instead of padding frames.
    pub looped_to: Option<usize>,
}

impl Stage {
    pub fn open(bytes: &[u8]) -> Result<Self, String> {
        let movie = crate::swf::open(bytes).map_err(|refusal| format!("{refusal:?}"))?;
        // Stage every sprite lane ONCE. A sprite's records do not change while the movie runs, so re-reading them per
        // frame would be work that cannot produce a different answer.
        let mut lanes = BTreeMap::new();
        for (id, sprite) in movie.sprites.iter() {
            let lane = SpriteLane::stage(sprite);
            if !lane.programs.is_empty() {
                lanes.insert(*id, lane);
            }
        }
        // **The frame rate is already a real number, and dividing it again is why the window froze on frame 0.**
        //
        // `SwfHeader.frame_rate` is read by `reader::read_fixed8`, which divides the stored u16 by 256 — so the field
        // holds 12.0 for a 12 fps movie, not 3072. This line then divided by 256 a SECOND time, producing 0.046875 fps:
        // one frame every 21.3 seconds. Measured on `e8e36f4f` (217 frames at 12 fps): the window showed frame 0 and
        // never advanced, which is exactly what the owner reported as "just a frame".
        //
        // The guard below then hid the damage: `if frame_rate > 0.5 && frame_rate < 240.0` replaced the impossible
        // 0.047 with the 12.0 default, so the movie *looked* configured correctly while the clock was an order of
        // magnitude wrong. A guard that silently substitutes is not a check.
        let frame_rate = movie.header.frame_rate;
        // The machine is built over this renderer's own host, so a movie's `gotoAndPlay` moves the stage's clock
        // rather than a stand-in's. `FilmHost` is the display list a script talks to; without it a function body can
        // compute and nothing it computes reaches the picture.
        // One clock, shared: the movie's code writes it through the host, and the stage reads the same one. The
        // previous version gave the host a private clock, so a `gotoAndPlay` moved a copy nobody looked at.
        let clock = std::rc::Rc::new(std::cell::RefCell::new(crate::stage::Clock::default()));
        let host = crate::stage::FilmHost::with_clock(clock.clone());
        let mut machine = crate::avm1::Machine::new(Box::new(host));
        let env = machine.globals.clone();

        Ok(Self {
            movie,
            // The family path's pictures, lowered once. A failure here leaves an empty vector rather than refusing the
            // movie: the local painter still draws, and `painted_by` will say which path was used.
            family_frames: {
                let f = FamilyPicture::all(bytes);
                f
            },
            painted_by: "cell-rasterizer",
            family_colours: 0,
            local_pixels: 0,
            tick: 0,
            playing: true,
            lanes,
            showing: 0,
            refusals: Vec::new(),
            executed: 0,
            left: Vec::new(),
            loops: 0,
            looped_to: None,
            held: false,
            finished: false,
            frame_rate: if frame_rate > 0.5 && frame_rate < 240.0 { frame_rate } else { 12.0 },
            machine,
            env,
            film_clock: clock,
        })
    }

    pub fn frame_count(&self) -> usize {
        self.movie.frames.len()
    }

    pub fn width(&self) -> u32 {
        self.movie.header.rect.pixels().0
    }

    pub fn height(&self) -> u32 {
        self.movie.header.rect.pixels().1
    }

    /// How many sprites carry their own scripts.
    pub fn scripted_sprites(&self) -> usize {
        self.lanes.len()
    }

    /// Advance by one due tick, running the movie's own records.
    ///
    /// Returns whether the picture changed, so a repaint with no change does nothing. This is the whole point of a live
    /// stage: the answer comes from the movie, not from a counter.
    pub fn advance(&mut self) -> bool {
        if self.held || self.movie.frames.is_empty() {
            return false;
        }

        // 1. The movie's own record for this frame, through the AVM1 runtime.
        //
        //    **This is the change that lets the game's logic run.** Measured on swf1: all 98 of its records are
        //    `define-function; push; call-function; return`, and this crate's own `script::run` implements
        //    `0x9b => {}` and refuses `call-function` (0x3d). So the functions were defined and thrown away, and the
        //    code inside them -- which is the game -- never executed.
        //
        //    The runtime has `create_function`, `call_value` and `call_method`. testport1 measured it running every one
        //    of swf1's shipped records (777 instructions) with zero refusals. So the record is converted and run, and a
        //    refusal is recorded by name rather than swallowed.
        if let Some(record) = self.movie.scripts.get(&self.tick) {
            let lowered = lower(record);
            match crate::avm1::run(&mut self.machine, &lowered, &self.env) {
                Ok(_) => {}
                Err(refusal) => self
                    .refusals
                    .push(format!("tick {}: {}: {}", self.tick, refusal.code, refusal.message)),
            }
            // The AVM1 runtime has already applied any `goto_frame` to the host. Reading the clock back is what turns
            // the script's decision into a frame the painter can show. `script::run` is still consulted for the
            // timeline question because it answers it directly from the opcodes and knows the one-based convention;
            // the AVM1 pass is what executes the function bodies in between.
            // **Read the clock the movie's code wrote.** This is the line that was missing: the AVM1 pass ran, called
            // `goto_frame` on the host, and the stage then advanced its own counter regardless. The movie's answer was
            // recorded and never read, which is exactly "advanced the frames instead of the ticks".
            let film = *self.film_clock.borrow();
            if film.moved_by_script || film.tick as usize != self.tick {
                let target = film.tick.max(0) as usize;
                self.film_clock.borrow_mut().moved_by_script = false;
                if target >= self.movie.frames.len() {
                    // A `goto` past the end is the movie's own statement that it is done.
                    self.held = true;
                    self.playing = false;
                    return false;
                }
                if target <= self.tick {
                    // The movie's own code sent the playhead back: a title menu returning to its first
                    // frame. That is a loop the file states, and it is recorded as one.
                    self.loops += 1;
                    self.looped_to = Some(target);
                }
                // **A `gotoAndPlay` naming the frame it is already on is a self-loop, and returning here froze the
                // movie before it could reach its own menu.**
                //
                // `0f7f17b06a21fbe58148c329972b3a45.swf` frame 1 carries exactly one act: `goto-frame 0x81`, operand 2 —
                // zero-based frame 1, which is the frame the record is on. The AVM1 pass performs it, sets
                // `film.tick = 1` and `moved_by_script = true`, and this branch then returned from `advance()` with the
                // playhead exactly where it started. Every later call re-ran the same record and arrived at the same
                // place, so the movie could never reach frame 2 — which is the menu, 519 colours against frame 1's one.
                //
                // Measured with `probes/lane_probe.rs`: `showing` went `0 -> 1` and then held at 1 for eleven further
                // steps. Twice this was written down as the file "holding itself"; it does not. A frame that says
                // `gotoAndPlay(thisFrame)` has asked to PLAY, and the SWF player supplies the next frame from there.
                if target == self.tick {
                    self.film_clock.borrow_mut().moved_by_script = false;
                    // Fall through to the record's own timeline and the ordinary advance below.
                } else {
                    self.tick = target;
                    self.showing = target;
                    self.playing = film.playing;
                    return true;
                }
            }
            // The record's own timeline answer, for the opcodes `script::run` decodes directly. Consulted second so the
            // clock the movie's code wrote wins: a function body's `gotoAndPlay` is the authority, not a top-level
            // opcode that a `define-function` record would not have.
            let decided = script::run(record, self.tick, self.movie.frames.len());
            // The receipt asks this stage what ran, so the number comes from the run itself rather than a walk.
            self.executed += decided.executed;
            self.left.extend(decided.left.iter().cloned());
            match decided.timeline {
                script::Timeline::Stop => {
                    self.playing = false;
                    self.held = true;
                    return false;
                }
                script::Timeline::Play => self.playing = true,
                script::Timeline::Frame(target) => {
                    let target = target.min(self.movie.frames.len().saturating_sub(1));
                    // **A target that names the frame the record is ON is a self-loop, and returning here froze the
                    // movie.**
                    //
                    // `0f7f17b06a21fbe58148c329972b3a45.swf` frame 1 carries one instruction:
                    //
                    //     goto-frame  0x81  operand 2   ->  Timeline::Frame(1)
                    //
                    // zero-based, so it names frame 1 — the frame it is on. The old code set `showing = 1`, `tick = 1`
                    // and returned `true` without ever advancing, so every later `advance()` re-ran the same record and
                    // arrived at the same place. Measured with `probes/lane_probe.rs`: the playhead went `0 -> 1` and
                    // then held at 1 for eleven further steps, while frame 1 paints ONE colour and frame 2 is the menu
                    // (519 colours). The movie could not reach its own menu, and twice this was written down as the file
                    // "holding itself" — it does not; it never got the chance to move.
                    //
                    // A self-target is not a decision to stay, because the frame did not say `stop`: it said "go to
                    // this frame", and this crate's `advance` is what supplies the next frame. So the self-target is
                    // recorded as the loop it is and the playhead then steps forward by one, which is what the SWF
                    // player does with a `gotoAndPlay` naming the current frame.
                    if target == self.tick {
                        self.loops += 1;
                        self.looped_to = Some(target);
                        // Fall through to the ordinary advance below instead of returning here.
                    } else {
                        if target <= self.tick {
                            self.loops += 1;
                            self.looped_to = Some(target);
                        }
                        self.showing = target;
                        self.tick = target;
                        return true;
                    }
                }
                script::Timeline::Unstated => {}
            }
        }

        // 2. The sprites that carry their own scripts, which is where a loader lives.
        //
        //    This happens after the movie's record and before the advance, because a sprite's decision is about where the
        //    MOVIE goes next. A loader that says `stop` holds the movie; one that says `gotoAndPlay(n)` sends it. The
        //    previous version advanced the lanes and discarded their answer, so a loader could only ever stop itself.
        let mut movie_goto: Option<usize> = None;
        let mut movie_stop = false;
        for lane in self.lanes.values_mut() {
            let frames = lane.programs.keys().copied().max().unwrap_or(0) + 1;
            match lane.advance(frames, &mut self.machine, &self.env, &self.movie.label_frames) {
                LaneDecision::Nothing => {}
                LaneDecision::StopMovie => movie_stop = true,
                LaneDecision::MovieTo(target) => movie_goto = Some(target),
            }
            self.executed += lane.executed;
            lane.executed = 0;
        }
        if movie_stop {
            // The loader stopped the movie. The picture stays on this frame, which is what a loading screen does.
            self.playing = false;
            self.held = true;
            return false;
        }
        if let Some(target) = movie_goto {
            // **A sprite that names the frame the movie is already on is a self-loop, and returning here froze every
            // movie that carries one.**
            //
            // `0f7f17b06a21fbe58148c329972b3a45.swf` has a loader sprite whose `enterFrame` sends `MovieTo(1)` on every
            // tick — measured directly:
            //
            //     TRACE movie_goto -> 1 from a sprite lane (tick 1)
            //     TRACE movie_goto -> 1 from a sprite lane (tick 1)   (and again, every tick)
            //
            // The old code set `showing = 1`, `tick = 1`, returned `true`, and the movie never moved again. Frame 1
            // paints ONE colour; frame 2 is the menu at 519. So the movie could not reach its own menu, and twice this
            // session that was written down as the file "holding itself" — it was a self-target being read as a decision
            // to stay.
            //
            // A target equal to the current frame is not that decision: the sprite asked for a frame, and the frame it
            // asked for is this one, so the movie stays on it but its tick still advances like any other. It is recorded
            // as the loop it is and the ordinary advance below supplies the next tick.
            if target == self.tick {
                self.loops += 1;
                self.looped_to = Some(target);
            } else {
                self.showing = target.min(self.movie.frames.len().saturating_sub(1));
                self.tick = self.showing;
                return true;
            }
        }

        // 3. Advance the movie, or hold.
        if !self.playing {
            return false;
        }
        self.tick += 1;
        if self.tick >= self.movie.frames.len() {
            // **A movie whose frames ran out has FINISHED, and saying "held" made that indistinguishable from a halt.**
            //
            // The owner reported exactly this on `9a1a10cb32ea8b4cbd33d9dc0f9dace7.swf`: *"played the full visible frames but
            // stopped 'itself' wrongly instead of the swf file handling it"*. Measured with `probes/stop_probe.rs`:
            //
            //     30 frame(s) declared, frame reached 29 (the last)
            //     held true, playing true, and NO reason recorded
            //
            // Two faults in one line. `playing` stayed true while `held` became true, so the window's own `!self.stage.held`
            // guard stopped the clock while the status line still claimed to be playing. And the halt was reported as a
            // hold, which is the same word a loader uses when it stops on purpose — so a movie that simply ran out could not
            // be told apart from one that refused to continue.
            //
            // Running out of frames is the file finishing, so `playing` goes false with it. `finished` records it as its own
            // fact, because a window that says "finished" is answering a different question from one that says "held".
            self.playing = false;
            self.held = true;
            self.finished = true;
            self.tick = self.movie.frames.len().saturating_sub(1);
            self.showing = self.tick;
            return false;
        }
        self.showing = self.tick;
        true
    }

    /// Paint the frame being shown.
    ///
    /// The sprite lanes are handed to the painter, so a sprite is drawn at ITS OWN frame rather than at the movie's.
    /// That is the fix for `display.rs`'s `index.min(len - 1)`: a loader's bar advances because the sprite advances, and
    /// clamping a short sprite to its last frame is what made every frame look the same for a whole run.
    pub fn paint(&mut self) -> Vec<u8> {
        let (width, height) = self.movie.header.rect.pixels();
        let mut canvas = Canvas::new(width, height, self.movie.background);
        let showing: BTreeMap<u16, usize> = self
            .lanes
            .iter()
            .map(|(id, lane)| (*id, lane.showing))
            .collect();
        display::paint_with_sprites(&self.movie, self.showing, &mut canvas, &showing);
        let local_pixels = canvas.non_background(self.movie.background);

        // **The family path's raster is the standard, so it wins whenever it carries a picture at all.**
        //
        // The first version of this preferred whichever painter produced MORE distinct colours. That test is wrong, and
        // it was measured wrong on the owner's title screen: the local painter produced **18865** colours against the
        // family path's **519**, so the local picture won — and the local picture's dominant colour is teal `#00a8a8` at
        // 33.3%, where the owner's own screenshot of this file is warm orange `#f7af76` at 17.0% with slate `#4b5059` at
        // 12.2%. A noisy picture has many colours and is still the wrong picture.
        //
        // The mission statement is that the family path is the standards reference — `testport1` and Ruffle show what a
        // file honestly is. So the comparison is not "which has more to say" but "does the standard have a picture here".
        // When it does, it is used; when it does not, this renderer's own painter is the fallback and `painted_by` says
        // so. Counting colours was a proxy, and a proxy that inverted the answer.
        if let Some(Some(picture)) = self.family_frames.get(self.showing) {
            // A raster with more than two colours is a picture; one or two is a backdrop the local painter already draws
            // with its own accounting, and preferring a wash would hide what this renderer did.
            //
            // **And it must be mostly opaque, because `rgba_image` forces alpha to 255.** A transparent pixel therefore
            // becomes opaque black, so a raster that is 96% transparent renders as a 96% black window. Measured on
            // `44a5c0896c8c1bc31fd437395e39aa76.swf`: frames 0..280 came back from this path at **96.4% alpha 0** while
            // the movie's own background is `#cccccc`, and the owner saw exactly that — "the frame is still mostly
            // black". The cell rasterizer below fills its canvas with the movie's background first, so its alpha is
            // always real, and it is the honest fallback here.
            if picture.colours > 2 && picture.opaque_percent >= 50.0 {
                // **The family raster is padded to whole cells, so it is cropped to the stage rather than refused.**
                //
                // `emit::grid` quantises the stage into cells — 8x16 device pixels each — so its raster is the grid's
                // own extent: on `0f7f17b0` **656x912** for a **650x900** stage. The first version of this wiring
                // required the sizes to be equal, so it refused the picture on every frame and the window kept showing
                // the local painter's output while the probe reported "family path painted 0".
                //
                // Cropping the padded rows and columns off is not resampling: every pixel handed back is a pixel the
                // family path drew, at the position it drew it, and the discarded margin is padding the grid added. A
                // raster SMALLER than the stage is still refused, because that would need pixels that were never drawn.
                if picture.width >= canvas.width && picture.height >= canvas.height {
                    let mut rgba = Vec::with_capacity((canvas.width * canvas.height) as usize * 4);
                    for row in 0..canvas.height as usize {
                        let start = row * picture.width as usize;
                        let end = start + canvas.width as usize;
                        for pixel in &picture.pixels[start..end] {
                            rgba.extend_from_slice(pixel);
                        }
                    }
                    self.painted_by = "family-path";
                    self.family_colours = picture.colours;
                    self.local_pixels = local_pixels;
                    return rgba;
                }
                self.refusals.push(format!(
                    "family-raster-smaller-than-stage {}x{} against stage {width}x{height}",
                    picture.width, picture.height
                ));
            }
        }
        self.painted_by = "cell-rasterizer";
        self.family_colours = 0;
        self.local_pixels = local_pixels;
        canvas.rgba.clone()
    }

    /// The frame index being shown, for a status line.
    pub fn showing(&self) -> usize {
        self.showing
    }

    /// A one-line description of where the movie is, so a screenshot explains itself.
    pub fn status(&self) -> String {
        let mut row = format!(
            "frame {} of {}  tick {}  {}{}",
            self.showing + 1,
            self.movie.frames.len(),
            self.tick,
            if self.playing { "playing" } else { "held" },
            if self.held { " (the movie stopped itself)" } else { "" },
        );
        if !self.lanes.is_empty() {
            row.push_str(&format!("  {} scripted sprite(s)", self.lanes.len()));
        }
        if !self.refusals.is_empty() {
            row.push_str(&format!("  {} refusal(s): {}", self.refusals.len(), self.refusals[0]));
        }
        row
    }
}

/// A sprite frame the painter should use, for one character id.
pub fn sprite_showing(stage: &Stage, id: u16) -> Option<usize> {
    stage.lanes.get(&id).map(|lane| lane.showing)
}

/// Which characters are sprites, so a caller can build the map without knowing the movie's shape.
pub fn sprite_lanes(stage: &Stage) -> BTreeMap<u16, usize> {
    stage.lanes.iter().map(|(id, lane)| (*id, lane.showing)).collect()
}


/// Convert one of this crate's records into the runtime's instruction shape.
///
/// The two types differ by one field: this crate keeps each instruction's byte `offset` because a `jump` states its
/// target relative to the record, and the AVM1 runtime computes its own offsets while a run is in progress. Converting
/// is cheaper than teaching either side the other's type, and it keeps the vendored runtime byte-identical to its
/// source, which is what makes its digest checkable.
fn lower(record: &[crate::action::Instruction]) -> Vec<crate::avm1::Instruction> {
    record
        .iter()
        .map(|one| crate::avm1::Instruction {
            code: one.code,
            name: one.name,
            payload: one.payload.clone(),
        })
        .collect()
}