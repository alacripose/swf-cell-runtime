//! **A scene-qualified goto lands inside its scene.** `gotoAndPlay("two", 2)` compiles to a scene
//! label followed by a zero-based frame. The frame used to be taken as an absolute tick, so a
//! two-scene movie always jumped to the first scene's frames and the second scene never advanced.

use swf_import::avm1::vm::{execute, Movie, SceneWindow};
use swf_import::avm1::Instruction;

fn label(bytes: &[u8]) -> Instruction {
    Instruction { code: 0x8c, name: "goto-label", payload: bytes.to_vec() }
}

fn frame(index: u16) -> Instruction {
    Instruction { code: 0x81, name: "goto-frame", payload: index.to_le_bytes().to_vec() }
}

fn movie() -> Movie {
    Movie {
        frames: 9,
        labels: vec![("intro".to_string(), 1)],
        scenes: vec![
            SceneWindow { name: "one".to_string(), first: 0, frames: 4 },
            SceneWindow { name: "two".to_string(), first: 4, frames: 3 },
        ],
    }
}

#[test]
fn a_scene_frame_counts_inside_its_scene() {
    let outcome = execute(12, &[label(b"two\0"), frame(1)], &movie());
    assert!(outcome.refusals.is_empty(), "{:?}", outcome.refusals);
    assert_eq!(outcome.tick, Some(5), "frame 2 of scene two is absolute tick 5");
}

#[test]
fn a_frame_past_the_scenes_end_is_refused_by_name() {
    let outcome = execute(12, &[label(b"two\0"), frame(7)], &movie());
    assert_eq!(outcome.tick, None);
    assert!(
        outcome.refusals.iter().any(|(code, _)| code == "avm1-vm-scene"),
        "{:?}",
        outcome.refusals
    );
}

#[test]
fn a_plain_label_stays_absolute() {
    let outcome = execute(12, &[label(b"intro\0"), frame(2)], &movie());
    assert!(outcome.refusals.is_empty(), "{:?}", outcome.refusals);
    assert_eq!(outcome.tick, Some(2), "without a scene the frame number is the movie's own");
}
