//! What the runs measured, as tables in Markdown.

use std::fmt::Write;

/// What one run of `gigasift scan` measured.
#[derive(Clone, PartialEq, Debug)]
pub struct Run {
    /// From the start until the tree was ready in memory, saving aside.
    pub scan_seconds: f64,
    pub load_seconds: Option<f64>,
    pub refresh_seconds: Option<f64>,
    pub save_seconds: Option<f64>,
    pub process_seconds: f64,
    pub peak_memory: u64,
    pub entries: u64,
    pub tree_bytes: u64,
    /// The share of the space in use that no entry accounts for.
    pub unattributed: f64,
}

/// One run of each kind.
#[derive(Clone, PartialEq, Debug)]
pub struct Round {
    pub read_seconds: f64,
    pub read_bytes: u64,
    pub read_peak_memory: u64,
    pub full: Run,
    pub unchanged: Run,
    pub changed: Run,
    /// The size of the saved scan.
    pub saved_bytes: u64,
}

struct Spread {
    median: f64,
    min: f64,
    max: f64,
}

impl Spread {
    /// `None` if there are no values.
    fn of(values: &[f64]) -> Option<Self> {
        let mut sorted = values.to_vec();
        sorted.sort_by(f64::total_cmp);
        let (&min, &max) = (sorted.first()?, sorted.last()?);
        let middle = sorted.len() / 2;
        let median = match sorted.len() % 2 {
            0 => (sorted[middle - 1] + sorted[middle]) / 2.0,
            _ => sorted[middle],
        };
        Some(Self { median, min, max })
    }
}

type Value = fn(&Round) -> Option<f64>;

/// The results. The first round is shown apart from the others, which the medians are of.
pub fn tables(rounds: &[Round]) -> String {
    let Some((first, rest)) = rounds.split_first() else {
        return String::new();
    };
    // With a single round there is nothing else to take the medians of.
    let rest = if rest.is_empty() { rounds } else { rest };
    let median = |value: Value| {
        let values: Vec<f64> = rest.iter().filter_map(value).collect();
        Spread::of(&values).map_or(0.0, |spread| spread.median)
    };

    let mut out = String::from(
        "| Run | Measure | Median | Min | Max | First round |\n\
         |---|---|---|---|---|---|\n",
    );
    const MIB: f64 = (1 << 20) as f64;
    let (seconds, memory) = (2, 0);
    let rows: [(&str, &str, usize, Value); 16] = [
        ("Read of the file table", "time (s)", seconds, |r| {
            Some(r.read_seconds)
        }),
        ("Read of the file table", "peak memory (MiB)", memory, |r| {
            Some(r.read_peak_memory as f64 / MIB)
        }),
        ("Full scan", "scan (s)", seconds, |r| {
            Some(r.full.scan_seconds)
        }),
        ("Full scan", "save (s)", seconds, |r| r.full.save_seconds),
        ("Full scan", "whole process (s)", seconds, |r| {
            Some(r.full.process_seconds)
        }),
        ("Full scan", "peak memory (MiB)", memory, |r| {
            Some(r.full.peak_memory as f64 / MIB)
        }),
        ("Reopen, nothing changed", "load (s)", seconds, |r| {
            r.unchanged.load_seconds
        }),
        ("Reopen, nothing changed", "refresh (s)", seconds, |r| {
            r.unchanged.refresh_seconds
        }),
        ("Reopen, nothing changed", "until ready (s)", seconds, |r| {
            Some(r.unchanged.scan_seconds)
        }),
        (
            "Reopen, nothing changed",
            "whole process (s)",
            seconds,
            |r| Some(r.unchanged.process_seconds),
        ),
        (
            "Reopen, nothing changed",
            "peak memory (MiB)",
            memory,
            |r| Some(r.unchanged.peak_memory as f64 / MIB),
        ),
        ("Reopen after 10,000 files", "load (s)", seconds, |r| {
            r.changed.load_seconds
        }),
        ("Reopen after 10,000 files", "refresh (s)", seconds, |r| {
            r.changed.refresh_seconds
        }),
        (
            "Reopen after 10,000 files",
            "until ready (s)",
            seconds,
            |r| Some(r.changed.scan_seconds),
        ),
        (
            "Reopen after 10,000 files",
            "whole process (s)",
            seconds,
            |r| Some(r.changed.process_seconds),
        ),
        (
            "Reopen after 10,000 files",
            "peak memory (MiB)",
            memory,
            |r| Some(r.changed.peak_memory as f64 / MIB),
        ),
    ];
    for (run, measure, decimals, value) in rows {
        let values: Vec<f64> = rest.iter().filter_map(value).collect();
        let number = |value: Option<f64>| {
            value.map_or_else(|| "-".to_string(), |value| format!("{value:.decimals$}"))
        };
        let spread = Spread::of(&values);
        let spread = spread.as_ref();
        let _ = writeln!(
            out,
            "| {run} | {measure} | {} | {} | {} | {} |",
            number(spread.map(|s| s.median)),
            number(spread.map(|s| s.min)),
            number(spread.map(|s| s.max)),
            number(value(first)),
        );
    }

    let entries = median(|r| Some(r.full.entries as f64));
    let per_entry = median(|r| Some(r.full.tree_bytes as f64 / r.full.entries.max(1) as f64));
    let unattributed = median(|r| Some(r.full.unattributed * 100.0));
    let _ = write!(
        out,
        "\n| Figure | Median |\n|---|---|\n\
         | Entries | {entries:.0} |\n\
         | File table read (MiB) | {:.0} |\n\
         | Saved scan (MiB) | {:.0} |\n\
         | Tree bytes per entry | {per_entry:.1} |\n\
         | Unattributed share of the volume | {unattributed:.2}% |\n",
        median(|r| Some(r.read_bytes as f64 / MIB)),
        median(|r| Some(r.saved_bytes as f64 / MIB)),
    );

    let full = median(|r| Some(r.full.scan_seconds));
    let against_read = full / median(|r| Some(r.read_seconds));
    let unchanged = median(|r| Some(r.unchanged.scan_seconds));
    let changed = median(|r| Some(r.changed.scan_seconds));
    let two = |value: f64| format!("{value:.2}");
    let goals = [
        ("Full scan (s)", "10", two(full), full <= 10.0),
        (
            "Full scan against the read alone",
            "1.20",
            two(against_read),
            against_read <= 1.2,
        ),
        (
            "Reopen, nothing changed (s)",
            "1",
            two(unchanged),
            unchanged <= 1.0,
        ),
        (
            "Reopen after 10,000 files (s)",
            "1",
            two(changed),
            changed <= 1.0,
        ),
        (
            "Tree bytes per entry",
            "120",
            format!("{per_entry:.1}"),
            per_entry <= 120.0,
        ),
        (
            "Unattributed share",
            "1%",
            format!("{unattributed:.2}%"),
            // Below zero the tree counts more than there is.
            (0.0..=1.0).contains(&unattributed),
        ),
    ];
    out.push_str("\n| Goal | Limit | Median | Met |\n|---|---|---|---|\n");
    for (goal, limit, measured, met) in goals {
        let met = if met { "yes" } else { "no" };
        let _ = writeln!(out, "| {goal} | at most {limit} | {measured} | {met} |");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_median_is_the_middle_value() {
        for (values, median, min, max) in [
            (&[3.0][..], 3.0, 3.0, 3.0),
            (&[5.0, 1.0, 4.0, 2.0, 9.0], 4.0, 1.0, 9.0),
            (&[4.0, 1.0, 3.0, 2.0], 2.5, 1.0, 4.0),
        ] {
            let spread = Spread::of(values).unwrap();
            assert_eq!(
                (spread.median, spread.min, spread.max),
                (median, min, max),
                "{values:?}"
            );
        }
        assert!(Spread::of(&[]).is_none());
    }

    /// A round whose times are all `factor` times those of the round with factor 1.
    fn round(factor: f64) -> Round {
        let run = |scan: f64| Run {
            scan_seconds: scan * factor,
            load_seconds: None,
            refresh_seconds: None,
            save_seconds: None,
            process_seconds: (scan + 1.0) * factor,
            peak_memory: 100 << 20,
            entries: 2000,
            tree_bytes: 200_000,
            unattributed: 0.005,
        };
        let reopened = |scan: f64| Run {
            load_seconds: Some(0.25 * factor),
            refresh_seconds: Some(0.5 * factor),
            ..run(scan)
        };
        Round {
            read_seconds: 4.0 * factor,
            read_bytes: 3 << 30,
            read_peak_memory: 64 << 20,
            full: Run {
                save_seconds: Some(1.5 * factor),
                ..run(6.0)
            },
            unchanged: reopened(0.75),
            changed: reopened(1.25),
            saved_bytes: 150 << 20,
        }
    }

    #[test]
    fn the_first_round_is_apart_from_the_median_and_its_range() {
        let rounds = [round(10.0), round(1.0), round(3.0), round(2.0)];

        let text = tables(&rounds);

        for line in [
            "| Run | Measure | Median | Min | Max | First round |",
            "| Read of the file table | time (s) | 8.00 | 4.00 | 12.00 | 40.00 |",
            "| Read of the file table | peak memory (MiB) | 64 | 64 | 64 | 64 |",
            "| Full scan | scan (s) | 12.00 | 6.00 | 18.00 | 60.00 |",
            "| Full scan | save (s) | 3.00 | 1.50 | 4.50 | 15.00 |",
            "| Full scan | whole process (s) | 14.00 | 7.00 | 21.00 | 70.00 |",
            "| Reopen, nothing changed | load (s) | 0.50 | 0.25 | 0.75 | 2.50 |",
            "| Reopen, nothing changed | refresh (s) | 1.00 | 0.50 | 1.50 | 5.00 |",
            "| Reopen, nothing changed | until ready (s) | 1.50 | 0.75 | 2.25 | 7.50 |",
            "| Reopen after 10,000 files | until ready (s) | 2.50 | 1.25 | 3.75 | 12.50 |",
            "| Entries | 2000 |",
            "| File table read (MiB) | 3072 |",
            "| Saved scan (MiB) | 150 |",
            "| Tree bytes per entry | 100.0 |",
            "| Unattributed share of the volume | 0.50% |",
        ] {
            assert!(text.lines().any(|l| l == line), "{line}\n{text}");
        }
    }

    #[test]
    fn every_goal_says_whether_it_is_met() {
        let rounds = [round(1.0), round(1.0)];

        let text = tables(&rounds);

        for line in [
            "| Full scan (s) | at most 10 | 6.00 | yes |",
            "| Full scan against the read alone | at most 1.20 | 1.50 | no |",
            "| Reopen, nothing changed (s) | at most 1 | 0.75 | yes |",
            "| Reopen after 10,000 files (s) | at most 1 | 1.25 | no |",
            "| Tree bytes per entry | at most 120 | 100.0 | yes |",
            "| Unattributed share | at most 1% | 0.50% | yes |",
        ] {
            assert!(text.lines().any(|l| l == line), "{line}\n{text}");
        }
    }

    #[test]
    fn a_tree_that_counts_more_than_the_volume_uses_misses_the_goal() {
        let mut round = round(1.0);
        round.full.unattributed = -0.5;

        let text = tables(&[round.clone(), round]);

        for line in [
            "| Unattributed share of the volume | -50.00% |",
            "| Unattributed share | at most 1% | -50.00% | no |",
        ] {
            assert!(text.lines().any(|l| l == line), "{line}\n{text}");
        }
    }

    #[test]
    fn a_goal_is_met_at_its_limit() {
        let mut round = round(1.0);
        round.full.scan_seconds = 10.0;
        round.full.tree_bytes = 240_000;
        round.full.unattributed = 0.01;

        let text = tables(&[round.clone(), round]);

        for line in [
            "| Full scan (s) | at most 10 | 10.00 | yes |",
            "| Tree bytes per entry | at most 120 | 120.0 | yes |",
            "| Unattributed share | at most 1% | 1.00% | yes |",
        ] {
            assert!(text.lines().any(|l| l == line), "{line}\n{text}");
        }
    }
}
