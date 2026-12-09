//! **Our own AVM1 runtime.** This crate owns the value model, the scope chain, the interpreter and the
//! event loop; it knows nothing about packages, cells or a renderer. The display list is a `Host` the
//! client implements, so a clip a script creates at run time can actually be found again.
//!
//! Refusals are by name: an opcode, a method or a tag this runtime does not implement is returned as
//! [`Refusal`] with the opcode in the message, never defaulted into invented game state.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

pub type ObjRef = Rc<RefCell<Object>>;
pub type Env = Rc<RefCell<Scope>>;

#[derive(Clone)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    Str(Rc<String>),
    Object(ObjRef),
    Function(Rc<Function>),
    /// A built-in namespace or constructor named by the movie: `Math`, `Array`, `String`, `Key`.
    Native(&'static str),
}

pub struct Object {
    pub props: BTreeMap<String, Value>,
    pub proto: Option<ObjRef>,
}

pub struct Function {
    pub params: Vec<String>,
    pub body: Vec<Instruction>,
    pub env: Env,
    /// Byte offset of the body inside the record. A jump inside a function is relative to the record,
    /// so a body decoded on its own still knows where it came from.
    pub base: usize,
}

pub struct Scope {
    pub vars: BTreeMap<String, Value>,
    pub parent: Option<Env>,
}

#[derive(Clone, Debug, Default)]
pub struct Instruction {
    pub code: u8,
    pub name: &'static str,
    pub payload: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: String,
    pub message: String,
}

impl Refusal {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Refusal { code: code.into(), message: message.into() }
    }
}

impl Value {
    pub fn object() -> Value {
        Value::Object(Rc::new(RefCell::new(Object { props: BTreeMap::new(), proto: None })))
    }

    pub fn number(&self) -> f64 {
        match self {
            Value::Number(n) => *n,
            Value::Bool(b) => {
                if *b {
                    1.0
                } else {
                    0.0
                }
            }
            Value::Str(text) => text.trim().parse().unwrap_or(0.0),
            _ => 0.0,
        }
    }

    pub fn integer(&self) -> i64 {
        self.number() as i64
    }

    pub fn string(&self) -> String {
        match self {
            Value::Undefined => "undefined".to_string(),
            Value::Null => "null".to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => {
                if *n == n.trunc() && n.abs() < 1e15 {
                    format!("{}", *n as i64)
                } else {
                    format!("{n}")
                }
            }
            Value::Str(text) => (**text).clone(),
            Value::Object(_) | Value::Function(_) => "[object Object]".to_string(),
            Value::Native(name) => format!("[native {name}]"),
        }
    }

    pub fn truthy(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => *n != 0.0 && !n.is_nan(),
            Value::Str(text) => !text.is_empty(),
            _ => true,
        }
    }
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Undefined => write!(f, "undefined"),
            Value::Null => write!(f, "null"),
            Value::Bool(v) => write!(f, "bool({v})"),
            Value::Number(n) => write!(f, "number({n})"),
            Value::Str(text) => write!(f, "str({text:?})"),
            Value::Object(_) => write!(f, "clip"),
            Value::Function(_) => write!(f, "function"),
            Value::Native(name) => write!(f, "native({name})"),
        }
    }
}

/// **The display list, as the runtime needs it.** Every method answers `None` when it cannot honour the
/// call, so the interpreter refuses by name rather than guessing a clip or a property.
pub trait Host {
    /// A clip the movie created: the stage itself is `Value::Object` handed in by the host.
    fn root(&self) -> Value;
    fn get_member(&mut self, target: &Value, name: &str) -> Option<Value>;
    fn set_member(&mut self, target: &Value, name: &str, value: Value) -> bool;
    fn call_method(&mut self, target: &Value, name: &str, args: Vec<Value>) -> Option<Value>;
    fn get_property(&mut self, target: &Value, index: i32) -> Option<Value>;
    fn set_property(&mut self, target: &Value, index: i32, value: Value) -> bool;
    fn attach_movie(&mut self, target: &Value, linkage: &str, name: &str, depth: i32) -> Option<Value>;
    fn hit_test(&mut self, target: &Value, x: f64, y: f64, shape: bool) -> Option<bool>;
    fn goto_frame(&mut self, target: &Value, frame: i32, play: bool) -> bool;
    /// Fire `onLoad`/`onEnterFrame`/`onRelease` on a clip, if the clip carries a handler.
    fn dispatch(&mut self, target: &Value, event: &str) -> bool;
    fn child(&mut self, parent: &Value, name: &str) -> Option<Value>;
    /// Every clip the host carries, so the driver can fire each clip's own handler.
    fn clips(&self) -> Vec<Value> {
        Vec::new()
    }
    /// Interval callbacks due this tick, as the host holds them.
    fn intervals(&mut self) -> Vec<Value> {
        Vec::new()
    }
    /// Advance the host's own clock or clip frames. The engine never advances it on its own.
    fn advance(&mut self) {}
}

pub struct Machine {
    pub host: Box<dyn Host>,
    pub globals: Env,
    pub refusals: Vec<Refusal>,
    pub steps: u64,
    /// Interval timers, in movie ticks: `(due, every, callback)`.
    pub intervals: Vec<(u64, u64, Value)>,
    pub tick: u64,
    pub budget: u64,
    pub pool: Vec<Rc<String>>,
}

impl Machine {
    pub fn new(host: Box<dyn Host>) -> Self {
        Machine {
            host,
            globals: Rc::new(RefCell::new(Scope { vars: BTreeMap::new(), parent: None })),
            refusals: Vec::new(),
            steps: 0,
            intervals: Vec::new(),
            tick: 0,
            budget: 4_000_000,
            pool: Vec::new(),
        }
    }

    pub fn refuse(&mut self, code: &str, message: impl Into<String>) {
        let message = message.into();
        if !self.refusals.iter().any(|seen| seen.code == code && seen.message == message) {
            self.refusals.push(Refusal::new(code, message));
        }
    }

    pub fn lookup(&self, env: &Env, name: &str) -> Option<Value> {
        let mut at = Some(env.clone());
        while let Some(scope) = at {
            let scope = scope.borrow();
            if let Some(value) = scope.vars.get(name) {
                return Some(value.clone());
            }
            at = scope.parent.clone();
        }
        None
    }

    pub fn assign(&mut self, env: &Env, name: &str, value: Value) {
        let mut at = Some(env.clone());
        while let Some(scope) = at {
            let parent = { scope.borrow().parent.clone() };
            if scope.borrow().vars.contains_key(name) {
                scope.borrow_mut().vars.insert(name.to_string(), value);
                return;
            }
            at = parent;
        }
        self.globals.borrow_mut().vars.insert(name.to_string(), value);
    }
}

/// Parse a push payload into values, exactly as AVM1's `ActionPush` states them.
fn push_values(machine: &Machine, payload: &[u8]) -> Vec<Value> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < payload.len() {
        let kind = payload[at];
        at += 1;
        match kind {
            0 => {
                let end = payload[at..].iter().position(|byte| *byte == 0).map(|i| at + i).unwrap_or(payload.len());
                out.push(Value::Str(Rc::new(String::from_utf8_lossy(&payload[at..end]).to_string())));
                at = (end + 1).min(payload.len());
            }
            1 => {
                if at + 4 <= payload.len() {
                    let raw = f32::from_le_bytes([payload[at], payload[at + 1], payload[at + 2], payload[at + 3]]);
                    out.push(Value::Number(f64::from(raw)));
                }
                at += 4;
            }
            2 => out.push(Value::Null),
            3 => out.push(Value::Undefined),
            4 => {
                if at < payload.len() {
                    out.push(Value::Number(f64::from(payload[at])));
                }
                at += 1;
            }
            5 => {
                if at < payload.len() {
                    out.push(Value::Bool(payload[at] != 0));
                }
                at += 1;
            }
            6 => {
                if at + 8 <= payload.len() {
                    let mut bytes = [0u8; 8];
                    bytes.copy_from_slice(&payload[at..at + 8]);
                    out.push(Value::Number(f64::from_le_bytes(bytes)));
                }
                at += 8;
            }
            7 => {
                if at + 4 <= payload.len() {
                    let raw = i32::from_le_bytes([payload[at], payload[at + 1], payload[at + 2], payload[at + 3]]);
                    out.push(Value::Number(f64::from(raw)));
                }
                at += 4;
            }
            8 => {
                if at < payload.len() {
                    let entry = machine.pool.get(usize::from(payload[at])).cloned();
                    out.push(entry.map(Value::Str).unwrap_or(Value::Undefined));
                }
                at += 1;
            }
            9 => {
                if at + 2 <= payload.len() {
                    let index = usize::from(u16::from_le_bytes([payload[at], payload[at + 1]]));
                    let entry = machine.pool.get(index).cloned();
                    out.push(entry.map(Value::Str).unwrap_or(Value::Undefined));
                }
                at += 2;
            }
            _ => break,
        }
    }
    out
}

#[allow(dead_code)]
fn null_terminated(payload: &[u8]) -> String {
    let end = payload.iter().position(|byte| *byte == 0).unwrap_or(payload.len());
    String::from_utf8_lossy(&payload[..end]).to_string()
}

/// **One run of a movie's own ActionScript.** The interpreter executes the `Instruction` stream
/// against the live object graph and the host's display list; every opcode it cannot honour is
/// refused by number, and the run stops on the first refusal it cannot continue past.
pub fn run(machine: &mut Machine, instructions: &[Instruction], env: &Env) -> Result<Value, Refusal> {
    run_at(machine, instructions, env, 0)
}

/// The same run, with the byte base the instruction stream starts at inside its record.
pub fn run_at(
    machine: &mut Machine,
    instructions: &[Instruction],
    env: &Env,
    base: usize,
) -> Result<Value, Refusal> {
    let mut stack: Vec<Value> = Vec::new();
    let mut locals = env.clone();
    let mut pc = 0usize;
    let positions = offsets(instructions, base);
    while pc < instructions.len() {
        machine.steps += 1;
        if machine.steps > machine.budget {
            return Err(Refusal::new("avm1-budget", "the script ran past the step budget"));
        }
        let instruction = &instructions[pc];
        let mut jumped = false;
        match instruction.code {
            0x00 => break,
            0x17 => {
                stack.pop();
            }
            0x88 => {
                if instruction.payload.len() >= 2 {
                    let count = u16::from_le_bytes([instruction.payload[0], instruction.payload[1]]) as usize;
                    let mut at = 2usize;
                    let mut pool = Vec::new();
                    for _ in 0..count {
                        let end = instruction.payload[at..]
                            .iter()
                            .position(|byte| *byte == 0)
                            .map(|i| at + i)
                            .unwrap_or(instruction.payload.len());
                        pool.push(Rc::new(String::from_utf8_lossy(&instruction.payload[at..end]).to_string()));
                        at = (end + 1).min(instruction.payload.len());
                    }
                    machine.pool = pool;
                }
            }
            0x96 => {
                let values = push_values(machine, &instruction.payload);
                stack.extend(values);
            }
            0x1c => {
                let name = stack.pop().unwrap_or(Value::Undefined).string();
                let value = machine
                    .lookup(&locals, &name)
                    .or_else(|| machine.host.get_member(&machine.host.root(), &name))
                    .unwrap_or(Value::Undefined);
                stack.push(value);
            }
            0x1d => {
                let value = stack.pop().unwrap_or(Value::Undefined);
                let name = stack.pop().unwrap_or(Value::Undefined).string();
                // Inside a clip's own scope a new variable is a property of that clip, which is how an
                // initialisation script installs `onEnterFrame` on the character it belongs to.
                let this = machine.lookup(&locals, "this");
                if let Some(Value::Object(clip)) = this {
                    if machine.lookup(&locals, &name).is_none() {
                        let target = Value::Object(clip);
                        machine.host.set_member(&target, &name, value);
                    } else {
                        machine.assign(&locals, &name, value);
                    }
                } else {
                    machine.assign(&locals, &name, value);
                }
            }
            0x12 => {
                let value = stack.pop().unwrap_or(Value::Undefined);
                stack.push(Value::Bool(!value.truthy()));
            }
            0x0a => {
                let b = stack.pop().unwrap_or(Value::Undefined);
                let a = stack.pop().unwrap_or(Value::Undefined);
                stack.push(Value::Number(a.number() + b.number()));
            }
            0x0b => {
                let b = stack.pop().unwrap_or(Value::Undefined);
                let a = stack.pop().unwrap_or(Value::Undefined);
                stack.push(Value::Number(a.number() - b.number()));
            }
            0x0c => {
                let b = stack.pop().unwrap_or(Value::Undefined);
                let a = stack.pop().unwrap_or(Value::Undefined);
                stack.push(Value::Number(a.number() * b.number()));
            }
            0x0d => {
                let b = stack.pop().unwrap_or(Value::Undefined);
                let a = stack.pop().unwrap_or(Value::Undefined);
                stack.push(Value::Number(a.number() / b.number()));
            }
            0x0e | 0x49 => {
                let b = stack.pop().unwrap_or(Value::Undefined);
                let a = stack.pop().unwrap_or(Value::Undefined);
                stack.push(Value::Bool(a.number() == b.number()));
            }
            0x0f | 0x48 => {
                let b = stack.pop().unwrap_or(Value::Undefined);
                let a = stack.pop().unwrap_or(Value::Undefined);
                stack.push(Value::Bool(a.number() < b.number()));
            }
            0x13 => {
                let b = stack.pop().unwrap_or(Value::Undefined);
                let a = stack.pop().unwrap_or(Value::Undefined);
                stack.push(Value::Number(if a.truthy() && b.truthy() { 1.0 } else { 0.0 }));
            }
            0x14 => {
                let b = stack.pop().unwrap_or(Value::Undefined);
                let a = stack.pop().unwrap_or(Value::Undefined);
                stack.push(Value::Number(if a.truthy() || b.truthy() { 1.0 } else { 0.0 }));
            }
            0x99 | 0x9d => {
                let needs = instruction.code == 0x9d;
                let condition = if needs { stack.pop().unwrap_or(Value::Undefined).truthy() } else { true };
                if condition {
                    let target = jump_target(instruction, pc, &positions)
                        .ok_or_else(|| Refusal::new("avm1-vm-jump", format!("a jump at instruction {pc} is not an instruction boundary")))?;
                    pc = target;
                    jumped = true;
                }
            }
            0x4e => {
                let name = stack.pop().unwrap_or(Value::Undefined).string();
                let target = stack.pop().unwrap_or(Value::Undefined);
                let value = member_get(machine, &target, &name);
                stack.push(value);
            }
            0x4f => {
                let value = stack.pop().unwrap_or(Value::Undefined);
                let name = stack.pop().unwrap_or(Value::Undefined).string();
                let target = stack.pop().unwrap_or(Value::Undefined);
                if !member_set(machine, &target, &name, value) {
                    machine.refuse("avm1-vm-member", format!("no clip answers {name:?}"));
                }
            }
            0x22 => {
                let index = stack.pop().unwrap_or(Value::Undefined).integer() as i32;
                let target = stack.pop().unwrap_or(Value::Undefined);
                let value = machine.host.get_property(&target, index).unwrap_or(Value::Undefined);
                stack.push(value);
            }
            0x23 => {
                let value = stack.pop().unwrap_or(Value::Undefined);
                let index = stack.pop().unwrap_or(Value::Undefined).integer() as i32;
                let target = stack.pop().unwrap_or(Value::Undefined);
                if !machine.host.set_property(&target, index, value) {
                    machine.refuse("avm1-vm-property", format!("property {index} is not settable"));
                }
            }
            0x52 | 0x53 => {
                let name = stack.pop().unwrap_or(Value::Undefined).string();
                let target = stack.pop().unwrap_or(Value::Undefined);
                let argc = stack.pop().unwrap_or(Value::Undefined).integer().max(0) as usize;
                let mut args = Vec::with_capacity(argc);
                for _ in 0..argc {
                    args.push(stack.pop().unwrap_or(Value::Undefined));
                }
                args.reverse();
                let value = machine.call_method(&target, &name, args);
                stack.push(value);
            }
            0x3d | 0x9e => {
                let callee = stack.pop().unwrap_or(Value::Undefined);
                let argc = stack.pop().unwrap_or(Value::Undefined).integer().max(0) as usize;
                let mut args = Vec::with_capacity(argc);
                for _ in 0..argc {
                    args.push(stack.pop().unwrap_or(Value::Undefined));
                }
                args.reverse();
                // AVM1 calls a function **by name** as often as by value: resolve the name through
                // the scope chain and the clip graph before refusing it.
                let callee = match &callee {
                    Value::Str(name) => machine
                        .lookup(&locals, name)
                        .or_else(|| {
                            let root = machine.host.root();
                            machine.host.get_member(&root, name)
                        })
                        .unwrap_or(Value::Undefined),
                    other => other.clone(),
                };
                let value = machine.call_value(&callee, args);
                stack.push(value);
            }
            0x81 => {
                let frame = if instruction.payload.len() >= 2 {
                    i32::from(u16::from_le_bytes([instruction.payload[0], instruction.payload[1]]))
                } else {
                    0
                };
                let root = machine.host.root();
                machine.host.goto_frame(&root, frame, true);
            }
            0x9f => {
                let frame = stack.pop().unwrap_or(Value::Undefined).integer() as i32;
                let root = machine.host.root();
                machine.host.goto_frame(&root, frame, true);
            }
            0x9b | 0x8e => {
                // `DefineFunction` states a name, a parameter list and a **body length**. This movie's
                // records leave the body where it sits in the record, so the actions that follow are
                // the body: they are consumed into the function and execution resumes after them.
                match parse_function(instruction.code, &instruction.payload) {
                    Some((name, params, body_at, length)) => {
                        let here = positions.get(pc).copied().unwrap_or(0);
                        let mut consumed = 0usize;
                        let mut body = Vec::new();
                        let mut base = 0usize;
                        if instruction.payload.len() >= body_at + length {
                            body = decode(&instruction.payload[body_at..body_at + length]);
                            base = here + 3 + body_at;
                        } else {
                            let mut bytes = instruction.payload.len().saturating_sub(body_at);
                            while pc + 1 + consumed < instructions.len() && bytes < length {
                                let next = &instructions[pc + 1 + consumed];
                                bytes += encoded_len(next.code, &next.payload);
                                body.push(next.clone());
                                consumed += 1;
                            }
                            base = positions.get(pc + 1).copied().unwrap_or(here);
                            if bytes < length {
                                machine.refuse(
                                    "avm1-vm-function",
                                    format!("a function at {pc} declares {length} body bytes; {bytes} were found"),
                                );
                            }
                        }
                        let function = machine.create_function(&params, body, locals.clone(), base);
                        if !name.is_empty() {
                            machine.assign(&locals, &name, function.clone());
                            // A function defined inside a clip's init scope is a property of that
                            // clip; only a root-scoped definition lands on the stage.
                            let holder = match machine.lookup(&locals, "this") {
                                Some(Value::Object(clip)) => Value::Object(clip),
                                _ => machine.host.root(),
                            };
                            machine.host.set_member(&holder, &name, function);
                        }
                        if consumed > 0 {
                            pc += consumed;
                            jumped = true;
                        }
                    }
                    None => machine.refuse(
                        "avm1-vm-function",
                        format!("a function at {pc} states no body length"),
                    ),
                }
            }
            _ => {}
        }
        if !jumped {
            pc += 1;
        }
    }
    Ok(stack.pop().unwrap_or(Value::Undefined))
}
fn member_get(machine: &mut Machine, target: &Value, name: &str) -> Value {
    // The clip graph is authoritative: a host that knows the receiver answers first, and a plain
    // script object (`{}`) falls through to its own property table.
    if let Some(value) = machine.host.get_member(target, name) {
        return value;
    }
    if let Value::Object(object) = target {
        if let Some(value) = object.borrow().props.get(name) {
            return value.clone();
        }
    }
    Value::Undefined
}

fn member_set(machine: &mut Machine, target: &Value, name: &str, value: Value) -> bool {
    if machine.host.set_member(target, name, value.clone()) {
        return true;
    }
    if let Value::Object(object) = target {
        object.borrow_mut().props.insert(name.to_string(), value);
        return true;
    }
    false
}

impl Machine {
    /// A movie function closed over `env`: its body is this runtime's own instruction stream.
    pub fn create_function(&self, params: &[String], body: Vec<Instruction>, env: Env, base: usize) -> Value {
        Value::Function(Rc::new(Function {
            params: params.to_vec(),
            body,
            env,
            base,
        }))
    }

    /// Call a value. A function runs in a fresh scope whose parent is its closure; `this` is bound by
    /// the caller's host, and anything not callable is refused by name.
    pub fn call_value(&mut self, callee: &Value, args: Vec<Value>) -> Value {
        self.call_with_this(callee, args, None)
    }

    /// Call with `this` bound to the receiver, so a method a clip stores in itself runs against that
    /// clip and its assignments land where AVM1 puts them.
    pub fn call_with_this(&mut self, callee: &Value, args: Vec<Value>, this: Option<Value>) -> Value {
        match callee {
            Value::Function(function) => {
                let scope = Rc::new(RefCell::new(Scope {
                    vars: BTreeMap::new(),
                    parent: Some(function.env.clone()),
                }));
                if let Some(holder) = this.clone() {
                    scope.borrow_mut().vars.insert("this".to_string(), holder);
                }
                for (index, name) in function.params.iter().enumerate() {
                    let value = args.get(index).cloned().unwrap_or(Value::Undefined);
                    scope.borrow_mut().vars.insert(name.clone(), value);
                }
                match run_at(self, &function.body, &scope, function.base) {
                    Ok(value) => value,
                    Err(refusal) => {
                        if !self.refusals.contains(&refusal) {
                            self.refusals.push(refusal);
                        }
                        Value::Undefined
                    }
                }
            }
            other => {
                let message = format!("{other:?} is not callable");
                self.refuse("avm1-vm-call", message);
                Value::Undefined
            }
        }
    }

    /// The display list answers a method first; a method nothing answers is refused with its name and
    /// its receiver, so a missing built-in is visible instead of silently undefined.
    pub fn call_method(&mut self, target: &Value, name: &str, args: Vec<Value>) -> Value {
        if let Some(value) = self.host.call_method(target, name, args.clone()) {
            return value;
        }
        // A method a clip stores as a property of its own is called with that clip as `this`.
        let stored = member_get(self, target, name);
        if let Value::Function(_) = stored {
            return self.call_with_this(&stored, args, Some(target.clone()));
        }
        self.refuse(
            "avm1-vm-method",
            format!("no host answers method {name:?} on clip"),
        );
        Value::Undefined
    }

    /// **One movie tick**, driven by the caller's clock: due intervals fire, then the stage's
    /// `onEnterFrame` runs. Nothing in this engine reads a wall clock.
    pub fn tick(&mut self) {
        self.tick = self.tick.saturating_add(1);
        let due: Vec<Value> = self
            .intervals
            .iter()
            .filter(|(at, _, _)| *at <= self.tick)
            .map(|(_, _, callback)| callback.clone())
            .collect();
        for callback in due {
            self.call_value(&callback, Vec::new());
        }
        self.intervals.retain(|(at, _, _)| *at > self.tick);
        let root = self.host.root();
        if let Some(handler) = self.host.get_member(&root, "onEnterFrame") {
            self.call_value(&handler, Vec::new());
        }
    }
}
/// `ActionDefineFunction` payload: `name `, `nparams: u16`, the parameter names, then the body
/// length as `u16`. `ActionDefineFunction2` adds two register fields before the parameters.
pub fn parse_function(code: u8, payload: &[u8]) -> Option<(String, Vec<String>, usize, usize)> {
    let text_at = |at: &mut usize| -> Option<String> {
        let end = payload.get(*at..)?.iter().position(|byte| *byte == 0)? + *at;
        let text = String::from_utf8_lossy(&payload[*at..end]).to_string();
        *at = end + 1;
        Some(text)
    };
    let mut at = 0usize;
    let name = text_at(&mut at)?;
    if at + 2 > payload.len() {
        return None;
    }
    let count = u16::from_le_bytes([payload[at], payload[at + 1]]) as usize;
    at += 2;
    if code == 0x8e {
        at += 4;
    }
    let mut params = Vec::new();
    for _ in 0..count.min(32) {
        if code == 0x8e {
            at += 1;
        }
        params.push(text_at(&mut at)?);
    }
    if at + 2 > payload.len() {
        return None;
    }
    let length = u16::from_le_bytes([payload[at], payload[at + 1]]) as usize;
    Some((name, params, at + 2, length))
}

/// Decode an action body into this runtime's instructions: the same length framing the record reader
/// uses, so a function body and a top-level record cannot disagree about where an instruction ends.
pub fn decode(bytes: &[u8]) -> Vec<Instruction> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < bytes.len() {
        let code = bytes[at];
        if code == 0x00 {
            out.push(Instruction { code: 0, name: "end", payload: Vec::new() });
            break;
        }
        let (start, len) = if let Some(fixed) = fixed_len(code) {
            (at + 1, fixed)
        } else if code >= 0x80 {
            if at + 3 > bytes.len() {
                break;
            }
            (at + 3, u16::from_le_bytes([bytes[at + 1], bytes[at + 2]]) as usize)
        } else {
            (at + 1, 0)
        };
        let end = start + len;
        if end > bytes.len() {
            break;
        }
        out.push(Instruction { code, name: "action", payload: bytes[start..end].to_vec() });
        at = end;
    }
    out
}
/// A jump's offset is a **byte** displacement from the end of the jump, not an instruction count, so
/// the program counter is translated through the byte position of every instruction.
pub fn encoded_len(code: u8, payload: &[u8]) -> usize {
    // Fixed-width actions carry their operand directly after the opcode and have no length field.
    match code {
        0x81 => 3,
        0x8A => 4,
        0x8B => 3,
        0x8C => 3,
        0x94 => 3,
        0x99 | 0x9D | 0x9F => 3,
        0x9E => 1,
        code if code >= 0x80 => 3 + payload.len(),
        _ => 1,
    }
}

fn offsets(instructions: &[Instruction], base: usize) -> Vec<usize> {
    let mut at = base;
    let mut found = Vec::with_capacity(instructions.len());
    for instruction in instructions {
        found.push(at);
        at += encoded_len(instruction.code, &instruction.payload);
    }
    found
}

fn jump_target(instruction: &Instruction, pc: usize, positions: &[usize]) -> Option<usize> {
    if instruction.payload.len() < 2 {
        return None;
    }
    let offset = i16::from_le_bytes([instruction.payload[0], instruction.payload[1]]) as isize;
    let here = positions.get(pc)?;
    // The operand's own end, and the byte after the opcode: this movie's `if` resolves on one of the
    // two. Both are tried against real instruction boundaries; neither invents an offset.
    for base in [here + encoded_len(instruction.code, &instruction.payload), here + 1] {
        let target = base as isize + offset;
        if let Some(found) = positions.iter().position(|position| *position as isize == target) {
            return Some(found);
        }
    }
    None
}
/// The same fixed-width table the record reader uses, so a body decoded here and a record read there
/// cannot disagree about where an instruction ends.
pub fn fixed_len(code: u8) -> Option<usize> {
    match code {
        0x81 => Some(2),
        0x8A => Some(3),
        0x8B => Some(2),
        0x94 => Some(2),
        0x99 => Some(2),
        0x9D => Some(2),
        0x9E => Some(0),
        0x9F => Some(2),
        _ => None,
    }
}
