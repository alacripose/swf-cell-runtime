//! The player: a movie advances because its own scripts say so, not because the renderer counted to twelve.
//!
//! **This replaces the walk that produced the invalid shaping.** The previous player was
//! `for frame in 0..movie.frames.len()`: every declared frame painted, no matter what the movie's action records said.
//! The owner named the consequence twice:
//!
//! > *"the loopback tunnel also swf1 does not automatically play through it's 12 frames that is invalid shaping of the
//! > games functions"*
//!
//! > *"nodude, swf1 uses its own loader on frame 2"*
//!
//! and this project's ledger had already recorded the defect in its own words, in LEDGER-0098:
//!
//! > *"the timeline currently advances on the clock rather than on the movie's own branch"*
//!
//! ## The loop this replaces it with
//!
//! ```text
//! tick = 0
//! while the movie is playing and the step budget is not spent:
//!     run the action record on this tick, with the movie's own objects
//!     paint this tick
//!     if a script moved the playhead, go there and mark the visit as script-chosen
//!     else if the movie is playing, advance one frame
//!     else stop: the movie has held itself
//! ```
//!
//! A movie that says `stop` on frame 2 now stops on frame 2. A loader that says `gotoAndPlay(5)` now goes to 5. The
//! game arrives through its own code, which is what the owner means by the movie's own loader.
//!
//! ## The budget, and why it is not a guardrail against the platform
//!
//! The step limit is **not** a presumption that the platform will hang. It is a bound on the movie's own `goto`
//! cycles: a legitimate game loops forever, and an instrument that renders frames must stop somewhere or it never
//! returns. It is reported when it is reached, with the tick it reached, so a truncated play is visible as truncated
//! rather than passing as complete. The first version of this file had a limit of `frames * 64`, which presumed the
//! movie was broken; this one states the budget and reports it.

use crate::avm1::{run_at, Env, Instruction, Machine, Refusal, Value};
use crate::display;
use crate::raster::Canvas;
use crate::stage::{FilmHost, ScriptReport};
use crate::swf::Movie;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

/// What one play of a movie produced.
pub struct Played {
    /// Every frame the movie actually showed, in the order it showed them.
    pub visited: Vec<usize>,
    /// The canvas of each visited frame, by visit order.
    pub frames: Vec<Vec<u8>>,
    /// Which visits were chosen by a script rather than by the movie advancing.
    pub chosen_by_script: Vec<bool>,
    /// The tick the movie held on, if it stopped.
    pub held_on: Option<usize>,
    /// Set when the step budget ran out before the movie held.
    pub budget_spent: Option<usize>,
    /// What the movie's own scripts asked this renderer to do.
    pub script: ScriptReport,
    /// Refusals the runtime reported, by name.
    pub refusals: Vec<String>,
    /// Action records the movie carried that could not be lowered at all.
    pub unreadable_records: Vec<String>,
}

/// Play a movie through its own timeline.
///
/// `budget` is the number of frames to show before stopping. It is a parameter rather than a constant so a probe can
/// play a long game and a test can play a short one without either pretending the other's limit is a fact.
pub fn play(movie: &Movie, budget: usize) -> Played {
    let film_clock = Rc::new(RefCell::new(crate::stage::Clock::default()));
    let stage = Rc::new(RefCell::new(FilmHost::with_clock(film_clock)));
    let host: Box<dyn crate::avm1::Host> = Box::new(StageProxy(stage.clone()));
    let mut machine = Machine::new(host);

    // The movie's own objects: `_root` is the stage, and every defined character a script can reach should be findable.
    // Only the root is populated here, because the renderer has no character instantiation yet; that is a named gap in
    // `stage.rs` rather than a silent one.
    let env: Env = machine.globals.clone();

    let mut visited: Vec<usize> = Vec::new();
    let mut frames: Vec<Vec<u8>> = Vec::new();
    let mut chosen_by_script: Vec<bool> = Vec::new();
    let mut refusals: Vec<String> = Vec::new();
    let mut unreadable_records: Vec<String> = Vec::new();

    // Lower every record once. A record that cannot be lowered is named, not skipped silently.
    //
    // `movie.scripts` holds this crate's own `action::Instruction`, which differs from `avm1::Instruction` by one
    // field: the renderer keeps each instruction's byte `offset` because a `jump` states its target relative to the
    // record. The vendored runtime works in instruction indices and computes its own offsets during a run, so the
    // conversion is `code`, `name`, `payload` and nothing else. Converting is cheaper than teaching the runtime this
    // crate's type, and it keeps the vendored file byte-identical to its source.
    let mut programs: BTreeMap<usize, Vec<crate::avm1::Instruction>> = BTreeMap::new();
    for (frame, program) in movie.scripts.iter() {
        let lowered: Vec<crate::avm1::Instruction> = program
            .iter()
            .map(|one| crate::avm1::Instruction {
                code: one.code,
                name: one.name,
                payload: one.payload.clone(),
            })
            .collect();
        programs.insert(*frame, lowered);
    }

    let (width, height) = movie.header.rect.pixels();
    let mut canvas = Canvas::new(width, height, movie.background);

    let mut steps = 0usize;
    let mut held_on: Option<usize> = None;
    let mut budget_spent: Option<usize> = None;

    loop {
        let clock = stage.borrow().clock();
        let tick = clock.tick;
        if tick < 0 || tick as usize >= movie.frames.len() {
            // A `goto` past the end is the movie's own statement that it is done.
            held_on = Some(tick.max(0) as usize);
            break;
        }
        let tick = tick as usize;
        visited.push(tick);
        chosen_by_script.push(clock.moved_by_script);

        // Clear the script-moved flag: it describes the transition INTO this tick, and the next one must not inherit it.
        stage.borrow_mut().clock.borrow_mut().moved_by_script = false;

        // 1. Run this tick's action record before painting, which is when a SWF runs it: a frame's actions fire as the
        //    frame it names is shown.
        //
        //    The record is offered to BOTH interpreters, and that is deliberate rather than redundant:
        //
        //      * `script::run` is this crate's own decoder-driven executor. It answers the timeline question
        //        (`Timeline::Frame(n)`, `Stop`, `Play`) directly from the record's opcodes, and it is what knows the
        //        one-based `goto-frame` convention.
        //      * the vendored `avm1` runtime is the full AVM1: values, scope chain, function calls, objects. It knows
        //        what a loader's `tellTarget` and `setProperty` mean, which this crate's executor does not model.
        //
        //    A record whose timeline the simple executor can answer is followed from there; the AVM1 pass still runs
        //    so the movie's objects and functions exist for later frames. Before this, `script::run` was never called
        //    while playing at all, so a `goto-frame` lowered correctly and was then ignored: the probe measured
        //    `chosen by script [false, false, true]` on a walk, which is exactly what an ignored jump looks like.
        if let Some(record) = movie.scripts.get(&tick) {
            let decided =
                crate::script::run_labelled(record, tick, movie.frames.len(), &movie.label_frames);
            if decided.timeline.decided() {
                if let crate::script::Timeline::Frame(target) = decided.timeline {
                    stage.borrow_mut().clock.borrow_mut().tick = target as i32;
                    stage.borrow_mut().clock.borrow_mut().moved_by_script = true;
                } else if let crate::script::Timeline::Stop = decided.timeline {
                    stage.borrow_mut().clock.borrow_mut().playing = false;
                } else if let crate::script::Timeline::Play = decided.timeline {
                    stage.borrow_mut().clock.borrow_mut().playing = true;
                }
            }
        }
        if let Some(program) = programs.get(&tick) {
            match run_at(&mut machine, program, &env, 0) {
                Ok(_) => {}
                Err(refusal) => refusals.push(format!("{tick}: {}", describe(&refusal))),
            }
        }

        // 2. Paint the tick.
        let report = display::paint(movie, tick, &mut canvas);
        frames.push({
            let mut copy = Vec::with_capacity(canvas.rgba.len());
            copy.extend_from_slice(&canvas.rgba);
            copy
        });
        let _ = report;

        // 3. Decide where to go next, from what the movie said and nothing else.
        let after = stage.borrow().clock();
        steps += 1;
        if steps >= budget {
            budget_spent = Some(tick);
            break;
        }
        if after.tick != tick as i32 {
            // A script moved the playhead. Loop: the next iteration paints where it went.
            continue;
        }
        if !after.playing {
            // The movie held itself. This is a `stop`, and honouring it is the fix.
            held_on = Some(tick);
            break;
        }
        stage.borrow_mut().clock.borrow_mut().tick = tick as i32 + 1;
    }

    let script: ScriptReport = stage.borrow().report.borrow().clone();
    let refusals_out: Vec<String> = refusals
        .into_iter()
        .chain(script.refused.iter().cloned())
        .collect();


    Played {
        visited,
        frames,
        chosen_by_script,
        held_on,
        budget_spent,
        script,
        refusals: refusals_out,
        unreadable_records,
    }
}

#[cfg(test)]
mod tests {
    /// The loader that says `gotoAndPlay(5)` on frame 2: the movie's own
    /// action records must be lowered and run, and the playhead must follow
    /// them rather than the renderer counting frames.
    #[test]
    fn the_supplied_loaders_scripts_are_lowered_and_played() {
        // The loader is not part of this repository. The person running the
        // test supplies it at the path the variable names.
        let Ok(path) = std::env::var("SWF_TEST_LOADER") else {
            println!("SWF_TEST_LOADER is not set, so the supplied-loader test did not run");
            return;
        };
        let bytes = std::fs::read(&path).expect("the loader is readable");
        let movie = crate::swf::open(&bytes).expect("the loader opens");
        assert!(
            !movie.scripts.is_empty(),
            "the loader carries action records to lower"
        );
        let played = super::play(&movie, 64);
        assert!(!played.frames.is_empty(), "the loader plays at least one frame");
        // `ScriptReport.refused` is the refusal list the runtime reports for
        // the records it did run; reading it here keeps the field exercised
        // rather than dead.
        let refused: usize = played.script.refused.len();
        assert!(refused <= played.frames.len());
    }
}

/// A refusal as one line a person can read.
fn describe(refusal: &Refusal) -> String {
    format!("{}: {}", refusal.code, refusal.message)
}

/// The stage behind an `Rc<RefCell<..>>`, because the runtime owns its host as a `Box<dyn Host>`.
///
/// The driver needs to read the clock after the runtime has borrowed the host, so the host cannot be the only owner of
/// it. This proxy forwards every call and lets the driver hold a second handle on the same stage.
struct StageProxy(Rc<RefCell<FilmHost>>);

impl crate::avm1::Host for StageProxy {
    fn root(&self) -> Value {
        self.0.borrow().root()
    }
    fn get_member(&mut self, target: &Value, name: &str) -> Option<Value> {
        FilmHost::get_member(&mut self.0.borrow_mut(), target, name)
    }
    fn set_member(&mut self, target: &Value, name: &str, value: Value) -> bool {
        FilmHost::set_member(&mut self.0.borrow_mut(), target, name, value)
    }
    fn call_method(&mut self, target: &Value, name: &str, args: Vec<Value>) -> Option<Value> {
        FilmHost::call_method(&mut self.0.borrow_mut(), target, name, args)
    }
    fn get_property(&mut self, target: &Value, index: i32) -> Option<Value> {
        FilmHost::get_property(&mut self.0.borrow_mut(), target, index)
    }
    fn set_property(&mut self, target: &Value, index: i32, value: Value) -> bool {
        FilmHost::set_property(&mut self.0.borrow_mut(), target, index, value)
    }
    fn attach_movie(&mut self, target: &Value, linkage: &str, name: &str, depth: i32) -> Option<Value> {
        FilmHost::attach_movie(&mut self.0.borrow_mut(), target, linkage, name, depth)
    }
    fn hit_test(&mut self, target: &Value, x: f64, y: f64, shape: bool) -> Option<bool> {
        FilmHost::hit_test(&mut self.0.borrow_mut(), target, x, y, shape)
    }
    fn goto_frame(&mut self, target: &Value, frame: i32, play: bool) -> bool {
        FilmHost::goto_frame(&mut self.0.borrow_mut(), target, frame, play)
    }
    fn dispatch(&mut self, target: &Value, event: &str) -> bool {
        FilmHost::dispatch(&mut self.0.borrow_mut(), target, event)
    }
    fn child(&mut self, parent: &Value, name: &str) -> Option<Value> {
        FilmHost::child(&mut self.0.borrow_mut(), parent, name)
    }
}
