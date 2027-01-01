#![allow(dead_code)]

mod support;

use gigasift_app::{CheckState, Command, Event, SelectionSummary, Viewport};
use gigasift_core::{
    record::{Flags, Link, Record},
    tree::TreeBuilder,
};
use support::{Harness, Refresh, opened, target, tree};

#[test]
fn checking_a_parent_absorbs_its_child_without_walking_the_tree() {
    let mut entries: Vec<(u64, u64, &[u8], bool, u64)> = vec![
        (2, 1, b"drafts", true, 0),
        (3, 2, b"child", false, 4096),
        (4, 2, b"sibling", false, 4096),
        (5, 1, b"other", false, 24576),
    ];
    entries.extend((6..300_004).map(|id| (id, 2, b"empty".as_slice(), false, 0)));
    let mut h = Harness::new();
    let choice = target(1);
    h.open(&choice)
        .1
        .send(Ok(opened(choice, tree(&entries), false)))
        .unwrap();
    assert_eq!(h.ready().scan.unwrap().allocated, 32768);
    let parent = h.row("drafts").key;
    h.submit(Command::Viewport(Viewport { first: 0, limit: 4 }));
    h.submit(Command::SetOpen {
        row: parent,
        open: true,
    });
    h.until(|event| matches!(event, Event::Page { page, .. } if page.total == 300_002));
    let child = h.row("child").key;

    h.submit(Command::ToggleChecked {
        row: child,
        make_current: false,
    });
    let view =
        h.until(|event| matches!(event, Event::Page { selection, .. } if selection.count == 1));
    assert_eq!(
        view.selection,
        SelectionSummary {
            count: 1,
            allocated: 4096,
            share: Some(1250)
        }
    );
    assert_eq!(h.row("drafts").check, CheckState::Mixed);
    h.formatted.store(0, std::sync::atomic::Ordering::Relaxed);

    h.submit(Command::ToggleChecked {
        row: parent,
        make_current: true,
    });
    let view = h.until(
        |event| matches!(event, Event::Page { selection, .. } if selection.allocated == 8192),
    );
    assert_eq!(
        view.selection,
        SelectionSummary {
            count: 1,
            allocated: 8192,
            share: Some(2500)
        }
    );
    assert_eq!(h.row("drafts").check, CheckState::Checked);
    assert_eq!(view.current, Some(parent));
    assert!(matches!(h.row("child").check, CheckState::Covered(_)));
    assert_eq!(h.formatted.load(std::sync::atomic::Ordering::Relaxed), 4);

    h.submit(Command::ToggleChecked {
        row: child,
        make_current: true,
    });
    let covered = h.event();
    assert_eq!(
        covered.event,
        Event::Covered("Included in drafts. Uncheck drafts to select individual items.".into())
    );
    assert_eq!(h.app.view().selection, view.selection);
    assert_eq!(h.app.view().current, Some(parent));
    h.submit(Command::ToggleChecked {
        row: parent,
        make_current: false,
    });
    h.until(|event| matches!(event, Event::Page { selection, .. } if selection.count == 0));
    assert_eq!(h.row("child").check, CheckState::Empty);
}

#[test]
fn linked_names_contribute_only_their_attributed_space() {
    let mut builder = TreeBuilder::new(1, b"root");
    builder.add(&Record {
        file_id: 2,
        links: &[
            Link {
                parent_id: 1,
                name: b"one",
            },
            Link {
                parent_id: 1,
                name: b"two",
            },
        ],
        flags: Flags::default(),
        allocated: 4096,
        logical: 4096,
        modified: 0,
    });
    let mut h = Harness::new();
    let choice = target(1);
    h.open(&choice)
        .1
        .send(Ok(opened(choice, builder.finish(), false)))
        .unwrap();
    let before = h.ready().page.unwrap();
    let (main, other) = (&before.rows[0], &before.rows[1]);
    assert_eq!((main.allocated, other.allocated), (4096, 0));
    h.submit(Command::ToggleChecked {
        row: other.key,
        make_current: false,
    });
    let view =
        h.until(|event| matches!(event, Event::Page { selection, .. } if selection.count == 1));
    assert_eq!(view.selection.allocated, 0);
    h.submit(Command::ToggleChecked {
        row: main.key,
        make_current: false,
    });
    let view =
        h.until(|event| matches!(event, Event::Page { selection, .. } if selection.count == 2));
    assert_eq!(view.selection.allocated, 4096);
    h.submit(Command::ClearSelection {
        generation: before.generation - 1,
    });
    h.submit(Command::ListVolumes);
    assert_eq!(
        h.until(|event| matches!(event, Event::Volumes { .. }))
            .selection
            .count,
        2
    );
    h.submit(Command::ClearSelection {
        generation: before.generation,
    });
    let view =
        h.until(|event| matches!(event, Event::Page { selection, .. } if selection.count == 0));
    assert!(
        view.page
            .unwrap()
            .rows
            .iter()
            .all(|row| row.check == CheckState::Empty)
    );
}

#[test]
fn refresh_clears_checks_and_uses_only_the_current_generation() {
    let mut h = Harness::new();
    let choice = target(1);
    h.open(&choice)
        .1
        .send(Ok(opened(choice, support::pair(), false)))
        .unwrap();
    h.ready();
    let row = h.row("a").key;
    h.submit(Command::ToggleChecked {
        row,
        make_current: false,
    });
    h.until(|event| matches!(event, Event::Page { selection, .. } if selection.count == 1));
    let (_, finish) = h.refresh();
    assert_eq!(h.app.view().selection.count, 0);
    finish.send(Refresh::Fail).unwrap();
    assert!(
        h.until(|event| matches!(event, Event::Failed { .. }))
            .previous
    );
    assert_eq!(h.row("a").check, CheckState::Unavailable);
    h.submit(Command::ToggleChecked {
        row,
        make_current: false,
    });
    let (_, finish) = h.refresh();
    finish.send(Refresh::Keep).unwrap();
    assert_eq!(h.ready().selection.count, 0);
    let fresh = h.row("a");
    assert_eq!(fresh.check, CheckState::Empty);
    assert_ne!(fresh.key, row);
    h.submit(Command::ToggleChecked {
        row,
        make_current: false,
    });
    h.submit(Command::ToggleChecked {
        row: fresh.key,
        make_current: false,
    });
    assert_eq!(
        h.until(|event| matches!(event, Event::Page { .. }))
            .selection
            .count,
        1
    );
}
