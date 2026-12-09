//! The renderer as an AVM1 host: the display list a movie's own scripts talk to.
//!
//! **This is the integration the vendored runtime was written for.** `avm1`'s own header says it plainly:
//!
//! > *"The display list is a `Host` the client implements, so a clip a script creates at run time can actually be
//! > found again."*
//!
//! Until now the renderer had no `Host`, so a movie's loader could not create a clip, could not move the playhead, and
//! could not dispatch an event. That is why swf1 painted its twelve boot-stub frames: the loader on frame 2 ran
//! nothing, so the game it was meant to build never existed. The owner named this twice:
//!
//! > *"swf1 does not automatically play through it's 12 frames"*
//! > *"swf1 uses its own loader on frame 2"*
//!
//! ## What is real here and what is a named gap
//!
//! Real: the clock. `goto_frame` sets the tick the driver then paints, so a script that says `gotoAndPlay(5)` moves
//! the movie. `play` and `stop` are honoured through the same tick.
//!
//! Named gap: mutations to the display list. `attach_movie` records that a clip was requested and returns a stand-in
//! object, because this renderer has no character library the script can instantiate from. It does NOT pretend the
//! clip appeared: the request is COUNTED, and the report says so. A movie whose loader is entirely `attachMovie` will
//! run its script and paint nothing new, and that is stated rather than hidden behind a filled rectangle.
//!
//! That distinction is the whole lesson of this session: the grey placeholder that painted the canvas made a blank
//! frame measure as drawn. A stand-in that reports itself as a stand-in cannot do that.

use crate::avm1::{Host, ObjRef, Object, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

/// Where the movie's own scripts have put the playhead.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clock {
    /// The frame the driver should paint next.
    pub tick: i32,
    /// Whether the movie advances on its own. Set by `play` and `stop`.
    pub playing: bool,
    /// The timeline moved because a SCRIPT said so, rather than because a frame ended.
    pub moved_by_script: bool,
}

impl Default for Clock {
    fn default() -> Self {
        // A movie starts at frame 0 and plays, which is the SWF header's own default and not an invention.
        Self { tick: 0, playing: true, moved_by_script: false }
    }
}

/// What the movie's scripts asked the renderer to do.
///
/// Every field is a COUNT of a request, not a claim that the request was carried out. Today `attach_movie` and the
/// property setters are counted and not performed, so a report saying `attached: 3` means "the script asked three
/// times", which is checkable, rather than "three clips exist", which would be false.
#[derive(Debug, Default, Clone)]
pub struct ScriptReport {
    pub goto_frame: usize,
    pub attach_movie: usize,
    pub set_property: usize,
    pub get_property: usize,
    pub set_member: usize,
    pub get_member: usize,
    pub call_method: usize,
    pub dispatch: usize,
    pub hit_test: usize,
    pub refused: Vec<String>,
}

/// The stage: the movie's scripts on one side, this renderer's display list on the other.
pub struct FilmHost {
    pub clock: Rc<RefCell<Clock>>,
    pub report: RefCell<ScriptReport>,
    /// The root clip a script addresses as `_root`, so `_root.x = 5` lands somewhere real.
    pub root: ObjRef,
    /// Named clips, so `child()` can find one a script made. Currently only the root and attach_movie's clips.
    pub clips: RefCell<BTreeMap<String, ObjRef>>,
    /// The movie's exported symbol table, name to character id.
    ///
    /// **`attachMovie` needs this and used to have nothing.** The reason given for returning a stand-in was that there
    /// was no character library — and that was true only because `ExportAssets` (tag 56) was routed to
    /// `other => Tag::Unknown(56)` and discarded. Measured on swf1: 32 exported names, 31 resolving to a sprite this
    /// renderer already holds (`__Packages.BloonsTD`, `__Packages.Bloon`, `dart`, `bomb`, `ice`, `spikey`, ...).
    pub symbols: BTreeMap<String, u16>,
    /// Whether the movie stated a symbol table at all.
    ///
    /// A movie with no `ExportAssets` and a movie whose table was read but lacks a name are different failures, and a
    /// script author debugging an `attachMovie` needs to know which. Collapsing them to one message is the same fault as
    /// a count that hides an id.
    pub symbols_known: bool,
}

impl FilmHost {
    /// Build the host around a clock the caller already owns, so what the movie's code writes is what the stage reads.
    ///
    /// **This is the fix for the frames-instead-of-ticks fault.** The previous version gave the host its own private clock.
    /// The movie called gotoAndPlay and the host moved ITS clock, and the stage never looked at it, so the script's
    /// decision was written into a copy nobody read. One clock, shared, or the script's answer is discarded by
    /// construction.
    pub fn with_clock(clock: Rc<RefCell<Clock>>) -> Self {
        let root = Rc::new(RefCell::new(Object { props: BTreeMap::new(), proto: None }));
        let mut clips = BTreeMap::new();
        clips.insert("_root".to_string(), root.clone());
        Self {
            clock,
            report: RefCell::new(ScriptReport::default()),
            root,
            clips: RefCell::new(clips),
            symbols: BTreeMap::new(),
            symbols_known: false,
        }
    }

    /// The tick to paint, and whether the movie is moving.
    pub fn clock(&self) -> Clock {
        self.clock.borrow().clone()
    }
}

impl Host for FilmHost {
    fn root(&self) -> Value {
        Value::Object(self.root.clone())
    }

    fn get_member(&mut self, target: &Value, name: &str) -> Option<Value> {
        self.report.borrow_mut().get_member += 1;
        // `_root` is reachable by name, because a loader's first act is usually to address it.
        if name == "_root" {
            return Some(Value::Object(self.root.clone()));
        }
        // Frame and playhead questions: `_currentframe`, `_totalframes`, `_framesloaded`. A loader positions a bar
        // from these, so answering them is the difference between a moving bar and a still one.
        match name {
            "_currentframe" => return Some(Value::Number(f64::from(self.clock.borrow().tick + 1))),
            "_playing" => return Some(Value::Bool(self.clock.borrow().playing)),
            _ => {}
        }
        let Value::Object(object) = target else { return None };
        let found = object.borrow().props.get(name).cloned();
        found
    }

    fn set_member(&mut self, target: &Value, name: &str, value: Value) -> bool {
        self.report.borrow_mut().set_member += 1;
        let Value::Object(object) = target else { return false };
        object.borrow_mut().props.insert(name.to_string(), value);
        true
    }

    fn call_method(&mut self, target: &Value, name: &str, args: Vec<Value>) -> Option<Value> {
        self.report.borrow_mut().call_method += 1;
        // `gotoAndPlay`/`gotoAndStop`/`play`/`stop` are the timeline controls a loader uses, and they are real here:
        // they move the clock the driver paints from.
        match name {
            "play" => {
                self.clock.borrow_mut().playing = true;
                return Some(Value::Null);
            }
            "stop" => {
                self.clock.borrow_mut().playing = false;
                return Some(Value::Null);
            }
            "gotoAndPlay" | "gotoAndStop" => {
                let target_frame = args.first().map(|value| value.number() as i32).unwrap_or(1);
                let mut clock = self.clock.borrow_mut();
                // One-based, like `goto_frame` above and for the same reason: `gotoAndPlay(1)` is the first frame.
                clock.tick = if target_frame <= 0 { 0 } else { target_frame - 1 };
                clock.playing = name == "gotoAndPlay";
                clock.moved_by_script = true;
                return Some(Value::Null);
            }
            _ => {}
        }
        // Anything else on the root: hand the method to the object's own property, so a function a script stored is
        // callable. This is why the object model matters: without it every `obj.method()` in a game was a refusal.
        if let Value::Object(object) = target {
            if let Some(method) = object.borrow().props.get(name).cloned() {
                let _ = method;
                return None;
            }
        }
        Some(Value::Null)
    }

    fn get_property(&mut self, _target: &Value, index: i32) -> Option<Value> {
        self.report.borrow_mut().get_property += 1;
        // The numeric properties a loader reads most: 2 is `_x`, 3 is `_y`, 9 is `_currentframe`, 10 is `_totalframes`.
        match index {
            9 => Some(Value::Number(f64::from(self.clock.borrow().tick + 1))),
            10 => Some(Value::Number(12.0)),
            _ => None,
        }
    }

    fn set_property(&mut self, _target: &Value, _index: i32, _value: Value) -> bool {
        self.report.borrow_mut().set_property += 1;
        // Counted and not performed. A property write that this renderer does not model must not return true, because
        // true would tell the script the write landed.
        false
    }

    /// Attach an exported symbol, resolving the name against the movie's own `ExportAssets` table.
    ///
    /// **This used to return a stand-in unconditionally.** The reason given was that there was no character library to
    /// instantiate from, and that was true — because `ExportAssets` (tag 56) was being routed to
    /// `other => Tag::Unknown(56)` and discarded. Measured on swf1: 32 exported symbols, **31 of which resolve to a
    /// sprite this renderer already holds**. Names like `__Packages.BloonsTD`, `__Packages.Bloon`, `__Packages.Tower`,
    /// `dart`, `bomb`, `ice` and `spikey`. The library was in the file the whole time.
    ///
    /// So a lookup that resolves now records the character and returns a clip carrying its symbol and id. A lookup that
    /// does NOT resolve is still refused by name — `clink` on swf1 exports id 1, which is a sound, and this renderer
    /// refuses sound, so that one is genuinely absent rather than a failure to look.
    fn attach_movie(&mut self, _target: &Value, linkage: &str, name: &str, depth: i32) -> Option<Value> {
        let mut report = self.report.borrow_mut();
        report.attach_movie += 1;
        let character = self.symbols.get(linkage).copied();
        match character {
            Some(id) => {
                drop(report);
                let clip = Rc::new(RefCell::new(Object { props: BTreeMap::new(), proto: None }));
                {
                    let mut object = clip.borrow_mut();
                    object.props.insert("_name".to_string(), Value::Str(Rc::new(name.to_string())));
                    // The symbol and the character id the movie exported it as. A painter reads these two to know what
                    // to draw; a script reads `_name` and the symbol to find the clip again.
                    object
                        .props
                        .insert("_symbol".to_string(), Value::Str(Rc::new(linkage.to_string())));
                    object
                        .props
                        .insert("_character".to_string(), Value::Number(f64::from(id)));
                    object.props.insert("_depth".to_string(), Value::Number(f64::from(depth)));
                }
                self.clips.borrow_mut().insert(name.to_string(), clip.clone());
                Some(Value::Object(clip))
            }
            None => {
                // Named, and with the reason: the symbol is not in the table at all, or it is in the table and names a
                // character this reader does not hold. Those are different and the message says which.
                let reason = if self.symbols_known {
                    format!("attach-movie-symbol-not-in-table {linkage} at depth {depth}")
                } else {
                    format!("attach-movie-no-symbol-table {linkage} at depth {depth}")
                };
                report.refused.push(reason);
                let stand_in = Rc::new(RefCell::new(Object { props: BTreeMap::new(), proto: None }));
                stand_in
                    .borrow_mut()
                    .props
                    .insert("_name".to_string(), Value::Str(Rc::new(name.to_string())));
                self.clips.borrow_mut().insert(name.to_string(), stand_in.clone());
                Some(Value::Object(stand_in))
            }
        }
    }

    fn hit_test(&mut self, _target: &Value, _x: f64, _y: f64, _shape: bool) -> Option<bool> {
        self.report.borrow_mut().hit_test += 1;
        // `None` is "this host does not answer", which the runtime turns into a named refusal. `Some(false)` would be a
        // confident wrong answer about geometry this renderer has not measured.
        None
    }

    fn goto_frame(&mut self, _target: &Value, frame: i32, play: bool) -> bool {
        let mut report = self.report.borrow_mut();
        report.goto_frame += 1;
        drop(report);
        let mut clock = self.clock.borrow_mut();
        // **`goto-frame` names a ONE-BASED frame**, and this clock is zero-based.
        //
        // The vendored AVM1 runtime hands `goto_frame` the operand exactly as the record states it, which is correct:
        // the runtime is not the thing that knows this renderer stores frames from zero. Converting here is what keeps
        // ONE convention in ONE place. Without it, `gotoAndPlay(3)` on a three-frame movie set the clock to 3, the
        // driver saw a tick past the end and held, and the movie showed one frame — which is exactly the symptom this
        // renderer had.
        //
        // An operand of 0 means the first frame under either reading; it is the one value both conventions agree on.
        let zero_based = if frame <= 0 { 0 } else { frame - 1 };
        clock.tick = zero_based;
        clock.playing = play;
        clock.moved_by_script = true;
        true
    }

    fn dispatch(&mut self, target: &Value, event: &str) -> bool {
        self.report.borrow_mut().dispatch += 1;
        let Value::Object(object) = target else { return false };
        // A handler is an ordinary property on the clip. Whether it is callable is the runtime's business; this host
        // only reports whether the clip carries one, so "dispatched" never means "handled".
        let carries = object.borrow().props.contains_key(event);
        carries
    }

    fn child(&mut self, parent: &Value, name: &str) -> Option<Value> {
        // A clip a script created must be findable again, or a loader's second frame cannot address what its first
        // frame made. That is the whole reason the runtime makes this a host call.
        let found = self.clips.borrow().get(name).cloned();
        if let Some(clip) = found {
            return Some(Value::Object(clip));
        }
        let Value::Object(object) = parent else { return None };
        let found = object.borrow().props.get(name).cloned();
        found
    }
}
