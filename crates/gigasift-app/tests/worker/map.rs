//! The map follows the rows, and the rows follow the map.

use std::sync::Arc;

use super::support::{Harness, Refresh, opened, target, tree};
use gigasift_app::map::{MapCommand, MapPage, TileKind, Towards};
use gigasift_app::{CheckState, Command, Event, Viewport};
use gigasift_core::tree::Tree;

const MIB: u64 = 1 << 20;
const SHOW: MapCommand = MapCommand::Show {
    width: 900.0,
    height: 600.0,
};

fn sample() -> Tree {
    tree(&[
        (2, 1, b"big", true, 0),
        (3, 2, b"inner", true, 0),
        (4, 3, b"film.mkv", false, 6 * MIB),
        (5, 3, b"song.mp3", false, 2 * MIB),
        (6, 2, b"note.txt", false, 3 * MIB),
        (7, 1, b"other.zip", false, 5 * MIB),
        (8, 1, b"empty", true, 0),
    ])
}

fn ready() -> Harness {
    let mut h = Harness::new();
    let target = target(1);
    let (_, release) = h.open(&target);
    release.send(Ok(opened(target, sample(), false))).unwrap();
    h.ready();
    h
}

fn map(h: &mut Harness, command: MapCommand) -> Arc<MapPage> {
    h.submit(Command::Map(command));
    shown(h)
}

fn shown(h: &mut Harness) -> Arc<MapPage> {
    let map = h.until(|event| matches!(event, Event::Map(_))).map.unwrap();
    h.until(|event| matches!(event, Event::Page { .. }));
    map
}

fn names(map: &MapPage) -> Vec<&str> {
    map.tiles.iter().map(|tile| tile.name.as_str()).collect()
}

fn current(map: &MapPage) -> &str {
    &map.current.as_ref().unwrap().0.cells.name
}

fn key(map: &MapPage, name: &str) -> gigasift_app::RowKey {
    let tile = map.tiles.iter().find(|tile| tile.name == name);
    tile.unwrap().key.unwrap()
}

#[test]
fn the_map_shows_the_folder_of_the_current_row() {
    let mut h = ready();
    let page = map(&mut h, SHOW);
    assert_eq!(page.path, ["root"]);
    assert_eq!(names(&page), ["big", "other.zip", "inner", "note.txt"]);
    assert_eq!(current(&page), "big");
    assert_eq!(page.tiles[0].kind, TileKind::Folder);
    assert_eq!(page.next(Towards::Right), Some(1));

    let inside = map(&mut h, MapCommand::Enter(key(&page, "inner")));
    assert_eq!(inside.path, ["root", "big", "inner"]);
    assert_eq!(names(&inside), ["film.mkv", "song.mp3"]);
    assert_eq!(current(&inside), "film.mkv");
    // The rows went along.
    let view = h.app.view();
    assert_eq!(view.current, Some(key(&inside, "film.mkv")));
    assert!(h.row("big").open && h.row("inner").open);

    let above = map(&mut h, MapCommand::Up(1));
    assert_eq!((above.path.len(), current(&above)), (2, "inner"));
    let top = map(&mut h, MapCommand::Up(9));
    assert_eq!((top.path.len(), current(&top)), (1, "big"));
    let top = map(&mut h, MapCommand::Up(1));
    assert_eq!(current(&top), "big");
}

#[test]
fn a_file_or_an_empty_folder_cannot_be_entered() {
    let mut h = ready();
    let page = map(&mut h, SHOW);
    let same = map(&mut h, MapCommand::Enter(key(&page, "other.zip")));
    assert_eq!((same.path.len(), current(&same)), (1, "big"));
}

#[test]
fn what_is_current_on_the_map_may_be_one_level_below() {
    let mut h = ready();
    let page = map(&mut h, SHOW);
    let note = key(&page, "note.txt");
    let page = map(&mut h, MapCommand::Current(note));
    assert_eq!((page.path.len(), current(&page)), (1, "note.txt"));
    // A smaller map has no room for it, but it stays current.
    let page = map(
        &mut h,
        MapCommand::Show {
            width: 40.0,
            height: 30.0,
        },
    );
    assert_eq!(page.current_tile(), None);
    assert_eq!(current(&page), "note.txt");

    h.submit(Command::Map(MapCommand::Hide));
    let view = h.until(|event| matches!(event, Event::Page { .. }));
    assert_eq!(view.current, Some(note));
}

#[test]
fn the_selection_is_the_one_of_the_rows() {
    let mut h = ready();
    let page = map(&mut h, SHOW);
    let inner = key(&page, "inner");
    h.submit(Command::ToggleChecked {
        row: inner,
        make_current: true,
    });
    let page = shown(&mut h);
    assert_eq!(current(&page), "inner");
    let check = |name: &str| &page.tiles.iter().find(|t| t.name == name).unwrap().check;
    assert_eq!(*check("inner"), CheckState::Checked);
    assert_eq!(*check("big"), CheckState::Mixed);
    assert_eq!(h.app.view().selection.allocated, 8 * MIB);
    assert_eq!(h.row("inner").check, CheckState::Checked);
}

#[test]
fn what_was_found_is_shown_in_its_folder() {
    let mut h = ready();
    h.submit(Command::Search {
        query: "song".into(),
    });
    h.until(|event| matches!(event, Event::Search { state, .. } if !state.running));
    let page = map(&mut h, SHOW);
    assert_eq!(page.path, ["root", "big", "inner"]);
    assert_eq!(current(&page), "song.mp3");
}

#[test]
fn the_map_stays_where_it_is_after_a_refresh() {
    let mut h = ready();
    let page = map(&mut h, SHOW);
    let page = map(&mut h, MapCommand::Enter(key(&page, "big")));
    h.submit(Command::ToggleChecked {
        row: key(&page, "note.txt"),
        make_current: false,
    });
    shown(&mut h);
    let (_, release) = h.refresh();
    let waiting = h.app.view().map.unwrap();
    assert!((waiting.tiles.iter()).all(|tile| tile.check == CheckState::Unavailable));
    release.send(Refresh::Replace(sample())).unwrap();
    let page = shown(&mut h);
    assert_eq!(page.path, ["root", "big"]);
    assert_eq!(current(&page), "inner");
    assert_ne!(page.generation, waiting.generation);
}

#[test]
fn another_drive_closes_the_map() {
    let mut h = ready();
    map(&mut h, SHOW);
    let other = target(2);
    let (_, release) = h.open(&other);
    assert!(h.app.view().map.is_none());
    release.send(Ok(opened(other, sample(), false))).unwrap();
    assert!(h.ready().map.is_none());
    h.submit(Command::Viewport(Viewport {
        first: 0,
        limit: 10,
    }));
    let view = h.until(|event| matches!(event, Event::Page { .. }));
    assert!(view.map.is_none());
}
