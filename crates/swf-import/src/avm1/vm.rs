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
    Null,
    Bool(bool),
    Number(f64),
    Str(String),
}

impl Value {
    pub fn truthy(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Bool(value) => *value,
            Value::Number(value) => *value != 0.0 && !value.is_nan(),
            Value::Str(value) => !value.is_empty(),
        }
    }

    pub fn number(&self) -> f64 {
        match self {
            Value::Undefined => f64::NAN,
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
pub struct Movie {
    pub frames: u32,
    pub labels: Vec<(String, u32)>,
}

impl Movie {
    pub fn tick_of_label(&self, label: &str) -> Option<u32> {
        self.labels
            .iter()
            .find(|(name, _)| name == label)
            .map(|(_, tick)| *tick)
    }
}

/// What one execution decided. `None` means the script said nothing about that fact, which is
/// different from saying "play" or "frame 0".
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    pub tick: Option<u32>,
    pub playing: Option<bool>,
    pub sounds: Vec<String>,
    pub steps: u32,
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
    constants: Vec<String>,
    registers: [Value; 4],
    movie: &'a Movie,
    frame: i64,
    outcome: Outcome,
    budget: u32,
    depth: usize,
}

/// Execute one action record. `tag` states whether the record begins with a character id (59), which
/// only shifts the byte base the jump offsets are measured from.
pub fn execute(tag: u16, instructions: &[Instruction], movie: &Movie) -> Outcome {
    let mut vm = Vm {
        stack: Vec::new(),
        vars: HashMap::new(),
        locals: Vec::new(),
        functions: HashMap::new(),
        constants: Vec::new(),
        registers: [
            Value::Undefined,
            Value::Undefined,
            Value::Undefined,
            Value::Undefined,
        ],
        movie,
        frame: 0,
        outcome: Outcome {
            steps: 0,
            ..Outcome::default()
        },
        budget: MAX_STEPS,
        depth: 0,
    };
    let base = if tag == 59 { 2 } else { 0 };
    let _ = vm.run_block(instructions, base);
    vm.outcome.steps = MAX_STEPS - vm.budget;
    vm.outcome
}

/// Execute a record's bytes, decoding them first. The decoder's refusal is returned unchanged.
pub fn execute_record(tag: u16, record: &[u8], movie: &Movie) -> Result<Outcome, super::Refusal> {
    let instructions = super::lower(tag, record)?;
    Ok(execute(tag, &instructions, movie))
}

fn encoded_len(instruction: &Instruction) -> usize {
    if instruction.code >= 0x80 {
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
            if instruction.code == 0x9b {
                // The body of a `DefineFunction` may follow the record's payload as the next
                // actions; the program counter is what skips it, so it is handled here rather than
                // in `step`.
                let following = &instructions[pc + 1..];
                let base = positions.get(pc + 1).copied().unwrap_or(0);
                let consumed = self.define_function(&instruction.payload, following, base);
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
                    let value = self.variable(&name);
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
                    let name = self.pop().string();
                    let value = self.pop();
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
                    self.pop();
                    self.stack.push(Value::Undefined);
                }
                0x44 => {
                    let value = self.pop();
                    let name = match value {
                        Value::Undefined => "undefined",
                        Value::Null => "null",
                        Value::Bool(_) => "boolean",
                        Value::Number(_) => "number",
                        Value::Str(_) => "string",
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
                    self.pop();
                    self.pop();
                    self.refuse("avm1-vm-member", "get-member needs a clip model".to_string());
                    self.stack.push(Value::Undefined);
                }
                0x4f => {
                    self.pop();
                    self.pop();
                    self.pop();
                    self.refuse("avm1-vm-member", "set-member needs a clip model".to_string());
                }
                0x50 | 0x51 => {
                    let value = self.pop();
                    let delta = if instruction.code == 0x50 { 1.0 } else { -1.0 };
                    self.stack.push(Value::Number(value.number() + delta));
                }
                0x52 | 0x53 => {
                    self.pop();
                    self.pop();
                    self.refuse("avm1-vm-method", "method calls need a clip model".to_string());
                    self.stack.push(Value::Undefined);
                }
                0x20 => {
                    self.pop();
                    self.refuse("avm1-vm-target", "set-target-2 names a clip target".to_string());
                }
                0x22 => {
                    self.pop();
                    self.pop();
                    self.refuse("avm1-vm-property", "get-property needs a clip model".to_string());
                    self.stack.push(Value::Undefined);
                }
                0x23 => {
                    self.pop();
                    self.pop();
                    self.pop();
                    self.refuse("avm1-vm-property", "set-property needs a clip model".to_string());
                }
                0x26 => {
                    self.pop();
                }
                0x81 => {
                    if instruction.payload.len() >= 2 {
                        let frame =
                            u16::from_le_bytes([instruction.payload[0], instruction.payload[1]]);
                        self.outcome.tick = Some(u32::from(frame));
                    }
                }
                0x83 => {
                    self.pop();
                    self.pop();
                    self.refuse("avm1-vm-url", "get-url would leave the movie".to_string());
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
                0x88 => {
                    let name = null_terminated(&instruction.payload)
                        .map(|bytes| String::from_utf8_lossy(bytes).to_string())
                        .unwrap_or_default();
                    match self.movie.tick_of_label(&name) {
                        Some(tick) => self.outcome.tick = Some(tick),
                        None => self.refuse(
                            "avm1-vm-label",
                            format!("goto-label {name:?} is not a label this movie carries"),
                        ),
                    }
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
                        Value::Str(name) => match self.movie.tick_of_label(&name) {
                            Some(tick) => self.outcome.tick = Some(tick),
                            None => self.refuse(
                                "avm1-vm-label",
                                format!("goto-frame-2 {name:?} is not a label this movie carries"),
                            ),
                        },
                        other => self.outcome.tick = Some(other.integer().max(0) as u32),
                    }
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
            self.refuse("avm1-vm-function", "a function name is unterminated".to_string());
            return 0;
        };
        let name = String::from_utf8_lossy(&payload[..name_end]).to_string();
        let mut at = name_end + 1;
        if payload.len() < at + 2 {
            self.refuse("avm1-vm-function", "a function names no parameters".to_string());
            return 0;
        }
        let count = u16::from_le_bytes([payload[at], payload[at + 1]]) as usize;
        at += 2;
        let mut params = Vec::with_capacity(count.min(32));
        for _ in 0..count.min(32) {
            let Some(end) = null_terminated(&payload[at..]).map(|bytes| bytes.len()) else {
                self.refuse("avm1-vm-function", "a parameter is unterminated".to_string());
                return 0;
            };
            params.push(String::from_utf8_lossy(&payload[at..at + end]).to_string());
            at += end + 1;
        }
        if payload.len() < at + 2 {
            self.refuse("avm1-vm-function", "a function states no body length".to_string());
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
                        "a function declares {length} body bytes; its payload carried {carried} and the stream ended after {bytes}"
                    ),
                );
            } else {
                self.refuse(
                    "avm1-vm-function-split",
                    format!(
                        "a function declares {length} body bytes in a {}-byte payload; the body was read from the {consumed} actions that follow",
                        payload.len()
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
        }
    }

    /// One extended action: opcode, its two-byte payload length, then the payload.
    fn action(code: u8, payload: &[u8]) -> Vec<u8> {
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
        record.extend(action(0x88, b"play\0"));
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
        record.extend(action(0x88, b"no\0"));
        record.push(0x00);
        let outcome = run(&record);
        assert_eq!(outcome.tick, None);
        assert_eq!(outcome.refusals[0].0, "avm1-vm-label");
    }

    #[test]
    fn a_backward_jump_past_the_budget_refuses_instead_of_spinning() {
        // jump -5 from the instruction after itself: an infinite loop on itself.
        let record = action(0x99, &[0xfb, 0xff]);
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
        record.extend(action(0x9d, &[0x01, 0x00]));
        record.extend([0x07, 0x00]);
        let outcome = run(&record);
        assert_eq!(outcome.refusals[0].0, "avm1-vm-function-split");
        assert_eq!(outcome.playing, None, "the split function returned true");
    }
}
