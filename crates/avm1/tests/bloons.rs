//! The shipped frame's own action records, lowered by the importer's reader and executed by this
//! runtime. Counts and refusal codes only: §19 keeps source names and tables out of reports.

use avm1::{run, Host, Instruction, Machine, ObjRef, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

fn frame_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated/swf1/swf1.frame")
}

fn action_records() -> Vec<(u16, Vec<u8>)> {
    let text = std::fs::read_to_string(frame_path()).expect("the imported frame");
    let mut rows = Vec::new();
    for line in text.lines() {
        if !line.starts_with("script/action") {
            continue;
        }
        let mut fields = line.split('\t');
        let path = fields.next().unwrap_or_default();
        let _digest = fields.next();
        let Some(hexed) = fields.next() else { continue };
        let tag = path
            .split("-tag")
            .nth(1)
            .and_then(|rest| rest.trim_end_matches(".bin").parse::<u16>().ok())
            .unwrap_or(12);
        if let Ok(bytes) = (0..hexed.len() / 2)
            .map(|at| u8::from_str_radix(&hexed[at * 2..at * 2 + 2], 16))
            .collect::<Result<Vec<u8>, _>>()
        {
            rows.push((tag, bytes));
        }
    }
    rows
}

struct Stage {
    root: ObjRef,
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
        object.borrow_mut().props.insert(name.to_string(), value);
        true
    }
    fn call_method(&mut self, _target: &Value, _name: &str, _args: Vec<Value>) -> Option<Value> { None }
    fn get_property(&mut self, _target: &Value, _index: i32) -> Option<Value> { None }
    fn set_property(&mut self, _target: &Value, _index: i32, _value: Value) -> bool { false }
    fn attach_movie(&mut self, _target: &Value, _linkage: &str, _name: &str, _depth: i32) -> Option<Value> { None }
    fn hit_test(&mut self, _target: &Value, _x: f64, _y: f64, _shape: bool) -> Option<bool> { None }
    fn goto_frame(&mut self, _target: &Value, _frame: i32, _play: bool) -> bool { false }
    fn dispatch(&mut self, _target: &Value, _event: &str) -> bool { false }
    fn child(&mut self, parent: &Value, name: &str) -> Option<Value> { self.get_member(parent, name) }
}

#[test]
fn the_shipped_frame_records_lower_and_execute() {
    let records = action_records();
    println!("action records    {}", records.len());
    assert!(records.len() >= 30, "the frame carries the movie's records");

    let mut lowered = 0usize;
    let mut instructions = 0usize;
    let mut refused: BTreeMap<String, usize> = BTreeMap::new();
    let mut programs: Vec<(u16, Vec<Instruction>)> = Vec::new();
    for (tag, raw) in &records {
        match swf_import::avm1::lower(*tag, raw) {
            Ok(list) => {
                lowered += 1;
                instructions += list.len();
                programs.push((
                    *tag,
                    list.into_iter()
                        .map(|one| Instruction { code: one.code, name: one.name, payload: one.payload })
                        .collect(),
                ));
            }
            Err(refusal) => *refused.entry(refusal.code.to_string()).or_default() += 1,
        }
    }
    println!("lowered           {lowered}");
    println!("instructions      {instructions}");
    println!("refused records   {} codes {:?}", refused.values().sum::<usize>(), refused.keys().collect::<Vec<_>>());
    assert!(lowered > 0, "at least one record lowers");

    let root = Rc::new(RefCell::new(avm1::Object { props: BTreeMap::new(), proto: None }));
    let mut machine = Machine::new(Box::new(Stage { root }));
    let env = machine.globals.clone();
    let mut executed = 0usize;
    let mut stopped: BTreeMap<String, usize> = BTreeMap::new();
    for (_tag, program) in &programs {
        println!("first {:#04x} {} len {}", program.first().map(|one| one.code).unwrap_or(0), program.first().map(|one| one.name).unwrap_or(""), program.len());
        match run(&mut machine, program, &env) {
            Ok(_value) => executed += 1,
            Err(refusal) => { if stopped.is_empty() { println!("first stop        {}: {}", refusal.code, refusal.message); } *stopped.entry(refusal.code.to_string()).or_default() += 1; },
        }
    }
    println!("stopped           {:?}", stopped);
    println!("refusal codes     {:?}", machine.refusals.iter().map(|one| one.code.clone()).collect::<Vec<_>>());
    if let Some((_, first)) = programs.first() {
        let at: Vec<String> = first.iter().skip(15).take(6).map(|one| format!("{:#04x}/{}", one.code, one.payload.len())).collect();
        println!("near 18           {at:?}");
    }
    println!("executed          {executed} of {}", programs.len());
    println!("runtime refusals  {:?}", machine.refusals.iter().map(|one| one.code.clone()).collect::<Vec<_>>());
}
