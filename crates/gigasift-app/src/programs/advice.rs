//! Which programs are worth a look because they are large and were not used for long.

use super::{Program, ProgramKind, Space};

/// From where on a program is pointed out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LittleUse {
    pub bytes: u64,
    /// Since the last use.
    pub days: u32,
}

impl Default for LittleUse {
    fn default() -> Self {
        Self {
            bytes: 500 << 20,
            days: 90,
        }
    }
}

/// Only with a last use that is known: the system keeps no trace of many programs that are used.
pub fn little_used(program: &Program, space: Space, from: LittleUse, now: i64) -> bool {
    let long_ago = now.saturating_sub(i64::from(from.days) * 86_400);
    program.kind != ProgramKind::Component
        && space.bytes().is_some_and(|bytes| bytes >= from.bytes)
        && program.last_used.is_some_and(|used| used <= long_ago)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::programs::tests::program;

    const DAY: i64 = 86_400;
    const MIB: u64 = 1 << 20;

    #[test]
    fn only_a_large_program_with_an_old_known_use_is_pointed_out() {
        let now = 1000 * DAY;
        let used = |days: i64| Program {
            last_used: Some(now - days * DAY),
            ..program("Kite")
        };
        let is = |program: &Program, space| little_used(program, space, LittleUse::default(), now);

        assert!(is(&used(90), Space::Measured(500 * MIB)));
        assert!(is(&used(90), Space::Declared(500 * MIB)));
        assert!(!is(&used(89), Space::Measured(500 * MIB)));
        assert!(!is(&used(90), Space::Measured(500 * MIB - 1)));
        assert!(!is(&used(90), Space::Unknown));
        assert!(!is(&program("Kite"), Space::Measured(500 * MIB)));
        let component = Program {
            kind: ProgramKind::Component,
            ..used(900)
        };
        assert!(!is(&component, Space::Measured(500 * MIB)));
    }

    #[test]
    fn both_limits_can_be_changed() {
        let used = Program {
            last_used: Some(0),
            ..program("Kite")
        };
        let from = LittleUse { bytes: 1, days: 2 };
        assert!(little_used(&used, Space::Measured(1), from, 2 * DAY));
        assert!(!little_used(&used, Space::Measured(1), from, 2 * DAY - 1));
    }
}
