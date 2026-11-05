//! **The script driver: the code lane's execution handed to the timeline, one tick at a time.**
//!
//! `planet_package::program` reads a compiled cell program and runs it purely; this module is where
//! that execution meets the movie clock. Each script tick the driver runs the programs from the tick
//! the clock reached and answers the tick the timeline should show, whether the timeline plays, and
//! the sound characters the programs announced.
//!
//! **A package carries one program per lowered action record.** The driver runs them in the order the
//! package carries them, each starting at the tick the previous one finished on, and reports them as
//! one entry: the timeline's start tick, whether it plays, and the sounds announced. A stop is sticky
//! within the entry: a later program that says nothing about playing does not silently resume a
//! timeline an earlier one stopped.
//!
//! **No program means no scripting, and that is stated.** The driver carries a list of programs;
//! without one it shows the clock's own tick, plays, and announces nothing. It never invents a goto, a
//! stop or a sound to fill the gap: a timeline that advances only because the clock did is a different
//! fact from one a script moved, and a run prints which of the two it is.
//!
//! **A program runs once, when it is presented, and the clock carries the timeline after it.** That is
//! what one program can honestly mean: it states the script's decision at the tick it was entered —
//! where the timeline starts, whether it plays, which sounds it starts — and it is not re-executed on
//! every later tick, because a re-executed `sound` would announce the same character sixty times a
//! second. A package whose script changes per frame is a package that carries a program per frame;
//! executing those per entry is the next unit, and this driver does not pretend otherwise.
//!
//! A stop freezes the shown tick but not the clock: the movie clock keeps earning ticks (the display
//! and the process decide that, not the script), and after a stop the shown tick does not advance.
//! That is what "stopped" means for a viewer.

use planet_package::program::{Execution, Program, Refusal};

/// What one script tick decided.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Step {
    /// The movie tick the timeline shows.
    pub tick: u64,
    /// Whether the timeline is playing. `false` after a program stopped it.
    pub playing: bool,
    /// The sound characters the programs announced on this tick, in order.
    pub sounds: Vec<String>,
    /// Whether a program ran at all.
    pub scripted: bool,
    /// How many programs ran on the entry tick.
    pub programs: usize,
}

/// The movie clock's tick, filtered through the compiled programs when any are present.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Driver {
    programs: Vec<Program>,
    /// The tick the timeline last showed. A stopped timeline keeps this tick while the clock moves.
    shown: u64,
    playing: bool,
    /// Set when a program was refused part-way: the driver then reports the refusal and shows the
    /// tick the programs reached, rather than guessing what the refused program meant.
    refused: Option<(String, String)>,
    /// Whether the programs have been run yet. They run once, on the tick they are presented.
    started: bool,
    /// The clock's tick on the previous script tick, so an unstopped timeline advances by exactly the
    /// ticks the clock earned rather than by a count of calls.
    last_due: u64,
}

impl Driver {
    /// A driver over one optional program. No program is a timeline with no scripting, and the driver
    /// says so in every [`Step`] rather than pretending the clock is a script.
    pub fn new(program: Option<Program>) -> Driver {
        Driver::with_programs(program.into_iter().collect())
    }

    /// A driver over the programs a package carried, in package order.
    pub fn with_programs(programs: Vec<Program>) -> Driver {
        Driver {
            programs,
            shown: 0,
            playing: true,
            refused: None,
            started: false,
            last_due: 0,
        }
    }

    /// The first program's identifier, when any program is present.
    pub fn program(&self) -> Option<&str> {
        self.programs.first().map(|program| program.id.as_str())
    }

    /// Every program's identifier, in the order the driver runs them.
    pub fn programs(&self) -> Vec<&str> {
        self.programs
            .iter()
            .map(|program| program.id.as_str())
            .collect()
    }

    /// The refusal a program raised, when one was refused during a tick.
    pub fn refused(&self) -> Option<(&str, &str)> {
        self.refused
            .as_ref()
            .map(|(code, message)| (code.as_str(), message.as_str()))
    }

    /// **One script tick.** `due_tick` is the tick the package's clock earned; the answer is what the
    /// timeline should show after the programs (if any) have had their say.
    pub fn run(&mut self, due_tick: u64) -> Step {
        if self.programs.is_empty() {
            // No program: the clock decides, and the step says it was not scripted.
            self.shown = due_tick;
            self.playing = true;
            return Step {
                tick: self.shown,
                playing: true,
                sounds: Vec::new(),
                scripted: false,
                programs: 0,
            };
        }
        // **Already entered: the clock carries the timeline.** No program is re-executed, so a tick
        // announces its sounds once and a stopped timeline holds its frame while the clock runs on.
        if self.started {
            let delta = due_tick.saturating_sub(self.last_due);
            self.last_due = due_tick;
            if self.playing {
                self.shown = self.shown.saturating_add(delta);
            }
            return Step {
                tick: self.shown,
                playing: self.playing,
                sounds: Vec::new(),
                scripted: true,
                programs: 0,
            };
        }
        self.started = true;
        self.last_due = due_tick;
        // **The programs run in package order, each from where the previous one stopped.** A stop is
        // sticky: `playing` is only ever narrowed here, so a later program that says nothing about
        // playing cannot resume a timeline an earlier one stopped.
        let mut tick = due_tick;
        let mut playing = true;
        let mut sounds = Vec::new();
        let mut ran = 0usize;
        for program in &self.programs {
            match program.run(tick) {
                Ok(Execution {
                    tick: reached,
                    playing: program_playing,
                    sounds: announced,
                    ..
                }) => {
                    tick = reached;
                    playing = playing && program_playing;
                    sounds.extend(announced);
                    ran += 1;
                }
                Err(Refusal::Budget { .. }) => {
                    self.refused = Some((
                        "program-budget".to_string(),
                        "the program ran past its step budget; the tick it reached is shown".to_string(),
                    ));
                    break;
                }
                Err(refusal) => {
                    self.refused = Some((refusal.code().to_string(), refusal.message()));
                    break;
                }
            }
        }
        self.shown = tick;
        self.playing = playing;
        Step {
            tick,
            playing,
            sounds,
            scripted: true,
            programs: ran,
        }
    }

    /// The tick the timeline shows, without running anything.
    pub fn shown(&self) -> u64 {
        self.shown
    }

    /// Whether the timeline is playing, without running anything.
    pub fn playing(&self) -> bool {
        self.playing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planet_package::program::HEADER;

    fn program(id: &str, body: &str) -> Program {
        Program::parse(&format!(
            "{HEADER}\nversion\t1\nprogram\t{id}\n{body}"
        ))
        .expect("a readable program")
    }

    #[test]
    fn without_a_program_the_clock_decides_and_the_step_says_so() {
        let mut driver = Driver::new(None);
        let step = driver.run(40);
        assert_eq!(step.tick, 40);
        assert!(step.playing);
        assert!(!step.scripted, "an unscripted tick is stated as unscripted");
        assert!(step.sounds.is_empty());
        assert_eq!(step.programs, 0);
    }

    #[test]
    fn a_goto_moves_the_shown_tick_away_from_the_clock() {
        let mut driver = Driver::new(Some(program("driver-test", "op\tgoto\t3\nop\tend\n")));
        let step = driver.run(40);
        assert_eq!(step.tick, 3, "the program's tick wins over the clock's");
        assert!(step.scripted);
        assert_eq!(step.programs, 1);
    }

    #[test]
    fn a_stop_freezes_the_shown_tick_while_the_clock_runs_on() {
        let mut driver = Driver::new(Some(program("driver-test", "op\tstop\nop\tend\n")));
        let first = driver.run(10);
        assert_eq!(first.tick, 10);
        assert!(!first.playing);
        let later = driver.run(90);
        assert_eq!(later.tick, 10, "a stopped timeline does not advance");
        assert!(!later.playing);
        let much_later = driver.run(900);
        assert_eq!(much_later.tick, 10, "eighty more clock ticks change nothing");
    }

    #[test]
    fn a_playing_timeline_after_entry_advances_by_the_clock_not_by_calls() {
        let mut driver = Driver::new(Some(program(
            "driver-test",
            "op\tgoto\t10\nop\tnext\nop\tend\n",
        )));
        let entered = driver.run(40);
        assert_eq!(entered.tick, 11, "the program's goto and next decide the entry tick");
        let later = driver.run(90);
        assert_eq!(
            later.tick, 61,
            "fifty clock ticks after entry advance the shown tick by fifty, not to ninety"
        );
        assert!(later.playing);
        assert!(later.sounds.is_empty(), "a program is not re-executed per tick");
    }

    #[test]
    fn a_sound_is_announced_on_the_tick_that_starts_it() {
        let mut driver = Driver::new(Some(program("driver-test", "op\tsound\t7\nop\tend\n")));
        let step = driver.run(5);
        assert_eq!(step.sounds, vec!["7".to_string()]);
        let quiet = driver.run(6);
        assert!(quiet.sounds.is_empty(), "a later tick announces nothing new");
    }

    #[test]
    fn the_same_ticks_produce_the_same_steps() {
        let program = program("driver-test", "op\twait\t2\nop\tsound\t4\nop\tend\n");
        let mut first = Driver::new(Some(program.clone()));
        let mut second = Driver::new(Some(program));
        for tick in [0u64, 1, 40, 41] {
            assert_eq!(first.run(tick), second.run(tick));
        }
    }

    #[test]
    fn programs_run_in_package_order_and_a_stop_is_sticky() {
        let mut driver = Driver::with_programs(vec![
            program("first", "op\tgoto\t4\nop\tstop\nop\tend\n"),
            program("second", "op\tsound\t9\nop\tend\n"),
        ]);
        let step = driver.run(1);
        assert_eq!(step.tick, 4, "the second program continues from the first");
        assert!(!step.playing, "the first program's stop is not resumed by silence");
        assert_eq!(step.sounds, vec!["9".to_string()]);
        assert_eq!(step.programs, 2);
        assert_eq!(driver.programs(), vec!["first", "second"]);
    }

    #[test]
    fn a_second_program_starts_where_the_first_finished() {
        let mut driver = Driver::with_programs(vec![
            program("first", "op\tgoto\t2\nop\tnext\nop\tend\n"),
            program("second", "op\tstop\nop\tend\n"),
        ]);
        let step = driver.run(0);
        assert_eq!(step.tick, 3, "the second program starts on the first one's tick");
        assert!(!step.playing, "the second program's stop is the entry's answer");
        assert_eq!(step.programs, 2);
        assert!(driver.refused().is_none(), "nothing was refused");
    }
}
