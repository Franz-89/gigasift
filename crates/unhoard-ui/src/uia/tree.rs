use unhoard_app::{
    Phase, RowKey, ViewState, Viewport,
    host::VolumeKey,
    text::{Locale, TextKey, text},
};

use crate::grid::Scroll;

use crate::input::{Focus, InputIntent};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AccessBounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum AccessId {
    Root,
    Control(Focus),
    Refresh,
    Cancel,
    Retry,
    List { session: u64, drives: bool },
    Drive(VolumeKey),
    Row { session: u64, key: RowKey },
    Text(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessKind {
    Window,
    Button,
    Edit,
    Header,
    List,
    Tree,
    Drive,
    Row,
    Text,
}

#[derive(Clone, Debug)]
pub struct AccessNode {
    pub id: AccessId,
    pub parent: AccessId,
    pub kind: AccessKind,
    pub name: String,
    pub bounds: AccessBounds,
    pub enabled: bool,
    pub tab: Option<Focus>,
    pub current: bool,
    pub level: u32,
    pub position: u64,
    pub open: Option<bool>,
    pub detail: String,
}

impl AccessNode {
    pub fn new(id: AccessId, kind: AccessKind, name: String, bounds: AccessBounds) -> Self {
        Self {
            id,
            kind,
            name,
            bounds,
            parent: AccessId::Root,
            enabled: true,
            tab: None,
            current: false,
            level: 0,
            position: 0,
            open: None,
            detail: String::new(),
        }
    }
}

pub struct AccessLayout {
    pub locale: Locale,
    pub window: AccessBounds,
    pub nodes: Vec<AccessNode>,
    pub focus: Option<Focus>,
    pub viewport: Viewport,
    pub row_bounds: AccessBounds,
    pub row_height: i32,
    pub can_use_rows: bool,
    pub total_drives: u64,
    pub native_focus: bool,
    pub search_hit: Option<AccessBounds>,
    pub status: String,
    pub notices: String,
}

pub struct AccessSnapshot {
    pub nodes: Vec<AccessNode>,
    pub focused: Option<AccessId>,
    pub viewport: Viewport,
    pub total: u64,
    pub(crate) locale: Locale,
    pub(crate) native_focus: bool,
    pub(crate) search_hit: Option<AccessBounds>,
    pub(crate) sort: Option<unhoard_app::SortOrder>,
    pub(crate) page_revision: Option<u64>,
    pub(crate) notices: String,
    pub(crate) phase: Phase,
    pub(crate) progress: Option<u64>,
    pub(crate) search: Option<unhoard_app::SearchState>,
    pub(crate) generation: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AccessAction {
    Focus(AccessId),
    Invoke(AccessId),
    Select(AccessId),
    Open(AccessId, bool),
    Menu(AccessId),
    Scroll(AccessId, f64),
    ScrollBy(AccessId, i64),
}

pub fn accessibility_snapshot(view: ViewState, layout: AccessLayout) -> AccessSnapshot {
    let list = layout
        .nodes
        .iter()
        .find(|node| node.tab == Some(Focus::List))
        .map(|node| node.id);
    let mut nodes = vec![AccessNode::new(
        AccessId::Root,
        AccessKind::Window,
        text(layout.locale, TextKey::AppName),
        layout.window,
    )];
    nodes[0].detail.clone_from(&layout.status);
    nodes.extend(layout.nodes);
    let viewport = layout.viewport;
    let mut total = 0;
    let mut sort = None;
    let mut page_revision = None;
    match list {
        Some(id @ AccessId::List { drives: false, .. }) if let Some(page) = view.page => {
            sort = Some(page.sort);
            page_revision = Some(page.revision);
            total = page.total;
            for (slot, row) in page
                .rows
                .into_iter()
                .take(usize::from(viewport.limit))
                .enumerate()
            {
                let rank = page.first.saturating_add(slot as u64);
                if rank >= total {
                    break;
                }
                let top = layout.row_bounds.top + slot as i32 * layout.row_height;
                let bounds = AccessBounds {
                    top,
                    bottom: (top + layout.row_height).min(layout.row_bounds.bottom),
                    ..layout.row_bounds
                };
                let mut node = AccessNode::new(
                    AccessId::Row {
                        session: view.session,
                        key: row.key,
                    },
                    AccessKind::Row,
                    row.cells.name,
                    bounds,
                );
                node.parent = id;
                node.enabled = layout.can_use_rows;
                node.current = view.current == Some(row.key);
                node.position = rank + 1;
                node.level = row.depth.saturating_add(1);
                node.open = row.expandable.then_some(row.open);
                node.detail = [
                    format!(
                        "{} {}",
                        text(layout.locale, TextKey::Allocated),
                        row.cells.allocated
                    ),
                    row.cells.share,
                    format!(
                        "{} {}",
                        text(layout.locale, TextKey::Files),
                        row.cells.files
                    ),
                    format!(
                        "{} {}",
                        text(layout.locale, TextKey::Modified),
                        row.cells.modified
                    ),
                    text(layout.locale, TextKey::AccessLevel(node.level)),
                    node.open.map_or_else(String::new, |open| {
                        text(layout.locale, TextKey::AccessOpen(open))
                    }),
                    text(layout.locale, TextKey::AccessPosition(rank + 1, total)),
                    row.folder_path.unwrap_or_default(),
                ]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
                nodes.push(node);
            }
        }
        Some(AccessId::List { drives: true, .. }) => {
            total = layout.total_drives;
        }
        _ => {}
    }
    let focused = layout
        .focus
        .and_then(|focus| {
            let control = nodes.iter().find(|node| node.tab == Some(focus))?;
            Some(
                nodes
                    .iter()
                    .find(|node| node.parent == control.id && node.current)
                    .map_or(control.id, |node| node.id),
            )
        })
        .or(layout.focus.map(|_| AccessId::Root));
    AccessSnapshot {
        nodes,
        focused,
        viewport,
        total,
        locale: layout.locale,
        native_focus: layout.native_focus,
        search_hit: layout.search_hit,
        sort,
        page_revision,
        notices: layout.notices,
        phase: view.phase,
        progress: view.progress.map(|progress| progress.items),
        search: view.search,
        generation: view.scan.map(|scan| scan.generation),
    }
}

impl AccessAction {
    pub(crate) fn target(self) -> AccessId {
        match self {
            Self::Focus(id)
            | Self::Invoke(id)
            | Self::Select(id)
            | Self::Open(id, _)
            | Self::Menu(id)
            | Self::Scroll(id, _)
            | Self::ScrollBy(id, _) => id,
        }
    }
}

impl AccessSnapshot {
    pub(crate) fn node(&self, id: AccessId) -> Option<&AccessNode> {
        self.nodes.iter().find(|node| node.id == id)
    }

    pub(crate) fn scroll(&self) -> Scroll {
        Scroll {
            first: self.viewport.first,
            limit: self.viewport.limit,
            total: self.total,
            ..Default::default()
        }
    }

    pub(crate) fn hit(&self, x: f64, y: f64) -> Option<AccessId> {
        if self.search_hit.is_some_and(|bounds| bounds.contains(x, y)) {
            return Some(AccessId::Control(Focus::Search));
        }
        let contains = |node: &&AccessNode| node.bounds.contains(x, y);
        self.nodes
            .iter()
            .rev()
            .filter(|node| {
                !matches!(
                    node.kind,
                    AccessKind::List | AccessKind::Tree | AccessKind::Window | AccessKind::Text
                )
            })
            .find(contains)
            .or_else(|| self.nodes.iter().rev().find(contains))
            .map(|node| node.id)
    }
}

impl AccessBounds {
    pub(super) fn contains(self, x: f64, y: f64) -> bool {
        (f64::from(self.left)..f64::from(self.right)).contains(&x)
            && (f64::from(self.top)..f64::from(self.bottom)).contains(&y)
    }
}

pub fn accessibility_intent(
    snapshot: &AccessSnapshot,
    action: AccessAction,
) -> Option<InputIntent> {
    use AccessAction::*;
    use AccessId::*;
    let node = snapshot.node(action.target()).filter(|node| node.enabled)?;
    Some(match (action, node.id) {
        (Focus(_), Root) => InputIntent::SetFocus(crate::input::Focus::List),
        (Focus(_), Row { key, .. }) => InputIntent::FocusRow(key),
        (Select(_), Row { key, .. }) => InputIntent::Current(key),
        (Focus(_) | Select(_), Drive(key)) => InputIntent::FocusDrive(key),
        (Focus(_), _) => InputIntent::SetFocus(node.tab?),
        (Invoke(_), Drive(key)) => InputIntent::OpenDrive(key),
        (Invoke(_), _) if matches!(node.kind, AccessKind::Button | AccessKind::Header) => {
            InputIntent::Press(node.tab?)
        }
        (Open(_, open), Row { key, .. }) if node.open.is_some() => {
            InputIntent::SetOpen { row: key, open }
        }
        (Menu(_), Row { key, .. }) => InputIntent::RowMenu(Some(key)),
        (Scroll(_, percent), List { .. }) if (0.0..=100.0).contains(&percent) => {
            InputIntent::ScrollTo(
                (snapshot.scroll().end() as f64 * (percent / 100.0)).round() as u64
            )
        }
        (ScrollBy(_, amount), List { .. }) => InputIntent::ScrollTo(
            snapshot
                .viewport
                .first
                .saturating_add_signed(amount)
                .min(snapshot.scroll().end()),
        ),
        _ => return None,
    })
}
