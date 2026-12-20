//! Jobs of a maker's program that Lumen does itself (D116).
//!
//! Some kernel drivers come with a small program of the maker's that hands them something once: a chip to
//! start, a firmware file's name, a calibration. Where the kernel side is open, Lumen does that job in a few
//! lines of its own and the maker's program is not started. Every such job is one [`StandIn`]: the device the
//! maker's program serves (by which the program is told, from the vendor's own policy), what kind of service
//! it is, and the function that does the job. The supervisor runs them all the same way: the maker's program
//! is held, the job runs on a thread once the kernel has the device, and the program is started after all if
//! the job could not be done. So a stand-in can only ever make a phone better, never leave it without.

/// One job Lumen does in place of a maker's program.
pub struct StandIn {
    /// What is done, for the log.
    pub what: &'static str,
    /// The device node the maker's program serves: the service the vendor's policy lets write it is that program.
    pub node: &'static str,
    /// The maker's program: a one-shot, or a daemon that stays.
    pub kind: Kind,
    /// The stand-in (its place in the table) that must have been done by Lumen before this one: the device of
    /// this one exists only then.
    pub after: Option<usize>,
    /// Does the job. Runs on a thread of its own: no call into a maker's driver is made on init's loop.
    pub run: fn(&Job) -> Result<Done, String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    OneShot,
    Daemon,
}

/// What a job is given.
pub struct Job {
    /// The command line of the maker's program in the vendor's script (it may carry a setting of the job).
    pub argv: Vec<String>,
    /// Called once the job serves the kernel from now on, where it has such a point: the driver's clients need
    /// not wait for its end.
    pub listening: Box<dyn Fn() + Send>,
}

/// A job done.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Done {
    /// What was done, for the log.
    pub said: String,
    /// What the maker's program would have reported: properties, set as it would set them.
    pub reports: Vec<(String, String)>,
}

/// Where one stand-in is this boot.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct State {
    /// The maker's programs held for it.
    pub held: Vec<String>,
    pub stage: Step,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Not begun (programs may be held, waiting for the device or for the stand-in before it).
    #[default]
    Waiting,
    Running,
    /// Running, and serving the kernel already.
    Listening,
    Done,
    /// Could not be done: the maker's programs run, now and when asked for later.
    Failed,
}

impl State {
    /// Whether the boot's later steps wait for this stand-in: programs are held and it does not serve yet.
    pub fn holds_boot(&self) -> bool {
        !self.held.is_empty() && matches!(self.stage, Step::Waiting | Step::Running)
    }
}

/// What to do with a stand-in that has programs held and has not begun.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    /// Its device is on its way, or the stand-in before it still runs.
    Wait,
    Run,
    /// It cannot be done; why.
    GiveUp(String),
}

/// Decides for a waiting stand-in: `before` is the stage of the one it comes after, `node` and `announced`
/// whether its device node is there and whether the kernel has announced the device.
pub fn next(before: Option<Step>, node: bool, announced: bool) -> Next {
    match before {
        Some(Step::Failed) => return Next::GiveUp("the step before it was not done by Lumen".into()),
        Some(Step::Waiting | Step::Running) => return Next::Wait,
        Some(Step::Listening | Step::Done) | None => {}
    }
    match (node, announced) {
        (true, _) => Next::Run,
        // The node is made when init's loop reaches the kernel's event.
        (false, true) => Next::Wait,
        (false, false) => Next::GiveUp("the kernel has no such device".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stand_in_runs_only_when_its_device_is_there_and_the_one_before_it_was_done() {
        assert_eq!(next(None, true, true), Next::Run);
        assert_eq!(next(None, false, true), Next::Wait);
        assert!(matches!(next(None, false, false), Next::GiveUp(_)));
        assert_eq!(next(Some(Step::Running), true, true), Next::Wait);
        assert_eq!(next(Some(Step::Waiting), false, false), Next::Wait);
        assert_eq!(next(Some(Step::Done), true, true), Next::Run);
        assert_eq!(next(Some(Step::Listening), false, true), Next::Wait);
        assert!(matches!(next(Some(Step::Done), false, false), Next::GiveUp(_)));
        assert!(matches!(next(Some(Step::Failed), true, true), Next::GiveUp(_)));
    }

    #[test]
    fn the_boot_waits_only_while_programs_are_held_and_nothing_serves() {
        let at = |held: &[&str], stage| State { held: held.iter().map(|s| s.to_string()).collect(), stage };
        assert!(at(&["loader"], Step::Waiting).holds_boot());
        assert!(at(&["loader"], Step::Running).holds_boot());
        assert!(!at(&["feeder"], Step::Listening).holds_boot());
        assert!(!at(&[], Step::Waiting).holds_boot());
        assert!(!at(&["x"], Step::Failed).holds_boot());
    }
}
