//! The runtime under test: a movie's ActionScript as this engine's instruction stream, run against a
//! live clip graph. Every number printed came out of the interpreter.

use avm1::{run, Host, Instruction, Machine, ObjRef, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

fn clip() -> ObjRef {
    Rc::new(RefCell::new(avm1::Object { props: BTreeMap::new(), proto: None }))
}

fn number(value: f64) -> Value {
    Value::Number(value)
}

struct Stage {
    root: ObjRef,
    spawned: u32,
    transition: String,
}

impl Stage {
    fn new() -> Self {
        let root = clip();
        root.borrow_mut().props.insert("round".to_string(), number(1.0));
        root.borrow_mut().props.insert("lives".to_string(), number(3.0));
        root.borrow_mut().props.insert("phase".to_string(), Value::Str(Rc::new("round1".into())));
        Stage { root, spawned: 0, transition: String::new() }
    }
}

impl Host for Stage {
    fn root(&self) -> Value {
        Value::Object(self.root.clone())
    }

    fn get_member(&mut self, target: &Value, name: &str) -> Option<Value> {
        if name == "_root" {
            return Some(Value::Object(self.root.clone()));
        }
        let Value::Object(object) = target else { return None };
        object.borrow().props.get(name).cloned()
    }

    fn set_member(&mut self, target: &Value, name: &str, value: Value) -> bool {
        let Value::Object(object) = target else { return false };
        if name == "lives" && value.number() <= 0.0 {
            let before = object.borrow().props.get("phase").cloned().unwrap_or(Value::Undefined);
            self.transition = format!("{before:?} -> gameover at lives {}", value.number());
            object.borrow_mut().props.insert("phase".to_string(), Value::Str(Rc::new("gameover".into())));
        }
        object.borrow_mut().props.insert(name.to_string(), value);
        true
    }

    fn call_method(&mut self, target: &Value, name: &str, _args: Vec<Value>) -> Option<Value> {
        let Value::Object(root) = target else { return None };
        if name == "spawnBloon" {
            self.spawned += 1;
            let child = clip();
            child.borrow_mut().props.insert("_name".to_string(), Value::Str(Rc::new(format!("bloon{}", self.spawned))));
            root.borrow_mut().props.insert(format!("child{}", self.spawned), Value::Object(child.clone()));
            return Some(Value::Object(child));
        }
        None
    }

    fn get_property(&mut self, _target: &Value, _index: i32) -> Option<Value> { None }
    fn set_property(&mut self, _target: &Value, _index: i32, _value: Value) -> bool { false }
    fn attach_movie(&mut self, target: &Value, _linkage: &str, name: &str, _depth: i32) -> Option<Value> {
        let clip = clip();
        clip.borrow_mut().props.insert("_name".to_string(), Value::Str(Rc::new(name.to_string())));
        if let Value::Object(root) = target {
            root.borrow_mut().props.insert(name.to_string(), Value::Object(clip.clone()));
        }
        Some(Value::Object(clip))
    }
    fn hit_test(&mut self, _target: &Value, _x: f64, _y: f64, _shape: bool) -> Option<bool> { None }
    fn goto_frame(&mut self, _target: &Value, _frame: i32, _play: bool) -> bool { false }
    fn dispatch(&mut self, _target: &Value, _event: &str) -> bool { false }
    fn child(&mut self, parent: &Value, name: &str) -> Option<Value> {
        self.get_member(parent, name)
    }
}

fn op(code: u8) -> Instruction {
    Instruction { code, name: "op", payload: vec![] }
}

fn push_str(text: &str) -> Instruction {
    let mut payload = vec![0u8];
    payload.extend_from_slice(text.as_bytes());
    payload.push(0);
    Instruction { code: 0x96, name: "push", payload }
}

fn push_num(value: i32) -> Instruction {
    let mut payload = vec![7u8];
    payload.extend_from_slice(&value.to_le_bytes());
    Instruction { code: 0x96, name: "push", payload }
}

fn getvar(name: &str) -> Vec<Instruction> {
    vec![push_str(name), op(0x1c)]
}

/// `_root.lives` read with the member arm, then written back with the member arm.
fn leak() -> Vec<Instruction> {
    let mut program: Vec<Instruction> = Vec::new();
    program.push(push_str("leaked"));
    program.extend(getvar("_root"));
    program.push(push_str("lives"));
    program.push(op(0x4e));
    program.push(push_num(1));
    program.push(op(0x0b));
    program.push(op(0x1d));
    program.extend(getvar("_root"));
    program.push(push_str("lives"));
    program.extend(getvar("leaked"));
    program.push(op(0x4f));
    program
}

fn read_lives(machine: &mut Machine) -> f64 {
    let root = machine.host.root();
    machine.host.get_member(&root, "lives").map(|value| value.number()).unwrap_or(-1.0)
}

fn read_phase(machine: &mut Machine) -> String {
    let root = machine.host.root();
    machine.host.get_member(&root, "phase").map(|value| value.string()).unwrap_or_default()
}

#[test]
fn member_arms_methods_and_a_round_to_a_fail_state() {
    let mut machine = Machine::new(Box::new(Stage::new()));
    let root = machine.host.root();
    let env = machine.globals.clone();

    // Read `_root.lives` through the get-member arm.
    let mut read: Vec<Instruction> = getvar("_root");
    read.push(push_str("lives"));
    read.push(op(0x4e));
    let read_value = run(&mut machine, &read, &env).expect("the read runs");
    println!("read lives        {read_value:?}");
    assert_eq!(read_value.number(), 3.0);

    // Write `_root.lives = 2` through the set-member arm.
    let mut write: Vec<Instruction> = getvar("_root");
    write.push(push_str("lives"));
    write.push(push_num(2));
    write.push(op(0x4f));
    run(&mut machine, &write, &env).expect("the write runs");
    println!("after write       {}", read_lives(&mut machine));
    assert_eq!(read_lives(&mut machine), 2.0);

    // Call `_root.spawnBloon("leaked")` through the method arm.
    let mut spawn: Vec<Instruction> = Vec::new();
    spawn.push(push_str("leaked"));
    spawn.push(push_num(1));
    spawn.extend(getvar("_root"));
    spawn.push(push_str("spawnBloon"));
    spawn.push(op(0x52));
    run(&mut machine, &spawn, &env).expect("the method call runs");
    let root_value = machine.host.root();
    println!("spawned           {} child {}", 1, machine.host.get_member(&root_value, "child1").is_some());
    assert!(machine.host.get_member(&root_value, "child1").is_some(), "attachMovie-style spawn is in the clip graph");

    // The round: three leaks take lives 2 -> 1 -> 0, and zero is the fail state.
    let round = {
        let root_value = machine.host.root();
        machine.host.get_member(&root_value, "round").map(|value| value.number()).unwrap_or(-1.0)
    };
    let mut seen = Vec::new();
    for _ in 0..3 {
        run(&mut machine, &leak(), &env).expect("the leak runs");
        seen.push(read_lives(&mut machine));
    }
    machine.tick();
    let phase = read_phase(&mut machine);
    println!("round index       {round}");
    println!("lives per leak    {seen:?}");
    println!("phase             {phase}");
    assert_eq!(seen, vec![1.0, 0.0, -1.0], "each leak costs exactly one life");
    assert_eq!(phase, "gameover", "zero lives is the game's fail state");
    assert!(machine.refusals.is_empty(), "no interpreter refusal: {:?}", machine.refusals);
}
