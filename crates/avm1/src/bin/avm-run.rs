//! **Run a shipped frame's own action records against a real display list.** One bounded command:
//! read the frame, lower every record with the importer's reader, execute them per tick, then let
//! every clip's own `onEnterFrame` run with its own scope. Counts, clip numbers and refusal codes are
//! printed; source names never are.

use avm1::{run, Host, Instruction, Machine, ObjRef, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

struct Clip {
    object: ObjRef,
    parent: Option<usize>,
    depth: i32,
    frame: i32,
    frames: i32,
    playing: bool,
    x: f64,
    y: f64,
}

struct Stage {
    clips: Vec<Clip>,
    root: usize,
    attached: u32,
    duplicated: u32,
    removed: u32,
    methods: BTreeMap<String, u32>,
    intervals: Vec<Value>,
    tick: u64,
}

impl Stage {
    fn new() -> Self {
        let root = Rc::new(RefCell::new(avm1::Object { props: BTreeMap::new(), proto: None }));
        root.borrow_mut().props.insert("_totalframes".to_string(), Value::Number(40.0));
        Stage {
            clips: vec![Clip { object: root, parent: None, depth: 0, frame: 1, frames: 40, playing: true, x: 0.0, y: 0.0 }],
            root: 0,
            attached: 0,
            duplicated: 0,
            removed: 0,
            methods: BTreeMap::new(),
            intervals: Vec::new(),
            tick: 0,
        }
    }

    fn find(&self, target: &Value) -> Option<usize> {
        let Value::Object(object) = target else { return None };
        self.clips.iter().position(|clip| Rc::ptr_eq(&clip.object, object))
    }

    fn spawn(&mut self, parent: usize, name: &str, depth: i32) -> Value {
        let object = Rc::new(RefCell::new(avm1::Object { props: BTreeMap::new(), proto: None }));
        object.borrow_mut().props.insert("_name".to_string(), Value::Str(Rc::new(name.to_string())));
        object.borrow_mut().props.insert("_totalframes".to_string(), Value::Number(1.0));
        let index = self.clips.len();
        self.clips.push(Clip {
            object: object.clone(),
            parent: Some(parent),
            depth,
            frame: 1,
            frames: 1,
            playing: true,
            x: 0.0,
            y: 0.0,
        });
        self.clips[parent]
            .object
            .borrow_mut()
            .props
            .insert(format!("child:{name}"), Value::Object(object.clone()));
        Value::Object(object)
    }

    fn count(&mut self, name: &str) {
        *self.methods.entry(name.to_string()).or_default() += 1;
    }

    fn advance_frames(&mut self) {
        self.tick += 1;
        for clip in self.clips.iter_mut() {
            if clip.playing {
                clip.frame = if clip.frame >= clip.frames { 1 } else { clip.frame + 1 };
            }
        }
        let root = self.clips[self.root].object.clone();
        root.borrow_mut().props.insert("_currentframe".to_string(), Value::Number(self.clips[self.root].frame as f64));
    }
}

impl Host for Stage {
    fn root(&self) -> Value {
        Value::Object(self.clips[self.root].object.clone())
    }

    fn clips(&self) -> Vec<Value> {
        self.clips.iter().map(|clip| Value::Object(clip.object.clone())).collect()
    }

    fn intervals(&mut self) -> Vec<Value> {
        self.intervals.clone()
    }

    fn advance(&mut self) {
        self.advance_frames();
    }

    fn get_member(&mut self, target: &Value, name: &str) -> Option<Value> {
        match name {
            "_root" => return Some(self.root()),
            "_parent" => {
                let at = self.find(target)?;
                let parent = self.clips[at].parent?;
                return Some(Value::Object(self.clips[parent].object.clone()));
            }
            "_currentframe" => {
                let at = self.find(target)?;
                return Some(Value::Number(self.clips[at].frame as f64));
            }
            "_totalframes" => {
                let at = self.find(target)?;
                return Some(Value::Number(self.clips[at].frames as f64));
            }
            "_x" | "_y" => {
                let at = self.find(target)?;
                let clip = &self.clips[at];
                return Some(Value::Number(if name == "_x" { clip.x } else { clip.y }));
            }
            "_visible" | "_alpha" | "_width" | "_height" => {
                let at = self.find(target)?;
                let clip = &self.clips[at];
                return clip.object.borrow().props.get(name).cloned();
            }
            _ => {}
        }
        let Value::Object(object) = target else { return None };
        object.borrow().props.get(name).cloned()
    }

    fn set_member(&mut self, target: &Value, name: &str, value: Value) -> bool {
        if let Some(at) = self.find(target) {
            match name {
                "_x" => {
                    self.clips[at].x = value.number();
                    return true;
                }
                "_y" => {
                    self.clips[at].y = value.number();
                    return true;
                }
                _ => {}
            }
        }
        let Value::Object(object) = target else { return false };
        object.borrow_mut().props.insert(name.to_string(), value);
        true
    }

    fn call_method(&mut self, target: &Value, name: &str, args: Vec<Value>) -> Option<Value> {
        self.count(name);
        let at = self.find(target);
        match name {
            "attachMovie" => {
                let linkage = args.first().map(Value::string).unwrap_or_default();
                let instance = args.get(1).map(Value::string).unwrap_or(linkage.clone());
                let depth = args.get(2).map(|value| value.integer() as i32).unwrap_or(1);
                let parent = at.unwrap_or(self.root);
                self.attached += 1;
                let clip = self.spawn(parent, &instance, depth);
                println!("attach {linkage} -> {instance} depth {depth} clips {}", self.clips.len());
                Some(clip)
            }
            "duplicateMovieClip" => {
                let instance = args.first().map(Value::string).unwrap_or_default();
                let depth = args.get(1).map(|value| value.integer() as i32).unwrap_or(1);
                let parent = at.and_then(|index| self.clips[index].parent).unwrap_or(self.root);
                self.duplicated += 1;
                Some(self.spawn(parent, &instance, depth))
            }
            "removeMovieClip" => {
                if let Some(index) = at {
                    if index != self.root {
                        self.clips.remove(index);
                        self.removed += 1;
                    }
                }
                Some(Value::Undefined)
            }
            "gotoAndStop" | "gotoAndPlay" => {
                if let Some(index) = at {
                    let frame = args.first().map(|value| value.integer() as i32).unwrap_or(1);
                    self.clips[index].frame = frame.max(1);
                    self.clips[index].playing = name == "gotoAndPlay";
                }
                Some(Value::Undefined)
            }
            "stop" => {
                if let Some(index) = at {
                    self.clips[index].playing = false;
                }
                Some(Value::Undefined)
            }
            "play" => {
                if let Some(index) = at {
                    self.clips[index].playing = true;
                }
                Some(Value::Undefined)
            }
            "hitTest" => Some(Value::Bool(false)),
            "getTimer" => Some(Value::Number((self.tick * 33) as f64)),
            "setInterval" => {
                if let Some(callback) = args.first().cloned() {
                    self.intervals.push(callback);
                }
                Some(Value::Number(self.intervals.len() as f64))
            }
            "clearInterval" => Some(Value::Undefined),
            "trace" => {
                println!("trace {}", args.len());
                Some(Value::Undefined)
            }
            _ => None,
        }
    }

    fn get_property(&mut self, _target: &Value, _index: i32) -> Option<Value> { None }
    fn set_property(&mut self, _target: &Value, _index: i32, _value: Value) -> bool { false }

    fn attach_movie(&mut self, target: &Value, linkage: &str, name: &str, depth: i32) -> Option<Value> {
        let parent = self.find(target).unwrap_or(self.root);
        self.attached += 1;
        Some(self.spawn(parent, &name.if_empty(linkage), depth))
    }

    fn hit_test(&mut self, _target: &Value, _x: f64, _y: f64, _shape: bool) -> Option<bool> {
        Some(false)
    }
    fn goto_frame(&mut self, target: &Value, frame: i32, play: bool) -> bool {
        let Some(at) = self.find(target) else { return false };
        self.clips[at].frame = frame.max(1);
        self.clips[at].playing = play;
        true
    }
    fn dispatch(&mut self, _target: &Value, _event: &str) -> bool { false }
    fn child(&mut self, parent: &Value, name: &str) -> Option<Value> {
        let at = self.find(parent)?;
        self.clips[at].object.borrow().props.get(&format!("child:{name}")).cloned()
    }
}

trait IfEmpty {
    fn if_empty(self, other: &str) -> String;
}

impl IfEmpty for &str {
    fn if_empty(self, other: &str) -> String {
        if self.is_empty() { other.to_string() } else { self.to_string() }
    }
}

impl Stage {
    fn clip_values(&self) -> Vec<Value> {
        self.clips.iter().map(|clip| Value::Object(clip.object.clone())).collect()
    }
}

fn main() {
    let frame = std::env::args().nth(1).expect("usage: avm-run <frame> [ticks]");
    let ticks: u64 = std::env::args().nth(2).and_then(|value| value.parse().ok()).unwrap_or(40);
    let text = std::fs::read_to_string(&frame).expect("the frame file");
    let mut records = 0usize;
    let mut programs: Vec<(u16, Option<u16>, Vec<Instruction>)> = Vec::new();
    let mut unreadable = 0usize;
    for line in text.lines().filter(|line| line.starts_with("script/action")) {
        records += 1;
        let mut fields = line.split('\t');
        let path = fields.next().unwrap_or_default();
        let _digest = fields.next();
        let Some(hexed) = fields.next() else { continue };
        let tag = path
            .split("-tag")
            .nth(1)
            .and_then(|rest| rest.trim_end_matches(".bin").parse::<u16>().ok())
            .unwrap_or(12);
        let bytes: Option<Vec<u8>> = (0..hexed.len() / 2)
            .map(|at| u8::from_str_radix(&hexed[at * 2..at * 2 + 2], 16))
            .collect::<Result<_, _>>()
            .ok();
        let Some(bytes) = bytes else { unreadable += 1; continue };
        let character = if tag == 59 && bytes.len() >= 2 {
            Some(u16::from_le_bytes([bytes[0], bytes[1]]))
        } else {
            None
        };
        match swf_import::avm1::lower(tag, &bytes) {
            Ok(list) => programs.push((
                tag,
                character,
                list.into_iter()
                    .map(|one| Instruction { code: one.code, name: one.name, payload: one.payload })
                    .collect(),
            )),
            Err(_) => unreadable += 1,
        }
    }
    let mut machine = Machine::new(Box::new(Stage::new()));
    let env = machine.globals.clone();
    println!("frame {frame}");
    println!("records {records} programs {} unreadable {unreadable}", programs.len());
    let mut failed = 0usize;
    let mut terminal = String::new();
    for tick in 0..ticks {
        for (_tag, character, program) in &programs {
            let scope = match character {
                Some(id) => {
                    let root = machine.host.root();
                    let name = format!("char{id}");
                    let clip = match machine.host.child(&root, &name) {
                        Some(clip) => clip,
                        None => machine
                            .host
                            .attach_movie(&root, &name, &name, *id as i32)
                            .unwrap_or_else(|| Value::Undefined),
                    };
                    let scope = Rc::new(RefCell::new(avm1::Scope {
                        vars: BTreeMap::new(),
                        parent: Some(env.clone()),
                    }));
                    scope.borrow_mut().vars.insert("this".to_string(), clip.clone());
                    scope.borrow_mut().vars.insert("_root".to_string(), root);
                    scope
                }
                None => env.clone(),
            };
            if run(&mut machine, program, &scope).is_err() {
                failed += 1;
            }
        }
        let clips = machine.host.clips();
        let mut fired = 0usize;
        for clip in &clips {
            if let Some(handler) = machine.host.get_member(clip, "onEnterFrame") {
                machine.call_value(&handler, Vec::new());
                fired += 1;
            }
        }
        for callback in machine.host.intervals() {
            machine.call_value(&callback, Vec::new());
        }
        machine.host.advance();
        let root = machine.host.root();
        let lives = machine.host.get_member(&root, "lives").map(|value| value.number());
        let frame_now = machine.host.get_member(&root, "_currentframe").map(|value| value.number()).unwrap_or(0.0);
        println!(
            "tick {tick} clips {} fired {fired} frame {} lives {:?} steps {}",
            clips.len(),
            frame_now,
            lives,
            machine.steps
        );
        if let Some(lives) = lives {
            if lives <= 0.0 {
                terminal = format!("game over at tick {tick}: lives {lives}");
                break;
            }
        }
    }
    let all = machine.host.clips();
    let mut handlers = 0usize;
    let mut with_lives = 0usize;
    for clip in &all {
        if machine.host.get_member(clip, "onEnterFrame").is_some() {
            handlers += 1;
        }
        if machine.host.get_member(clip, "lives").is_some() {
            with_lives += 1;
        }
    }
    println!("clips {} handlers {handlers} clips-with-lives {with_lives}", all.len());
    let root = machine.host.root();
    if let Value::Object(object) = &root {
        let names: Vec<String> = object.borrow().props.keys().cloned().collect();
        println!("root props {} {:?}", names.len(), names.iter().take(24).collect::<Vec<_>>());
    }
    for clip in all.iter().skip(1).take(2) {
        if let Value::Object(object) = clip {
            let names: Vec<String> = object.borrow().props.keys().cloned().collect();
            println!("clip props {} {:?}", names.len(), names.iter().take(12).collect::<Vec<_>>());
        }
    }
    let mut codes: Vec<String> = machine.refusals.iter().map(|one| one.code.clone()).collect();
    codes.sort();
    codes.dedup();
    println!("failed {failed} refusals {} {codes:?}", machine.refusals.len());
    if terminal.is_empty() {
        println!("terminal none");
    } else {
        println!("terminal {terminal}");
    }
}
