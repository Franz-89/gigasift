use gigasift_app::{
    CheckState, Phase, RowKey, ScanProgress, ViewState, Viewport,
    host::VolumeKey,
    map::MapCommand,
    removal::ReviewId,
    text::{Locale, TextKey, text},
};

use crate::grid::Scroll;

use crate::input::{Focus, InputIntent, PageId, SettingsControl, Step};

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
    List {
        session: u64,
        drives: bool,
    },
    Drive(VolumeKey),
    SkippedDrive(u64),
    Row(RowKey),
    CheckBox(RowKey),
    ClearSelection(u64),
    ReviewModes,
    ReviewList,
    ReviewRow(ReviewId, u64),
    ReviewConfirm(ReviewId),
    RemovalProgress,
    RemovalResult(ReviewId),
    ResultClose(ReviewId),
    ResultRow(ReviewId, u64),
    Text(u16),
    /// The panel about compressing, with all that it says.
    Shrink,
    ShrinkProgress,
    Tabs,
    Map,
    SideList,
    SideRow(PageId, u64),
    SideCheck(PageId, u64),
    SettingsList,
    SettingsRow(u64),
    SettingsStep(u64, Step),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessKind {
    Window,
    Button,
    Radio,
    Tab,
    Group,
    Edit,
    Header,
    List,
    Tree,
    Drive,
    Row,
    CheckBox,
    Progress,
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
    pub check: CheckState,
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
            check: CheckState::Unavailable,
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
    pub check_bounds: Option<AccessBounds>,
    pub can_use_rows: bool,
    pub list_total: u64,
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
    pub(crate) sort: Option<gigasift_app::SortOrder>,
    pub(crate) page_revision: Option<u64>,
    pub(crate) notices: String,
    pub(crate) phase: Phase,
    pub(crate) progress: Option<u64>,
    pub(crate) search: Option<gigasift_app::SearchState>,
    pub(crate) generation: Option<u64>,
    pub(crate) checked_count: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AccessAction {
    Focus(AccessId),
    Invoke(AccessId),
    Select(AccessId),
    Toggle(AccessId),
    Open(AccessId, bool),
    Menu(AccessId),
    Scroll(AccessId, f64),
    ScrollBy(AccessId, i64),
}

pub fn accessibility_snapshot(view: ViewState, layout: AccessLayout) -> AccessSnapshot {
    let list = layout
        .nodes
        .iter()
        .find(|node| matches!(node.kind, AccessKind::Tree | AccessKind::List))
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
                let checkbox = layout
                    .check_bounds
                    .filter(|_| layout.can_use_rows && row.check != CheckState::Unavailable)
                    .map(|bounds| {
                        let mut node = AccessNode::new(
                            AccessId::CheckBox(row.key),
                            AccessKind::CheckBox,
                            row.cells.name.clone(),
                            AccessBounds {
                                top: bounds.top + slot as i32 * layout.row_height,
                                bottom: (bounds.bottom + slot as i32 * layout.row_height)
                                    .min(layout.row_bounds.bottom),
                                ..bounds
                            },
                        );
                        node.parent = AccessId::Row(row.key);
                        if let CheckState::Covered(message) = &row.check {
                            node.enabled = false;
                            node.detail.clone_from(message);
                        }
                        node.check = row.check;
                        node
                    });
                let mut node = AccessNode::new(
                    AccessId::Row(row.key),
                    AccessKind::Row,
                    [
                        row.cells.name,
                        format!(
                            "{} {}",
                            text(layout.locale, TextKey::Allocated),
                            row.cells.allocated
                        ),
                        format!(
                            "{} {}",
                            text(layout.locale, TextKey::Share),
                            row.cells.share
                        ),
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
                        row.folder_path.unwrap_or_default(),
                    ]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(", "),
                    bounds,
                );
                node.parent = id;
                node.enabled = layout.can_use_rows;
                node.current = view.current == Some(row.key);
                node.position = rank + 1;
                node.level = row.depth.saturating_add(1);
                node.open = row.expandable.then_some(row.open);
                nodes.push(node);
                nodes.extend(checkbox);
            }
        }
        Some(
            AccessId::List { drives: true, .. }
            | AccessId::ReviewList
            | AccessId::Map
            | AccessId::SideList
            | AccessId::SettingsList,
        ) => {
            total = layout.list_total;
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
        progress: scan_items(view.progress),
        search: view.search,
        generation: view.scan.map(|scan| scan.generation),
        checked_count: view.selection.count,
    }
}

pub(crate) fn scan_items(progress: Option<ScanProgress>) -> Option<u64> {
    progress
        .map(|sample| sample.items)
        .filter(|&items| items > 0)
}

impl AccessAction {
    pub(crate) fn target(self) -> AccessId {
        match self {
            Self::Focus(id)
            | Self::Invoke(id)
            | Self::Select(id)
            | Self::Toggle(id)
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
    use crate::review::ReviewControl;
    use AccessAction::*;
    use AccessId::*;
    let node = snapshot.node(action.target()).filter(|node| node.enabled)?;
    Some(match (action, node.id) {
        (Focus(_), Root) => InputIntent::SetFocus(if snapshot.node(RemovalProgress).is_some() {
            snapshot
                .node(Control(crate::input::Focus::Review(ReviewControl::Cancel)))
                .filter(|node| node.enabled)?
                .tab?
        } else if snapshot
            .nodes
            .iter()
            .any(|node| matches!(node.id, ResultClose(_)))
        {
            crate::input::Focus::Review(ReviewControl::Close)
        } else if snapshot.node(ReviewList).is_some() {
            crate::input::Focus::Review(ReviewControl::Back)
        } else if snapshot.node(SettingsList).is_some() {
            crate::input::Focus::Settings(SettingsControl::List)
        } else {
            crate::input::Focus::List
        }),
        (Focus(_) | Select(_), SideRow(id, rank)) => InputIntent::SideRow(id, rank),
        (Open(_, open), SideRow(id, rank)) if node.open.is_some() => {
            InputIntent::SideOpen(id, rank, Some(open))
        }
        (Toggle(_), SideCheck(id, rank)) => InputIntent::SideCheck(id, rank),
        (Focus(_) | Select(_), SettingsRow(rank)) => InputIntent::SettingsRow(rank),
        (Invoke(_) | Toggle(_), SettingsStep(rank, step)) => InputIntent::Setting(Some(rank), step),
        (Select(_), _) if node.kind == AccessKind::Tab => InputIntent::Press(node.tab?),
        (Focus(_), Row(key)) => InputIntent::FocusRow(key),
        (Focus(_) | Select(_), ReviewRow(id, rank) | ResultRow(id, rank)) => {
            InputIntent::FocusReviewRow(id, rank)
        }
        (Select(_), Row(key)) => InputIntent::Current(key),
        (Toggle(_), CheckBox(row)) => InputIntent::Check {
            row,
            make_current: false,
        },
        (Focus(_) | Select(_), Drive(key)) => InputIntent::FocusDrive(key),
        (Focus(_), _) => InputIntent::SetFocus(node.tab?),
        (Invoke(_), Drive(key)) => InputIntent::OpenDrive(key),
        (Invoke(_), ClearSelection(generation)) => InputIntent::ClearSelection(generation),
        (Invoke(_), ReviewConfirm(id)) => InputIntent::ConfirmReview(id),
        (Select(_), Control(crate::input::Focus::Review(ReviewControl::Mode(_)))) => {
            InputIntent::Press(node.tab?)
        }
        (Invoke(_), _) if matches!(node.kind, AccessKind::Button | AccessKind::Header) => {
            InputIntent::Press(node.tab?)
        }
        (Open(_, true), Row(key)) if snapshot.node(Map).is_some() => {
            InputIntent::Map(MapCommand::Enter(key))
        }
        (Open(_, false), Row(_)) if snapshot.node(Map).is_some() => return None,
        (Open(_, open), Row(key)) if node.open.is_some() => InputIntent::SetOpen { row: key, open },
        (Menu(_), Row(key)) => InputIntent::RowMenu(Some(key)),
        (Scroll(_, percent), List { .. } | ReviewList | SideList | SettingsList)
            if (0.0..=100.0).contains(&percent) =>
        {
            InputIntent::ScrollTo(
                (snapshot.scroll().end() as f64 * (percent / 100.0)).round() as u64
            )
        }
        (ScrollBy(_, amount), List { .. } | ReviewList | SideList | SettingsList) => {
            InputIntent::ScrollTo(
                snapshot
                    .viewport
                    .first
                    .saturating_add_signed(amount)
                    .min(snapshot.scroll().end()),
            )
        }
        _ => return None,
    })
}
