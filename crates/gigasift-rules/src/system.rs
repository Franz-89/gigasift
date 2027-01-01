//! Large files of the system and virtual disks. They are only explained: each
//! needs a tool of its own, and deleting it by hand breaks something.

use std::ops::Range;

use gigasift_core::record::Flags;
use gigasift_core::tree::NodeId;

use crate::engine::{Group, Run};
use crate::pattern::matches;
use crate::rules::matching;
use crate::types::PlaceKind::{LocalData, OtherProfile, RecycleBin, Windows};
use crate::types::{Action, Level, RuleId};

const DISK: &str = "*.vhdx|*.vhd|*.vmdk|*.vdi|*.qcow2";

fn explain(run: &mut Run<'_>, rule: RuleId, node: NodeId) {
    if let Some(candidate) = run.explained(node) {
        let group = Group::new(rule, Level::Info, Action::Explain);
        run.propose(group, candidate);
    }
}

pub(crate) fn system_files(run: &mut Run<'_>) {
    let windows = run.places(Windows);
    // Without Windows on the volume, only a page file is surely the system's.
    let installed = !windows.is_empty();
    let root: Vec<NodeId> = run.tree.children(run.tree.root()).collect();
    for node in root {
        let name = run.tree.name(node);
        let folder = run.tree.flags(node).contains(Flags::DIRECTORY);
        let memory = matches("pagefile.sys", name) || (installed && matches("swapfile.sys", name));
        let old_windows = folder && matches("Windows.old", name);
        let rule = if memory && !folder {
            Some(RuleId::VirtualMemory)
        } else if installed && !folder && matches("hiberfil.sys", name) {
            Some(RuleId::Hibernation)
        } else if installed && old_windows {
            Some(RuleId::PreviousWindows)
        } else {
            None
        };
        if let Some(rule) = rule {
            explain(run, rule, node);
        }
        // Explained or not, the old installation is never picked apart.
        if old_windows {
            run.reserve(node);
        }
    }
    for (rule, path) in [
        (RuleId::WindowsComponents, "WinSxS"),
        (RuleId::WindowsUpdates, r"SoftwareDistribution\Download"),
    ] {
        for node in matching(run, &windows, path) {
            explain(run, rule, node);
        }
    }
}

pub(crate) fn virtual_disks(run: &mut Run<'_>) {
    let data = run.places(LocalData);
    let below = |run: &Run<'_>, path| -> Vec<Range<u32>> {
        let folders = matching(run, &data, path);
        folders.into_iter().map(|n| run.span(n)).collect()
    };
    let docker = below(run, "Docker");
    let wsl = below(run, "wsl");
    let distributions = below(run, r"Packages\*\LocalState\ext4.vhdx");
    let holds = |spans: &[Range<u32>], at: u32| spans.iter().any(|s| s.contains(&at));

    for node in run.nodes() {
        if run.tree.flags(node).contains(Flags::DIRECTORY)
            || !matches(DISK, run.tree.name(node))
            || matches!(run.zone(node), Some(OtherProfile | RecycleBin))
        {
            continue;
        }
        let Some(candidate) = run.explained(node) else {
            continue;
        };
        if candidate.bytes < run.facts.thresholds.virtual_disk_bytes {
            continue;
        }
        let at = run.span(node).start;
        let app = if holds(&docker, at) {
            Some("Docker")
        } else if holds(&wsl, at) || holds(&distributions, at) {
            Some("WSL")
        } else {
            None
        };
        let mut group = Group::new(RuleId::VirtualDisk, Level::Info, Action::Explain);
        group.app = app;
        group.apart = true;
        run.propose(group, candidate);
    }
}
