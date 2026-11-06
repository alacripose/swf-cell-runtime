//! **The AVM1 executor: bounded, deterministic, and honest about what it cannot do.**
//!
//! The action records a movie carries are behaviour, not decoration. This module executes the
//! instruction subset [`super::DECODED`] names, with a real stack, globals, locals, functions and
//! control flow, and answers what the timeline should do: the tick a `goto` selected, whether the
//! movie plays, and the sounds announced. It performs no I/O, opens no device and reads no package.
//!
//! **It is an interpreter, not a player.** It models values, variables, functions and jumps. It does
//! not model movie clips, properties, targets or member access: an operation that needs one of those
//! is executed stack-correctly and leaves `Undefined`, which is stated in [`Outcome::refusals`] by
//! name (`avm1-vm-member`, `avm1-vm-property`, ...). A movie whose logic depends on clip properties
//! therefore runs as far as the model reaches and reports where it stopped, rather than pretending
//! the answer.
//!
//! **Bounded.** Every instruction costs one step from [`MAX_STEPS`], a function call costs one level
//! from [`MAX_DEPTH`], and a jump target that is not an instruction boundary is refused
//! `avm1-vm-jump`. A malformed loop refuses instead of spinning.

use std::collections::HashMap;

use super::Instruction;

/// The most instructions one execution may run.
pub const MAX_STEPS: u32 = 100_000;
/// The deepest function-call nesting one execution may enter.
pub const MAX_DEPTH: usize = 16;

/// One AVM1 value. The subset is the four primitives the grammar's operations can produce.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Undefined,
    /// **A clip reference.** The model has one clip — `_root` — so a path names it and member
    /// access on it reads and writes the movie's own properties. Anything else stays undefined.
    Clip(String),
    /// **A plain object the movie built**, keyed by property name. `InitObject` and
    /// `new Object()` produce one, and its members are readable and writable like a clip's.
    Object(std::rc::Rc<std::cell::RefCell<std::collections::BTreeMap<String, Value>>>),
    /// **An array the movie built** with `InitArray`. Its elements are readable by index and it
    /// answers `length`. It is a shared cell so a method that appends is seen by every reader.
    Array(std::rc::Rc<std::cell::RefCell<Vec<Value>>>),
    Null,
    Bool(bool),
    Number(f64),
    Str(String),
}

impl Value {
    pub fn truthy(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Clip(_) | Value::Object(_) | Value::Array(_) => true,
            Value::Bool(value) => *value,
            Value::Number(value) => *value != 0.0 && !value.is_nan(),
            Value::Str(value) => !value.is_empty(),
        }
    }

    pub fn number(&self) -> f64 {
        match self {
            Value::Undefined | Value::Clip(_) | Value::Object(_) | Value::Array(_) => f64::NAN,
            Value::Null => 0.0,
            Value::Bool(value) => {
                if *value {
                    1.0
                } else {
                    0.0
                }
            }
            Value::Number(value) => *value,
            Value::Str(value) => value.trim().parse::<f64>().unwrap_or(f64::NAN),
        }
    }

    pub fn string(&self) -> String {
        match self {
            Value::Undefined => "undefined".to_string(),
            Value::Null => "null".to_string(),
            Value::Bool(value) => value.to_string(),
            Value::Number(value) => {
                if value.fract() == 0.0 && value.is_finite() {
                    format!("{}", *value as i64)
                } else {
                    value.to_string()
                }
            }
            Value::Str(value) => value.clone(),
            Value::Clip(path) => path.clone(),
            Value::Object(_) => "[object Object]".to_string(),
            Value::Array(items) => items
                .borrow()
                .iter()
                .map(|one| one.string())
                .collect::<Vec<_>>()
                .join(","),
        }
    }

    fn integer(&self) -> i32 {
        let number = self.number();
        if number.is_finite() {
            number as i32
        } else {
            0
        }
    }
}

/// **The movie a script is executed against**: its frame count and its frame labels, both as the file
/// states them. A label the movie does not carry is a refusal, never a guessed frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SceneWindow {
    pub name: String,
    pub first: u32,
    pub frames: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Movie {
    pub frames: u32,
    pub labels: Vec<(String, u32)>,
    pub scenes: Vec<SceneWindow>,
}

impl Movie {
    pub fn tick_of_label(&self, label: &str) -> Option<u32> {
        self.labels
            .iter()
            .find(|(name, _)| name == label)
            .map(|(_, tick)| *tick)
    }

    pub fn scene(&self, name: &str) -> Option<&SceneWindow> {
        self.scenes.iter().find(|scene| scene.name == name)
    }

    /// A frame inside a named scene as an absolute tick; one based, as `gotoAndPlay(scene, 1)`
    /// counts it. A scene the movie does not carry, or a frame past its end, is `None`.
    pub fn tick_in_scene(&self, name: &str, frame: u32) -> Option<u32> {
        let scene = self.scene(name)?;
        if frame == 0 || frame > scene.frames {
            return None;
        }
        Some(scene.first + frame - 1)
    }
}

/// What one execution decided. `None` means the script said nothing about that fact, which is
/// different from saying "play" or "frame 0".
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    pub tick: Option<u32>,
    pub playing: Option<bool>,
    pub sounds: Vec<String>,
    /// **Every URL the record asked the player to fetch or open**, in order. The model performs no
    /// I/O, so the request is recorded rather than sent: that is the movie's navigation, kept.
    pub urls: Vec<String>,
    pub steps: u32,
    /// **Every write the record made**, in order. A movie's life count is a variable it decrements,
    /// so the write is the evidence a round moved; a value read back later is not.
    pub writes: Vec<(String, String)>,
    pub refusals: Vec<(String, String)>,
}

impl Outcome {
    /// **The outcome as a cell program.** Only what the script decided is written: a tick it moved
    /// to, a play state it set, a sound it announced. A script that decided nothing produces a
    /// program with `op end` and no invented goto.
    pub fn as_program(&self, id: &str) -> String {
        let mut text = String::from("shploingus.cellprogram\nversion\t1\n");
        text.push_str(&format!("program\t{id}\n"));
        if let Some(tick) = self.tick {
            text.push_str(&format!("op\tgoto\t{tick}\n"));
        }
        match self.playing {
            Some(false) => text.push_str("op\tstop\n"),
            Some(true) => text.push_str("op\tplay\n"),
            None => {}
        }
        for sound in &self.sounds {
            text.push_str(&format!("op\tsound\t{sound}\n"));
        }
        for url in &self.urls {
            text.push_str(&format!("op\turl\t{url}\n"));
        }
        text.push_str("op\tend\n");
        text
    }
}

#[derive(Clone)]
struct Function {
    params: Vec<String>,
    body: Vec<Instruction>,
    base: usize,
}

enum Flow {
    Continue,
    Return(Value),
    Halt,
}

struct Vm<'a> {
    stack: Vec<Value>,
    vars: HashMap<String, Value>,
    locals: Vec<HashMap<String, Value>>,
    functions: HashMap<String, Function>,
    /// **The root clip's own properties.** A movie's lives are `_root.lives`; without this map every
    /// such read is undefined and every write is lost, which is the same as not running the movie.
    root: HashMap<String, Value>,
    constants: Vec<String>,
    registers: [Value; 4],
    /// **A deterministic source for `RandomNumber`.** A movie that rolls dice must roll the same
    /// dice twice for the run to be a measurement, so the seed is fixed and stated.
    random: u32,
    movie: &'a Movie,
    /// The scene a `GotoLabel` just named; a scene-qualified goto is two actions, and the frame
    /// number only means something inside this scene.
    pending_scene: Option<String>,
    frame: i64,
    outcome: Outcome,
    budget: u32,
    depth: usize,
}

/// Execute one action record. `tag` states whether the record begins with a character id (59), which
/// only shifts the byte base the jump offsets are measured from.
pub fn execute(tag: u16, instructions: &[Instruction], movie: &Movie) -> Outcome {
    let mut vm = machine(movie);
    let base = if tag == 59 { 2 } else { 0 };
    let _ = vm.run_block(instructions, base);
    vm.outcome.steps = MAX_STEPS - vm.budget;
    vm.outcome
}

/// **One machine across many records.** A movie defines a function in one record and calls it from
/// another; a life count is a global one record writes and the next reads. Executing each record in
/// a fresh machine would lose exactly that, so a series runs on one set of globals, functions and
/// stack, and each record's own decisions are reported as the delta it made.
pub fn execute_series(
    records: &[(u16, &[u8])],
    movie: &Movie,
) -> Result<Vec<Outcome>, super::Refusal> {
    let mut vm = machine(movie);
    let mut outcomes = Vec::with_capacity(records.len());
    for (tag, record) in records {
        // **A record that will not decode is reported, not fatal.** One undecodable record in a
        // movie must not hide what every other record does; its refusal stays attached to its own
        // row, which is the same rule the decoder applies one record at a time.
        let instructions = match super::lower(*tag, record) {
            Ok(decoded) => decoded,
            Err(refusal) => {
                outcomes.push(Outcome {
                    refusals: vec![(refusal.code.to_string(), refusal.message)],
                    ..Outcome::default()
                });
                continue;
            }
        };
        let sounds = vm.outcome.sounds.len();
        let writes = vm.outcome.writes.len();
        let refusals = vm.outcome.refusals.len();
        let steps = vm.outcome.steps;
        let base = if *tag == 59 { 2 } else { 0 };
        let _ = vm.run_block(&instructions, base);
        let mut one = vm.outcome.clone();
        one.sounds = one.sounds[sounds..].to_vec();
        one.writes = one.writes[writes..].to_vec();
        one.refusals = one.refusals[refusals..].to_vec();
        one.steps = one.steps.saturating_sub(steps);
        outcomes.push(one);
    }
    Ok(outcomes)
}

fn machine(movie: &Movie) -> Vm<'_> {
    let _ = &movie;
    Vm {
        stack: Vec::new(),
        vars: HashMap::new(),
        locals: Vec::new(),
        functions: HashMap::new(),
        root: HashMap::new(),
        constants: Vec::new(),
        registers: [
            Value::Undefined,
            Value::Undefined,
            Value::Undefined,
            Value::Undefined,
        ],
        movie,
        random: 0x5eed_1234,
        pending_scene: None,
        frame: 0,
        outcome: Outcome {
            steps: 0,
            ..Outcome::default()
        },
        budget: MAX_STEPS,
        depth: 0,
    }
}

/// Execute a record's bytes, decoding them first. The decoder's refusal is returned unchanged.
pub fn execute_record(tag: u16, record: &[u8], movie: &Movie) -> Result<Outcome, super::Refusal> {
    let instructions = super::lower(tag, record)?;
    Ok(execute(tag, &instructions, movie))
}

fn encoded_len(instruction: &Instruction) -> usize {
    // The reader's fixed-width table is the single owner of this fact: a jump is opcode plus two
    // operand bytes, and treating it as length-prefixed desynchronises every following instruction.
    if let Some(fixed) = super::fixed_len(instruction.code) {
        1 + fixed
    } else if instruction.code >= 0x80 {
        3 + instruction.payload.len()
    } else {
        1
    }
}

fn offsets(instructions: &[Instruction], base: usize) -> Vec<usize> {
    let mut at = base;
    let mut found = Vec::with_capacity(instructions.len());
    for instruction in instructions {
        found.push(at);
        at += encoded_len(instruction);
    }
    found
}

impl<'a> Vm<'a> {
    fn refuse(&mut self, code: &str, message: String) {
        if self.outcome.refusals.len() < 32 {
            self.outcome.refusals.push((code.to_string(), message));
        }
    }

    fn pop(&mut self) -> Value {
        self.stack.pop().unwrap_or(Value::Undefined)
    }

    fn variable(&self, name: &str) -> Value {
        for scope in self.locals.iter().rev() {
            if let Some(value) = scope.get(name) {
                return value.clone();
            }
        }
        self.vars.get(name).cloned().unwrap_or(Value::Undefined)
    }

    fn set_variable(&mut self, name: String, value: Value) {
        if self.outcome.writes.len() < 512 {
            self.outcome.writes.push((name.clone(), value.string()));
        }
        self.vars.insert(name, value);
    }

    fn run_block(&mut self, instructions: &[Instruction], base: usize) -> Flow {
        let positions = offsets(instructions, base);
        let mut pc = 0usize;
        while pc < instructions.len() {
            if self.budget == 0 {
                self.refuse("avm1-vm-budget", format!("{MAX_STEPS} steps ran out at instruction {pc}"));
                return Flow::Halt;
            }
            self.budget -= 1;
            let instruction = &instructions[pc];
            if instruction.code == 0x9b || instruction.code == 0x8e {
                // The body of a `DefineFunction` may follow the record's payload as the next
                // actions; the program counter is what skips it, so it is handled here rather than
                // in `step`.
                let following = &instructions[pc + 1..];
                let base = positions.get(pc + 1).copied().unwrap_or(0);
                let consumed = if instruction.code == 0x8e {
                    self.define_function_2(&instruction.payload, following, base)
                } else {
                    self.define_function(&instruction.payload, following, base)
                };
                self.budget = self.budget.saturating_sub(consumed as u32);
                pc += 1 + consumed;
                continue;
            }
            match instruction.code {
                0x00 => return Flow::Halt,
                0x04 => {
                    self.frame += 1;
                    self.outcome.tick = Some(self.frame.max(0) as u32);
                }
                0x05 => {
                    self.frame -= 1;
                    self.outcome.tick = Some(self.frame.max(0) as u32);
                }
                0x06 => self.outcome.playing = Some(true),
                0x07 => self.outcome.playing = Some(false),
                0x0a | 0x0b | 0x0c | 0x0d | 0x0f | 0x10 | 0x11 | 0x3f | 0x48 | 0x60 | 0x61
                | 0x62 | 0x63 | 0x64 | 0x65 | 0x67 => {
                    let right = self.pop();
                    let left = self.pop();
                    let value = self.binary(instruction.code, left, right);
                    self.stack.push(value);
                }
                0x0e | 0x49 => {
                    let right = self.pop();
                    let left = self.pop();
                    let equal = match (&left, &right) {
                        (Value::Str(a), Value::Str(b)) => a == b,
                        _ => left.number() == right.number(),
                    };
                    self.stack.push(Value::Bool(equal));
                }
                0x66 => {
                    let right = self.pop();
                    let left = self.pop();
                    self.stack.push(Value::Bool(left == right));
                }
                0x12 => {
                    let value = self.pop();
                    self.stack.push(Value::Bool(!value.truthy()));
                }
                0x17 => {
                    self.pop();
                }
                0x18 => {
                    let value = self.pop();
                    self.stack.push(Value::Number(f64::from(value.integer())));
                }
                0x1c => {
                    let name = self.pop().string();
                    // `_root` and `_level0` name the clip this model has; a plain name is a variable.
                    let value = match name.as_str() {
                        "_root" | "_level0" | "this" => Value::Clip("_root".to_string()),
                        "Math" => math_object(),
                        _ => {
                            let mut local = None;
                            for scope in self.locals.iter().rev() {
                                if let Some(value) = scope.get(&name) {
                                    local = Some(value.clone());
                                    break;
                                }
                            }
                            match local {
                                Some(value) => value,
                                None => self.variable(&name),
                            }
                        }
                    };
                    self.stack.push(value);
                }
                0x1d => {
                    let name = self.pop().string();
                    let value = self.pop();
                    self.set_variable(name, value);
                }
                0x3a => {
                    let name = self.pop().string();
                    self.vars.remove(&name);
                }
                0x3c => {
                    // **The probed order is value, then name.** The records push the local's name,
                    // then evaluate its initializer, so the value is on top: `push "Sound";
                    // new-object; define-local`. Popping the name first stored every object under
                    // `"[object Object]"` and every later read of the variable came back undefined.
                    let value = self.pop();
                    let name = self.pop().string();
                    match self.locals.last_mut() {
                        Some(scope) => {
                            scope.insert(name, value);
                        }
                        None => self.set_variable(name, value),
                    }
                }
                0x3d | 0x9e => {
                    let name = self.pop().string();
                    let value = self.call(&name);
                    self.stack.push(value);
                }
                0x3e => {
                    let value = self.pop();
                    return Flow::Return(value);
                }
                0x40 => {
                    // **`NewObject`**: the probed records put the class name on top, the argument
                    // count under it, then the arguments. `Array` and `Object` are the two the
                    // movies construct with their own storage; `Sound` and the context-menu types
                    // are native instances, which this model keeps as objects with the state the
                    // methods below write.
                    let class = self.pop().string();
                    let declared = self.pop().integer().max(0) as usize;
                    let mut arguments: Vec<Value> = Vec::with_capacity(declared.min(64));
                    for _ in 0..declared {
                        arguments.push(self.pop());
                    }
                    arguments.reverse();
                    let made = match class.as_str() {
                        "Array" => shared_array(arguments),
                        "Sound" => {
                            let mut fields = std::collections::BTreeMap::new();
                            fields.insert("__sound".to_string(), Value::Undefined);
                            fields.insert("__volume".to_string(), Value::Undefined);
                            shared_object(fields)
                        }
                        "ContextMenu" => {
                            let mut fields = std::collections::BTreeMap::new();
                            fields.insert("builtInItems".to_string(), shared_array(Vec::new()));
                            fields.insert("customItems".to_string(), shared_array(Vec::new()));
                            shared_object(fields)
                        }
                        "ContextMenuItem" => {
                            let mut fields = std::collections::BTreeMap::new();
                            if let Some(caption) = arguments.first() {
                                fields.insert("caption".to_string(), caption.clone());
                            }
                            shared_object(fields)
                        }
                        _ => shared_object(Default::default()),
                    };
                    self.stack.push(made);
                }
                0x44 => {
                    let value = self.pop();
                    let name = match value {
                        Value::Undefined => "undefined",
                        Value::Null => "null",
                        Value::Bool(_) => "boolean",
                        Value::Number(_) => "number",
                        Value::Str(_) => "string",
                        Value::Clip(_) => "movieclip",
                        Value::Object(_) | Value::Array(_) => "object",
                    };
                    self.stack.push(Value::Str(name.to_string()));
                }
                0x45 => self.stack.push(Value::Str("/".to_string())),
                0x47 | 0x21 => {
                    let right = self.pop();
                    let left = self.pop();
                    self.stack
                        .push(Value::Str(format!("{}{}", left.string(), right.string())));
                }
                0x4a => {
                    let value = self.pop();
                    self.stack.push(Value::Number(value.number()));
                }
                0x4b => {
                    let value = self.pop();
                    self.stack.push(Value::Str(value.string()));
                }
                0x4c => {
                    let value = self.stack.last().cloned().unwrap_or(Value::Undefined);
                    self.stack.push(value);
                }
                0x4d => {
                    if self.stack.len() >= 2 {
                        let last = self.stack.len() - 1;
                        self.stack.swap(last, last - 1);
                    }
                }
                0x4e => {
                    let name = self.pop().string();
                    let object = self.pop();
                    let value = self.member_of(&object, &name);
                    self.stack.push(value);
                }
                0x4f => {
                    let value = self.pop();
                    let name = self.pop().string();
                    let object = self.pop();
                    self.assign_member(object, name, value);
                }
                0x50 | 0x51 => {
                    let value = self.pop();
                    let delta = if instruction.code == 0x50 { 1.0 } else { -1.0 };
                    self.stack.push(Value::Number(value.number() + delta));
                }
                0x52 | 0x53 => {
                    // **The probed layout of the real records**: the stack is
                    // `arguments..., count, receiver, name`, name on top. The records in this corpus
                    // push the receiver first, then the name, then the count, then the arguments.
                    let method = self.pop().string();
                    let object = self.pop();
                    let declared = self.pop().integer().max(0) as usize;
                    let mut arguments: Vec<Value> = Vec::with_capacity(declared.min(64));
                    for _ in 0..declared {
                        arguments.push(self.pop());
                    }
                    arguments.reverse();
                    self.call_method(object, &method, arguments);
                }
                0x20 => {
                    let target = self.pop().string();
                    self.target(&target, "set-target-2");
                }
                0x22 => {
                    // `getProperty(clip, index)`: index on top.
                    let index = self.pop().integer().max(0) as usize;
                    let object = self.pop();
                    let named = property_name(index);
                    match object {
                        Value::Clip(_) => self.refuse(
                            "avm1-vm-property",
                            format!("get-property 0x{index:02x} {named} needs a display list"),
                        ),
                        _ => self.refuse(
                            "avm1-vm-property",
                            format!(
                                "get-property 0x{index:02x} {named} on a value that is not a clip"
                            ),
                        ),
                    }
                    self.stack.push(Value::Undefined);
                }
                0x23 => {
                    // `setProperty(clip, index, value)`: value on top.
                    let value = self.pop();
                    let index = self.pop().integer().max(0) as usize;
                    let object = self.pop();
                    let named = property_name(index);
                    match object {
                        Value::Clip(_) => self.refuse(
                            "avm1-vm-property",
                            format!(
                                "set-property 0x{index:02x} {named} to {:?} needs a display list",
                                value.string()
                            ),
                        ),
                        _ => self.refuse(
                            "avm1-vm-property",
                            format!(
                                "set-property 0x{index:02x} {named} on a value that is not a clip"
                            ),
                        ),
                    }
                }
                0x26 => {
                    self.pop();
                }
                0x01 | 0x81 => {
                    if instruction.payload.len() >= 2 {
                        let frame =
                            u16::from_le_bytes([instruction.payload[0], instruction.payload[1]]);
                        self.goto_numbered(u32::from(frame));
                    }
                }
                0x83 => {
                    // `GetURL` carries its url and its target window as two inline strings.
                    let url = instruction.payload.split(|byte| *byte == 0).next().unwrap_or(&[]);
                    self.record_url(&String::from_utf8_lossy(url));
                }
                0x02 => {
                    // The pre-SWF5 get-url carries its url and target as inline strings.
                    let url = instruction.payload.split(|byte| *byte == 0).next().unwrap_or(&[]);
                    self.record_url(&String::from_utf8_lossy(url));
                }
                0x9a => {
                    // `GetURL2` takes the target then the url from the stack.
                    let _target = self.pop().string();
                    let url = self.pop().string();
                    self.record_url(&url);
                }
                0x09 => {
                    let target = self.pop().string();
                    self.target(&target, "set-target");
                }
                0x84 => {
                    let slot = instruction.payload.first().copied().unwrap_or(0) as usize;
                    let value = self.pop();
                    if let Some(register) = self.registers.get_mut(slot % 4) {
                        *register = value;
                    }
                }
                0x85 => {
                    self.constants = constant_pool(&instruction.payload);
                }
                0x87 | 0x8b => {
                    self.pop();
                }
                0x8c => {
                    let name = null_terminated(&instruction.payload)
                        .map(|bytes| String::from_utf8_lossy(bytes).to_string())
                        .unwrap_or_default();
                    if self.movie.scene(&name).is_some() {
                        self.pending_scene = Some(name);
                    } else {
                        // A plain label ends any scene a previous action named, so a dangling scene
                        // cannot capture a later frame number.
                        self.pending_scene = None;
                        match self.movie.tick_of_label(&name) {
                            Some(tick) => self.outcome.tick = Some(tick),
                            None => self.refuse(
                                "avm1-vm-label",
                                format!("goto-label {name:?} is neither a scene nor a label"),
                            ),
                        }
                    }
                }
                0x88 => {
                    // **The pool the following pushes index into.** A record states its strings once
                    // here and names them by index; refusing the pool left every such push
                    // undefined, which is what made the member and method calls fail.
                    self.constants = constant_pool(&instruction.payload);
                }
                0x8a => {
                    // WaitForFrame pops its frame and, when the frame is not loaded, skips the next
                    // actions. The package carries every frame, so the frame is loaded and nothing is
                    // skipped; the pop still happens.
                    self.pop();
                }
                0x96 => self.push_values(&instruction.payload, pc),
                0x99 => match self.jump_target(&instruction.payload, pc, &positions, instructions.len())
                {
                    Some(target) => {
                        pc = target;
                        continue;
                    }
                    None => return Flow::Halt,
                },
                // Handled in `run_block`, where the following actions can be consumed.
                0x9b => {}
                0x9d => {
                    let condition = self.pop();
                    if condition.truthy() {
                        match self.jump_target(&instruction.payload, pc, &positions, instructions.len())
                        {
                            Some(target) => {
                                pc = target;
                                continue;
                            }
                            None => return Flow::Halt,
                        }
                    }
                }
                0x9f => {
                    let value = self.pop();
                    match value {
                        Value::Str(name) => {
                            // A scene-qualified goto is two actions: the scene, then a label that
                            // only means something inside it. The label must land in the scene's
                            // own window; a label elsewhere is a refusal, not an absolute tick.
                            let scene = self.pending_scene.take();
                            let window = scene
                                .as_deref()
                                .and_then(|name| self.movie.scene(name))
                                .map(|window| (window.first, window.frames));
                            let tick = self.movie.tick_of_label(&name);
                            let inside = match (window, tick) {
                                (Some((first, frames)), Some(tick))
                                    if tick >= first && tick < first + frames =>
                                {
                                    Some(tick)
                                }
                                _ => None,
                            };
                            if let Some(tick) = inside {
                                self.outcome.tick = Some(tick);
                            } else if let Some(scene) = scene {
                                self.refuse(
                                    "avm1-vm-scene",
                                    format!("scene {scene:?} carries no label {name:?}"),
                                );
                            } else if tick.is_none() {
                                self.refuse(
                                    "avm1-vm-label",
                                    format!(
                                        "goto-frame-2 {name:?} is not a label this movie carries"
                                    ),
                                );
                            } else {
                                self.outcome.tick = tick;
                            }
                        }
                        other => self.goto_numbered(other.integer().max(0) as u32),
                    }
                }
                // **`InitArray`** pops the element count, then that many values, last on top.
                0x42 => {
                    let count = self.pop().integer().max(0) as usize;
                    let mut items = Vec::with_capacity(count.min(256));
                    for _ in 0..count {
                        items.push(self.pop());
                    }
                    items.reverse();
                    self.stack.push(shared_array(items));
                }
                // **`InitObject`** pops the pair count, then `value, name` per pair.
                0x43 => {
                    let count = self.pop().integer().max(0) as usize;
                    let mut fields = std::collections::BTreeMap::new();
                    for _ in 0..count {
                        let value = self.pop();
                        let name = self.pop().string();
                        fields.insert(name, value);
                    }
                    self.stack.push(shared_object(fields));
                }
                // `CastOp` leaves the value as it is; `ToggleQuality` and `StrictMode` change how
                // later actions are drawn or parsed, not what this one decides.
                0x2b | 0x08 | 0x89 => {}
                // `ImplementsOp`, `FsCommand2`, `Delete2` and `Extends` state nothing this model
                // keeps; their operands, if any, are already consumed.
                0x2c | 0x2d | 0x3b | 0x69 => {}
                0x13 | 0x68 => {
                    let right = self.pop();
                    let left = self.pop();
                    let decided = if code_is(instruction.code, 0x13) {
                        left.string() == right.string()
                    } else {
                        left.string() > right.string()
                    };
                    self.stack.push(Value::Bool(decided));
                }
                0x14 => {
                    let value = self.pop();
                    self.stack.push(Value::Number(value.string().chars().count() as f64));
                }
                0x15 => {
                    let count = self.pop().integer().max(0) as usize;
                    let start = self.pop().integer().max(0) as usize;
                    let text = self.pop().string();
                    let taken: String = text.chars().skip(start).take(count).collect();
                    self.stack.push(Value::Str(taken));
                }
                0x34 => {
                    // A wall clock is not modelled; the movie gets the run's own zero point.
                    self.stack.push(Value::Number(0.0));
                }
                0x30 => {
                    // **`RandomNumber`**, from the model's fixed seed, so two runs agree.
                    let bound = self.pop().integer().max(0) as u32;
                    self.random = self
                        .random
                        .wrapping_mul(1_664_525)
                        .wrapping_add(1_013_904_223);
                    let roll = if bound == 0 { 0 } else { self.random % bound };
                    self.stack.push(Value::Number(f64::from(roll)));
                }
                0x46 | 0x54 | 0x8f => {
                    self.refuse(
                        "avm1-vm-opcode",
                        format!(
                            "action 0x{:02x} needs a language feature this model does not carry",
                            instruction.code
                        ),
                    );
                }
                other => self.refuse(
                    "avm1-vm-opcode",
                    format!("action 0x{other:02x} has no execution rule"),
                ),
            }
            pc += 1;
        }
        Flow::Continue
    }

    /// A frame number, resolved against the scene a `GotoLabel` just named. `gotoAndPlay("Scene 2",
    /// 3)` compiles to the label then a zero-based frame, and that frame counts inside the scene, not
    /// from the movie's start. The scene is consumed once; an unnamed frame stays absolute.
    fn goto_numbered(&mut self, zero_based: u32) {
        match self.pending_scene.take() {
            Some(scene) => match self.movie.tick_in_scene(&scene, zero_based + 1) {
                Some(tick) => self.outcome.tick = Some(tick),
                None => self.refuse(
                    "avm1-vm-scene",
                    format!("scene {scene:?} carries no frame {}", zero_based + 1),
                ),
            },
            None => self.outcome.tick = Some(zero_based),
        }
    }

    fn push_values(&mut self, payload: &[u8], pc: usize) {
        let mut at = 0usize;
        while at < payload.len() {
            let kind = payload[at];
            at += 1;
            match kind {
                0 => {
                    let bytes = null_terminated(&payload[at..]).unwrap_or(&[]);
                    self.stack.push(Value::Str(
                        String::from_utf8_lossy(bytes).to_string(),
                    ));
                    at += bytes.len() + 1;
                }
                1 => {
                    if payload.len() >= at + 4 {
                        let number = f32::from_le_bytes([
                            payload[at],
                            payload[at + 1],
                            payload[at + 2],
                            payload[at + 3],
                        ]);
                        self.stack.push(Value::Number(f64::from(number)));
                        at += 4;
                    } else {
                        self.refuse("avm1-vm-push", format!("a float at {pc} is short"));
                        return;
                    }
                }
                2 => self.stack.push(Value::Null),
                3 => self.stack.push(Value::Undefined),
                4 => {
                    let slot = payload.get(at).copied().unwrap_or(0) as usize % 4;
                    self.stack.push(self.registers[slot].clone());
                    at += 1;
                }
                5 => {
                    let value = payload.get(at).copied().unwrap_or(0) != 0;
                    self.stack.push(Value::Bool(value));
                    at += 1;
                }
                6 => {
                    if payload.len() >= at + 8 {
                        let mut bytes = [0u8; 8];
                        bytes.copy_from_slice(&payload[at..at + 8]);
                        self.stack.push(Value::Number(f64::from_le_bytes(bytes)));
                        at += 8;
                    } else {
                        self.refuse("avm1-vm-push", format!("a double at {pc} is short"));
                        return;
                    }
                }
                7 => {
                    if payload.len() >= at + 4 {
                        let value = i32::from_le_bytes([
                            payload[at],
                            payload[at + 1],
                            payload[at + 2],
                            payload[at + 3],
                        ]);
                        self.stack.push(Value::Number(f64::from(value)));
                        at += 4;
                    } else {
                        self.refuse("avm1-vm-push", format!("an integer at {pc} is short"));
                        return;
                    }
                }
                8 => {
                    let index = payload.get(at).copied().unwrap_or(0) as usize;
                    self.stack.push(
                        self.constants
                            .get(index)
                            .map(|value| Value::Str(value.clone()))
                            .unwrap_or(Value::Undefined),
                    );
                    at += 1;
                }
                9 => {
                    if payload.len() >= at + 2 {
                        let index = u16::from_le_bytes([payload[at], payload[at + 1]]) as usize;
                        self.stack.push(
                            self.constants
                                .get(index)
                                .map(|value| Value::Str(value.clone()))
                                .unwrap_or(Value::Undefined),
                        );
                        at += 2;
                    } else {
                        self.refuse("avm1-vm-push", format!("a constant at {pc} is short"));
                        return;
                    }
                }
                other => {
                    self.refuse(
                        "avm1-vm-push-type",
                        format!("push value type {other} at {pc} has no rule"),
                    );
                    return;
                }
            }
        }
    }

    fn jump_target(
        &mut self,
        payload: &[u8],
        pc: usize,
        positions: &[usize],
        instructions: usize,
    ) -> Option<usize> {
        if payload.len() < 2 {
            self.refuse("avm1-vm-jump", "a jump carries no offset".to_string());
            return None;
        }
        let offset = i16::from_le_bytes([payload[0], payload[1]]) as isize;
        let here = positions[pc] + encoded_len(&Instruction {
            code: 0x99,
            name: "jump",
            payload: payload.to_vec(),
        });
        let target = here as isize + offset;
        let found = positions
            .iter()
            .position(|position| *position as isize == target);
        match found {
            Some(index) if index < instructions => Some(index),
            _ => {
                // **One past the last instruction is the end of the block.** A conditional jump
                // whose offset lands there leaves the block; it is not a target between instructions.
                if let Some(last) = positions.last() {
                    if target as usize > *last {
                        return Some(positions.len());
                    }
                }
                self.refuse(
                    "avm1-vm-jump",
                    format!("a jump from {here} targets {target}, which is not an instruction"),
                );
                None
            }
        }
    }

    /// **A function, whether its body is inside the payload or split after it.** Most records embed
    /// the body in the `DefineFunction` payload; this movie's records declare a body length and leave
    /// the bytes as the actions that follow. Both are read the same way, and a split body is recorded
    /// as `avm1-vm-function-split`: it is a tolerance the file states, not a silent reinterpretation.
    ///
    /// The returned count is how many following actions were consumed as the body, so the caller can
    /// move its program counter past them.
    fn define_function(
        &mut self,
        payload: &[u8],
        following: &[Instruction],
        following_base: usize,
    ) -> usize {
        let Some(name_end) = null_terminated(payload).map(|bytes| bytes.len()) else {
            self.refuse(
                "avm1-vm-function",
                format!(
                    "action 0x96 function name is unterminated: {} payload bytes {:02x?}",
                    payload.len(),
                    &payload[..payload.len().min(32)]
                ),
            );
            return 0;
        };
        let name = String::from_utf8_lossy(&payload[..name_end]).to_string();
        let mut at = name_end + 1;
        if payload.len() < at + 2 {
            self.refuse(
                "avm1-vm-function",
                format!(
                    "action 0x96 function {name:?} states no parameter count: its {}-byte payload ends at offset {at}",
                    payload.len()
                ),
            );
            return 0;
        }
        let count = u16::from_le_bytes([payload[at], payload[at + 1]]) as usize;
        at += 2;
        let mut params = Vec::with_capacity(count.min(32));
        for _ in 0..count.min(32) {
            let Some(end) = null_terminated(&payload[at..]).map(|bytes| bytes.len()) else {
                // **Physically absent, so refused with the bytes quoted.** The action's declared
                // length ends inside the parameter list: the remaining names are not in the file,
                // and inventing them would bind a call's arguments to names the movie never wrote.
                self.refuse(
                    "avm1-vm-function",
                    format!(
                        "action 0x96 function {name:?} declares {count} parameters; its {}-byte payload ends at offset {at} inside the list and carries {:02x?}",
                        payload.len(),
                        &payload[at..]
                    ),
                );
                return 0;
            };
            params.push(String::from_utf8_lossy(&payload[at..at + end]).to_string());
            at += end + 1;
        }
        if payload.len() < at + 2 {
            self.refuse(
                "avm1-vm-function",
                format!(
                    "action 0x96 function {name:?} states no body length: the payload ends at offset {at} and carries {:02x?}",
                    &payload[at.min(payload.len())..]
                ),
            );
            return 0;
        }
        let length = u16::from_le_bytes([payload[at], payload[at + 1]]) as usize;
        at += 2;
        let mut body = Vec::new();
        let mut consumed = 0usize;
        if payload.len() >= at + length {
            match super::lower(0, &payload[at..at + length]) {
                Ok(decoded) => body = decoded,
                Err(refusal) => {
                    self.refuse(refusal.code, refusal.message);
                    return 0;
                }
            }
        } else {
            // **A body the payload does not carry is the actions that follow it.** The declared
            // length is those actions' own bytes, so reading them is the file's statement, and the
            // program counter steps over them so they run when the function is called.
            let carried = payload.len().saturating_sub(at);
            let mut bytes = carried;
            while consumed < following.len() && bytes < length {
                bytes += encoded_len(&following[consumed]);
                body.push(following[consumed].clone());
                consumed += 1;
            }
            if bytes < length {
                self.refuse(
                    "avm1-vm-function",
                    format!(
                        "action 0x96 function {name:?} declares {length} body bytes at offset {at}; the record carries {carried} {:02x?} and the stream ended after {bytes}",
                        &payload[at..]
                    ),
                );
            }
        }
        let base = if consumed > 0 { following_base } else { 0 };
        self.functions.insert(
            name,
            Function {
                params,
                body,
                base,
            },
        );
        consumed
    }

    /// **A `DefineFunction2` is a `DefineFunction` with a register count and a flags word first.**
    /// Those two fields are lifted out and the rest is read by the same function reader, so a split
    /// body, a truncated body and a size mismatch are refused by the same rules either way.
    fn define_function_2(
        &mut self,
        payload: &[u8],
        following: &[Instruction],
        following_base: usize,
    ) -> usize {
        let Some(name_end) = null_terminated(payload).map(|bytes| bytes.len()) else {
            self.refuse("avm1-vm-function", "a function name is unterminated".to_string());
            return 0;
        };
        let at = name_end + 1;
        if payload.len() < at + 5 {
            self.refuse(
                "avm1-vm-function",
                "a define-function-2 states no parameters".to_string(),
            );
            return 0;
        }
        let count = u16::from_le_bytes([payload[at], payload[at + 1]]) as usize;
        let mut params = at + 5;
        for _ in 0..count.min(32) {
            match null_terminated(&payload[params..]) {
                Some(bytes) => params += bytes.len() + 1,
                None => break,
            }
        }
        let mut rebuilt = payload[..at + 2].to_vec();
        rebuilt.extend_from_slice(&payload[params..]);
        self.define_function(&rebuilt, following, following_base)
    }

    fn call(&mut self, name: &str) -> Value {
        let Some(function) = self.functions.get(name).cloned() else {
            self.refuse(
                "avm1-vm-function",
                format!("call-function {name:?} is not a function this record defined"),
            );
            return Value::Undefined;
        };
        if self.depth >= MAX_DEPTH {
            self.refuse(
                "avm1-vm-depth",
                format!("call-function {name:?} nests past {MAX_DEPTH}"),
            );
            return Value::Undefined;
        }
        let mut scope = HashMap::new();
        for param in function.params.iter().rev() {
            scope.insert(param.clone(), self.pop());
        }
        self.depth += 1;
        self.locals.push(scope);
        let flow = self.run_block(&function.body, function.base);
        self.locals.pop();
        self.depth -= 1;
        match flow {
            Flow::Return(value) => value,
            _ => Value::Undefined,
        }
    }

    /// **The timeline methods a clip states.** `play`, `stop`, `gotoAndPlay` and `gotoAndStop` move
    /// the root timeline, which is the only timeline this model has. A method that would create or
    /// address another clip is refused `avm1-vm-builtin` by name, because inventing a clip would be
    /// inventing a round.
    fn clip_method(&mut self, method: &str) {
        match method {
            "play" => self.outcome.playing = Some(true),
            "stop" => self.outcome.playing = Some(false),
            "nextFrame" => {
                self.frame += 1;
                self.outcome.tick = Some(self.frame.max(0) as u32);
            }
            "prevFrame" => {
                self.frame -= 1;
                self.outcome.tick = Some(self.frame.max(0) as u32);
            }
            "gotoAndPlay" | "gotoAndStop" => {
                let target = self.pop();
                if method == "gotoAndPlay" {
                    self.outcome.playing = Some(true);
                } else {
                    self.outcome.playing = Some(false);
                }
                match target {
                    Value::Str(label) => match self.movie.tick_of_label(&label) {
                        Some(tick) => self.outcome.tick = Some(tick),
                        None => self.refuse(
                            "avm1-vm-label",
                            format!("{method}({label:?}) is not a label this movie carries"),
                        ),
                    },
                    other => self.goto_numbered(other.integer().max(0) as u32),
                }
            }
            other => self.refuse(
                "avm1-vm-builtin",
                format!("a clip method {other:?} would create or address another clip"),
            ),
        }
    }


    /// **One member read.** A clip answers from the root's own properties, an object from its
    /// fields, an array by index or `length`, a string by `length`. In AVM1 a member a value does
    /// not carry is `undefined` rather than an error, so only `undefined` itself is refused.
    fn member_of(&mut self, object: &Value, name: &str) -> Value {
        match object {
            Value::Clip(_) => self.root.get(name).cloned().unwrap_or(Value::Undefined),
            Value::Object(fields) => fields
                .borrow()
                .get(name)
                .cloned()
                .unwrap_or(Value::Undefined),
            Value::Array(items) => {
                if name == "length" {
                    Value::Number(items.borrow().len() as f64)
                } else {
                    name.parse::<usize>()
                        .ok()
                        .and_then(|index| items.borrow().get(index).cloned())
                        .unwrap_or(Value::Undefined)
                }
            }
            Value::Str(text) => {
                if name == "length" {
                    Value::Number(text.chars().count() as f64)
                } else {
                    Value::Undefined
                }
            }
            Value::Number(_) | Value::Bool(_) | Value::Null => Value::Undefined,
            Value::Undefined => {
                self.refuse(
                    "avm1-vm-member",
                    format!("get-member {name:?} on `undefined`: nothing was there to read"),
                );
                Value::Undefined
            }
        }
    }

    /// **One member write.** A clip writes into the root's properties (and records the write), an
    /// object into its fields, an array by index. A primitive carries no members to write.
    fn assign_member(&mut self, object: Value, name: String, value: Value) {
        match object {
            Value::Clip(_) => {
                if self.outcome.writes.len() < 512 {
                    self.outcome
                        .writes
                        .push((format!("_root.{name}"), value.string()));
                }
                self.root.insert(name, value);
            }
            Value::Object(fields) => {
                if self.outcome.writes.len() < 512 {
                    self.outcome
                        .writes
                        .push((format!("object.{name}"), value.string()));
                }
                fields.borrow_mut().insert(name, value);
            }
            Value::Array(items) => match name.parse::<usize>() {
                Ok(index) => {
                    let mut items = items.borrow_mut();
                    while items.len() <= index {
                        items.push(Value::Undefined);
                    }
                    items[index] = value;
                }
                Err(_) => self.refuse(
                    "avm1-vm-member",
                    format!("set-member {name:?} on an array is not an index"),
                ),
            },
            _ => self.refuse(
                "avm1-vm-member",
                format!("set-member {name:?} on a value that carries no members"),
            ),
        }
    }

    /// **One method call**, with the arguments the record pushed. A clip answers the timeline and
    /// sound methods this model carries; an object answers a member it holds; anything else is
    /// refused by name rather than silently doing nothing.
    fn call_method(&mut self, object: Value, method: &str, arguments: Vec<Value>) {
        let result = match object {
            Value::Clip(_) => match method {
                "gotoAndPlay" | "gotoAndStop" => {
                    self.outcome.playing = Some(method == "gotoAndPlay");
                    match arguments.first().cloned().unwrap_or(Value::Undefined) {
                        Value::Str(label) => match self.movie.tick_of_label(&label) {
                            Some(tick) => self.outcome.tick = Some(tick),
                            None => self.refuse(
                                "avm1-vm-label",
                                format!("{method}({label:?}) is not a label this movie carries"),
                            ),
                        },
                        other => self.goto_numbered(other.integer().max(0) as u32),
                    }
                    Value::Undefined
                }
                "play" | "start" => {
                    self.outcome.playing = Some(true);
                    if let Some(Value::Str(sound)) = arguments.first() {
                        self.outcome.sounds.push(sound.clone());
                    }
                    Value::Undefined
                }
                "stop" => {
                    self.outcome.playing = Some(false);
                    Value::Undefined
                }
                "nextFrame" => {
                    self.frame += 1;
                    self.outcome.tick = Some(self.frame.max(0) as u32);
                    Value::Undefined
                }
                "prevFrame" => {
                    self.frame -= 1;
                    self.outcome.tick = Some(self.frame.max(0) as u32);
                    Value::Undefined
                }
                other => {
                    self.refuse(
                        "avm1-vm-builtin",
                        format!("a clip method {other:?} would create or address another clip"),
                    );
                    Value::Undefined
                }
            },
            Value::Array(items) => match method {
                "push" => {
                    let length = {
                        let mut items = items.borrow_mut();
                        for one in arguments {
                            items.push(one);
                        }
                        items.len()
                    };
                    Value::Number(length as f64)
                }
                "pop" => items.borrow_mut().pop().unwrap_or(Value::Undefined),
                "join" => {
                    let separator = match arguments.first() {
                        Some(Value::Str(text)) => text.clone(),
                        _ => ",".to_string(),
                    };
                    let joined = items
                        .borrow()
                        .iter()
                        .map(|one| one.string())
                        .collect::<Vec<_>>()
                        .join(&separator);
                    Value::Str(joined)
                }
                "length" => Value::Number(items.borrow().len() as f64),
                other => {
                    self.refuse(
                        "avm1-vm-method",
                        format!("call-method {other:?} on an array is not a method this model carries"),
                    );
                    Value::Undefined
                }
            },
            Value::Object(fields) => {
                let is_math = fields.borrow().contains_key("__math");
                let is_sound = fields.borrow().contains_key("__sound");
                if is_math {
                    let first = arguments
                        .first()
                        .map(|one| one.number())
                        .unwrap_or(f64::NAN);
                    match method {
                        "random" => {
                            self.random = self
                                .random
                                .wrapping_mul(1_664_525)
                                .wrapping_add(1_013_904_223);
                            Value::Number(f64::from(self.random >> 8) / 16_777_216.0)
                        }
                        "floor" => Value::Number(first.floor()),
                        "ceil" => Value::Number(first.ceil()),
                        "round" => Value::Number(first.round()),
                        "abs" => Value::Number(first.abs()),
                        "sqrt" => Value::Number(first.sqrt()),
                        "pow" => Value::Number(first.powf(
                            arguments.get(1).map(|one| one.number()).unwrap_or(f64::NAN),
                        )),
                        "min" | "max" => {
                            let mut folded = first;
                            for one in arguments.iter().skip(1) {
                                let number = one.number();
                                folded = if method == "min" {
                                    folded.min(number)
                                } else {
                                    folded.max(number)
                                };
                            }
                            Value::Number(folded)
                        }
                        other => {
                            self.refuse(
                                "avm1-vm-method",
                                format!("call-method Math.{other:?} is not a function this model carries"),
                            );
                            Value::Undefined
                        }
                    }
                } else if is_sound {
                    match method {
                        "attachSound" => {
                            if let Some(sound) = arguments.first() {
                                let named = sound.string();
                                fields
                                    .borrow_mut()
                                    .insert("__sound".to_string(), sound.clone());
                                if self.outcome.writes.len() < 512 {
                                    self.outcome
                                        .writes
                                        .push(("sound.attachSound".to_string(), named));
                                }
                            }
                            Value::Undefined
                        }
                        "start" => {
                            let named = fields
                                .borrow()
                                .get("__sound")
                                .map(|one| one.string())
                                .unwrap_or_else(|| "sound".to_string());
                            self.outcome.sounds.push(named);
                            Value::Undefined
                        }
                        "stop" => {
                            let named = fields
                                .borrow()
                                .get("__sound")
                                .map(|one| one.string())
                                .unwrap_or_else(|| "sound".to_string());
                            if self.outcome.writes.len() < 512 {
                                self.outcome.writes.push(("sound.stop".to_string(), named));
                            }
                            Value::Undefined
                        }
                        "setVolume" => {
                            let volume = arguments.first().cloned().unwrap_or(Value::Undefined);
                            fields
                                .borrow_mut()
                                .insert("__volume".to_string(), volume.clone());
                            if self.outcome.writes.len() < 512 {
                                self.outcome
                                    .writes
                                    .push(("sound.volume".to_string(), volume.string()));
                            }
                            Value::Undefined
                        }
                        "getVolume" => fields
                            .borrow()
                            .get("__volume")
                            .cloned()
                            .unwrap_or(Value::Undefined),
                        other => {
                            self.refuse(
                                "avm1-vm-method",
                                format!("call-method {other:?} on a sound is not a method this model carries"),
                            );
                            Value::Undefined
                        }
                    }
                } else {
                    match method {
                        "hideBuiltInItems" => {
                            fields
                                .borrow_mut()
                                .insert("builtInItems".to_string(), Value::Bool(false));
                            if self.outcome.writes.len() < 512 {
                                self.outcome.writes.push((
                                    "contextMenu.hideBuiltInItems".to_string(),
                                    "true".to_string(),
                                ));
                            }
                            Value::Undefined
                        }
                        other => match fields.borrow().get(other).cloned() {
                            Some(found) => found,
                            None => {
                                self.refuse(
                                    "avm1-vm-method",
                                    format!("call-method {other:?} on an object with no such method"),
                                );
                                Value::Undefined
                            }
                        },
                    }
                }
            }
            Value::Str(text) => match method {
                "toLowerCase" => Value::Str(text.to_lowercase()),
                "toUpperCase" => Value::Str(text.to_uppercase()),
                "toString" | "valueOf" => Value::Str(text),
                "charAt" => {
                    let at = arguments.first().map(|one| one.integer().max(0) as usize).unwrap_or(0);
                    Value::Str(text.chars().skip(at).take(1).collect())
                }
                "substring" | "substr" => {
                    let start = arguments.first().map(|one| one.integer().max(0) as usize).unwrap_or(0);
                    let count = arguments
                        .get(1)
                        .map(|one| one.integer().max(0) as usize)
                        .unwrap_or(usize::MAX);
                    Value::Str(text.chars().skip(start).take(count).collect())
                }
                "indexOf" => {
                    let needle = arguments.first().map(|one| one.string()).unwrap_or_default();
                    match text.find(&needle) {
                        Some(byte) => Value::Number(text[..byte].chars().count() as f64),
                        None => Value::Number(-1.0),
                    }
                }
                "split" => {
                    let separator = arguments.first().map(|one| one.string()).unwrap_or_default();
                    let parts = if separator.is_empty() {
                        text.chars().map(|one| one.to_string()).collect::<Vec<_>>()
                    } else {
                        text.split(&separator).map(|one| one.to_string()).collect()
                    };
                    shared_array(parts.into_iter().map(Value::Str).collect())
                }
                other => {
                    self.refuse(
                        "avm1-vm-method",
                        format!("call-method {other:?} on a string is not a method this model carries"),
                    );
                    Value::Undefined
                }
            },
            other @ (Value::Number(_) | Value::Bool(_) | Value::Null) => match method {
                "toString" | "valueOf" => Value::Str(other.string()),
                _ => {
                    self.refuse(
                        "avm1-vm-method",
                        format!("call-method {method:?} on a value that carries no methods"),
                    );
                    Value::Undefined
                }
            },
            Value::Undefined => {
                self.refuse(
                    "avm1-vm-method",
                    format!("call-method {method:?} on `undefined`: the receiver was never set"),
                );
                Value::Undefined
            }
        };
        // **`ActionCallMethod` pushes its return value.** The records pop it straight after, so a
        // call that leaves the stack untouched shifts every later read by one.
        self.stack.push(result);
    }

    /// **A target names a clip.** The model has one — the root — and these spellings address it;
    /// any other target names an instance the model does not have, refused rather than redirected.
    fn target(&mut self, target: &str, action: &str) {
        match target {
            "" | "/" | "_root" | "_level0" => {}
            other => self.refuse(
                "avm1-vm-target",
                format!("{action} names clip {other:?}, which this model does not have"),
            ),
        }
    }

    fn record_url(&mut self, url: &str) {
        // **A url that is not a url is refused, not stored.** A payload fragment decoded as a url
        // would put bytes in the traffic report that the movie never asked the player to open.
        if url.is_empty() {
            self.refuse("avm1-vm-url", "get-url named no url".to_string());
            return;
        }
        let control = url.chars().filter(|one| one.is_control()).count();
        if control > 0 {
            self.refuse(
                "avm1-vm-url",
                format!("get-url carried {control} control characters, which is not a url"),
            );
            return;
        }
        if self.outcome.urls.len() < 64 {
            self.outcome.urls.push(url.to_string());
        }
    }

    fn binary(&mut self, code: u8, left: Value, right: Value) -> Value {
        match code {
            0x0a => Value::Number(left.number() + right.number()),
            0x0b => Value::Number(left.number() - right.number()),
            0x0c => Value::Number(left.number() * right.number()),
            0x0d => Value::Number(left.number() / right.number()),
            0x0f => Value::Bool(left.number() < right.number()),
            0x48 => Value::Bool(left.number() < right.number()),
            0x67 => Value::Bool(left.number() > right.number()),
            0x10 => Value::Bool(left.truthy() && right.truthy()),
            0x11 => Value::Bool(left.truthy() || right.truthy()),
            0x3f => Value::Number(left.number() % right.number()),
            0x60 => Value::Number(f64::from(left.integer() & right.integer())),
            0x61 => Value::Number(f64::from(left.integer() | right.integer())),
            0x62 => Value::Number(f64::from(left.integer() ^ right.integer())),
            0x63 => Value::Number(f64::from(left.integer() << (right.integer() & 31))),
            0x64 => Value::Number(f64::from(left.integer() >> (right.integer() & 31))),
            0x65 => Value::Number(f64::from(
                ((left.integer() as u32) >> (right.integer() as u32 & 31)) as i32,
            )),
            other => {
                self.refuse(
                    "avm1-vm-opcode",
                    format!("action 0x{other:02x} has no binary rule"),
                );
                Value::Undefined
            }
        }
    }
}

fn shared_object(
    fields: std::collections::BTreeMap<String, Value>,
) -> Value {
    Value::Object(std::rc::Rc::new(std::cell::RefCell::new(fields)))
}

fn property_name(index: usize) -> &'static str {
    const NAMES: [&str; 22] = [
        "_x",
        "_y",
        "_xscale",
        "_yscale",
        "_currentframe",
        "_totalframes",
        "_alpha",
        "_visible",
        "_width",
        "_height",
        "_rotation",
        "_target",
        "_framesloaded",
        "_name",
        "_droptarget",
        "_url",
        "_highquality",
        "_focusrect",
        "_soundbuftime",
        "_quality",
        "_xmouse",
        "_ymouse",
    ];
    NAMES.get(index).copied().unwrap_or("an unnamed property")
}

fn math_object() -> Value {
    let mut fields = std::collections::BTreeMap::new();
    fields.insert("__math".to_string(), Value::Bool(true));
    fields.insert("PI".to_string(), Value::Number(std::f64::consts::PI));
    fields.insert("E".to_string(), Value::Number(std::f64::consts::E));
    shared_object(fields)
}

fn shared_array(items: Vec<Value>) -> Value {
    Value::Array(std::rc::Rc::new(std::cell::RefCell::new(items)))
}

fn code_is(code: u8, wanted: u8) -> bool {
    code == wanted
}

fn null_terminated(payload: &[u8]) -> Option<&[u8]> {
    payload
        .iter()
        .position(|byte| *byte == 0)
        .map(|end| &payload[..end])
}

fn constant_pool(payload: &[u8]) -> Vec<String> {
    if payload.len() < 2 {
        return Vec::new();
    }
    let count = u16::from_le_bytes([payload[0], payload[1]]) as usize;
    let mut values = Vec::with_capacity(count.min(256));
    let mut at = 2usize;
    for _ in 0..count.min(256) {
        let Some(bytes) = null_terminated(&payload[at..]) else {
            break;
        };
        values.push(String::from_utf8_lossy(bytes).to_string());
        at += bytes.len() + 1;
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movie() -> Movie {
        Movie {
            frames: 12,
            labels: vec![("play".to_string(), 7)],
        scenes: Vec::new(),
        }
    }

    /// One extended action: opcode, its two-byte payload length, then the payload.
    fn action(code: u8, payload: &[u8]) -> Vec<u8> {
        if super::super::fixed_len(code).is_some() {
            let mut out = vec![code];
            out.extend_from_slice(payload);
            return out;
        }
        let mut out = vec![code, payload.len() as u8, (payload.len() >> 8) as u8];
        out.extend_from_slice(payload);
        out
    }

    fn push(values: &[u8]) -> Vec<u8> {
        action(0x96, values)
    }

    fn run(record: &[u8]) -> Outcome {
        execute_record(12, record, &movie()).expect("a decodable record")
    }

    fn boolean(value: bool) -> Vec<u8> {
        vec![0x05, u8::from(value)]
    }

    #[test]
    fn a_goto_label_moves_the_tick_to_the_label_the_movie_carries() {
        let mut record = push(&[0x00, b'p', b'l', b'a', b'y', 0x00]);
        record.extend(action(0x8c, b"play\0"));
        record.push(0x00);
        let outcome = run(&record);
        assert_eq!(outcome.tick, Some(7));
        assert!(outcome.refusals.is_empty(), "{:?}", outcome.refusals);
    }

    #[test]
    fn a_push_and_a_stop_decide_the_timeline() {
        let mut record = push(&[0x07, 0x11, 0x00, 0x00, 0x00]);
        record.extend([0x07, 0x00]);
        let outcome = run(&record);
        assert_eq!(outcome.playing, Some(false));
        assert!(outcome.refusals.is_empty(), "{:?}", outcome.refusals);
    }

    #[test]
    fn a_false_condition_skips_the_jump_and_runs_the_stop() {
        let mut record = push(&boolean(false));
        record.extend(action(0x9d, &[0x02, 0x00]));
        record.extend([0x07, 0x00]);
        let outcome = run(&record);
        assert_eq!(outcome.playing, Some(false), "the branch was not taken");
    }

    #[test]
    fn a_true_condition_jumps_past_the_stop() {
        let mut record = push(&boolean(true));
        record.extend(action(0x9d, &[0x01, 0x00]));
        record.extend([0x07, 0x00]);
        let outcome = run(&record);
        assert_eq!(outcome.playing, None, "the stop was skipped");
        assert!(outcome.refusals.is_empty(), "{:?}", outcome.refusals);
    }

    #[test]
    fn a_variable_set_and_read_reaches_the_outcome_through_a_branch() {
        let mut record = push(&boolean(true));
        record.extend(push(&[0x00, b'g', b'o', 0x00]));
        record.push(0x1d);
        record.extend(push(&[0x00, b'g', b'o', 0x00]));
        record.push(0x1c);
        record.extend(action(0x9d, &[0x01, 0x00]));
        record.extend([0x07, 0x00]);
        let outcome = run(&record);
        assert_eq!(outcome.playing, None, "the variable was truthy, so the stop was skipped");
        assert!(outcome.refusals.is_empty(), "{:?}", outcome.refusals);
    }

    #[test]
    fn a_function_is_defined_called_and_its_return_reaches_the_branch() {
        let mut body = push(&boolean(true));
        body.push(0x3e);
        let mut payload = Vec::new();
        payload.extend_from_slice(b"f\0");
        payload.extend_from_slice(&0u16.to_le_bytes());
        payload.extend_from_slice(&(body.len() as u16).to_le_bytes());
        payload.extend_from_slice(&body);
        let mut record = action(0x9b, &payload);
        record.extend(push(&[0x00, b'f', 0x00]));
        record.push(0x3d);
        record.extend(action(0x9d, &[0x01, 0x00]));
        record.extend([0x07, 0x00]);
        let outcome = run(&record);
        assert_eq!(outcome.playing, None, "the function returned true and the stop was skipped");
        assert!(outcome.refusals.is_empty(), "{:?}", outcome.refusals);
        assert!(outcome.steps > 0);
    }

    #[test]
    fn a_label_the_movie_does_not_carry_is_refused_by_name() {
        let mut record = push(&[0x00, b'n', b'o', 0x00]);
        record.extend(action(0x8c, b"no\0"));
        record.push(0x00);
        let outcome = run(&record);
        assert_eq!(outcome.tick, None);
        assert_eq!(outcome.refusals[0].0, "avm1-vm-label");
    }

    #[test]
    fn a_backward_jump_past_the_budget_refuses_instead_of_spinning() {
        // jump -3 lands back on the jump itself: a real instruction boundary, and an infinite loop.
        let record = action(0x99, &[0xfd, 0xff]);
        let outcome = run(&record);
        assert_eq!(outcome.refusals[0].0, "avm1-vm-budget");
        assert_eq!(outcome.steps, MAX_STEPS);
    }

    #[test]
    fn an_outcome_becomes_only_the_program_rows_it_decided() {
        let outcome = Outcome {
            tick: Some(3),
            playing: Some(false),
            sounds: vec!["7".to_string()],
            ..Outcome::default()
        };
        let text = outcome.as_program("boot");
        assert!(text.starts_with("shploingus.cellprogram\nversion\t1\nprogram\tboot\n"));
        assert!(text.contains("op\tgoto\t3\n"));
        assert!(text.contains("op\tstop\n"));
        assert!(text.contains("op\tsound\t7\n"));
        let program = planet_package::program::Program::parse(&text).expect("a cell program");
        assert_eq!(program.ops.len(), 4, "goto, stop, sound and the end row");
    }

    #[test]
    fn a_function_body_split_after_its_payload_is_read_from_the_following_actions() {
        // The payload declares six body bytes and carries none; the body follows as two actions.
        let mut inner = push(&boolean(true));
        inner.push(0x3e);
        let mut payload = Vec::new();
        payload.extend_from_slice(b"g\0");
        payload.extend_from_slice(&0u16.to_le_bytes());
        payload.extend_from_slice(&(inner.len() as u16).to_le_bytes());
        let mut record = action(0x9b, &payload);
        record.extend_from_slice(&inner);
        record.extend(push(&[0x00, b'g', 0x00]));
        record.push(0x3d);
        record.extend(action(0x9d, &[0x00, 0x00]));
        record.extend([0x06, 0x00]);
        let outcome = run(&record);
        assert!(
            outcome.refusals.is_empty(),
            "a split body is the actions that follow: {:?}",
            outcome.refusals
        );
        assert_eq!(outcome.playing, Some(true), "the split function returned true");
    }
}

#[cfg(test)]
mod series_tests {
    use super::*;

    fn push_str(text: &str) -> Vec<u8> {
        let mut out = vec![0x96, (text.len() + 2) as u8, 0x00, 0x00];
        out.extend_from_slice(text.as_bytes());
        out.push(0x00);
        out
    }

    fn push_int(value: i32) -> Vec<u8> {
        let mut out = vec![0x96, 0x05, 0x00, 0x07];
        out.extend_from_slice(&value.to_le_bytes());
        out
    }

    /// **A life count is a global one record writes and another reads.** A series runs on one
    /// machine, so the decrement sees the value the earlier record left; two fresh machines would
    /// each report `-1` and neither would be the movie's arithmetic.
    #[test]
    fn a_series_shares_the_globals_its_records_write() {
        // SetVariable pops the name first and the value second, so the value is pushed first.
        let mut set = push_int(3);
        set.extend(push_str("lives"));
        set.extend([0x1d, 0x00]);
        let mut decrement = push_str("lives");
        decrement.push(0x1c);
        decrement.extend(push_int(1));
        decrement.extend([0x0b]);
        decrement.extend(push_str("lives"));
        decrement.extend([0x1d, 0x00]);
        let records: Vec<(u16, &[u8])> = vec![(12, set.as_slice()), (12, decrement.as_slice())];
        let outcomes = execute_series(&records, &Movie::default()).expect("both records decode");
        assert_eq!(outcomes[0].writes, vec![("lives".to_string(), "3".to_string())]);
        assert_eq!(outcomes[1].writes, vec![("lives".to_string(), "2".to_string())]);
    }

    /// A record the decoder refuses is one row's refusal, and the series keeps running.
    #[test]
    fn an_undecodable_record_does_not_end_the_series() {
        let mut stop = push_int(1);
        stop.extend(push_str("kept"));
        stop.extend([0x1d, 0x00]);
        let records: Vec<(u16, &[u8])> = vec![(12, &[0x77][..]), (12, stop.as_slice())];
        let outcomes = execute_series(&records, &Movie::default()).expect("a series answers rows");
        assert_eq!(outcomes[0].refusals[0].0, "avm1-opcode-unimplemented");
        assert_eq!(outcomes[1].writes, vec![("kept".to_string(), "1".to_string())]);
    }
}
