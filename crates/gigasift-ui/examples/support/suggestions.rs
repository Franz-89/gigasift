//! Invented suggestions of every level, on invented items.

use std::{
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use gigasift_app::{
    host::{HostError, OpenedScan},
    settings::Limits,
    suggest::{Suggester, SuggestionFacts},
};
use gigasift_core::{
    record::{Flags, Link, Record},
    scan::Progress,
    tree::{NodeId, Tree, TreeBuilder},
};
use gigasift_rules::{Action, Answer, Evidence, Level, Outcome, Question, RuleId, Suggestion};

const FOLDER: u64 = 2_000_000;
const MODULES: u64 = FOLDER + 12;
const PROJECT: u64 = FOLDER + 11;
const MIB: u64 = 1 << 20;

/// The id, the folder, the name and the size. Those without a size are folders.
const ITEMS: [(u64, u64, &str, u64); 18] = [
    (FOLDER, 1, "Suggestion samples", 0),
    (FOLDER + 1, FOLDER, "Kite draft.tmp", 310 * MIB),
    (FOLDER + 2, FOLDER, "Lantern export.tmp", 120 * MIB),
    (FOLDER + 3, FOLDER, "Unpacked preview.tmp", 45 * MIB),
    (FOLDER + 4, FOLDER, "Paper Browser cache", 0),
    (FOLDER + 5, FOLDER + 4, "Pages", 860 * MIB),
    (FOLDER + 6, FOLDER, "Render in doubt.tmp", 95 * MIB),
    (FOLDER + 7, FOLDER, "Poster fonts.iso", 2300 * MIB),
    (FOLDER + 8, FOLDER, "Kite sounds.7z", 640 * MIB),
    (FOLDER + 9, FOLDER, "Finished exhibition", 0),
    (FOLDER + 10, FOLDER + 9, "Wall texts.bmp", 1900 * MIB),
    (PROJECT, FOLDER, "Ticket desk project", 0),
    (MODULES, PROJECT, "node_modules", 0),
    (FOLDER + 13, MODULES, "Packages", 720 * MIB),
    (FOLDER + 14, PROJECT, "Posters.psd", 1100 * MIB),
    (FOLDER + 15, FOLDER, "Long rehearsal.mov", 7100 * MIB),
    (FOLDER + 16, FOLDER, "Simulated Recycle Bin", 3200 * MIB),
    (FOLDER + 17, FOLDER, "Simulated hiberfil.sys", 6400 * MIB),
];

pub fn add_items(builder: &mut TreeBuilder) {
    for (file_id, parent_id, name, size) in ITEMS {
        builder.add(&Record {
            file_id,
            links: &[Link {
                parent_id,
                name: name.as_bytes(),
            }],
            logical: size,
            allocated: size,
            modified: 1_589_448_600,
            flags: if size == 0 {
                Flags::DIRECTORY
            } else {
                Flags::default()
            },
        });
    }
}

/// Takes `step` for each question, so that a search can be watched and stopped.
pub struct Demo {
    pub step: Duration,
}

impl Suggester for Demo {
    fn facts(
        &self,
        _: &OpenedScan,
        limits: Limits,
        stop: Arc<Progress>,
    ) -> Result<Box<dyn SuggestionFacts>, HostError> {
        let step = self.step;
        Ok(Box::new(DemoFacts { step, stop, limits }))
    }
}

struct DemoFacts {
    step: Duration,
    stop: Arc<Progress>,
    limits: Limits,
}

impl DemoFacts {
    fn wait(&self) {
        let end = Instant::now() + self.step;
        while Instant::now() < end && !self.stop.is_cancelled() {
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn suggestion(
    tree: &Tree,
    (rule, level, action): (RuleId, Level, Action),
    app: Option<&'static str>,
    ids: &[u64],
) -> Option<Suggestion> {
    let nodes: Vec<_> = ids.iter().flat_map(|&id| tree.nodes_of(id)).collect();
    let bytes: u64 = nodes.iter().map(|&node| tree.totals(node).allocated).sum();
    let zip = action == Action::Zip;
    let after = if zip && ids.contains(&PROJECT) {
        tree.nodes_of(MODULES).to_vec()
    } else {
        Vec::new()
    };
    (!nodes.is_empty()).then(|| Suggestion {
        rule,
        level,
        action,
        nodes,
        bytes: if zip { bytes / 2 } else { bytes },
        after,
        evidence: Evidence {
            app,
            days_still: Some(460),
            use_unchecked: rule == RuleId::TempFiles && level == Level::Review,
        },
        synced: rule == RuleId::LargeFiles,
    })
}

impl SuggestionFacts for DemoFacts {
    fn cloud_drive(&self) -> bool {
        false
    }

    fn whole_volume(&self) -> bool {
        true
    }

    fn suggest(&self, tree: &Tree, answers: &[Answer]) -> Outcome {
        use Action::{Choose, Delete, EmptyRecycleBin, Explain, Zip};
        use Level::{Info, Review, Safe};
        let asked: Vec<_> = tree.nodes_of(FOLDER + 1).into_iter().take(1).collect();
        let used = answers
            .iter()
            .any(|answer| matches!(answer, Answer::InUse(..)));
        let zipped = answers
            .iter()
            .any(|answer| matches!(answer, Answer::ZipSaving { .. }));
        let questions = if !used {
            asked.into_iter().map(Question::InUse).collect()
        } else if !zipped {
            let folders = tree.nodes_of(FOLDER + 9).into_iter().take(1);
            folders
                .map(|folder| Question::ZipSaving {
                    folder,
                    without: Vec::new(),
                })
                .collect()
        } else {
            Vec::new()
        };
        let at = |offset: u64| FOLDER + offset;
        let suggestions = [
            suggestion(
                tree,
                (RuleId::TempFiles, Safe, Delete),
                None,
                &[at(1), at(2), at(3)],
            ),
            suggestion(
                tree,
                (RuleId::BrowserCache, Safe, Delete),
                Some("Paper Browser"),
                &[at(4)],
            ),
            suggestion(tree, (RuleId::TempFiles, Review, Delete), None, &[at(6)]),
            suggestion(
                tree,
                (RuleId::OldDownloads, Review, Delete),
                None,
                &[at(7), at(8)],
            ),
            suggestion(
                tree,
                (RuleId::RecycleBin, Review, EmptyRecycleBin),
                None,
                &[at(16)],
            ),
            suggestion(
                tree,
                (RuleId::Regenerable, Review, Delete),
                Some("Node.js"),
                &[MODULES],
            ),
            suggestion(tree, (RuleId::StillFolders, Review, Zip), None, &[at(9)]),
            suggestion(tree, (RuleId::StillFolders, Review, Zip), None, &[PROJECT]),
            suggestion(tree, (RuleId::LargeFiles, Review, Choose), None, &[at(15)]),
            suggestion(tree, (RuleId::Hibernation, Info, Explain), None, &[at(17)]),
        ];
        Outcome {
            suggestions: suggestions
                .into_iter()
                .flatten()
                .filter(|suggestion| {
                    let mut nodes = suggestion.nodes.iter();
                    !nodes.any(|node| self.limits.ignored.contains(node))
                })
                .collect(),
            questions,
        }
    }

    fn answers_in_use(&self, _: &Tree, nodes: &[NodeId], _: Instant) -> Vec<Answer> {
        self.wait();
        nodes
            .iter()
            .map(|&node| Answer::InUse(node, false))
            .collect()
    }

    fn answer(
        &self,
        _: &Tree,
        question: &Question,
        _: Option<Instant>,
        _: &Progress,
    ) -> Option<Answer> {
        self.wait();
        match question {
            Question::ZipSaving { folder, .. } => Some(Answer::ZipSaving {
                folder: *folder,
                archive_bytes: MIB,
            }),
            _ => None,
        }
    }
}
