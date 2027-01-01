//! The rows of the page of the programs. All of them: even a full PC has a few hundred.

use super::{ListedProgram, LittleUse, ProgramKind, ProgramOrder, compare_programs, little_used};

/// What of the programs is shown, and how.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProgramsFilter {
    pub order: ProgramOrder,
    /// Searched for in the name and in the publisher.
    pub query: String,
    pub components: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgramRow {
    /// Before those that are worth a look, if there are any.
    LittleUsed {
        count: u32,
        /// Of those whose space is known.
        bytes: u64,
    },
    /// Before the others, if there is a group above them.
    Others { count: u32 },
    /// By its place in the list that the rows were made of.
    Program(u32),
}

pub fn program_rows(
    programs: &[ListedProgram],
    filter: &ProgramsFilter,
    from: LittleUse,
    now: i64,
) -> Vec<ProgramRow> {
    let query = filter.query.trim().to_lowercase();
    let has = |text: &str| text.to_lowercase().contains(&query);
    let mut shown: Vec<_> = (0..)
        .zip(programs)
        .filter(|(_, listed)| {
            let program = &listed.program;
            (filter.components || program.kind != ProgramKind::Component)
                && (has(&program.name) || program.publisher.as_deref().is_some_and(has))
        })
        .collect();
    shown.sort_by(|(_, a), (_, b)| compare_programs(a, b, filter.order));
    let (little, others): (Vec<_>, Vec<_>) = shown
        .into_iter()
        .partition(|(_, listed)| little_used(&listed.program, listed.space, from, now));
    let mut rows = Vec::with_capacity(little.len() + others.len() + 2);
    if !little.is_empty() {
        let bytes = little.iter().filter_map(|(_, listed)| listed.space.bytes());
        rows.push(ProgramRow::LittleUsed {
            count: little.len() as u32,
            bytes: bytes.fold(0, u64::saturating_add),
        });
        rows.extend(little.iter().map(|(index, _)| ProgramRow::Program(*index)));
        if !others.is_empty() {
            let count = others.len() as u32;
            rows.push(ProgramRow::Others { count });
        }
    }
    rows.extend(others.iter().map(|(index, _)| ProgramRow::Program(*index)));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::programs::tests::program;
    use crate::programs::{Program, ProgramColumn, Space};

    const NOW: i64 = 1000 * 86_400;
    const GIB: u64 = 1 << 30;

    fn listed(name: &str, publisher: &str, space: Space, last_used: Option<i64>) -> ListedProgram {
        let program = Program {
            publisher: Some(publisher.into()),
            last_used,
            ..program(name)
        };
        ListedProgram::new(program, space)
    }

    fn sample() -> Vec<ListedProgram> {
        let mut library = listed("Runtime", "Kite Works", Space::Measured(9 * GIB), Some(0));
        library.program.kind = ProgramKind::Component;
        vec![
            listed("Harbour", "North Pier", Space::Measured(8 * GIB), None),
            listed("Viewer", "Kite Works", Space::Measured(2 * GIB), Some(0)),
            library,
            listed("Atelier", "Kite Works", Space::Declared(3 * GIB), Some(0)),
            listed("Weather", "Ärland", Space::Unknown, Some(NOW)),
        ]
    }

    fn rows(filter: ProgramsFilter) -> Vec<ProgramRow> {
        program_rows(&sample(), &filter, LittleUse::default(), NOW)
    }

    #[test]
    fn those_worth_a_look_come_first_each_group_in_order() {
        use ProgramRow::{LittleUsed, Others, Program};
        assert_eq!(
            rows(ProgramsFilter::default()),
            [
                LittleUsed {
                    count: 2,
                    bytes: 5 * GIB
                },
                Program(3),
                Program(1),
                Others { count: 2 },
                Program(0),
                Program(4),
            ]
        );
        let order = ProgramOrder {
            column: ProgramColumn::Name,
            descending: true,
        };
        let by_name = rows(ProgramsFilter {
            order,
            ..ProgramsFilter::default()
        });
        assert_eq!(by_name[1..3], [Program(1), Program(3)]);
        assert_eq!(by_name[4..], [Program(4), Program(0)]);
    }

    #[test]
    fn the_query_looks_at_names_and_publishers() {
        let find = |query: &str| {
            rows(ProgramsFilter {
                query: query.into(),
                ..ProgramsFilter::default()
            })
        };
        assert_eq!(find(" HARB "), [ProgramRow::Program(0)]);
        assert_eq!(find("ärl"), [ProgramRow::Program(4)]);
        // Without others there is no heading for them.
        assert_eq!(find("kite").len(), 3);
        assert!(find("nothing").is_empty());
    }

    #[test]
    fn components_are_shown_on_request_and_never_pointed_out() {
        let all = rows(ProgramsFilter {
            components: true,
            ..ProgramsFilter::default()
        });
        assert_eq!(all[3], ProgramRow::Others { count: 3 });
        assert_eq!(all[4], ProgramRow::Program(2));
    }
}
