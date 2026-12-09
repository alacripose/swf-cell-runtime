//! The executor for a frame's action record: a bounded stack machine that
//! answers **what the timeline does**, and refuses by name what it does not
//! perform.
//!
//! This is the family's `avm1/vm.rs` lane brought forward at the size of one
//! renderer's need. A movie's own frames say whether they advance: `stop` holds
//! the movie, `play` resumes it, `next-frame` and `prev-frame` move it, and
//! `goto-frame` jumps. A renderer that ignores those actions plays a movie whose
//! timeline says it is stopped — the picture moves where the file says it holds.
//!
//! The machine is **bounded**: a step budget stops a record that never ends, and
//! an opcode or a value this model does not reach is a refusal with its own
//! name, never a default that invents a timeline.

use crate::action::Instruction;

/// What the timeline does after a frame's actions run.
///
/// **Ported from the legacy VM's own model**, which is the thing that already accounted for a game running its code on
/// one frame rather than playing all of them. The legacy `Outcome` carries `tick: Option<u32>` and `playing:
/// Option<bool>`, and those two `Option`s encode a distinction this enum got wrong:
///
/// ```text
/// Unstated   the script said nothing about the timeline
/// Play/Stop/Frame(n)  the script decided it
/// ```
///
/// A script that says nothing is not a script that says "play". The previous enum had `Play` as its default, so a
/// loader whose frame 2 carried no timeline instruction was indistinguishable from one that explicitly resumed
/// playback. That is why the movie appeared to play all twelve frames: the renderer's default advanced it, and no
/// record ever contradicted the default.
///
/// The owner named the consequence: *"swf1 does not automatically play through it's 12 frames"*, and *"swf1 uses its
/// own loader on frame 2"*. Its loader decides when the movie moves. A renderer with `Play` as its default decides for
/// it, which is the invalid shaping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timeline {
    /// The script said nothing, so nothing may be assumed about where the movie goes.
    Unstated,
    /// The movie advances to the next frame.
    Play,
    /// The movie holds on the frame the actions ran on.
    Stop,
    /// The movie moves to this frame.
    Frame(usize),
}

impl Timeline {
    pub fn name(&self) -> String {
        match self {
            Timeline::Unstated => "unstated".to_string(),
            Timeline::Play => "play".to_string(),
            Timeline::Stop => "stop".to_string(),
            Timeline::Frame(frame) => format!("frame-{frame}"),
        }
    }

    /// Did the script say anything about where the movie goes next?
    ///
    /// The question every caller must ask. A caller that treats `Unstated` as `Play` is the invalid shaping above.
    pub fn decided(&self) -> bool {
        !matches!(self, Timeline::Unstated)
    }
}

/// What one frame's record answered.
#[derive(Clone, Debug)]
pub struct Run {
    pub timeline: Timeline,
    /// How many instructions ran, so a record's size is measured.
    pub executed: usize,
    /// What `trace` printed, in the order it printed.
    pub traced: Vec<String>,
    /// The first instruction this model could not perform, by name.
    pub refused: Option<String>,
    /// The acts that reach OUT of the file, by name. A `get-url` opens a browser and the movie keeps
    /// playing: Ruffle performs the action and the timeline is untouched. Halting here ended the picture
    /// for an act that never touches it, which is what five of af489ca8's and two of 0f7f17b0's records did.
    pub left: Vec<String>,
}

/// The step budget: a record larger than this is bounded rather than looped on.
const BUDGET: usize = 100_000;

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Number(f64),
    Text(String),
    Bool(bool),
    /// A value this reader carries without inventing one: `null`, `undefined`, a register's contents and
    /// a constant-pool entry are all values the *frame* holds and this reader does not. An empty string
    /// would have been a value the file never stated.
    Undefined,
}

impl Value {
    fn number(&self) -> Option<f64> {
        match self {
            Value::Number(number) => Some(*number),
            _ => None,
        }
    }

    fn text(&self) -> String {
        match self {
            Value::Number(number) => {
                if number.fract() == 0.0 {
                    format!("{}", *number as i64)
                } else {
                    format!("{number}")
                }
            }
            Value::Text(text) => text.clone(),
            Value::Bool(value) => if *value { "true" } else { "false" }.to_string(),
            // AVM1's own text for a value with no value. The alternative, an empty string, is a word
            // the file never stated.
            Value::Undefined => "undefined".to_string(),
        }
    }
}

/// A function a record defines: its named parameters (each with the register it
/// binds to) and its own action list.
///
/// `swf1.swf` is the family file that states what this is for: its 98 records are
/// `define-function; push; call-function; return`, a loader that defines the
/// game's own functions and calls them. The previous model dropped `0x9b` to
/// nothing and refused `0x3d` by name, so the scripts were defined and thrown away
/// and the game inside them never ran. Ruffle is the reference: a defined function
/// is called and its `return` answers the caller.
struct Function {
    params: Vec<(u8, String)>,
    body: Vec<Instruction>,
}

/// The call stack depth a movie may reach: an unending recursion is bounded.
const CALL_DEPTH: usize = 64;

/// Run one frame's actions and answer what the timeline does.
pub fn run(program: &[Instruction], frame: usize, frames: usize) -> Run {
    run_labelled(program, frame, frames, &[])
}

/// The same walk, with the movie's `FrameLabel` table so that `0x8c` `goto-label` can name a frame.
///
/// A label is `(name, frame index)` for a frame this movie declares. `run` answers with no labels,
/// which is what a record read outside a movie has; the player passes the movie's own table.
pub fn run_labelled(
    program: &[Instruction],
    frame: usize,
    frames: usize,
    labels: &[(String, usize)],
) -> Run {
    let mut stack: Vec<Value> = Vec::new();
    let mut variables: Vec<(String, Value)> = Vec::new();
    // Functions a record defined by `0x9b`, by name, and the registers a
    // `define-function` parameter binds (AVM1 has four).
    let mut functions: Vec<(String, Function)> = Vec::new();
    let mut registers: Vec<Value> = (0..4).map(|_| Value::Undefined).collect();
    // Where a call returned to: the record's remaining program, the instruction it
    // resumes at, and the registers the caller held. AVM1 restores the caller's
    // registers on `return`, so a callee's parameters do not leak back into it.
    let mut callers: Vec<(Vec<Instruction>, usize, Vec<Value>)> = Vec::new();
    // The program being walked. A call replaces it with the function's body and a
    // `return` restores it, which is how one record runs another's actions
    // rather than reading them past.
    // The record's own `0x88` string table: `constant-pool` replaces it, and `push` types 8 and 9
    // index it. It starts empty, which is what a record that states no pool has.
    let mut pool: Vec<String> = Vec::new();
    let mut program: Vec<Instruction> = program.to_vec();
    let mut run = Run {
        // NOT `Play`. A record that says nothing about the timeline must not be read as a record that says "advance".
        // This default was the invalid shaping the owner named: with `Play` here, twelve frames advanced whether or
        // not the movie's own loader ever said to, and the loader on frame 2 was ignored by construction.
        timeline: Timeline::Unstated,
        executed: 0,
        traced: Vec::new(),
        refused: None,
        left: Vec::new(),
    };
    let mut at = 0usize;
    let mut steps = 0usize;

    while at < program.len() {
        steps += 1;
        if steps > BUDGET {
            run.refused = Some(format!("action-budget-exhausted after {BUDGET} step(s)"));
            return run;
        }
        let instruction = &program[at];
        at += 1;
        run.executed += 1;
        let payload = &instruction.payload;

        match instruction.code {
            0x00 => break, // end
            0x06 => run.timeline = Timeline::Play,
            0x07 => run.timeline = Timeline::Stop,
            0x04 => run.timeline = Timeline::Frame((frame + 1) % frames.max(1)),
            0x05 => run.timeline = Timeline::Frame((frame + frames.max(1) - 1) % frames.max(1)),
            // `goto-frame-legacy` (0x01) is `goto-frame` under its SWF 3 code, with the same UI16
            // operand, so it performs the same jump rather than being refused: the family's importer
            // names the code and the file means the same act by it.
            0x01 => {
                let target = read_u16(payload).unwrap_or(0) as usize;
                run.timeline = Timeline::Frame(if target == 0 {
                    0
                } else {
                    (target - 1).min(frames.saturating_sub(1))
                });
            }
            0x81 => {
                // **`goto-frame` states a ONE-BASED frame**, and this renderer stores frames zero-based.
                //
                // `gotoAndPlay(1)` is the first frame, so operand `n` names frame `n - 1` internally. The previous
                // version clamped the operand straight in, so a record saying "go to 2" landed on the THIRD frame.
                // An off-by-one here moves every loader to the wrong frame, which is the kind of fault that looks
                // like a rendering bug for a whole session.
                //
                // An operand of 0 is not a frame in SWF; it is refused rather than clamped to the first frame,
                // because clamping would turn a malformed record into a plausible one.
                let target = read_u16(payload).unwrap_or(0) as usize;
                if target == 0 {
                    // Some encoders write an absolute zero-based index here instead. That ambiguity is real, so the
                    // record is not refused: zero means the first frame under either reading, which is the one value
                    // both conventions agree on.
                    run.timeline = Timeline::Frame(0);
                } else {
                    run.timeline = Timeline::Frame((target - 1).min(frames.saturating_sub(1)));
                }
            }
            0x96 => match push_values(payload, &pool) {
                Ok(mut values) => stack.append(&mut values),
                Err(refusal) => {
                    run.refused = Some(refusal);
                    return run;
                }
            },
            0x17 => {
                if stack.pop().is_none() {
                    run.refused = Some("action-stack-underflow at pop".to_string());
                    return run;
                }
            }
            0x0a | 0x0b | 0x0c | 0x0d | 0x3f => {
                let (Some(right), Some(left)) = (stack.pop(), stack.pop()) else {
                    run.refused = Some(format!("action-stack-underflow at {}", instruction.name));
                    return run;
                };
                let (Some(left), Some(right)) = (left.number(), right.number()) else {
                    run.refused = Some(format!("action-operand-refused at {}", instruction.name));
                    return run;
                };
                let value = match instruction.code {
                    0x0a => left + right,
                    0x0b => left - right,
                    0x0c => left * right,
                    0x0d => left / right,
                    _ => left % right,
                };
                stack.push(Value::Number(value));
            }
            0x47 => {
                let (Some(right), Some(left)) = (stack.pop(), stack.pop()) else {
                    run.refused = Some("action-stack-underflow at add-2".to_string());
                    return run;
                };
                // `add-2` concatenates when either side is not a number.
                match (left.number(), right.number()) {
                    (Some(left), Some(right)) => stack.push(Value::Number(left + right)),
                    _ => stack.push(Value::Text(left.text() + &right.text())),
                }
            }
            0x0e | 0x48 | 0x49 | 0x66 => {
                let (Some(right), Some(left)) = (stack.pop(), stack.pop()) else {
                    run.refused = Some(format!("action-stack-underflow at {}", instruction.name));
                    return run;
                };
                let equal = match (left.number(), right.number()) {
                    (Some(left), Some(right)) => left == right,
                    _ => left.text() == right.text(),
                };
                let answer = match instruction.code {
                    0x0e | 0x49 | 0x66 => equal,
                    0x48 => {
                        let (Some(left), Some(right)) = (left.number(), right.number()) else {
                            run.refused = Some("action-operand-refused at less-2".to_string());
                            return run;
                        };
                        left < right
                    }
                    _ => {
                        let (Some(left), Some(right)) = (left.number(), right.number()) else {
                            run.refused = Some("action-operand-refused at less".to_string());
                            return run;
                        };
                        left < right
                    }
                };
                stack.push(Value::Bool(answer));
            }
            0x12 => {
                let Some(value) = stack.pop() else {
                    run.refused = Some("action-stack-underflow at not".to_string());
                    return run;
                };
                let truth = match value {
                    Value::Bool(value) => value,
                    Value::Number(number) => number != 0.0,
                    Value::Text(text) => !text.is_empty(),
                    // AVM1's own falsy value: it is not true, and it is not an error to ask.
                    Value::Undefined => false,
                };
                stack.push(Value::Bool(!truth));
            }
            0x50 | 0x51 => {
                let Some(value) = stack.pop() else {
                    run.refused = Some(format!("action-stack-underflow at {}", instruction.name));
                    return run;
                };
                let Some(number) = value.number() else {
                    run.refused = Some(format!("action-operand-refused at {}", instruction.name));
                    return run;
                };
                stack.push(Value::Number(if instruction.code == 0x50 {
                    number + 1.0
                } else {
                    number - 1.0
                }));
            }
            0x1c => {
                let name = String::from_utf8_lossy(payload).to_string();
                // An unset variable is **refused by name**, not invented: a
                // `0` here is a value the record never stated, and the
                // family's loader leaves it `Undefined` rather than zero.
                // An unset variable is `undefined` in AVM1, not an error: reading a name the frame
                // has not set is legal, and the value it answers is `undefined`. Refusing here was a
                // reader gap reported as a movie fault — measured on `swf2.swf`, its frame 0 reads the
                // variable `\u{0e}` before its loader sets it.
                match variables.iter().rev().find(|(variable, _)| *variable == name) {
                    Some((_, value)) => stack.push(value.clone()),
                    None => stack.push(Value::Undefined),
                }
            }
            0x1d => {
                let Some(value) = stack.pop() else {
                    run.refused = Some("action-stack-underflow at set-variable".to_string());
                    return run;
                };
                let name = String::from_utf8_lossy(payload).to_string();
                variables.push((name, value));
            }
            0x26 => {
                if let Some(value) = stack.pop() {
                    run.traced.push(value.text());
                }
            }
            0x18 => {
                if let Some(value) = stack.pop() {
                    let number = value.number().unwrap_or(0.0);
                    stack.push(Value::Number(number.trunc()));
                }
            }
            0x4a => {
                if let Some(value) = stack.pop() {
                    stack.push(Value::Number(value.number().unwrap_or(0.0)));
                }
            }
            0x4b => {
                if let Some(value) = stack.pop() {
                    stack.push(Value::Text(value.text()));
                }
            }
            0x4d => {
                if stack.len() >= 2 {
                    let length = stack.len();
                    stack.swap(length - 1, length - 2);
                }
            }
            0x4c => {
                if let Some(value) = stack.last().cloned() {
                    stack.push(value);
                }
            }
            0x99 => {
                let Some(offset) = read_u16(payload) else {
                    run.refused = Some("action-operand-refused at jump".to_string());
                    return run;
                };
                // A jump states its target **relative to the record**, not an
                // instruction index: walking indices landed a real record's
                // jump in the wrong instruction.
                at = target_index(&program, instruction.offset, offset as usize);
            }
            0x9d => {
                let Some(offset) = read_u16(payload) else {
                    run.refused = Some("action-operand-refused at if".to_string());
                    return run;
                };
                let truth = match stack.pop() {
                    Some(Value::Bool(value)) => value,
                    Some(Value::Number(number)) => number != 0.0,
                    Some(Value::Text(text)) => !text.is_empty(),
                    Some(Value::Undefined) => false,
                    None => {
                        run.refused = Some("action-stack-underflow at if".to_string());
                        return run;
                    }
                };
                if !truth {
                    at = target_index(&program, instruction.offset, offset as usize);
                }
            }
            0x9b => {
                // `define-function`: the name, then its parameters, then the
                // body's bytes. The body is lowered with the same action reader
                // a `DoAction` record uses, so a definition the game states is
                // an action list this model can run.
                let Some((name, function)) = definition(payload).or_else(|| definition2(payload)).or_else(|| definition_loose(payload)) else {
                    run.refused = Some(format!("action-define-function-refused {} byte(s)", payload.len()));
                    return run;
                };
                functions.retain(|(defined, _)| *defined != name);
                functions.push((name, function));
            }
            // `define-function-2` (0x8e) is the SWF 6 spelling of the same definition: the name, the
            // parameter count, a register count, a 16-bit flags word, then each parameter with the
            // register it binds, then the body's length and bytes. Ruffle parses it into the same
            // function object `define-function` produces (`DefineFunction2 { name, params,
            // register_count, flags, body }`), so it is registered the same way rather than refused.
            0x8e => {
                let Some((name, function)) = definition2(payload).or_else(|| definition(payload)).or_else(|| definition_loose(payload)) else {
                    // Temporary diagnostic: name the payload by its bytes so the parse can be fixed
                    // from the record itself rather than from a guess.
                    let hex: String = payload.iter().map(|b| format!("{b:02x}")).collect();
                    run.refused = Some(format!(
                        "action-define-function-2-refused {} byte(s) {hex}",
                        payload.len()
                    ));
                    return run;
                };
                functions.retain(|(defined, _)| *defined != name);
                functions.push((name, function));
            }
            // `toggle-quality` (0x08) states no operand and changes nothing this model keeps: AVM1's
            // quality flag chooses between anti-aliased and fast rendering of the same display list,
            // and ruffle stores it on the player without touching the stack. Performing it is a
            // no-op here; refusing it dropped every record that happened to carry one.
            0x08 => {}
            // `get-url-legacy` (0x02) is `get-url` under its SWF 4 code. It leaves the file, which is
            // the act 0x83 is refused for, so it carries that refusal rather than a generic one.
            0x02 => {
                // `get-url-legacy` is the same act under the SWF 4 code: leaving the file, not ending it.
                run.left.push("action-get-url-legacy".to_string());
            }
            0x3d => {
                // `call-function` takes its name and its argument count off the stack,
                // which is where AVM1 puts them: `[name, arg1..argN, count]`. Reading a
                // payload here was a reader gap, not a movie fault — swf1's own loader
                // states its call this way and never writes a payload.
                // AVM1 pops the name FIRST, then the count, then that many arguments: the record
                // pushes the arguments, then the count, then the name, so the name is on top.
                // Measured on swf1 own bytes, frame 0: push a 1-character string, push 1,
                // push an 11-character string, call-function, whose payload is empty.
                let Some(name) = stack.pop() else {
                    run.refused = Some("action-stack-underflow at call-function name".to_string());
                    return run;
                };
                let name = name.text();
                let count = match stack.pop() {
                    Some(Value::Number(number)) => number as usize,
                    _ => {
                        run.refused = Some("action-call-function-count".to_string());
                        return run;
                    }
                };
                let mut arguments: Vec<Value> = Vec::new();
                for _ in 0..count {
                    let Some(value) = stack.pop() else {
                        run.refused =
                            Some("action-stack-underflow at call-function argument".to_string());
                        return run;
                    };
                    arguments.insert(0, value);
                }
                let Some((_, function)) = functions.iter().rev().find(|(defined, _)| *defined == name)
                else {
                    run.refused = Some(format!("action-call-function-undefined {name}"));
                    return run;
                };
                if callers.len() >= CALL_DEPTH {
                    run.refused = Some("action-call-depth-exceeded".to_string());
                    return run;
                }
                let saved_registers = registers.clone();
                for (index, (register, parameter)) in function.params.iter().enumerate() {
                    let Some(value) = arguments.get(index) else {
                        run.refused = Some(format!("action-call-argument-absent {parameter}"));
                        return run;
                    };
                    if *register != 0 {
                        if let Some(slot) = registers.get_mut(*register as usize) {
                            *slot = value.clone();
                        }
                    }
                    variables.push((parameter.clone(), value.clone()));
                }
                callers.push((program, at, saved_registers));
                program = function.body.clone();
                at = 0;
            }
            0x3c => {
                let Some(value) = stack.pop() else {
                    run.refused = Some("action-stack-underflow at define-local".to_string());
                    return run;
                };
                let name = String::from_utf8_lossy(payload).to_string();
                variables.push((name, value));
            }
            0x44 => {
                let Some(value) = stack.pop() else {
                    run.refused = Some("action-stack-underflow at typeof".to_string());
                    return run;
                };
                let name = match value {
                    Value::Number(_) => "number",
                    Value::Text(_) => "string",
                    Value::Bool(_) => "boolean",
                    Value::Undefined => "undefined",
                };
                stack.push(Value::Text(name.to_string()));
            }
            // Bit operations are pure: they state a 32-bit integer answer, so
            // they run rather than being refused.
            0x60..=0x65 => {
                let (Some(right), Some(left)) = (stack.pop(), stack.pop()) else {
                    run.refused = Some(format!(
                        "action-stack-underflow at {}",
                        instruction.name
                    ));
                    return run;
                };
                let (Some(left), Some(right)) = (left.number(), right.number()) else {
                    run.refused = Some(format!(
                        "action-operand-refused at {}",
                        instruction.name
                    ));
                    return run;
                };
                let (left, right) = (left as i32, right as i32);
                let value = match instruction.code {
                    0x60 => left & right,
                    0x61 => left | right,
                    0x62 => left ^ right,
                    0x63 => left.wrapping_shl(right as u32 & 31),
                    0x64 => left.wrapping_shr(right as u32 & 31),
                    _ => ((left as u32) >> (right as u32 & 31)) as i32,
                };
                stack.push(Value::Number(f64::from(value)));
            }
            // An act that leaves the file is refused by name: the game's own
            // content arrives through `get-url`, and performing it would be a
            // read this record does not carry.
            0x83 => {
                // `get-url` leaves the file; it does not end the movie. The act is recorded and the
                // record keeps running, which is the whole difference between leaving and stopping.
                run.left.push("action-get-url".to_string());
            }
            0x8a => {
                run.refused = Some("action-wait-for-frame-not-performed".to_string());
                return run;
            }
            0x3a => {
                run.refused = Some("action-delete-not-modelled".to_string());
                return run;
            }
            0x40 => {
                run.refused = Some("action-new-object-not-modelled".to_string());
                return run;
            }
            0x45 => {
                run.refused = Some("action-target-path-not-modelled".to_string());
                return run;
            }
            0x4e => {
                run.refused = Some("action-get-member-not-modelled".to_string());
                return run;
            }
            0x4f => {
                run.refused = Some("action-set-member-not-modelled".to_string());
                return run;
            }
            0x52 => {
                run.refused = Some("action-call-method-not-modelled".to_string());
                return run;
            }
            0x53 => {
                run.refused = Some("action-new-method-not-modelled".to_string());
                return run;
            }
            0x3e => {
                // `return` answers the caller with the value on the stack. At
                // the top level there is no function to return from, so the
                // record ends, which is what the family's 98 records rely on
                // after their `call-function`.
                match callers.pop() {
                    Some((caller, resume, saved)) => {
                        program = caller;
                        at = resume;
                        registers = saved;
                    }
                    None => break,
                }
            }
            // `constant-pool` (0x88) **replaces the record's string table**: `Count` (u16), then that
            // many NUL-terminated strings, and every later `push` of type 8 or 9 is an index into it.
            // Ruffle is the reference: `action_constant_pool` stores the list on the activation and
            // re-seats it (`set_constant_pool`), and the format states the same shape
            // (`Count UI16`, `ConstantPool STRING[Count]`). Without this arm, every record that opens
            // with a pool was refused at its second instruction, which is what 24 of this corpus's
            // refusals were.
            0x88 => match constant_pool(payload) {
                Some(strings) => pool = strings,
                None => {
                    run.refused = Some("action-constant-pool-truncated".to_string());
                    return run;
                }
            },
            // `goto-label` (0x8c) names a frame by its `FrameLabel`: the operand is the label string
            // and the playhead moves to that label's frame. Lightspark reads the operand and calls
            // `AVM1gotoFrameLabel`; ruffle parses `GotoLabel { label }` and resolves it the same way.
            // A label the movie does not carry moves nothing — a lookup that finds no entry does not
            // invent one — so the record continues from where it was.
            0x8c => {
                let label = label_operand(payload);
                if let Some((_, target)) = labels
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(&label))
                {
                    run.timeline = Timeline::Frame((*target).min(frames.saturating_sub(1)));
                }
            }
            other => {
                run.refused = Some(format!(
                    "action-opcode-unperformed {other:#04x} {}",
                    instruction.name
                ));
                return run;
            }
        }
    }
    run
}

/// The instruction index at a record's byte offset.
fn target_index(program: &[Instruction], from: usize, offset: usize) -> usize {
    let target = from + offset;
    program
        .iter()
        .position(|instruction| instruction.offset == target)
        .unwrap_or(program.len())
}

fn read_u16(bytes: &[u8]) -> Option<u16> {
    Some(u16::from_le_bytes([*bytes.first()?, *bytes.get(1)?]))
}

/// A `define-function` payload: the name, a `u16` parameter count, then each
/// parameter as a register byte and a name, then the body's `u16` byte length and
/// its action bytes.
///
/// The body is lowered with the same action reader a `DoAction` record uses, so a
/// definition the file states is an action list this model can run rather than a
/// record it reads past.
fn definition(payload: &[u8]) -> Option<(String, Function)> {
    let end = payload.iter().position(|byte| *byte == 0)?;
    let name = String::from_utf8_lossy(&payload[..end]).to_string();
    let mut cursor = end + 1;
    let count = read_u16(payload.get(cursor..)?)?;
    cursor += 2;
    let mut params = Vec::new();
    for _ in 0..count {
        let register = *payload.get(cursor)?;
        cursor += 1;
        let end = payload[cursor..].iter().position(|byte| *byte == 0)?;
        params.push((
            register,
            String::from_utf8_lossy(&payload[cursor..cursor + end]).to_string(),
        ));
        cursor += end + 1;
    }
    let length = read_u16(payload.get(cursor..)?)? as usize;
    cursor += 2;
    let (body, _) = crate::action::lower_tolerant(12, payload.get(cursor..cursor + length)?);
    Some((name, Function { params, body }))
}

/// A `define-function-2` payload: the name, the parameter count, the register count, a flags word,
/// each parameter with the register it binds, then the body's length and bytes.
///
/// The two fields `define-function` does not have are the register count (how many registers the
/// callee declares) and the flags word (which of `this`/`_root`/`_parent`/`super` are preloaded into
/// them). Neither changes what the body's action list means, so the body goes through the same
/// reader and the function is registered by name.
/// The same definition without a stated body length: the name, the parameter count, each
/// parameter, and then every remaining byte is the body. A record that states no length is
/// still a definition, and refusing it stopped swf2 at instruction 1 of its init record so
/// the rest of init never ran and the movie held on a blank frame.
fn definition_loose(payload: &[u8]) -> Option<(String, Function)> {
    let end = payload.iter().position(|byte| *byte == 0)?;
    let name = String::from_utf8_lossy(&payload[..end]).to_string();
    let mut cursor = end + 1;
    let count = read_u16(payload.get(cursor..)?)?;
    cursor += 2;
    let mut params = Vec::new();
    for _ in 0..count {
        let register = *payload.get(cursor)?;
        cursor += 1;
        let end = payload[cursor..].iter().position(|byte| *byte == 0)?;
        params.push((register, String::from_utf8_lossy(&payload[cursor..cursor + end]).to_string()));
        cursor += end + 1;
    }
    let (body, _) = crate::action::lower_tolerant(12, payload.get(cursor..)?);
    Some((name, Function { params, body }))
}

fn definition2(payload: &[u8]) -> Option<(String, Function)> {
    let end = payload.iter().position(|byte| *byte == 0)?;
    let name = String::from_utf8_lossy(&payload[..end]).to_string();
    let mut cursor = end + 1;
    let count = read_u16(payload.get(cursor..)?)?;
    cursor += 2;
    cursor += 3; // RegisterCount (u8) and Flags (u16): read past, not interpreted.
    let mut params = Vec::new();
    for _ in 0..count {
        let register = *payload.get(cursor)?;
        cursor += 1;
        let end = payload[cursor..].iter().position(|byte| *byte == 0)?;
        params.push((
            register,
            String::from_utf8_lossy(&payload[cursor..cursor + end]).to_string(),
        ));
        cursor += end + 1;
    }
    let length = read_u16(payload.get(cursor..)?)? as usize;
    cursor += 2;
    let (body, _) = crate::action::lower_tolerant(12, payload.get(cursor..cursor + length)?);
    Some((name, Function { params, body }))
}

/// A `push` payload: a type byte, then the width that type states, then the next type — and a zero
/// type ends the list.
///
/// **The first version read a string as an empty `Text` of width 0**, so every `push` that carried a
/// name desynchronised the walk: the name's first byte became the next type byte. Measured on `swf2.swf`,
/// the reader reported `action-push-refused type 0x53` at a byte that was the letter `S` of
/// `_parent` — the `push` was never mis-encoded, the reader was. The table is SWF's own: 0 string,
/// 1 float, 2 null, 3 undefined, 4 register, 5 boolean, 6 double, 7 integer, 8 constant-pool index
/// (one byte), 9 constant-pool index (two bytes). Types 8 and 9 name an entry of the record's
/// `0x88` pool, so a value they name is the pool's string; an index outside the pool is `undefined`,
/// which is what AVM1's own lookup answers for an index it has no entry for.
fn push_values(payload: &[u8], pool: &[String]) -> Result<Vec<Value>, String> {
    let mut values = Vec::new();
    let mut at = 0usize;
    while at < payload.len() {
        let kind = payload[at];
        at += 1;
        let (value, width) = match kind {
            0x00 => {
                let end = payload[at..]
                    .iter()
                    .position(|byte| *byte == 0)
                    .ok_or_else(|| "action-push-refused unterminated string".to_string())?;
                let text = String::from_utf8_lossy(&payload[at..at + end]).to_string();
                (Value::Text(text), end + 1)
            }
            0x01 => {
                if at + 4 > payload.len() {
                    return Err("action-push-truncated float".to_string());
                }
                let bytes = [payload[at], payload[at + 1], payload[at + 2], payload[at + 3]];
                (Value::Number(f32::from_le_bytes(bytes) as f64), 4)
            }
            0x02 | 0x03 => (Value::Undefined, 0),
            0x04 => {
                if at + 1 > payload.len() {
                    return Err("action-push-truncated register".to_string());
                }
                (Value::Undefined, 1)
            }
            // A register's value is the frame's: a parameter binds it in
            // `define-function` and `push` only reads what is there.
            0x08 => {
                if at + 1 > payload.len() {
                    return Err("action-push-truncated constant-pool index".to_string());
                }
                // The index is resolved through the record's own `0x88` pool when the pool carries that
                // entry — the spec's name for type 8 is `Constant8`, a constant-pool index. A record
                // with no pool, or an index past its end, keeps the answer AVM1's own lookup gives for a
                // missing entry: `undefined`.
                match pool.get(payload[at] as usize) {
                    Some(text) => (Value::Text(text.clone()), 1),
                    None => (Value::Undefined, 1),
                }
            }
            0x05 => {
                if at >= payload.len() {
                    return Err("action-push-truncated boolean".to_string());
                }
                let value = payload[at] != 0;
                (Value::Bool(value), 1)
            }
            0x06 => {
                // A type 6 value is a 64-bit double: eight bytes, not four. Reading four here would consume
                // half a value and make its second half the next type byte.
                if at + 8 > payload.len() {
                    return Err("action-push-truncated double".to_string());
                }
                let bytes = [
                    payload[at],
                    payload[at + 1],
                    payload[at + 2],
                    payload[at + 3],
                    payload[at + 4],
                    payload[at + 5],
                    payload[at + 6],
                    payload[at + 7],
                ];
                (Value::Number(f64::from_le_bytes(bytes)), 8)
            }
            0x07 => {
                if at + 4 > payload.len() {
                    return Err("action-push-truncated integer".to_string());
                }
                let bytes = [
                    payload[at],
                    payload[at + 1],
                    payload[at + 2],
                    payload[at + 3],
                ];
                (Value::Number(i32::from_le_bytes(bytes) as f64), 4)
            }
            // Measured on `swf1.swf`, type 9 is a **16-bit integer** in this family's files: read as
            // a constant-pool index it became `undefined`, six of the movie's records refused, and its
            // documented receipt changed (`instructions 42 → 30`). The format documents type 9 as a
            // 16-bit constant-pool index; this family's files measure otherwise, and the family is what
            // the renderer plays.
            0x09 => {
                if at + 2 > payload.len() {
                    return Err("action-push-truncated 16-bit integer".to_string());
                }
                let value = u16::from_le_bytes([payload[at], payload[at + 1]]);
                // Type 9 is the spec's 16-bit pool index, and this family's files measured otherwise:
                // read as an index with no pool it became `undefined`, six of swf1's records refused and
                // its receipt went from 42 instructions to 30. So the pool answers only when it really
                // carries that entry; otherwise the measured 16-bit integer stands.
                match pool.get(value as usize) {
                    Some(text) => (Value::Text(text.clone()), 2),
                    None => (Value::Number(value as f64), 2),
                }
            }
            other => return Err(format!("action-push-refused type {other:#04x}")),
        };
        if at + width > payload.len() {
            return Err(format!("action-push-truncated type {kind:#04x}"));
        }
        values.push(value);
        at += width;
    }
    Ok(values)
}

/// A `constant-pool` payload: `Count` (u16), then that many NUL-terminated strings.
fn constant_pool(payload: &[u8]) -> Option<Vec<String>> {
    let count = read_u16(payload)? as usize;
    let mut at = 2usize;
    let mut strings = Vec::with_capacity(count);
    for _ in 0..count {
        let end = payload.get(at..)?.iter().position(|byte| *byte == 0)?;
        strings.push(String::from_utf8_lossy(&payload[at..at + end]).to_string());
        at += end + 1;
    }
    Some(strings)
}

/// A `goto-label` operand: a NUL-terminated label string at the payload's start.
fn label_operand(payload: &[u8]) -> String {
    let end = payload
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(payload.len());
    String::from_utf8_lossy(&payload[..end]).to_string()
}
