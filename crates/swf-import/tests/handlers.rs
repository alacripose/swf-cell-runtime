//! **The handler bodies a movie attaches to its buttons, read from the real files.**
//!
//! These tests run the importer binary against `inputs/swf1.swf` and `inputs/swf2.swf` and hold it to
//! what it printed: a button's press record is part of the movie's behaviour, so it is counted, its
//! action bytes are decoded by the same table as a timeline record, and the records execute in one
//! machine whose writes are reported. A file with no handler bodies is a file that states none, and
//! the assertion says which case it saw rather than passing on an empty list.

use std::path::Path;
use std::process::Command;

fn import(name: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let input = root.join(format!("inputs/{name}.swf"));
    if !input.exists() {
        eprintln!("absent: inputs/{name}.swf is not in this checkout, so nothing was proved");
        return String::new();
    }
    let generated = root.join("generated");
    std::fs::create_dir_all(&generated).expect("generated/ is writable");
    let output = Command::new(env!("CARGO_BIN_EXE_swf-import"))
        .arg(&input)
        .arg(generated.join(format!("handlers-{name}.pkg")))
        .arg(generated.join(format!("handlers-{name}.tsv")))
        .arg(name)
        .output()
        .expect("the importer binary runs");
    assert!(output.status.success(), "the importer refused {name}");
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn field(printed: &str, prefix: &str, index: usize) -> Option<String> {
    printed
        .lines()
        .find(|line| line.starts_with(prefix))
        .and_then(|line| line.split_whitespace().nth(index).map(|one| one.to_string()))
}

#[test]
fn a_loader_movie_states_button_bodies_and_they_decode() {
    let printed = import("swf1");
    if printed.is_empty() {
        return;
    }
    let records: usize = field(&printed, "handler_records", 1)
        .expect("handler_records is printed")
        .parse()
        .expect("a count");
    assert!(records > 0, "swf1 states button bodies: {records}");
    let refused: usize = field(&printed, "handler_records", 5)
        .expect("the refusal count is printed")
        .parse()
        .expect("a count");
    assert_eq!(refused, 0, "every button body in swf1 was located: {refused}");
    let decoded: usize = field(&printed, "handler_lower", 2)
        .expect("handler_lower is printed")
        .parse()
        .expect("a count");
    assert_eq!(decoded, records, "every located body decodes: {decoded} of {records}");
    let refused_actions: usize = field(&printed, "handler_lower", 6)
        .expect("the decoder refusal count is printed")
        .parse()
        .expect("a count");
    assert_eq!(refused_actions, 0, "no button body was refused by the decoder");
}

#[test]
fn the_movies_records_execute_in_one_machine() {
    let printed = import("swf2");
    if printed.is_empty() {
        return;
    }
    let records: usize = field(&printed, "handler_records", 1)
        .expect("handler_records is printed")
        .parse()
        .expect("a count");
    assert!(records > 0, "swf2 states button bodies: {records}");
    let session = printed
        .lines()
        .find(|line| line.starts_with("session_run"))
        .unwrap_or_else(|| panic!("the series ran: {printed}"));
    assert!(
        session.starts_with("session_run records "),
        "the machine ran the movie's records: {session}"
    );
    let rows = printed
        .lines()
        .filter(|line| line.starts_with("session_record "))
        .count();
    assert!(rows > 0, "one row per record executed: {rows}");
    // A body that decrements a global is the movie's own life arithmetic, not this reader's.
    assert!(
        printed.lines().any(|line| line.starts_with("session_write ")),
        "at least one record wrote a variable"
    );
}
