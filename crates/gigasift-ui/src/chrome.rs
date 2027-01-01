use gigasift_app::{
    Phase, Problem, SearchState, SortColumn,
    host::{ScanTarget, VolumeInfo, VolumeKey},
    removal::ReviewId,
    text::{
        SettingsNote, SuggestNote, TextKey, selection_status, space_status, text, volume_fill,
        volume_sizes,
    },
};

use crate::{
    ElevationState,
    gfx::{Graphics, Icon, Text, TextStyle},
    grid::{GridLayout, bar, padded, paint_scrollbar},
    input::Focus,
    map::MapLayout,
    metrics::{self as m, Dpi, Point, Rect},
    model::{Controller, Model},
    review::{ReviewControl, ReviewLayout},
    settings::{self, SettingsControl, SettingsLayout, Step},
    shrink::{ShrinkLayout, ShrinkPress},
    side::{SideAction, SideLayout, Tab},
    theme::{Color, Theme},
    tooltip::Help,
    uia::scan_items,
    uia::{AccessBounds, AccessId, AccessKind, AccessLayout, AccessNode},
};

const GAP: f32 = 8.0;
const LINE: f32 = 18.0;
const STATUS_INSET: f32 = 25.0;
const VOLUME_HEIGHT: f32 = 74.0;
const CARD_RADIUS: f32 = 12.0;
const BUTTON_RADIUS: f32 = 8.0;
const CARD_INSET: f32 = 14.0;
const TAB: f32 = 28.0;
/// From the edge of the search field to its text.
const SEARCH_ICON: f32 = 32.0;
/// Around the tabs, in their track.
const TRACK_PAD: f32 = 3.0;
const SEPARATOR: &str = "  ·  ";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hit {
    Back,
    ChooseFolder,
    Restart,
    Journal,
    Header(SortColumn),
    Refresh,
    Cancel,
    Retry,
    ClearSelection(u64),
    ReviewSelection,
    Review(ReviewControl),
    ConfirmReview(ReviewId),
    Drive(VolumeKey),
    Tab(Tab),
    Side(SideAction),
    MapUp(u8),
    OpenSettings,
    Settings(SettingsControl),
    Setting(u64, Step),
    Shrink(ShrinkPress),
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Pointer {
    pub point: Option<Point>,
    pub pressed: Option<Hit>,
}

#[derive(Clone, Copy)]
struct RestartLayout {
    button: Rect,
    help: Rect,
}

#[derive(Clone)]
pub(crate) struct Layout {
    pub dpi: Dpi,
    top: Rect,
    back: Rect,
    heading: Rect,
    pub choose_folder: Option<Rect>,
    restart: Option<RestartLayout>,
    pub action: Rect,
    action_kind: Hit,
    action_enabled: bool,
    open_settings: Rect,
    pub search: Rect,
    pub edit: Rect,
    volume_heading: Rect,
    journal: Option<Rect>,
    pub volumes: Rect,
    pub volume_height: f32,
    pub volume_limit: u16,
    pub grid: GridLayout,
    pub tabs: Option<[Rect; 5]>,
    pub side: Option<SideLayout>,
    pub map: Option<MapLayout>,
    pub shrink: Option<ShrinkLayout>,
    pub notices: Rect,
    pub status: Rect,
    clear_selection: Option<(Rect, u64)>,
    review_selection: Option<Rect>,
    pub review: Option<ReviewLayout>,
    pub settings: Option<SettingsLayout>,
    notice_lines: Vec<String>,
    status_lines: Vec<String>,
    help: Vec<Help>,
    activity: Option<Rect>,
}

impl Layout {
    pub fn for_controller(
        size: (u32, u32),
        dpi: Dpi,
        controller: &mut Controller,
        measure: &mut Text,
    ) -> Self {
        let error = controller.model.view.error;
        let mut layout = Self::new(size, dpi, &controller.model, measure);
        if let Some(review) = &layout.review {
            controller.review_geometry(review.limit);
        } else if let (Some(layout), Some(page)) =
            (&layout.settings, &mut controller.model.settings)
        {
            page.resize(layout.limit, &controller.model.view);
        } else {
            controller.geometry(layout.grid.limit, layout.volume_limit);
            if let Some(side) = &layout.side {
                controller.side_geometry(side.limit);
                if let Some((of, size)) = side.preview(&controller.model) {
                    controller.show_preview(of, size);
                }
            }
            if let Some(map) = &layout.map {
                controller.map_geometry(map.body.width(), map.body.height());
            }
        }
        if controller.model.view.error != error {
            // A failed viewport request adds a notice that changes the row capacity.
            layout = Self::new(size, dpi, &controller.model, measure);
            controller.geometry(layout.grid.limit, layout.volume_limit);
        }
        layout
    }

    pub fn new(size: (u32, u32), dpi: Dpi, model: &Model, measure: &mut Text) -> Self {
        let width = dpi.dips(size.0 as i32);
        let height = dpi.dips(size.1 as i32);
        let top = Rect::new(m::TOP_PAD, 6.0, width - m::TOP_PAD, m::TOP - 2.0);
        let controls = top.inset(6.0, 6.0);
        let back = Rect::new(
            controls.left,
            controls.top,
            controls.left + 82.0,
            controls.bottom,
        );
        let open_settings = Rect {
            left: controls.right - controls.height(),
            ..controls
        };
        let toolbar_right = open_settings.left - GAP;
        let toolbar_action = Rect::new(
            toolbar_right - 92.0,
            controls.top,
            toolbar_right,
            controls.bottom,
        );
        let search = Rect::new(
            (toolbar_action.left - 232.0).max(back.right + 112.0),
            controls.top,
            toolbar_action.left - GAP,
            controls.bottom,
        );
        let edit = Rect {
            left: search.left + SEARCH_ICON,
            ..search.inset(12.0, (search.height() - LINE) / 2.0)
        };
        let button_width = measure
            .styled_width(
                &text(model.locale, TextKey::ChooseFolder),
                TextStyle::Center,
            )
            .ceil()
            + 24.0;
        let choose_right = if model.folders() {
            search.left - GAP
        } else {
            toolbar_action.left - GAP
        };
        let choose_left = choose_right - button_width;
        let choose_folder = (model.choose || choose_left >= back.right + 112.0)
            .then(|| Rect::new(choose_left, controls.top, choose_right, controls.bottom));
        let heading_right = choose_folder.map_or(search.left, |rect| rect.left) - GAP;
        let heading = Rect::new(back.right + GAP, back.top, heading_right, back.bottom);
        let action_kind = if model.cancellable() {
            Hit::Cancel
        } else if model.choose || model.folders() {
            Hit::Refresh
        } else {
            Hit::Retry
        };
        let action_enabled = match action_kind {
            Hit::Cancel => true,
            Hit::Refresh | Hit::Retry => {
                model.view.error != Some(Problem::WorkerStopped)
                    && (model.choose
                        || model.view.phase != Phase::Saving && !model.view.is_shrinking())
                    && (!model.choose || model.listed)
            }
            _ => false,
        };

        let selection = model.selection_generation();
        let status_width = top.width() - 2.0 * STATUS_INSET;
        let status_lines = if selection.is_some() {
            wrap(
                &selection_status(
                    model.locale,
                    model.view.selection,
                    model.view.scan.unwrap().allocated,
                ),
                status_width,
                |line| measure.width(line),
            )
        } else {
            status_lines(model, status_width, measure)
        };
        let bottom = height - 8.0;
        let status_height = if status_lines.is_empty() {
            0.0
        } else {
            14.0 + status_lines.len() as f32 * LINE
        };
        let status_height = status_height + if selection.is_some() { 36.0 } else { 0.0 };
        let status = Rect::new(top.left, bottom - status_height, top.right, bottom);
        let clear_selection = selection.map(|generation| {
            let width = measure
                .styled_width(
                    &text(model.locale, TextKey::ClearSelection),
                    TextStyle::Center,
                )
                .ceil()
                + 24.0;
            let left = status.left + STATUS_INSET;
            let rect = Rect::new(left, bottom - 35.0, left + width, bottom - 7.0);
            (rect, generation)
        });
        let review_selection = clear_selection.map(|(clear, _)| {
            let width = measure
                .styled_width(&text(model.locale, TextKey::Review), TextStyle::Center)
                .ceil()
                + 24.0;
            let right = status.right - STATUS_INSET;
            Rect::new(
                (right - width).max(clear.right + GAP),
                clear.top,
                right,
                clear.bottom,
            )
        });
        let mut help = Vec::new();
        if selection.is_none()
            && let Some(scan) = model.view.scan
        {
            let unreadable = text(model.locale, TextKey::Unreadable(scan.unreadable));
            let gap = scan
                .used_bytes
                .map(|used| space_status(model.locale, used, scan.allocated)[1].clone());
            let left = status.left + STATUS_INSET;
            for (index, label) in status_lines.iter().enumerate() {
                let top = status.top + 7.0 + index as f32 * LINE;
                for (label_part, key) in std::iter::once((&unreadable, TextKey::UnreadableHelp))
                    .chain(gap.as_ref().map(|gap| (gap, TextKey::UnattributedHelp)))
                {
                    if let Some(start) = label.find(label_part) {
                        let x = left + measure.width(&label[..start]);
                        let right = left + measure.width(&label[..start + label_part.len()]);
                        help.push(Help {
                            anchor: Rect::new(x, top, right, top + LINE),
                            message: text(model.locale, key),
                        });
                    }
                }
            }
        }
        let notice_bottom = status.top - if status_height > 0.0 { GAP } else { 0.0 };
        let mut notice_lines = Vec::new();
        for message in model.notice_messages() {
            notice_lines.extend(wrap(&message, top.width() - 2.0 * CARD_INSET, |line| {
                measure.width(line)
            }));
        }
        let notice_height = if notice_lines.is_empty() {
            0.0
        } else {
            12.0 + notice_lines.len() as f32 * LINE
        };
        let notices = Rect::new(
            top.left,
            notice_bottom - notice_height,
            top.right,
            notice_bottom,
        );
        let content_top = m::TOP + GAP;
        let content_bottom = notices.top - if notice_height > 0.0 { GAP } else { 0.0 };
        let below_tabs = content_top + TRACK_PAD + TAB + TRACK_PAD + GAP;
        let shrink = ShrinkLayout::new(
            Rect::new(top.left, below_tabs, top.right, content_bottom),
            model,
            measure,
        );
        let content_bottom = (shrink.as_ref())
            .map_or(content_bottom, |panel| panel.bounds.top - GAP)
            .max(below_tabs);
        let volume_height = dpi.dips(dpi.pixels(VOLUME_HEIGHT));
        let heading_line = line(top, content_top - top.top, 26.0);
        let journal = model.choose.then(|| {
            let label = text(model.locale, TextKey::Journal);
            let width = measure.styled_width(&label, TextStyle::Center).ceil() + 24.0;
            Rect {
                left: heading_line.right - width,
                ..heading_line
            }
        });
        let volume_heading = Rect {
            right: journal.map_or(heading_line.right, |rect| rect.left - GAP),
            ..heading_line
        };
        let drive_controls_top = content_top + 29.0;
        let restart = (model.choose && model.elevation != ElevationState::Elevated).then(|| {
            let width = measure
                .styled_width(
                    &text(model.locale, TextKey::RestartAsAdmin),
                    TextStyle::Center,
                )
                .ceil()
                + 24.0;
            let button = Rect::new(
                top.left,
                drive_controls_top,
                (top.left + width).min(top.right),
                drive_controls_top + 32.0,
            );
            let help_width = measure.width(&text(model.locale, TextKey::RestartAsAdminHelp));
            let help = if button.right + 12.0 + help_width <= top.right {
                Rect::new(
                    button.right + 12.0,
                    button.top + 7.0,
                    top.right,
                    button.top + 7.0 + LINE,
                )
            } else {
                line(top, button.bottom + 4.0 - top.top, LINE)
            };
            RestartLayout { button, help }
        });
        let volume_top = restart.map_or(drive_controls_top, |restart| {
            restart.button.bottom.max(restart.help.bottom) + GAP
        });
        let volume_limit = ((content_bottom - volume_top) / volume_height)
            .floor()
            .max(0.0) as u16;
        let volumes = Rect::new(
            top.left,
            volume_top,
            top.right,
            volume_top + f32::from(volume_limit) * volume_height,
        );
        let activity = (!model.choose && !model.folders()).then(|| {
            let card_width = top.width().min(520.0);
            let left = (width - card_width) / 2.0;
            let card_top = ((content_top + content_bottom - 194.0) / 2.0).max(content_top);
            Rect::new(left, card_top, left + card_width, card_top + 194.0)
        });
        let action = activity.map_or(toolbar_action, |card| {
            Rect::new(
                card.left + 24.0,
                card.bottom - 58.0,
                card.left + 156.0,
                card.bottom - 24.0,
            )
        });
        let tabs = model.folders().then(|| {
            let bar = line(top, content_top - top.top + TRACK_PAD, TAB);
            let mut left = bar.left + TRACK_PAD;
            let widths = Tab::ALL.map(|tab| {
                let label = text(model.locale, tab.label());
                measure.styled_width(&label, TextStyle::Center).ceil()
            });
            let room = bar.width() - 2.0 * TRACK_PAD - widths.iter().sum::<f32>();
            let around = (room / widths.len() as f32).floor().clamp(0.0, 32.0);
            widths.map(|width| {
                let width = width + around;
                let rect = Rect::new(left, bar.top, left + width, bar.bottom);
                left = rect.right;
                rect
            })
        });
        let page = Rect::new(
            top.left,
            tabs.map_or(content_top, |tabs| tabs[0].bottom + TRACK_PAD + GAP),
            top.right,
            content_bottom,
        );
        let over = Rect::new(22.0, 15.0, width - 22.0, height - 14.0);
        let map = (model.shown_tab() == Tab::Map && model.uncovered())
            .then(|| MapLayout::new(page, dpi, model, measure));
        let side = (model.beside() && map.is_none() && model.uncovered())
            .then(|| SideLayout::new(page, dpi, model, measure));
        Self {
            dpi,
            top,
            back,
            heading,
            choose_folder,
            restart,
            action,
            action_kind,
            action_enabled,
            open_settings,
            search,
            edit,
            volume_heading,
            journal,
            volumes,
            volume_height,
            volume_limit,
            grid: GridLayout::new(page, dpi, model.locale, measure),
            tabs,
            side,
            map,
            shrink,
            notices,
            status,
            clear_selection,
            review_selection,
            review: model
                .review
                .as_ref()
                .map(|review| ReviewLayout::new(over, dpi, model, review, measure)),
            settings: (model.settings.as_ref())
                .map(|page| SettingsLayout::new(over, dpi, model, page, measure)),
            notice_lines,
            status_lines,
            help,
            activity,
        }
    }

    fn shows_rows(&self, model: &Model) -> bool {
        model.folders() && self.side.is_none() && self.map.is_none()
    }

    pub fn volume_card(&self, index: u16) -> Rect {
        let top = self.volumes.top + f32::from(index) * self.volume_height;
        Rect::new(
            self.volumes.left,
            top,
            self.volumes.right - 14.0,
            top + self.volume_height - GAP,
        )
    }

    fn action_label(&self) -> TextKey {
        match self.action_kind {
            Hit::Cancel => TextKey::Cancel,
            Hit::Retry => TextKey::ScanAgain,
            _ => TextKey::Refresh,
        }
    }

    pub fn accessibility(
        &self,
        model: &Model,
        dpi: Dpi,
        origin: (i32, i32),
        window: AccessBounds,
        focus: bool,
        native_focus: bool,
    ) -> AccessLayout {
        use AccessId::*;
        let bounds = |rect: Rect, native: bool| {
            let px = |edge| {
                if native {
                    dpi.pixels(edge)
                } else {
                    (edge * dpi.scale()).ceil() as i32
                }
            };
            AccessBounds {
                left: (origin.0 + px(rect.left)).clamp(window.left, window.right),
                top: (origin.1 + px(rect.top)).clamp(window.top, window.bottom),
                right: (origin.0 + px(rect.right)).clamp(window.left, window.right),
                bottom: (origin.1 + px(rect.bottom)).clamp(window.top, window.bottom),
            }
        };
        let label = |key| text(model.locale, key);
        if let (Some(layout), Some(review)) = (&self.review, &model.review) {
            return AccessLayout {
                locale: model.locale,
                window,
                nodes: layout.access_nodes(model, review, |rect| bounds(rect, false)),
                focus: focus.then_some(model.focus),
                viewport: gigasift_app::Viewport {
                    first: review.scroll.first,
                    limit: layout.limit,
                },
                row_bounds: bounds(layout.body, false),
                row_height: 0,
                check_bounds: None,
                can_use_rows: false,
                list_total: review.scroll.total,
                native_focus: false,
                search_hit: None,
                status: review.title(model.locale),
                notices: if review.result() && !review.is_journal() {
                    review.refresh_notice(model).unwrap_or_default()
                } else {
                    review.notice(model.locale)
                },
            };
        }
        if let (Some(layout), Some(page)) = (&self.settings, &model.settings) {
            return AccessLayout {
                locale: model.locale,
                window,
                nodes: layout.access_nodes(model, page, |rect| bounds(rect, false)),
                focus: focus.then_some(model.focus),
                viewport: gigasift_app::Viewport {
                    first: page.scroll.first,
                    limit: layout.limit,
                },
                row_bounds: bounds(layout.body, false),
                row_height: 0,
                check_bounds: None,
                can_use_rows: false,
                list_total: page.scroll.total,
                native_focus: false,
                search_hit: None,
                status: label(TextKey::Settings(SettingsNote::Open)),
                notices: settings::notice(model).unwrap_or_default(),
            };
        }
        let mut nodes = Vec::new();
        let order = self.focus_order(model);
        let list = List {
            session: model.view.session,
            drives: model.choose,
        };
        let activity_bounds = self.activity.unwrap_or(self.status);
        let list_bounds = if model.choose {
            self.volumes
        } else {
            self.grid.body
        };
        let mut control = |focus, id, rect, key, kind| {
            let mut node =
                AccessNode::new(id, kind, label(key), bounds(rect, kind == AccessKind::Edit));
            node.enabled = order.contains(&focus);
            node.tab = Some(focus);
            nodes.push(node);
        };
        if !model.choose {
            control(
                Focus::Back,
                Control(Focus::Back),
                self.back,
                TextKey::Volumes,
                AccessKind::Button,
            );
        }
        if let Some(rect) = self.choose_folder {
            control(
                Focus::ChooseFolder,
                Control(Focus::ChooseFolder),
                rect,
                TextKey::ChooseFolder,
                AccessKind::Button,
            );
        }
        if model.folders() {
            control(
                Focus::Search,
                Control(Focus::Search),
                self.edit,
                TextKey::Search,
                AccessKind::Edit,
            );
        }
        let action_id = match self.action_kind {
            Hit::Cancel => Cancel,
            Hit::Retry => Retry,
            _ => Refresh,
        };
        control(
            Focus::Action,
            action_id,
            self.action,
            self.action_label(),
            AccessKind::Button,
        );
        control(
            Focus::OpenSettings,
            Control(Focus::OpenSettings),
            self.open_settings,
            TextKey::Settings(SettingsNote::Open),
            AccessKind::Button,
        );
        if let Some(restart) = self.restart {
            control(
                Focus::Restart,
                Control(Focus::Restart),
                restart.button,
                TextKey::RestartAsAdmin,
                AccessKind::Button,
            );
        }
        if let Some(rect) = self.journal {
            control(
                Focus::Journal,
                Control(Focus::Journal),
                rect,
                TextKey::Journal,
                AccessKind::Button,
            );
        }
        if let Some(tabs) = self.tabs {
            for (tab, rect) in Tab::ALL.into_iter().zip(tabs) {
                let focus = Focus::Tab(tab);
                control(focus, Control(focus), rect, tab.label(), AccessKind::Tab);
            }
        }
        if self.shows_rows(model) {
            for (column, rect) in crate::grid::COLUMNS.into_iter().zip(self.grid.columns) {
                if let Some(rect) = rect {
                    let focus = Focus::Header(column);
                    control(
                        focus,
                        Control(focus),
                        rect,
                        crate::grid::column_label(column),
                        AccessKind::Header,
                    );
                }
            }
        }
        if model.choose {
            control(
                Focus::List,
                list,
                list_bounds,
                TextKey::Volumes,
                AccessKind::List,
            );
        } else if self.shows_rows(model) {
            control(
                Focus::List,
                list,
                list_bounds,
                TextKey::Folders,
                AccessKind::Tree,
            );
        }
        if let Some((rect, generation)) = self.clear_selection {
            control(
                Focus::ClearSelection,
                ClearSelection(generation),
                rect,
                TextKey::ClearSelection,
                AccessKind::Button,
            );
        }
        if let Some(rect) = self.review_selection {
            control(
                Focus::ReviewSelection,
                Control(Focus::ReviewSelection),
                rect,
                TextKey::Review,
                AccessKind::Button,
            );
        }
        if let Some(tabs) = self.tabs {
            for node in &mut nodes {
                if node.kind == AccessKind::Tab {
                    node.parent = AccessId::Tabs;
                    node.current = node.tab == Some(Focus::Tab(model.shown_tab()));
                }
            }
            let area = Rect {
                right: tabs[tabs.len() - 1].right,
                ..tabs[0]
            };
            let views = label(TextKey::Suggest(SuggestNote::Views));
            nodes.push(AccessNode::new(
                AccessId::Tabs,
                AccessKind::Group,
                views,
                bounds(area, false),
            ));
        }
        let beside = match (&self.side, &self.map) {
            (Some(side), _) => side.access_nodes(model, |rect| bounds(rect, false)),
            (_, Some(map)) => map.access_nodes(model, |rect| bounds(rect, false)),
            _ => Vec::new(),
        };
        if !beside.is_empty() {
            // In the order of the Tab key, which goes on to the buttons of the selection.
            let after = |node: &AccessNode| {
                matches!(
                    node.tab,
                    Some(Focus::ClearSelection | Focus::ReviewSelection)
                )
            };
            let place = nodes.iter().position(after).unwrap_or(nodes.len());
            nodes.splice(place..place, beside);
        }
        if let Some(panel) = &self.shrink {
            nodes.extend(panel.access_nodes(model, |rect| bounds(rect, false)));
        }
        let sort = model.displayed_sort();
        if let Some(node) = nodes
            .iter_mut()
            .find(|node| node.id == Control(Focus::Header(sort.column)))
        {
            node.detail = label(TextKey::AccessDescending(sort.descending));
        }
        if model.choose {
            let listing = &model.view.volumes;
            for slot in 0..self.volume_limit {
                let rank = model.volumes.first + u64::from(slot);
                let index = rank as usize;
                let rect = bounds(self.volume_card(slot), false);
                let mut node = if let Some(volume) = listing.volumes.get(index) {
                    let [name, _, used, free] = volume_labels(model, volume);
                    let mut node = AccessNode::new(
                        Drive(volume.key),
                        AccessKind::Drive,
                        format!("{name}, {used}, {free}"),
                        rect,
                    );
                    node.enabled = model.view.error != Some(Problem::WorkerStopped);
                    node.current = model.drive_current == rank;
                    node
                } else if let Some(skipped) = listing.skipped.get(index - listing.volumes.len()) {
                    let name = format!(
                        "{}, {}",
                        skipped.root,
                        label(TextKey::SkippedVolume(skipped.reason))
                    );
                    let mut node =
                        AccessNode::new(SkippedDrive(rank), AccessKind::Drive, name, rect);
                    node.enabled = false;
                    node
                } else {
                    break;
                };
                node.parent = list;
                node.position = rank + 1;
                nodes.push(node);
            }
        }

        let activity = if model.choose {
            label(volume_heading(model))
        } else if self.activity.is_some() {
            model.view.error.map_or_else(
                || label(activity_heading(model)),
                |error| {
                    format!(
                        "{}, {}",
                        label(activity_heading(model)),
                        label(TextKey::Problem(error))
                    )
                },
            )
        } else {
            label(TextKey::Phase(model.view.phase))
        };
        let status = if self.status_lines.is_empty() {
            activity
        } else {
            format!("{activity}{SEPARATOR}{}", self.status_lines.join(SEPARATOR))
        };
        let notices = model.notice_messages().join(SEPARATOR);
        for (index, rect, name) in [
            (
                0,
                if model.choose {
                    self.volume_heading
                } else {
                    activity_bounds
                },
                &status,
            ),
            (1, self.notices, &notices),
        ] {
            if !name.is_empty() {
                nodes.push(AccessNode::new(
                    Text(index),
                    AccessKind::Text,
                    name.clone(),
                    bounds(rect, false),
                ));
            }
        }
        if let Some(restart) = self.restart {
            nodes.push(AccessNode::new(
                Text(2),
                AccessKind::Text,
                label(TextKey::RestartAsAdminHelp),
                bounds(restart.help, false),
            ));
        }
        if self.shows_rows(model)
            && model
                .pages
                .shown
                .as_ref()
                .is_none_or(|page| page.total == 0)
        {
            nodes.push(AccessNode::new(
                Text(3),
                AccessKind::Text,
                label(empty_rows_label(model)),
                bounds(padded(line(self.grid.body, 6.0, 27.0)), false),
            ));
        }
        if let Some(card) = self.activity
            && model.view.error.is_none()
            && model.cancellable()
            && let Some(items) = scan_items(model.view.progress)
        {
            nodes.push(AccessNode::new(
                Text(4),
                AccessKind::Text,
                label(TextKey::Items(items)),
                bounds(line(card.inset(24.0, 0.0), 55.0, 22.0), false),
            ));
        }
        AccessLayout {
            locale: model.locale,
            window,
            nodes,
            focus: focus.then_some(model.focus),
            viewport: if model.choose {
                gigasift_app::Viewport {
                    first: model.volumes.first,
                    limit: self.volume_limit,
                }
            } else if let Some(scroll) = self.side.as_ref().and(model.side_scroll()) {
                gigasift_app::Viewport {
                    first: scroll.first,
                    limit: scroll.limit,
                }
            } else {
                gigasift_app::Viewport {
                    first: model.pages.scroll.first,
                    limit: self.grid.limit,
                }
            },
            row_bounds: AccessBounds {
                bottom: bounds(self.grid.body, false).bottom,
                ..bounds(self.grid.row(0), false)
            },
            row_height: dpi.pixels(self.grid.row_height),
            check_bounds: Some(bounds(self.grid.checkbox(0), false)),
            can_use_rows: model.can_use_rows(),
            list_total: match self.side.as_ref().and(model.side_scroll()) {
                Some(scroll) => scroll.total,
                None => model.volumes.total,
            },
            native_focus,
            search_hit: model.can_search().then(|| bounds(self.search, false)),
            status,
            notices,
        }
    }

    pub fn focus_order(&self, model: &Model) -> Vec<Focus> {
        if let (Some(layout), Some(review)) = (&self.review, &model.review) {
            return layout.focus_order(review);
        }
        if let Some(layout) = &self.settings {
            return layout.focus_order();
        }
        [
            (!model.choose).then_some(Focus::Back),
            (self.choose_folder.is_some() && model.can_choose_folder())
                .then_some(Focus::ChooseFolder),
            model.can_search().then_some(Focus::Search),
            self.action_enabled.then_some(Focus::Action),
            Some(Focus::OpenSettings),
            (self.restart.is_some() && model.can_restart()).then_some(Focus::Restart),
            (self.journal.is_some() && model.can_open_journal()).then_some(Focus::Journal),
        ]
        .into_iter()
        .flatten()
        .chain(self.tabs.iter().flat_map(|_| Tab::ALL.map(Focus::Tab)))
        .chain(
            crate::grid::COLUMNS
                .into_iter()
                .zip(self.grid.columns)
                .filter_map(|(column, rect)| {
                    (model.can_sort() && rect.is_some()).then_some(Focus::Header(column))
                }),
        )
        .chain(self.map.iter().flat_map(MapLayout::controls))
        .chain(
            (model.folders()
                || model.choose
                    && !model.view.volumes.volumes.is_empty()
                    && model.view.error != Some(Problem::WorkerStopped))
            .then_some(Focus::List),
        )
        .chain(self.side.iter().flat_map(SideLayout::controls))
        .chain(self.shrink.iter().flat_map(ShrinkLayout::controls))
        .chain(self.clear_selection.map(|_| Focus::ClearSelection))
        .chain(
            (self.review_selection.is_some() && model.can_review())
                .then_some(Focus::ReviewSelection),
        )
        .collect()
    }

    pub fn focus_hit(&self, model: &Model, focus: Focus) -> Option<Hit> {
        if let Some(review) = &model.review {
            return match focus {
                Focus::Review(control) => ReviewLayout::focus_hit(review, control),
                _ => None,
            };
        }
        if let Some(layout) = &self.settings {
            return match focus {
                Focus::Settings(control) => layout.focus_hit(control),
                _ => None,
            };
        }
        match focus {
            Focus::OpenSettings => Some(Hit::OpenSettings),
            Focus::Back if !model.choose => Some(Hit::Back),
            Focus::Tab(tab) if self.tabs.is_some() => Some(Hit::Tab(tab)),
            Focus::MapUp(levels) if self.map.as_ref().is_some_and(|map| map.goes_up(levels)) => {
                Some(Hit::MapUp(levels))
            }
            Focus::SideAction(index) => self.side.as_ref()?.action(index).map(Hit::Side),
            Focus::Shrink(index) => self.shrink.as_ref()?.focus_hit(index),
            Focus::ChooseFolder if self.choose_folder.is_some() && model.can_choose_folder() => {
                Some(Hit::ChooseFolder)
            }
            Focus::Action if self.action_enabled => Some(self.action_kind),
            Focus::ClearSelection => self
                .clear_selection
                .map(|(_, generation)| Hit::ClearSelection(generation)),
            Focus::ReviewSelection if model.can_review() => Some(Hit::ReviewSelection),
            Focus::Restart if self.restart.is_some() && model.can_restart() => Some(Hit::Restart),
            Focus::Journal if self.journal.is_some() && model.can_open_journal() => {
                Some(Hit::Journal)
            }
            Focus::Header(column)
                if model.can_sort() && self.grid.columns[column as usize].is_some() =>
            {
                Some(Hit::Header(column))
            }
            Focus::List if model.choose => match model.volume_at(model.drive_current) {
                Some(ScanTarget::Volume { key }) => Some(Hit::Drive(key)),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn help_at(&self, model: &Model, point: Point, measure: &mut Text) -> Option<Help> {
        if let (Some(layout), Some(review)) = (&self.review, &model.review) {
            return layout.help(review, layout.rank_at(review, point)?);
        }
        if let (Some(layout), Some(page)) = (&self.settings, &model.settings) {
            return layout.help(model, page, point, measure);
        }
        if self.open_settings.contains(point) {
            return Some(Help {
                anchor: self.open_settings,
                message: text(model.locale, TextKey::Settings(SettingsNote::Open)),
            });
        }
        if let Some(panel) = &self.shrink
            && panel.bounds.contains(point)
        {
            return panel.help_at(point);
        }
        self.help
            .iter()
            .find(|help| help.anchor.contains(point))
            .cloned()
            .or_else(|| {
                model.folders().then_some(())?;
                match (&self.side, &self.map) {
                    (Some(side), _) => side.help_at(model, point, measure),
                    (_, Some(map)) => map.help_at(model, point, measure),
                    _ => self.grid.help_at(model, point, measure),
                }
            })
    }

    pub fn hit(&self, model: &Model, point: Point) -> Option<Hit> {
        if let (Some(layout), Some(review)) = (&self.review, &model.review) {
            return layout.hit(review, point);
        }
        if let (Some(layout), Some(page)) = (&self.settings, &model.settings) {
            return layout.hit(model, page, point);
        }
        if let Some(panel) = &self.shrink
            && panel.bounds.contains(point)
        {
            panel.hit(point)
        } else if self.open_settings.contains(point) {
            Some(Hit::OpenSettings)
        } else if self.action.contains(point) && self.action_enabled {
            Some(self.action_kind)
        } else if let Some(slot) = self
            .tabs
            .and_then(|tabs| tabs.iter().position(|rect| rect.contains(point)))
        {
            Some(Hit::Tab(Tab::ALL[slot]))
        } else if let Some((_, action)) = self.side.as_ref().and_then(|side| side.hit(point)) {
            Some(Hit::Side(action))
        } else if let Some(hit) = self.map.as_ref().and_then(|map| map.hit(point)) {
            Some(hit)
        } else if model.can_review()
            && self
                .review_selection
                .is_some_and(|rect| rect.contains(point))
        {
            Some(Hit::ReviewSelection)
        } else if let Some((rect, generation)) = self.clear_selection
            && rect.contains(point)
        {
            Some(Hit::ClearSelection(generation))
        } else if self.back.contains(point) && !model.choose {
            Some(Hit::Back)
        } else if model.can_choose_folder()
            && self.choose_folder.is_some_and(|rect| rect.contains(point))
        {
            Some(Hit::ChooseFolder)
        } else if model.can_restart()
            && self
                .restart
                .is_some_and(|restart| restart.button.contains(point))
        {
            Some(Hit::Restart)
        } else if model.can_open_journal() && self.journal.is_some_and(|rect| rect.contains(point))
        {
            Some(Hit::Journal)
        } else if model.can_sort()
            && let Some(column) = self.grid.header_column_at(point)
        {
            Some(Hit::Header(column))
        } else if model.choose
            && self.volumes.contains(point)
            && model.view.error != Some(Problem::WorkerStopped)
        {
            let slot = ((point.y - self.volumes.top) / self.volume_height) as u16;
            if self.volume_card(slot).contains(point)
                && let Some(ScanTarget::Volume { key }) =
                    model.volume_at(model.volumes.first + u64::from(slot))
            {
                return Some(Hit::Drive(key));
            }
            None
        } else {
            None
        }
    }
}

fn volume_heading(model: &Model) -> TextKey {
    if !model.listed {
        TextKey::ListingVolumes
    } else if model.volumes.total == 0 {
        TextKey::NoVolumes
    } else {
        TextKey::ChooseVolume
    }
}

fn empty_rows_label(model: &Model) -> TextKey {
    if model.waiting_query || model.view.search.is_some_and(|state| state.running) {
        TextKey::Searching
    } else if model.pages.shown.is_none() {
        TextKey::LoadingRows
    } else {
        TextKey::NoRows
    }
}

fn activity_heading(model: &Model) -> TextKey {
    if model.view.error.is_some() {
        TextKey::NoScanHeading
    } else {
        TextKey::Phase(model.view.phase)
    }
}

fn volume_labels(model: &Model, volume: &VolumeInfo) -> [String; 4] {
    let name = if volume.label.is_empty() {
        volume.root.clone()
    } else {
        format!("{}{SEPARATOR}{}", volume.root, volume.label)
    };
    let [total, used] = volume_sizes(model.locale, volume.total, volume.free);
    let free = text(model.locale, TextKey::FreeSpace(volume.free));
    [name, total, used, free]
}

pub(crate) fn wrap(message: &str, width: f32, mut measure: impl FnMut(&str) -> f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in message.split_whitespace() {
        let end = line.len();
        if end > 0 {
            line.push(' ');
        }
        line.push_str(word);
        if end > 0 && measure(&line) > width {
            line.truncate(end);
            lines.push(std::mem::take(&mut line));
            line.push_str(word);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

fn status_lines(model: &Model, width: f32, measure: &mut Text) -> Vec<String> {
    let Some(scan) = model.view.scan.filter(|_| model.folders()) else {
        return Vec::new();
    };
    let label = |key| text(model.locale, key);
    let unreadable_priority = if scan.unreadable > 0 { 8 } else { 0 };
    let mut entries = vec![
        (4, label(TextKey::Method(scan.method))),
        (
            unreadable_priority,
            label(TextKey::Unreadable(scan.unreadable)),
        ),
        (3, label(TextKey::LastScan(scan.local_scan_time))),
    ];
    if model.busy() {
        entries.insert(0, (9, label(TextKey::Phase(model.view.phase))));
    }
    if let Some(used) = scan.used_bytes {
        let [used, gap] = space_status(model.locale, used, scan.allocated);
        entries.extend([(2, used), (1, gap)]);
    }
    if model.waiting_query {
        entries.push((5, label(TextKey::Searching)));
    } else if let Some(search) = model.view.search {
        entries.push((
            7,
            label(TextKey::SearchStatus(SearchState {
                found: search.found,
                running: false,
                limited: false,
            })),
        ));
        if search.running {
            entries.push((5, label(TextKey::Searching)));
        }
        if search.limited {
            entries.push((6, label(TextKey::SearchLimited)));
        }
    }
    pack_status(entries, width, |line| measure.width(line))
}

fn pack_status(
    mut entries: Vec<(u8, String)>,
    width: f32,
    mut measure: impl FnMut(&str) -> f32,
) -> Vec<String> {
    let join = |items: &[(u8, String)]| {
        items
            .iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>()
            .join(SEPARATOR)
    };
    loop {
        let one = join(&entries);
        if entries.len() <= 1 || measure(&one) <= width {
            return vec![one];
        }
        for split in (1..entries.len()).rev() {
            let first = join(&entries[..split]);
            if measure(&first) <= width {
                let second = join(&entries[split..]);
                if measure(&second) <= width {
                    return vec![first, second];
                }
            }
        }
        let least = entries
            .iter()
            .enumerate()
            .min_by_key(|(_, (priority, _))| priority)
            .unwrap()
            .0;
        entries.remove(least);
    }
}

pub(crate) fn paint(
    gfx: &mut Graphics,
    layout: &Layout,
    model: &Model,
    theme: Theme,
    native_search: bool,
    pointer: Pointer,
) -> windows_core::Result<()> {
    gfx.begin(theme);
    if let (Some(layout), Some(review)) = (&layout.review, &model.review) {
        return layout.paint(gfx, model, review, theme, pointer);
    }
    if let (Some(layout), Some(page)) = (&layout.settings, &model.settings) {
        return layout.paint(gfx, model, page, theme, pointer);
    }
    let hovered = pointer.point.and_then(|point| layout.hit(model, point));
    if model.choose {
        paint_volumes(gfx, layout, model, theme, hovered, pointer.pressed)?;
    } else if let Some(side) = &layout.side {
        side.paint(gfx, model, theme, hovered, pointer.pressed)?;
    } else if let Some(map) = &layout.map {
        map.paint(gfx, model, theme, hovered, pointer.pressed)?;
    } else if model.folders() {
        layout.grid.paint(gfx, model, theme)?;
        if model
            .pages
            .shown
            .as_ref()
            .is_none_or(|page| page.total == 0)
        {
            gfx.text(
                &text(model.locale, empty_rows_label(model)),
                padded(line(layout.grid.body, 6.0, 27.0)),
                theme.secondary,
            )?;
        }
    } else if let Some(card) = layout.activity {
        paint_activity(gfx, card, model, theme)?;
    }
    if let Some(tabs) = layout.tabs {
        paint_tabs(gfx, tabs, model, theme, hovered, pointer.pressed)?;
    }
    if let Some(shrink) = &layout.shrink {
        shrink.paint(gfx, model, theme, hovered, pointer.pressed)?;
    }
    paint_bottom(gfx, layout, theme)?;
    if let Some((rect, generation)) = layout.clear_selection {
        button(
            gfx,
            rect,
            &text(model.locale, TextKey::ClearSelection),
            theme,
            Visual::new(
                Hit::ClearSelection(generation),
                true,
                hovered,
                pointer.pressed,
            ),
            model.focus_indicator(Focus::ClearSelection),
        )?;
    }
    if let Some(rect) = layout.review_selection {
        // It only opens the list: nothing is removed yet.
        button_lines(
            gfx,
            rect,
            &[text(model.locale, TextKey::Review)],
            theme,
            Visual::new(
                Hit::ReviewSelection,
                model.can_review(),
                hovered,
                pointer.pressed,
            ),
            model.focus_indicator(Focus::ReviewSelection),
            Emphasis::Default,
        )?;
    }
    paint_top(gfx, layout, model, theme, native_search)?;
    if let Some(rect) = layout.choose_folder {
        let visual = Visual::new(
            Hit::ChooseFolder,
            model.can_choose_folder(),
            hovered,
            pointer.pressed,
        );
        tool(
            gfx,
            rect,
            &text(model.locale, TextKey::ChooseFolder),
            theme,
            visual,
            model.focus_indicator(Focus::ChooseFolder) && model.can_choose_folder(),
        )?;
    }
    let visual = Visual::new(
        layout.action_kind,
        layout.action_enabled,
        hovered,
        pointer.pressed,
    );
    // In the middle of the page it is a button like the others.
    let draw = if layout.activity.is_some() {
        button
    } else {
        tool
    };
    draw(
        gfx,
        layout.action,
        &text(model.locale, layout.action_label()),
        theme,
        visual,
        model.focus_indicator(Focus::Action) && layout.action_enabled,
    )?;
    let visual = Visual::new(Hit::OpenSettings, true, hovered, pointer.pressed);
    let focused = model.focus_indicator(Focus::OpenSettings);
    let ink = tool_back(gfx, layout.open_settings, theme, visual, focused);
    gfx.icon(Icon::Settings, layout.open_settings, ink)?;
    if !model.choose {
        let visual = Visual::new(Hit::Back, true, hovered, pointer.pressed);
        tool(
            gfx,
            layout.back,
            &text(model.locale, TextKey::Volumes),
            theme,
            visual,
            model.focus_indicator(Focus::Back),
        )?;
    }
    Ok(())
}

pub(crate) fn focus_color(theme: Theme, fill: Color, ink: Color) -> Color {
    if theme.accent.contrast(fill) >= 3.0 {
        theme.accent
    } else {
        ink
    }
}

fn paint_top(
    gfx: &mut Graphics,
    layout: &Layout,
    model: &Model,
    theme: Theme,
    native_search: bool,
) -> windows_core::Result<()> {
    let label = |key| text(model.locale, key);
    gfx.glass(layout.top, layout.top.height() / 2.0, true);
    if model.choose {
        gfx.styled(
            &label(TextKey::Volumes),
            padded(layout.back),
            TextStyle::Header,
            theme.text,
        )?;
    } else {
        let origin = match &model.view.target {
            Some(ScanTarget::Volume { key }) => model
                .view
                .volumes
                .volumes
                .iter()
                .find(|volume| volume.key == *key)
                .map(|volume| volume.root.as_str()),
            _ => None,
        };
        let title = origin.map_or_else(
            || label(TextKey::Folders),
            |root| format!("{root}{SEPARATOR}{}", label(TextKey::Folders)),
        );
        let mut heading = layout.heading;
        if !model.folders() {
            heading.right = layout
                .choose_folder
                .map_or(layout.top.right, |rect| rect.left)
                - GAP;
        }
        gfx.styled(&title, heading, TextStyle::Header, theme.text)?;
    }
    if model.folders() {
        let enabled = model.can_search();
        let fill = if enabled || theme.high_contrast {
            theme.surface
        } else {
            theme.background
        };
        let search_focused = enabled && model.focus_indicator(Focus::Search);
        let rim = if search_focused {
            focus_color(theme, fill, theme.text)
        } else {
            theme.border
        };
        panel(
            gfx,
            layout.search,
            layout.search.height() / 2.0,
            fill,
            rim,
            if search_focused { 2.0 } else { 1.0 },
        );
        let icon = Rect {
            left: layout.search.left + 6.0,
            right: layout.search.left + SEARCH_ICON - 2.0,
            ..layout.search
        };
        gfx.icon(Icon::Search, icon, theme.secondary)?;
        if !native_search {
            let (query, color) = if model.query().is_empty() {
                (label(TextKey::Search), theme.secondary)
            } else {
                (
                    model.query().to_owned(),
                    if enabled { theme.text } else { theme.secondary },
                )
            };
            gfx.text(&query, layout.edit, color)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Visual {
    Rest,
    Hover,
    Pressed,
    Disabled,
}

impl Visual {
    pub(crate) fn new(hit: Hit, enabled: bool, hovered: Option<Hit>, pressed: Option<Hit>) -> Self {
        if !enabled {
            Self::Disabled
        } else if hovered != Some(hit) {
            Self::Rest
        } else if pressed == Some(hit) {
            Self::Pressed
        } else {
            Self::Hover
        }
    }

    /// For a button that is all of one color, with what is on it in white or in black.
    fn filled(self, color: Color) -> (Color, Color, Color) {
        let [white, black] = [0xffffff, 0x000000].map(Color::rgb);
        let ink = if color.contrast(white) >= 4.5 {
            white
        } else {
            black
        };
        let fill = match self {
            // Away from the ink, so that it is read as well as before.
            Self::Hover => color.mix(if ink == white { black } else { white }, 0.1),
            Self::Pressed => color.mix(if ink == white { black } else { white }, 0.2),
            Self::Rest | Self::Disabled => color,
        };
        (fill, fill, ink)
    }

    fn colors(self, theme: Theme) -> (Color, Color, Color) {
        use Visual::*;
        if theme.high_contrast {
            match self {
                Rest => (theme.surface, theme.border, theme.text),
                Hover => (theme.surface, theme.accent, theme.text),
                Pressed => (theme.text, theme.accent, theme.background),
                Disabled => (theme.background, theme.background, theme.secondary),
            }
        } else {
            match self {
                Rest => (theme.surface, theme.border, theme.text),
                Hover => (
                    theme.surface.mix(theme.text, 0.07),
                    theme.border,
                    theme.text,
                ),
                Pressed => (
                    theme.surface.mix(theme.text, 0.16),
                    theme.border,
                    theme.text,
                ),
                Disabled => (theme.background, theme.background, theme.secondary),
            }
        }
    }
}

pub(crate) fn panel(
    gfx: &mut Graphics,
    rect: Rect,
    radius: f32,
    fill: Color,
    rim: Color,
    stroke: f32,
) {
    gfx.round(rect, radius, rim);
    gfx.round(rect.inset(stroke, stroke), radius - stroke, fill);
}

pub(crate) fn button(
    gfx: &mut Graphics,
    rect: Rect,
    label: &str,
    theme: Theme,
    visual: Visual,
    focused: bool,
) -> windows_core::Result<()> {
    let (fill, rim, ink) = visual.colors(theme);
    let (rim, stroke) = if focused {
        (focus_color(theme, fill, ink), 2.0)
    } else {
        (rim, 1.0)
    };
    panel(gfx, rect, BUTTON_RADIUS, fill, rim, stroke);
    gfx.styled(label, padded(rect), TextStyle::Center, ink)
}

/// The shape of a button of the top bar, flat on the bar. Returns the color of what is on it.
fn tool_back(gfx: &mut Graphics, rect: Rect, theme: Theme, visual: Visual, focused: bool) -> Color {
    let radius = rect.height() / 2.0;
    let (fill, rim, ink) = visual.colors(theme);
    if theme.high_contrast {
        panel(gfx, rect, radius, fill, rim, 1.0);
    } else {
        let strength = match visual {
            Visual::Rest => 0.05,
            Visual::Hover => 0.10,
            Visual::Pressed => 0.18,
            Visual::Disabled => 0.0,
        };
        gfx.tint(rect, radius, theme, strength);
    }
    if focused {
        gfx.focus_ring(rect, radius, focus_color(theme, fill, ink));
    }
    ink
}

fn tool(
    gfx: &mut Graphics,
    rect: Rect,
    label: &str,
    theme: Theme,
    visual: Visual,
    focused: bool,
) -> windows_core::Result<()> {
    let ink = tool_back(gfx, rect, theme, visual, focused);
    gfx.styled(label, padded(rect), TextStyle::Center, ink)
}

/// One track for all the views, with a lens on the one that is shown.
fn paint_tabs(
    gfx: &mut Graphics,
    tabs: [Rect; 5],
    model: &Model,
    theme: Theme,
    hovered: Option<Hit>,
    pressed: Option<Hit>,
) -> windows_core::Result<()> {
    let track = Rect {
        right: tabs[tabs.len() - 1].right,
        ..tabs[0]
    }
    .inset(-TRACK_PAD, -TRACK_PAD);
    gfx.glass(track, track.height() / 2.0, true);
    if !theme.high_contrast && !theme.dark {
        // A darker track makes the lens look raised.
        gfx.tint(track, track.height() / 2.0, theme, 0.04);
    }
    for (tab, rect) in Tab::ALL.into_iter().zip(tabs) {
        let radius = rect.height() / 2.0;
        let shown = tab == model.shown_tab();
        let strength = match Visual::new(Hit::Tab(tab), true, hovered, pressed) {
            Visual::Hover => 0.05,
            Visual::Pressed => 0.10,
            _ => 0.0,
        };
        if shown {
            gfx.lens(rect, theme);
        } else if strength > 0.0 && theme.high_contrast {
            panel(gfx, rect, radius, theme.surface, theme.accent, 1.0);
        } else {
            gfx.tint(rect, radius, theme, strength);
        }
        if model.focus_indicator(Focus::Tab(tab)) {
            gfx.focus_ring(rect, radius, focus_color(theme, theme.surface, theme.text));
        }
        let ink = if shown { theme.text } else { theme.secondary };
        let label = text(model.locale, tab.label());
        // The label can be as wide as the tab.
        gfx.styled(&label, rect, TextStyle::Center, ink)?;
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Emphasis {
    Plain,
    Default,
    /// What it does cannot be undone.
    Danger,
}

pub(crate) fn button_lines(
    gfx: &mut Graphics,
    rect: Rect,
    labels: &[String],
    theme: Theme,
    visual: Visual,
    focused: bool,
    emphasis: Emphasis,
) -> windows_core::Result<()> {
    let stands_out = emphasis != Emphasis::Plain && visual != Visual::Disabled;
    let (fill, rim, ink) = match emphasis {
        Emphasis::Danger if stands_out && !theme.high_contrast => {
            visual.filled(Color::rgb(0xb3261e))
        }
        Emphasis::Default if stands_out && !theme.high_contrast => visual.filled(theme.accent),
        _ => visual.colors(theme),
    };
    if stands_out && !theme.high_contrast {
        panel(gfx, rect, BUTTON_RADIUS, fill, rim, 1.0);
        if focused {
            // Inside, where it is seen whatever is around the button.
            gfx.focus_ring(rect.inset(2.0, 2.0), BUTTON_RADIUS - 2.0, ink);
        }
    } else {
        let (rim, stroke) = if focused {
            (focus_color(theme, fill, ink), 2.0)
        } else if stands_out {
            (theme.text, 2.0)
        } else {
            (rim, 1.0)
        };
        panel(gfx, rect, BUTTON_RADIUS, fill, rim, stroke);
    }
    let offset = (rect.height() - labels.len() as f32 * LINE) / 2.0;
    for (index, label) in labels.iter().enumerate() {
        gfx.styled(
            label,
            line(rect, offset + index as f32 * LINE, LINE),
            TextStyle::Center,
            ink,
        )?;
    }
    Ok(())
}

fn paint_volumes(
    gfx: &mut Graphics,
    layout: &Layout,
    model: &Model,
    theme: Theme,
    hovered: Option<Hit>,
    pressed: Option<Hit>,
) -> windows_core::Result<()> {
    gfx.styled(
        &text(model.locale, volume_heading(model)),
        layout.volume_heading,
        TextStyle::Header,
        theme.secondary,
    )?;
    if let Some(rect) = layout.journal {
        let enabled = model.can_open_journal();
        button(
            gfx,
            rect,
            &text(model.locale, TextKey::Journal),
            theme,
            Visual::new(Hit::Journal, enabled, hovered, pressed),
            model.focus_indicator(Focus::Journal) && enabled,
        )?;
    }
    if let Some(restart) = layout.restart {
        let visual = Visual::new(Hit::Restart, model.can_restart(), hovered, pressed);
        button(
            gfx,
            restart.button,
            &text(model.locale, TextKey::RestartAsAdmin),
            theme,
            visual,
            model.focus_indicator(Focus::Restart),
        )?;
        gfx.text(
            &text(model.locale, TextKey::RestartAsAdminHelp),
            restart.help,
            theme.secondary,
        )?;
    }
    let listing = &model.view.volumes;
    for index in 0..layout.volume_limit {
        let rank = (model.volumes.first + u64::from(index)) as usize;
        let card = layout.volume_card(index);
        let inner = card.inset(CARD_INSET, 0.0);
        if let Some(volume) = listing.volumes.get(rank) {
            let visual = Visual::new(
                Hit::Drive(volume.key),
                model.view.error != Some(Problem::WorkerStopped),
                hovered,
                pressed,
            );
            let (fill, rim, ink) = visual.colors(theme);
            let (rim, stroke) =
                if model.focus_indicator(Focus::List) && model.drive_current == rank as u64 {
                    (focus_color(theme, fill, ink), 2.0)
                } else {
                    (rim, 1.0)
                };
            panel(gfx, card, CARD_RADIUS, fill, rim, stroke);
            let [name, total, used, free] = volume_labels(model, volume);
            let amount_ink = if theme.high_contrast {
                ink
            } else {
                theme.secondary
            };
            let right_width = 132.0;
            let mut title = line(inner, 4.0, 22.0);
            title.right -= right_width;
            let icon = Rect {
                right: title.left + 16.0,
                ..title
            };
            gfx.icon(Icon::Drive, icon, amount_ink)?;
            title.left = icon.right + 7.0;
            gfx.styled(&name, title, TextStyle::Header, ink)?;
            let right = Rect::new(
                inner.right - right_width,
                inner.top,
                inner.right,
                inner.bottom,
            );
            gfx.styled(
                &total,
                line(right, 4.0, 22.0),
                TextStyle::Numeric,
                amount_ink,
            )?;
            gfx.text(&used, line(inner, 27.0, 18.0), amount_ink)?;
            gfx.styled(
                &free,
                line(right, 27.0, 18.0),
                TextStyle::Numeric,
                amount_ink,
            )?;
            if let Some(share) = volume_fill(volume.total, volume.free) {
                bar(
                    gfx,
                    line(inner, 50.0, 5.0),
                    f32::from(share) / 10_000.0,
                    theme,
                );
            }
        } else if let Some(skipped) = rank
            .checked_sub(listing.volumes.len())
            .and_then(|index| listing.skipped.get(index))
        {
            panel(
                gfx,
                card,
                CARD_RADIUS,
                theme.background,
                theme.background,
                1.0,
            );
            gfx.styled(
                &skipped.root,
                line(inner, 3.0, 21.0),
                TextStyle::Header,
                theme.secondary,
            )?;
            let reason = text(model.locale, TextKey::SkippedVolume(skipped.reason));
            let lines = wrap(&reason, inner.width(), |text| gfx.width(text));
            for (index, message) in lines.iter().enumerate() {
                gfx.text(
                    message,
                    line(inner, 25.0 + index as f32 * LINE, LINE),
                    theme.secondary,
                )?;
            }
        } else {
            break;
        }
    }
    if model.focus_indicator(Focus::List)
        && !(model.volumes.first..model.volumes.first + u64::from(layout.volume_limit))
            .contains(&model.drive_current)
    {
        gfx.focus_ring(
            layout.volumes,
            CARD_RADIUS,
            focus_color(theme, theme.background, theme.text),
        );
    }
    paint_scrollbar(gfx, &model.volumes, layout.volumes, theme);
    Ok(())
}

fn paint_activity(
    gfx: &mut Graphics,
    card: Rect,
    model: &Model,
    theme: Theme,
) -> windows_core::Result<()> {
    panel(gfx, card, CARD_RADIUS, theme.surface, theme.border, 1.0);
    let inner = card.inset(24.0, 0.0);
    gfx.styled(
        &text(model.locale, activity_heading(model)),
        line(inner, 17.0, 32.0),
        TextStyle::Title,
        theme.text,
    )?;
    if let Some(error) = model.view.error {
        let message = text(model.locale, TextKey::Problem(error));
        let lines = wrap(&message, inner.width(), |text| gfx.width(text));
        for (index, message) in lines.iter().enumerate() {
            gfx.text(
                message,
                line(inner, 58.0 + index as f32 * LINE, LINE),
                theme.secondary,
            )?;
        }
    } else if model.cancellable() {
        if let Some(items) = scan_items(model.view.progress) {
            gfx.text(
                &text(model.locale, TextKey::Items(items)),
                line(inner, 55.0, 22.0),
                theme.secondary,
            )?;
        }
        if let Some((done, total)) = model.view.progress.and_then(|progress| progress.bytes)
            && total > 0
        {
            bar(
                gfx,
                line(inner, 92.0, 6.0),
                done as f32 / total as f32,
                theme,
            );
        }
    }
    Ok(())
}

fn paint_bottom(gfx: &mut Graphics, layout: &Layout, theme: Theme) -> windows_core::Result<()> {
    if !layout.notice_lines.is_empty() {
        panel(
            gfx,
            layout.notices,
            BUTTON_RADIUS,
            theme.surface,
            theme.border,
            1.0,
        );
        let inner = layout.notices.inset(CARD_INSET, 0.0);
        for (index, notice) in layout.notice_lines.iter().enumerate() {
            gfx.text(
                notice,
                line(inner, 6.0 + index as f32 * LINE, LINE),
                theme.text,
            )?;
        }
    }
    if !layout.status_lines.is_empty() {
        let radius = if layout.clear_selection.is_some() {
            BUTTON_RADIUS
        } else {
            layout.status.height() / 2.0
        };
        gfx.glass(layout.status, radius, true);
        let inner = layout.status.inset(STATUS_INSET, 0.0);
        for (index, message) in layout.status_lines.iter().enumerate() {
            gfx.text(
                message,
                line(inner, 7.0 + index as f32 * LINE, LINE),
                theme.secondary,
            )?;
        }
    }
    Ok(())
}

pub(crate) fn line(rect: Rect, offset: f32, height: f32) -> Rect {
    Rect::new(
        rect.left,
        rect.top + offset,
        rect.right,
        rect.top + offset + height,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ElevationState, input::tab_focus, uia::accessibility_snapshot};
    use gigasift_app::ScanProgress;
    use gigasift_app::text::Locale;

    #[test]
    fn filled_buttons_can_be_read_in_any_color() {
        for color in [
            0x0067c0, 0x72b5ff, 0xb3261e, 0xffb900, 0x767676, 0x777777, 0, 0xffffff,
        ] {
            for visual in [Visual::Rest, Visual::Hover, Visual::Pressed] {
                let (fill, _, ink) = visual.filled(Color::rgb(color));
                assert!(ink.contrast(fill) >= 4.5, "{color:06x}");
            }
        }
    }

    #[test]
    fn scan_item_count_waits_for_the_first_items() {
        let mut model = Model::new(Locale::En);
        model.choose = false;
        model.view.phase = Phase::Scanning;
        let dpi = Dpi::new(96);
        let bounds = AccessBounds {
            right: 900,
            bottom: 700,
            ..AccessBounds::default()
        };
        let size = (900, 700);
        let layout = Layout::new(size, dpi, &model, &mut Text::new().unwrap());
        let band = line(layout.activity.unwrap().inset(24.0, 0.0), 55.0, 22.0);
        let mut graphics =
            Graphics::new(windows::Win32::Foundation::HWND::default(), size, dpi).unwrap();
        let theme = Theme::build(false, Color::rgb(0x0067c0), true, None);
        let drawn =
            [(None, None), (Some(0), None), (Some(42), Some(42))].map(|(sample, expected)| {
                model.view.progress = sample.map(|items| ScanProgress {
                    items,
                    bytes: Some((1, 2)),
                });
                let access = layout.accessibility(&model, dpi, (0, 0), bounds, false, false);
                let item_label = access
                    .nodes
                    .iter()
                    .find(|node| node.id == AccessId::Text(4));
                assert_eq!(
                    item_label.map(|node| node.name.clone()),
                    expected.map(|items| text(model.locale, TextKey::Items(items)))
                );
                assert_eq!(
                    accessibility_snapshot(model.view.clone(), access).progress,
                    expected
                );
                paint(
                    &mut graphics,
                    &layout,
                    &model,
                    theme,
                    false,
                    Pointer::default(),
                )
                .unwrap();
                let mut bitmap = Vec::new();
                graphics.write_bmp(&mut bitmap).unwrap();
                // The test BMP is top-down with four bytes per pixel.
                let left = 4 * dpi.pixels(band.left) as usize;
                let right = 4 * dpi.pixels(band.right) as usize;
                (dpi.pixels(band.top)..dpi.pixels(band.bottom)).any(|y| {
                    let offset = 54 + 4 * size.0 as usize * y as usize;
                    let row = &bitmap[offset + left..offset + right];
                    let (pixels, _) = row.as_chunks::<4>();
                    pixels.iter().any(|pixel| pixel != pixels.last().unwrap())
                })
            });
        assert_eq!(drawn, [false, false, true], "ink in the item count band");
    }

    #[test]
    fn restart_is_tabbable_without_crowding_the_narrow_drive_picker() {
        let mut measure = Text::new().unwrap();
        let dpi = Dpi::new(144);
        for locale in [Locale::En, Locale::It] {
            let mut model = Model::new(locale);
            model.listed = true;
            model.elevation = ElevationState::Ready;
            let layout = Layout::new((675, 540), dpi, &model, &mut measure);
            let restart = layout.restart.expect("restart button");
            let order = layout.focus_order(&model);
            assert_eq!(
                tab_focus(&order, Focus::OpenSettings, false),
                Focus::Restart
            );
            assert_eq!(tab_focus(&order, Focus::Restart, true), Focus::OpenSettings);
            model.focus = Focus::Restart;
            assert!(matches!(
                layout.focus_hit(&model, model.focus),
                Some(Hit::Restart)
            ));
            assert!(restart.button.left >= 0.0 && restart.button.right <= 450.0);
            assert!(layout.choose_folder.unwrap().right <= layout.action.left);
            assert!(restart.button.top >= layout.action.bottom);
            assert!(
                restart.help.width() >= measure.width(&text(locale, TextKey::RestartAsAdminHelp))
            );
            assert!(restart.button.bottom.max(restart.help.bottom) <= layout.volumes.top);
            assert!(layout.volume_limit > 0);
        }
    }

    #[test]
    fn elevated_drive_picker_has_no_restart_button() {
        let model = Model::new(Locale::En);
        let layout = Layout::new((450, 400), Dpi::new(96), &model, &mut Text::new().unwrap());
        assert!(layout.restart.is_none());
        assert!(!layout.focus_order(&model).contains(&Focus::Restart));
    }

    #[test]
    fn status_uses_two_lines_before_dropping_the_lowest_priority() {
        let entries = || {
            vec![
                (3, "Quick scan".into()),
                (8, "Unreadable: 2".into()),
                (0, "Unattributed space".into()),
            ]
        };
        let measure = |text: &str| text.chars().count() as f32;
        assert_eq!(pack_status(entries(), 60.0, measure).len(), 1);
        assert_eq!(
            pack_status(entries(), 30.0, measure),
            ["Quick scan  ·  Unreadable: 2", "Unattributed space",]
        );
        assert_eq!(
            pack_status(entries(), 16.0, measure),
            ["Quick scan", "Unreadable: 2"]
        );
        assert_eq!(
            pack_status(entries(), 13.0, measure),
            ["Quick scan", "Unreadable: 2"]
        );
    }

    #[test]
    fn every_button_and_card_state_keeps_its_text_readable() {
        for dark in [false, true] {
            let theme = Theme::build(dark, Color::rgb(0x0067c0), true, None);
            for visual in [
                Visual::Rest,
                Visual::Hover,
                Visual::Pressed,
                Visual::Disabled,
            ] {
                let (fill, _, ink) = visual.colors(theme);
                assert!(ink.contrast(fill) >= 4.5);
                assert!(theme.secondary.contrast(fill) >= 4.5);
            }
            for accent in [0x000000, 0xffffff] {
                let selected = theme.surface.mix(Color::rgb(accent), 0.13);
                assert!(theme.text.contrast(selected) >= 4.5);
                assert!(theme.secondary.contrast(selected) >= 4.5);
            }
        }
    }
}
