//! Orchestration of a running TUI: focus, pages, data resolution, hooks,
//! mouse routing, and the result record. Widget-specific behaviour lives in
//! `widgets/*`; the session only applies the [`Effect`]s they return.
use crate::app::{TuiApp, merge_context, widget_to_record};
use crate::filter::Filter;
use crate::hooks::{self, HookAction, HookOutcome, call_closure};
use crate::image::Images;
use crate::keys::{KeyPress, normalize_bind, single_char};
use crate::layout::{SplitterHandle, assign_areas, subtree_ids};
use crate::stream::trim_front;
use crate::theme::{FileFacts, FileKind, FileStyle, Theme};
use crate::tree::TreeRow;
use crate::widget::{Effect, PreviewState, Size, Widget, WidgetKind, WidgetState};
use crate::widgets::label::Slot;
use crate::widgets::split::{SplitDir, SplitWidget};
use crossterm::event::{Event, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
use lscolors::LsColors;
use nu_color_config::StyleComputer;
use nu_engine::get_columns;
use nu_explore::style::create_lscolors;
use nu_protocol::engine::{Closure, EngineState, Stack};
use nu_protocol::{Config, Record, Span, Value};
use nu_utils::get_ls_colors;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs::Metadata;
use std::ops::Deref;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Submit,
    Quit,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub action: Action,
    pub selected: Value,
}

/// The rows a list widget shows. Unfiltered rows are borrowed straight
/// from the data, so asking for them costs nothing; filtered rows are a
/// copy shared through the session's cache.
pub enum Rows<'a> {
    Borrowed(&'a [Value]),
    Shared(Rc<SharedRows>),
}

/// Rows computed once and cached: a filter's matches, or a tree's visible
/// nodes.
#[derive(Debug)]
pub struct SharedRows {
    rows: Vec<Value>,
    /// Where each row sits in the unfiltered list, ascending. A tree's
    /// unfiltered list is its open nodes (see [`TreeRow::source`]).
    sources: Vec<usize>,
}

impl Rows<'_> {
    /// Where each shown row sits in the unfiltered list, ascending. `None`
    /// when shown row `i` is row `i` of that list.
    fn sources(&self) -> Option<&[usize]> {
        match self {
            Rows::Shared(shared) => Some(&shared.sources),
            Rows::Borrowed(_) => None,
        }
    }

    /// Where shown row `i` sits in the unfiltered list. The highlight, check
    /// marks, and `--index` count rows of that list, so a filter cannot move
    /// them to another row.
    pub fn source(&self, i: usize) -> Option<usize> {
        match self.sources() {
            Some(sources) => sources.get(i).copied(),
            None => (i < self.len()).then_some(i),
        }
    }

    /// The shown position closest to row `source` of the unfiltered list:
    /// that row, else the first shown row after it, else the last shown
    /// row. `None` when nothing is shown. This is where a highlight on a
    /// row the filter hides is drawn.
    pub fn nearest(&self, source: usize) -> Option<usize> {
        let last = self.len().checked_sub(1)?;
        let pos = match self.sources() {
            Some(sources) => sources.partition_point(|&s| s < source),
            None => source,
        };
        Some(pos.min(last))
    }
}

impl Deref for Rows<'_> {
    type Target = [Value];

    fn deref(&self) -> &[Value] {
        match self {
            Rows::Borrowed(rows) => rows,
            Rows::Shared(shared) => &shared.rows,
        }
    }
}

/// One entry in the tab bar: a top-level `Tab` widget.
#[derive(Debug, Clone)]
pub struct Page {
    pub title: String,
    /// Widget id of the tab, or `None` for the implicit page when there are
    /// no top-level tabs.
    pub id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogDrag {
    Move { grab_x: u16, grab_y: u16 },
    Resize,
}

/// A hook that wants the terminal, from `{action: suspend}`.
#[derive(Debug, Clone)]
pub struct Suspend {
    pub hook: Closure,
    /// Where its output starts; the TUI stays on screen round it.
    pub area: Option<Rect>,
    /// What followed it in a list of actions, applied after the hook.
    pub rest: Vec<HookOutcome>,
}

/// The floating window of `tui run --dialog`.
#[derive(Debug, Clone)]
pub struct DialogFrame {
    pub rect: Rect,
    pub screen: Rect,
    drag: Option<DialogDrag>,
}

impl DialogFrame {
    pub fn close_area(&self) -> Rect {
        Rect {
            x: self
                .rect
                .x
                .saturating_add(self.rect.width.saturating_sub(3)),
            y: self.rect.y,
            width: self.rect.width.min(3),
            height: 1,
        }
    }

    pub fn title_area(&self) -> Rect {
        Rect {
            x: self.rect.x,
            y: self.rect.y,
            width: self.rect.width.saturating_sub(3),
            height: 1,
        }
    }

    pub fn resize_area(&self) -> Rect {
        Rect {
            x: self
                .rect
                .x
                .saturating_add(self.rect.width.saturating_sub(2)),
            y: self
                .rect
                .y
                .saturating_add(self.rect.height.saturating_sub(2)),
            width: self.rect.width.min(2),
            height: self.rect.height.min(2),
        }
    }
}

fn clamp_dialog(rect: Rect, screen: Rect) -> Rect {
    let width = rect.width.clamp(20, screen.width.max(20));
    let height = rect.height.clamp(8, screen.height.max(8));
    let max_x = screen.x + screen.width.saturating_sub(width);
    let max_y = screen.y + screen.height.saturating_sub(height);
    Rect {
        x: rect.x.min(max_x).max(screen.x),
        y: rect.y.min(max_y).max(screen.y),
        width,
        height,
    }
}

/// Whether following `from` would make `id` follow itself: `from` is `id`,
/// or its chain of sources reaches `id`. The chains in `sources` end,
/// because [`Session::sources`] adds no link that closes a loop.
fn leads_to(sources: &HashMap<String, String>, from: &str, id: &str) -> bool {
    std::iter::successors(Some(from), |at| sources.get(*at).map(String::as_str)).any(|at| at == id)
}

#[derive(Debug, Clone)]
pub struct Session {
    pub app: TuiApp,
    /// Child-index path of every widget id (see [`TuiApp::paths`]).
    pub paths: HashMap<String, Vec<usize>>,
    /// Runtime state of every widget, keyed by id.
    pub states: HashMap<String, WidgetState>,
    /// Data produced for widgets that follow a source (`--from`, a source
    /// closure).
    derived: HashMap<String, Value>,
    /// The (source id, source row, pane size, view context) each derived
    /// value was computed from, so unchanged selections do not re-run
    /// closures, and a resize or a context write does. Only a preview's
    /// closure sees the context; for other widgets it is nothing.
    derived_key: HashMap<String, (String, Value, (u16, u16), Value)>,
    pub page: usize,
    pub focused: Option<String>,
    /// The chords of a bind sequence typed so far (`m` of `m s`). The key
    /// panel lists what can follow; a key that continues no bind drops it.
    pub pending: Vec<String>,
    /// A hook waiting for the terminal (`{action: suspend}`); the runtime
    /// takes it, hands the terminal over, and runs it.
    pub suspend: Option<Suspend>,
    /// What the last layout covered: the screen, or the dialog's content.
    pub laid_out: Rect,
    pub areas: HashMap<String, Rect>,
    pub handles: Vec<SplitterHandle>,
    pub tab_areas: Vec<Rect>,
    /// Split id and handle index being dragged.
    pub dragging: Option<(String, usize)>,
    pub outcome: Option<Outcome>,
    pub cwd: PathBuf,
    /// Engine used to run hooks, source closures, and previews. Absent in
    /// unit tests.
    pub engine: Option<(EngineState, Stack)>,
    pub stream_live: bool,
    /// A hook replaced the shared data, so streamed rows no longer go there.
    data_from_hook: bool,
    /// An `--on-select` hook is running (see [`Effect::Selected`]).
    in_on_select: bool,
    pub dialog: Option<DialogFrame>,
    /// The frame of the TUI whose hook opened this one as a dialog, drawn
    /// dimmed behind the dialog (see [`crate::runtime::run`]).
    pub underlay: Option<ratatui::buffer::Buffer>,
    pub theme: Theme,
    /// `LS_COLORS`, for the path cells no `file_styles` rule colors.
    pub ls_colors: LsColors,
    /// `$env.config.ls.use_ls_colors`.
    pub use_ls_colors: bool,
    /// Last failure from a hook or source closure; shown on the status bar.
    pub error: Option<String>,
    /// The graphics protocol previews encode images with. `None` until
    /// [`Session::enable_images`], or when `$env.config.tui.image_protocol`
    /// is `none`: previews then describe an image instead of drawing it.
    pub images: Option<Images>,
    /// Filtered rows per widget, kept until data, a filter, or a selection
    /// changes. A frame asks for rows several times; a 100k-row list must
    /// not be filtered and cloned each time.
    rows_cache: RefCell<HashMap<String, Rc<SharedRows>>>,
    /// Flattened tree rows per tree widget, kept on the same terms.
    tree_cache: RefCell<HashMap<String, Rc<Vec<TreeRow>>>>,
}

/// The file one path cell stands for. Every path cell builds one each frame,
/// so the disk is asked at most once for each fact, and only when a color, a
/// rule or an icon needs it.
pub struct FileMeta<'a> {
    row: &'a Value,
    disk: PathBuf,
    lstat: OnceCell<Option<Metadata>>,
    target: OnceCell<Option<Metadata>>,
    rule: OnceCell<Option<&'a FileStyle>>,
}

impl FileMeta<'_> {
    /// The file's own metadata: a symlink's, not its target's.
    fn lstat(&self) -> Option<&Metadata> {
        self.lstat
            .get_or_init(|| self.disk.symlink_metadata().ok())
            .as_ref()
    }

    /// The metadata of what the path leads to. Only a symlink costs a
    /// second look at the disk; `None` for one with no target.
    fn target(&self) -> Option<&Metadata> {
        match self.lstat() {
            Some(meta) if meta.is_symlink() => self
                .target
                .get_or_init(|| std::fs::metadata(&self.disk).ok())
                .as_ref(),
            meta => meta,
        }
    }
}

/// The file's mode as `ls -l` shows it. Windows has none.
fn mode_string(meta: &Metadata) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(umask::Mode::from(meta.permissions().mode()).to_string())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

impl Session {
    #[cfg(test)]
    pub fn new(app: TuiApp) -> Self {
        Self::with_engine(app, PathBuf::from("."), None)
    }

    pub fn with_engine(app: TuiApp, cwd: PathBuf, engine: Option<(EngineState, Stack)>) -> Self {
        let states = app
            .iter()
            .map(|w| {
                let mut state = w.kind.init_state();
                // A split's live sizes cover every child from the start so
                // handles can be dragged before any layout pass.
                if let (WidgetKind::Split(split), Some(sizes)) = (&w.kind, state.as_split_mut()) {
                    sizes.sizes = split.sizes_for(w.children.len());
                }
                (w.id.clone(), state)
            })
            .collect();
        let paths = app.paths();
        let (theme, ls_colors, use_ls_colors) = match &engine {
            Some((engine_state, stack)) => (
                Theme::from_config(engine_state, stack, &app.theme),
                create_lscolors(engine_state, stack),
                stack.get_config(engine_state).ls.use_ls_colors,
            ),
            None => (Theme::default(), get_ls_colors(None), true),
        };
        let mut session = Self {
            app,
            paths,
            states,
            derived: HashMap::new(),
            derived_key: HashMap::new(),
            page: 0,
            focused: None,
            areas: HashMap::new(),
            handles: Vec::new(),
            tab_areas: Vec::new(),
            dragging: None,
            outcome: None,
            cwd,
            engine,
            stream_live: false,
            data_from_hook: false,
            in_on_select: false,
            dialog: None,
            pending: Vec::new(),
            suspend: None,
            laid_out: Rect::default(),
            underlay: None,
            theme,
            ls_colors,
            use_ls_colors,
            error: None,
            images: None,
            rows_cache: RefCell::new(HashMap::new()),
            tree_cache: RefCell::new(HashMap::new()),
        };
        // Derived values wait for the first layout pass, which knows the
        // pane sizes their closures see.
        session.focused = session.default_focus();
        session
    }

    // ----- tree queries -------------------------------------------------

    /// The widget with `id`, found by its child-index path. The tree does not
    /// change after [`Session::new`], so `paths` stays valid, and the lookup
    /// walks one branch instead of every widget.
    pub fn widget(&self, id: &str) -> Option<&Widget> {
        self.paths.get(id).and_then(|path| self.app.at_path(path))
    }

    pub fn kind(&self, id: &str) -> Option<&WidgetKind> {
        self.app.widget_kind(id)
    }

    pub fn state(&self, id: &str) -> Option<&WidgetState> {
        self.states.get(id)
    }

    pub fn is_focused(&self, id: &str) -> bool {
        self.focused.as_deref() == Some(id)
    }

    /// Tab-bar entries: top-level `Tab` widgets in order, or one implicit
    /// page when there are none.
    pub fn pages(&self) -> Vec<Page> {
        let pages: Vec<Page> = self
            .app
            .widgets
            .iter()
            .filter_map(|w| match &w.kind {
                WidgetKind::Tab(tab) => Some(Page {
                    title: tab.title.clone(),
                    id: Some(w.id.clone()),
                }),
                _ => None,
            })
            .collect();
        if pages.is_empty() {
            vec![Page {
                title: "main".into(),
                id: None,
            }]
        } else {
            pages
        }
    }

    /// The tab bar shows whenever any top-level tab exists.
    pub fn has_tabs(&self) -> bool {
        self.app
            .widgets
            .iter()
            .any(|w| matches!(w.kind, WidgetKind::Tab(_)))
    }

    /// Ids of the widgets on screen right now, preorder: bare content roots
    /// and the active tab's subtree. Chrome and hidden tabs are excluded.
    pub fn visible_ids(&self) -> Vec<String> {
        let active = self.pages().get(self.page).and_then(|p| p.id.clone());
        let mut out = Vec::new();
        for (i, w) in self.app.widgets.iter().enumerate() {
            match &w.kind {
                WidgetKind::Tab(_) => {
                    if Some(&w.id) == active.as_ref() {
                        out.extend(subtree_ids(&self.app, &[i]));
                    }
                }
                k if k.is_chrome() => {}
                _ => out.extend(subtree_ids(&self.app, &[i])),
            }
        }
        out
    }

    fn visible_widgets(&self) -> impl Iterator<Item = &Widget> {
        self.visible_ids()
            .into_iter()
            .filter_map(|id| self.app.widget(&id))
    }

    /// Tab order: top-level menu/search first, then visible leaves, then
    /// visible splits last.
    pub fn focusable_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .app
            .widgets
            .iter()
            .filter(|w| matches!(w.kind, WidgetKind::Menu(_) | WidgetKind::Search(_)))
            .map(|w| w.id.clone())
            .collect();
        let visible: Vec<&Widget> = self.visible_widgets().collect();
        ids.extend(
            visible
                .iter()
                .filter(|w| w.kind.is_focusable() && !w.kind.is_container())
                .map(|w| w.id.clone()),
        );
        ids.extend(
            visible
                .iter()
                .filter(|w| matches!(w.kind, WidgetKind::Split(_)))
                .map(|w| w.id.clone()),
        );
        ids
    }

    /// Focus the widget marked `--focus` if one is reachable, else the most
    /// useful widget on the page: a list before an input, an input before
    /// chrome.
    pub fn default_focus(&self) -> Option<String> {
        let ids = self.focusable_ids();
        if let Some(id) = ids
            .iter()
            .find(|id| self.widget(id).is_some_and(|w| w.focus))
        {
            return Some(id.clone());
        }
        let rank = |k: &WidgetKind| match k {
            WidgetKind::Table(_) => 0,
            WidgetKind::Select(_) => 1,
            WidgetKind::Tree(_) => 2,
            WidgetKind::Log(_) => 3,
            WidgetKind::TextBox(_) => 4,
            WidgetKind::Search(_) => 5,
            WidgetKind::Button(_) => 6,
            WidgetKind::Menu(_) => 7,
            _ => 8,
        };
        ids.into_iter()
            .min_by_key(|id| self.kind(id).map(rank).unwrap_or(9))
    }

    /// Whether the focused widget wants every key: a text input, or a menu
    /// with its dropdown open. Plain-letter binds do not fire then.
    pub fn is_capturing(&self) -> bool {
        self.focused
            .as_deref()
            .and_then(|id| Some((self.kind(id)?, self.state(id)?)))
            .is_some_and(|(kind, state)| kind.captures_keys(state))
    }

    pub fn is_resizing(&self) -> bool {
        self.dragging.is_some() || self.dialog.as_ref().is_some_and(|d| d.drag.is_some())
    }

    // ----- data ---------------------------------------------------------

    /// The value a widget shows: its own `--data`, else what its source
    /// produced, else the nearest ancestor's data, else the outer pipeline's.
    pub fn data_for(&self, id: &str) -> &Value {
        if let Some(w) = self.widget(id)
            && let Some(data) = &w.data
        {
            return data;
        }
        if let Some(value) = self.derived.get(id) {
            return value;
        }
        if let Some(path) = self.paths.get(id) {
            for depth in (1..path.len()).rev() {
                if let Some(ancestor) = self.app.at_path(&path[..depth])
                    && let Some(data) = &ancestor.data
                {
                    return data;
                }
            }
        }
        &self.app.data
    }

    /// What a source closure produced for `id`, if it follows one.
    pub fn derived(&self, id: &str) -> Option<&Value> {
        self.derived.get(id)
    }

    /// Rows of a list widget after filtering. Unfiltered rows are borrowed
    /// from the data; filtered rows are computed once and shared until
    /// something changes them (see [`Session::invalidate_rows`]). A tree
    /// lists the values of its visible nodes; a select its items.
    pub fn rows(&self, id: &str) -> Rows<'_> {
        if let Some(rows) = self.rows_cache.borrow().get(id) {
            return Rows::Shared(Rc::clone(rows));
        }
        match self.kind(id) {
            Some(WidgetKind::Tree(_)) => {
                let nodes = self.tree_rows(id);
                self.share_rows(
                    id,
                    SharedRows {
                        rows: nodes.iter().map(|r| r.value.clone()).collect(),
                        sources: nodes.iter().map(|r| r.source).collect(),
                    },
                )
            }
            Some(_) => self.filtered(id, self.source_rows(id)),
            None => Rows::Borrowed(&[]),
        }
    }

    /// The unfiltered rows of a table or select: its items, else its data.
    /// Check marks and `--index` count rows of this list.
    pub fn source_rows(&self, id: &str) -> &[Value] {
        match self.kind(id) {
            Some(WidgetKind::Select(select)) => select.items_or_data(id, self),
            _ => as_list(self.data_for(id)),
        }
    }

    /// `rows` through the filter on widget `id`: borrowed as they are when
    /// nothing filters them, else filtered once and cached.
    fn filtered<'a>(&'a self, id: &str, rows: &'a [Value]) -> Rows<'a> {
        let filter = self.filter_for(id);
        if filter.is_empty() {
            return Rows::Borrowed(rows);
        }
        let sources = filter.matching(rows);
        let shared = SharedRows {
            rows: sources
                .iter()
                .filter_map(|&i| rows.get(i).cloned())
                .collect(),
            sources,
        };
        self.share_rows(id, shared)
    }

    fn share_rows(&self, id: &str, rows: SharedRows) -> Rows<'_> {
        let rows = Rc::new(rows);
        self.rows_cache
            .borrow_mut()
            .insert(id.to_string(), Rc::clone(&rows));
        Rows::Shared(rows)
    }

    /// The visible rows of a tree widget, flattened once per change.
    pub fn tree_rows(&self, id: &str) -> Rc<Vec<TreeRow>> {
        if let Some(rows) = self.tree_cache.borrow().get(id) {
            return Rc::clone(rows);
        }
        let rows = match (self.kind(id), self.state(id).and_then(WidgetState::as_tree)) {
            (Some(WidgetKind::Tree(tree)), Some(state)) => tree.rows_with(id, state, self),
            _ => Vec::new(),
        };
        let rows = Rc::new(rows);
        self.tree_cache
            .borrow_mut()
            .insert(id.to_string(), Rc::clone(&rows));
        rows
    }

    /// Forget cached rows. Called whenever data, a filter, a selection, or
    /// an expansion may have changed.
    fn invalidate_rows(&self) {
        self.rows_cache.borrow_mut().clear();
        self.tree_cache.borrow_mut().clear();
    }

    /// Resolved columns of a table: `--columns`, else the data's columns,
    /// else one `item` column for scalars.
    pub fn columns_for(&self, id: &str) -> Vec<String> {
        if let Some(WidgetKind::Table(table)) = self.kind(id)
            && !table.columns.is_empty()
        {
            return table.columns.clone();
        }
        // Read the columns from the first rows only, so a long list is not
        // walked every frame.
        let rows = as_list(self.data_for(id));
        let cols = get_columns(&rows[..rows.len().min(200)]);
        if cols.is_empty() {
            vec!["item".into()]
        } else {
            cols
        }
    }

    /// The filter applied to widget `id`: its own captured chord, else the
    /// search box that scopes it.
    pub fn filter_for(&self, id: &str) -> Filter {
        if let Some(list) = self.state(id).and_then(WidgetState::as_list)
            && !list.captured.is_empty()
        {
            return Filter {
                query: list.captured.clone(),
                ..Filter::default()
            };
        }
        match self.scoping_search(id) {
            Some(search) => match self.kind(&search) {
                Some(WidgetKind::Search(s)) => s.filter(self.state(&search)),
                _ => Filter::default(),
            },
            None => Filter::default(),
        }
    }

    /// The search box that filters widget `id`: the deepest search whose
    /// parent container encloses `id`. A top-level search encloses everything.
    pub fn scoping_search(&self, id: &str) -> Option<String> {
        let path = self.paths.get(id)?;
        let mut best: Option<(usize, String)> = None;
        for w in self.app.iter() {
            if !matches!(w.kind, WidgetKind::Search(_)) {
                continue;
            }
            let Some(spath) = self.paths.get(&w.id) else {
                continue;
            };
            let parent = &spath[..spath.len().saturating_sub(1)];
            if path.starts_with(parent)
                && best.as_ref().is_none_or(|(depth, _)| parent.len() > *depth)
            {
                best = Some((parent.len(), w.id.clone()));
            }
        }
        best.map(|(_, id)| id)
    }

    /// Which widget drives `id` (see [`Session::sources`]). `None` for
    /// widgets that follow nothing.
    pub fn source_id(&self, id: &str) -> Option<String> {
        self.sources().remove(id)
    }

    /// The table, tree, or select each follower follows, keyed by follower
    /// id. A follower follows its `--from`, unless that names itself, a
    /// widget that is not a table, tree, or select, or one whose `--from`
    /// chain leads back to it. Every other follower takes the focused one
    /// (for a focused search box, the one its arrow keys move), else the
    /// nearest in an enclosing container, else the first visible,
    /// else the first on a hidden tab page. It skips one that follows it,
    /// directly or along a chain, so followers never follow each other in a
    /// loop. A follower missing from the map has nothing to
    /// follow. Focus and the page change only which one a follower takes,
    /// never whether it finds one.
    pub fn sources(&self) -> HashMap<String, String> {
        let is_row_source = |id: &str| self.kind(id).is_some_and(|k| k.is_row_source());
        let followers: Vec<&Widget> = self.app.iter().filter(|w| w.follows_source()).collect();
        let mut sources = HashMap::new();
        // `--from` first: a follower that picks its own source must see
        // every fixed link, or it could pick one that leads back to it.
        for widget in &followers {
            if let Some(from) = widget.source.as_ref().and_then(|s| s.from.as_deref())
                && is_row_source(from)
                && !leads_to(&sources, from, &widget.id)
            {
                sources.insert(widget.id.clone(), from.to_string());
            }
        }
        let picking: Vec<&Widget> = followers
            .into_iter()
            .filter(|w| w.source.as_ref().is_none_or(|s| s.from.is_none()))
            .collect();
        let nearest = |id: &str| -> Vec<String> {
            let Some(path) = self.paths.get(id) else {
                return Vec::new();
            };
            (1..path.len())
                .rev()
                .flat_map(|depth| subtree_ids(&self.app, &path[..depth]))
                .collect()
        };
        /// The ids one tier offers a follower, best first.
        type Tier<'a> = &'a dyn Fn(&str) -> Vec<String>;
        let focused = match &self.focused {
            Some(id) if matches!(self.kind(id), Some(WidgetKind::Search(_))) => {
                self.current_source()
            }
            focused => focused.clone(),
        };
        let tiers: [Tier; 4] = [
            &|_| focused.iter().cloned().collect(),
            &nearest,
            &|_| self.visible_ids(),
            &|_| self.app.iter().map(|w| w.id.clone()).collect(),
        ];
        // Each tier is tried for every follower before the next, so a
        // follower takes the focused widget before that widget can take the
        // follower as its own nearest one.
        for candidates in tiers {
            for widget in &picking {
                if sources.contains_key(&widget.id) {
                    continue;
                }
                if let Some(found) = candidates(&widget.id)
                    .into_iter()
                    .find(|other| is_row_source(other) && !leads_to(&sources, other, &widget.id))
                {
                    sources.insert(widget.id.clone(), found);
                }
            }
        }
        sources
    }

    /// The highlighted row of widget `id`.
    pub fn row_of(&self, id: &str) -> Option<Value> {
        let widget = self.widget(id)?;
        let state = self.state(id)?;
        widget.kind.current_row(id, state, self)
    }

    /// The row highlighted in the row source [`Session::current_source`]
    /// picks.
    pub fn current_row(&self) -> Value {
        self.current_source()
            .and_then(|id| self.row_of(&id))
            .unwrap_or_else(|| Value::nothing(Span::unknown()))
    }

    /// The selection of the row source [`Session::current_source`] picks:
    /// what Enter in a search box or a log submits. A `--multi` list gives
    /// its checked rows, even those its filter hides.
    pub fn current_selection(&self) -> Value {
        self.current_source()
            .and_then(|id| {
                let widget = self.widget(&id)?;
                Some(widget.kind.selection(&id, self.state(&id)?, self))
            })
            .unwrap_or_else(|| Value::nothing(Span::unknown()))
    }

    /// The row source the focused widget acts on: the focused one when it
    /// is a row source with a highlighted row. Otherwise a focused search
    /// box picks among the visible lists it filters, and anything else
    /// among every visible list: the first with a highlighted row, else the
    /// first (a filter may hide every row of a list that still has checks).
    fn current_source(&self) -> Option<String> {
        if let Some(id) = &self.focused
            && self.kind(id).is_some_and(|k| k.is_row_source())
            && self.row_of(id).is_some()
        {
            return Some(id.clone());
        }
        let sources: Vec<&Widget> = self
            .visible_widgets()
            .filter(|w| w.kind.is_row_source())
            .collect();
        let scoped: Vec<&Widget> = sources
            .iter()
            .copied()
            .filter(|w| self.focus_filters(&w.id))
            .collect();
        let pool = if scoped.is_empty() { sources } else { scoped };
        pool.iter()
            .find(|w| self.row_of(&w.id).is_some())
            .or(pool.first())
            .map(|w| w.id.clone())
    }

    /// Whether the focused widget is the search box that filters `id`.
    fn focus_filters(&self, id: &str) -> bool {
        self.focused.is_some() && self.scoping_search(id) == self.focused
    }

    /// What `selected` holds on submit: the focused widget's selection, or
    /// the selection of the first visible list when nothing is focused.
    pub fn selected_value(&self) -> Value {
        if let Some(id) = &self.focused
            && let (Some(widget), Some(state)) = (self.widget(id), self.state(id))
        {
            return widget.kind.selection(id, state, self);
        }
        self.current_selection()
    }

    /// Draw images with `images` from now on, and give every preview the
    /// Kitty id it transmits under.
    /// Called before the first layout pass, so nothing is encoded twice.
    pub fn enable_images(&mut self, mut images: Images) {
        self.change_previews(|preview| preview.kitty_id = Some(images.alloc_id()));
        self.images = Some(images);
    }

    /// Apply `change` to every preview's state, and forget what each one
    /// shows so the next refresh reads it again.
    fn change_previews(&mut self, mut change: impl FnMut(&mut PreviewState)) {
        for widget in self.app.iter() {
            if !matches!(widget.kind, WidgetKind::Preview(_)) {
                continue;
            }
            if let Some(preview) = self
                .states
                .get_mut(&widget.id)
                .and_then(WidgetState::as_preview_mut)
            {
                change(preview);
            }
            self.derived_key.remove(&widget.id);
        }
    }

    /// Collect images whose decode-and-encode threads finished (see
    /// [`crate::widget::PreviewState::poll_image`]) and say whether any
    /// arrived. `wait` blocks for every running job.
    pub fn poll_images(&mut self, wait: bool) -> bool {
        let mut arrived = false;
        for preview in self
            .states
            .values_mut()
            .filter_map(WidgetState::as_preview_mut)
        {
            arrived |= preview.poll_image(wait);
        }
        arrived
    }

    /// How long the event loop may sleep before the next
    /// [`Self::poll_images`]; `None` when no job is running.
    pub fn image_wait(&self) -> Option<Duration> {
        self.states
            .values()
            .filter_map(WidgetState::as_preview)
            .filter_map(PreviewState::image_wait)
            .min()
    }

    /// The Kitty ids this run allocated, to delete from the terminal when
    /// it ends. Deleting an id that was never transmitted is harmless, so no widget
    /// tracks whether it showed anything.
    pub fn kitty_ids_to_free(&self) -> Vec<u32> {
        if !self.images.as_ref().is_some_and(Images::is_kitty) {
            return Vec::new();
        }
        self.app
            .iter()
            .filter_map(|w| self.state(&w.id)?.as_preview()?.kitty_id)
            .collect()
    }

    /// Recompute every widget that follows a source whose highlighted row
    /// changed, and every `tui image` whose pane changed size. Runs a few
    /// passes so chains (tree → table → preview) settle.
    pub fn refresh_derived(&mut self) {
        self.rederive(false);
    }

    /// [`Session::refresh_derived`], where `force` re-runs every closure on
    /// the first pass even when its row is unchanged (the data under it was
    /// replaced).
    fn rederive(&mut self, force: bool) {
        let ids: Vec<String> = self
            .app
            .iter()
            .filter(|w| w.follows_source() || w.is_fixed_image())
            .map(|w| w.id.clone())
            .collect();
        let sources = self.sources();
        for pass in 0..3 {
            let mut changed = false;
            for id in &ids {
                changed |=
                    self.refresh_one(id, sources.get(id).map(String::as_str), force && pass == 0);
            }
            if !changed {
                break;
            }
        }
    }

    /// The size a widget's closures see as `$env.TUI_WIDTH` and
    /// `$env.TUI_HEIGHT`: the area inside its border, or the terminal size
    /// for a widget that is not laid out (on a hidden page).
    pub fn inner_size(&self, id: &str) -> (u16, u16) {
        match self.areas.get(id) {
            Some(area) => (area.width.saturating_sub(2), area.height.saturating_sub(2)),
            None => nu_utils::terminal_size().unwrap_or((80, 24)),
        }
    }

    /// The stack closures run on: the session's, with the widget's pane size
    /// in `TUI_WIDTH` / `TUI_HEIGHT` so `table -w $env.TUI_WIDTH` fits.
    pub fn closure_stack(&self, id: &str) -> Option<Stack> {
        let (_, stack) = self.engine.as_ref()?;
        let (width, height) = self.inner_size(id);
        let mut stack = stack.clone();
        stack.add_env_var(
            "TUI_WIDTH".into(),
            Value::int(width as i64, Span::unknown()),
        );
        stack.add_env_var(
            "TUI_HEIGHT".into(),
            Value::int(height as i64, Span::unknown()),
        );
        Some(stack)
    }

    /// What a preview's `--on-change` hook returns for the state record:
    /// nothing without a hook or an engine, and a hook error is reported
    /// like any other.
    fn on_change(&mut self, hook: Option<&Closure>) -> Value {
        let span = Span::unknown();
        let (Some(closure), Some((engine_state, stack))) = (hook, self.engine.clone()) else {
            return Value::nothing(span);
        };
        let state = self.state_record(span);
        match call_closure(&engine_state, &stack, closure.clone(), state)
            .and_then(|data| data.into_value(span))
        {
            Ok(part @ (Value::Record { .. } | Value::Nothing { .. })) => part,
            Ok(other) => {
                self.error = Some(format!(
                    "--on-change must return a record, not {}",
                    other.get_type()
                ));
                Value::nothing(span)
            }
            Err(err) => {
                self.error = Some(truncate_chars(&err.to_string(), 80));
                Value::nothing(span)
            }
        }
    }

    /// Recompute what `id` shows from the highlighted row of `source`, if
    /// that row or the pane size changed, or when `force` is set. Checks on
    /// `id` count rows of the data it showed, so they are cleared when it
    /// now shows another row's data; a resize keeps them.
    fn refresh_one(&mut self, id: &str, source: Option<&str>, force: bool) -> bool {
        let row = source.and_then(|src| self.row_of(src));
        let Some(widget) = self.widget(id).cloned() else {
            return false;
        };
        let mut key = (
            source.unwrap_or_default().to_string(),
            row.clone()
                .unwrap_or_else(|| Value::nothing(Span::unknown())),
            self.inner_size(id),
            match widget.kind {
                WidgetKind::Preview(_) => self.view_context(id),
                _ => Value::nothing(Span::unknown()),
            },
        );
        let old = self.derived_key.get(id);
        if !force && old == Some(&key) {
            return false;
        }
        if old.is_some_and(|(src, row, ..)| (src, row) != (&key.0, &key.1)) {
            match self.states.get_mut(id) {
                Some(WidgetState::Tree(tree)) => tree.checked.clear(),
                Some(state) => {
                    if let Some(list) = state.as_list_mut() {
                        list.checked.clear();
                    }
                }
                None => {}
            }
        }
        let stack = self.closure_stack(id);
        if let WidgetKind::Preview(preview) = &widget.kind {
            let shown = preview.shown_row(row.as_ref()).cloned();
            let changed = self
                .state(id)
                .is_some_and(|state| preview.file_changed(state, shown.as_ref(), &self.cwd));
            if changed {
                // A new file: the pane's part of the context starts over
                // from what `--on-change` returns, and the key takes it so
                // the closure runs once for it.
                if let Some(state) = self
                    .states
                    .get_mut(id)
                    .and_then(WidgetState::as_preview_mut)
                {
                    state.row = shown;
                }
                let part = self.on_change(preview.on_change.as_ref());
                self.set_view_context(id, part);
                key.3 = self.view_context(id);
            }
            let Some(mut state) = self.states.remove(id) else {
                return false;
            };
            preview.refresh(
                id,
                &mut state,
                row.as_ref(),
                changed,
                self,
                stack.as_ref(),
                &key.3,
            );
            self.states.insert(id.to_string(), state);
            self.derived_key.insert(id.to_string(), key);
            return true;
        }
        self.derived_key.insert(id.to_string(), key);
        let closure = widget.source.as_ref().and_then(|s| s.closure.clone());
        let value = match (closure, &self.engine, stack, row) {
            (Some(closure), Some((engine_state, _)), Some(stack), Some(row)) => {
                match call_closure(engine_state, &stack, closure, row)
                    .and_then(|d| d.into_value(Span::unknown()))
                {
                    Ok(value) => value,
                    Err(err) => {
                        self.error = Some(truncate_chars(&err.to_string(), 80));
                        Value::nothing(Span::unknown())
                    }
                }
            }
            (_, _, _, Some(row)) => row,
            _ => Value::nothing(Span::unknown()),
        };
        self.derived.insert(id.to_string(), expand_range(value));
        self.invalidate_rows();
        self.clamp_list(id);
        true
    }

    /// Put the highlight of list `id` back on a shown row and drop checks
    /// past the end of its data (see [`crate::widget::ListState::clamp`]). The state is
    /// clamped as a copy: the rows are read through the session, which
    /// needs the original (its captured chord is a filter).
    fn clamp_list(&mut self, id: &str) {
        let Some(mut list) = self.state(id).and_then(WidgetState::as_list).cloned() else {
            return;
        };
        // Counting a tree's open nodes takes a second flatten. Its highlight
        // does without the bound: that only matters while nothing is shown,
        // and the clamp after it puts the highlight on a node again.
        let total = match self.kind(id) {
            Some(WidgetKind::Tree(_)) => usize::MAX,
            _ => self.source_rows(id).len(),
        };
        list.clamp(&self.rows(id), total);
        if let Some(slot) = self.states.get_mut(id).and_then(WidgetState::as_list_mut) {
            *slot = list;
        }
    }

    fn clamp_all_lists(&mut self) {
        let ids: Vec<String> = self
            .states
            .iter()
            .filter(|(_, state)| state.as_list().is_some())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.clamp_list(&id);
        }
    }

    /// Append streamed rows to the data of `owners` (the widgets a child
    /// list's stream feeds), or to the shared data when `owners` is empty.
    /// Tables keep their highlight (a stream that lands while you read
    /// should not move it), even when the oldest rows are dropped to stay
    /// under the cap; logs follow the tail unless scrolled up, resolved when
    /// they draw. Once a hook has replaced the shared data, rows for it are
    /// ignored: the hook's rows win.
    pub fn append_values(&mut self, owners: &[String], values: Vec<Value>) {
        if values.is_empty() || (owners.is_empty() && self.data_from_hook) {
            return;
        }
        let cap = self.app.stream_row_cap();
        match owners.split_last() {
            None => {
                let dropped = append_capped(&mut self.app.data, values, cap);
                self.shift_rows(None, dropped);
            }
            Some((last, rest)) => {
                for owner in rest {
                    self.append_to_widget(owner, values.clone(), cap);
                }
                self.append_to_widget(last, values, cap);
            }
        }
        self.invalidate_rows();
        self.clamp_all_lists();
        self.refresh_derived();
    }

    fn append_to_widget(&mut self, id: &str, values: Vec<Value>, cap: usize) {
        let Some(path) = self.paths.get(id) else {
            return;
        };
        let Some(data) = self.app.at_path_mut(path).and_then(|w| w.data.as_mut()) else {
            return;
        };
        let dropped = append_capped(data, values, cap);
        self.shift_rows(Some(id), dropped);
    }

    /// After `dropped` rows left the front of a list (the shared data, or
    /// widget `owner`'s), move the highlights and check marks of the tables
    /// and selects showing it, so they stay on the same rows.
    fn shift_rows(&mut self, owner: Option<&str>, dropped: usize) {
        if dropped == 0 {
            return;
        }
        let list = match owner {
            None => Some(&self.app.data),
            Some(id) => self.widget(id).and_then(|w| w.data.as_ref()),
        };
        let Some(list) = list else {
            return;
        };
        let showing: Vec<String> = self
            .states
            .keys()
            .filter(|id| self.shows_list(id, list))
            .cloned()
            .collect();
        for id in showing {
            if let Some(list) = self.states.get_mut(&id).and_then(WidgetState::as_list_mut) {
                list.drop_front(dropped);
            }
        }
    }

    /// Whether widget `id` is a table or select whose rows are `list`, so
    /// trimming that list moves its rows.
    fn shows_list(&self, id: &str, list: &Value) -> bool {
        match self.kind(id) {
            Some(WidgetKind::Table(_)) => {}
            Some(WidgetKind::Select(select)) if select.items.is_empty() => {}
            _ => return false,
        }
        std::ptr::eq(self.data_for(id), list)
    }

    /// Replace the shared data list (from a hook or the refresh closure).
    /// From then on the hook owns it: a piped stream still producing no
    /// longer adds to it, or `ls | tui table | tui run --refresh 1sec { ls }`
    /// would show the listing twice.
    pub fn replace_data(&mut self, value: Value) {
        self.set_data(value);
        self.rederive(true);
    }

    /// [`Session::replace_data`] without re-running the closures that
    /// follow a list, for a caller that moves a highlight before they run.
    /// Returns the data it replaced.
    fn set_data(&mut self, value: Value) -> Value {
        let old = std::mem::replace(&mut self.app.data, as_rows(value));
        self.data_from_hook = true;
        for state in self.states.values_mut() {
            if let Some(tree) = state.as_tree_mut() {
                tree.expanded.clear();
                tree.cache.clear();
            }
        }
        // Tree checks inside folders the walk opened went with the cache;
        // the rest stay while their nodes are still in the data, as table
        // checks stay while their rows are.
        let kept: Vec<(String, HashSet<String>)> = self
            .app
            .iter()
            .filter_map(|w| {
                let WidgetKind::Tree(tree) = &w.kind else {
                    return None;
                };
                let state = self.state(&w.id)?.as_tree()?;
                Some((w.id.clone(), tree.existing_checks(&w.id, state, self)))
            })
            .collect();
        for (id, checked) in kept {
            if let Some(tree) = self.states.get_mut(&id).and_then(WidgetState::as_tree_mut) {
                tree.checked = checked;
            }
        }
        self.invalidate_rows();
        self.clamp_all_lists();
        old
    }

    /// A hook's `{action: select}`: replace the data when `data` is given,
    /// then move the highlight of list `id` to row `index` (see
    /// [`Session::move_highlight`]). Closures that follow a list run once,
    /// after both, and `--on-select` runs when the highlight moved or new
    /// data put another row under it. A select that fails leaves the data
    /// as it was.
    fn select_row(
        &mut self,
        id: Option<String>,
        index: usize,
        data: Option<Value>,
    ) -> Result<(), String> {
        let replaced = data.is_some();
        // What `set_data` changes, so a failed select can put it back.
        let saved = data.map(|data| {
            let states = self.states.clone();
            let from_hook = self.data_from_hook;
            (self.set_data(data), from_hook, states)
        });
        let (id, moved) = match self.move_highlight(id, index) {
            Ok(found) => found,
            Err(err) => {
                if let Some((data, from_hook, states)) = saved {
                    self.app.data = data;
                    self.data_from_hook = from_hook;
                    self.states = states;
                    self.invalidate_rows();
                }
                return Err(err);
            }
        };
        if replaced {
            self.rederive(true);
        }
        if moved || replaced {
            self.apply(vec![Effect::Selected(id)]);
        }
        Ok(())
    }

    /// Move the highlight of list `id` (the focused list, else the first
    /// visible one, when `None`) to `index`, counted as `values.<id>.index`
    /// counts: rows of the unfiltered data for a table or select, shown
    /// nodes for a tree. A row a search filter hides puts the highlight on
    /// the first shown row after it (see [`Rows::nearest`]). The scroll
    /// offset follows, as it does for a key, so the next key moves the
    /// highlight rather than the view. Returns the list's id and whether
    /// the highlight moved. On an error nothing has changed.
    fn move_highlight(
        &mut self,
        id: Option<String>,
        index: usize,
    ) -> Result<(String, bool), String> {
        let id = match id {
            Some(id) => id,
            None => self
                .current_source()
                .ok_or("select: there is no table, tree, or select to move")?,
        };
        // Rows of room, as each widget's keys count them: a table's header
        // takes a line besides the border.
        let (total, chrome) = match self.kind(&id) {
            Some(WidgetKind::Tree(_)) => (self.tree_rows(&id).len(), 2),
            Some(WidgetKind::Table(_)) => (self.source_rows(&id).len(), 3),
            Some(kind) if kind.is_row_source() => (self.source_rows(&id).len(), 2),
            _ => return Err(format!("select: `{id}` is not a table, tree, or select")),
        };
        if index >= total {
            return Err(format!(
                "select: row {index} is out of range, `{id}` has {total} rows"
            ));
        }
        // A tree's `index` counts shown nodes, its highlight open ones.
        let index = match self.kind(&id) {
            Some(WidgetKind::Tree(_)) => self.rows(&id).source(index).unwrap_or(index),
            _ => index,
        };
        let Some(list) = self.states.get_mut(&id).and_then(WidgetState::as_list_mut) else {
            return Err(format!("select: `{id}` is not a table, tree, or select"));
        };
        let before = list.highlight;
        list.highlight = index;
        self.clamp_list(&id);
        let page = crate::widgets::inner_rows(self.areas.get(&id), chrome);
        let rows = self.rows(&id);
        let mut list = self
            .state(&id)
            .and_then(WidgetState::as_list)
            .cloned()
            .unwrap_or_default();
        list.ensure_visible(&rows, page);
        drop(rows);
        let moved = list.highlight != before;
        if let Some(slot) = self.states.get_mut(&id).and_then(WidgetState::as_list_mut) {
            *slot = list;
        }
        Ok((id, moved))
    }

    /// Run a hook closure with the state record and apply what it returns.
    pub fn run_hook(&mut self, closure: Closure) {
        let outcome = self.hook_outcome(closure);
        self.apply_outcome(outcome);
    }

    /// Run a hook closure with the state record. Nothing happens without an
    /// engine (unit tests).
    fn hook_outcome(&mut self, closure: Closure) -> HookOutcome {
        let Some((engine_state, stack)) = self.engine.clone() else {
            return HookOutcome::Nothing;
        };
        let state = self.state_record(Span::unknown());
        hooks::run_hook(&engine_state, &stack, closure, state)
    }

    fn apply_outcome(&mut self, outcome: HookOutcome) {
        match outcome {
            HookOutcome::Nothing => self.error = None,
            HookOutcome::Data(value) => {
                self.error = None;
                self.replace_data(value);
            }
            HookOutcome::Submit(selected) => {
                self.outcome = Some(Outcome {
                    action: Action::Submit,
                    selected,
                })
            }
            HookOutcome::Quit => self.quit(),
            HookOutcome::Action(action) => {
                self.error = None;
                self.apply_action(action);
            }
            HookOutcome::Many(items) => {
                // The first error stays up: an item after it that works
                // would clear it.
                let mut error = None;
                let mut items = items.into_iter();
                while let Some(item) = items.next() {
                    if self.outcome.is_some() {
                        break;
                    }
                    // A suspended hook runs once the runtime has handed the
                    // terminal over; what follows it waits its turn.
                    if let Some(suspend) = &mut self.suspend {
                        suspend.rest.push(item);
                        suspend.rest.extend(items);
                        break;
                    }
                    self.apply_outcome(item);
                    error = error.or_else(|| self.error.clone());
                }
                if error.is_some() {
                    self.error = error;
                }
            }
            HookOutcome::Select { id, index, data } => {
                self.error = None;
                if let Err(err) = self.select_row(id, index, data) {
                    self.error = Some(truncate_chars(&err, 80));
                }
            }
            HookOutcome::Error(err) => self.error = Some(truncate_chars(&err, 80)),
        }
    }

    /// Change one widget as a hook asked. A wrong id or widget kind is
    /// reported like a hook error.
    fn apply_action(&mut self, action: HookAction) {
        let not_a = |id: &str, kind: &str| Some(format!("`{id}` is not a {kind}"));
        match action {
            HookAction::Focus(id) => {
                if self.kind(&id).is_some_and(WidgetKind::is_focusable) {
                    self.apply(vec![Effect::Focus(id)]);
                } else {
                    self.error = not_a(&id, "focusable widget");
                }
            }
            HookAction::Resize(id, mut sizes) => {
                match self.states.get_mut(&id).and_then(WidgetState::as_split_mut) {
                    Some(split) => {
                        // One size per child, whatever the hook sent.
                        sizes.resize(split.sizes.len(), Size::Fill(1));
                        split.sizes = sizes;
                    }
                    None => self.error = not_a(&id, "split"),
                }
            }
            HookAction::Context(id, value) => {
                if let Some(id) = &id
                    && self.widget(id).is_none()
                {
                    self.error = not_a(id, "widget");
                } else {
                    self.patch_context(id.as_deref(), value);
                    // The view context is in the derived key, so only the
                    // closures that see a change run again.
                    self.refresh_derived();
                }
            }
            HookAction::Scroll(id, line) => {
                let height = crate::widgets::inner_rows(self.areas.get(&id), 2);
                match self
                    .states
                    .get_mut(&id)
                    .and_then(WidgetState::as_preview_mut)
                {
                    Some(preview) => preview.scroll_to(line, height),
                    None => self.error = not_a(&id, "preview"),
                }
            }
            HookAction::Suspend { hook, area } => {
                let area = area.map(|id| (self.areas.get(&id).copied(), id));
                match area {
                    Some((None, id)) => self.error = not_a(&id, "widget on screen"),
                    area => {
                        self.suspend = Some(Suspend {
                            hook,
                            area: area.and_then(|(rect, _)| rect),
                            rest: Vec::new(),
                        })
                    }
                }
            }
            HookAction::Columns(id, columns) => {
                let widget = self
                    .paths
                    .get(&id)
                    .and_then(|path| self.app.at_path_mut(path));
                match widget.map(|w| &mut w.kind) {
                    Some(WidgetKind::Table(table)) => table.columns = columns,
                    _ => self.error = not_a(&id, "table"),
                }
            }
        }
    }

    /// Run a suspended hook, the terminal being its to use, and apply what
    /// it returns, then the actions that followed it in its list. The state
    /// record gains `area` when the hook has one,
    /// with the whole laid-out `screen` inside it for margins.
    pub fn run_suspended(&mut self, suspend: Suspend) {
        let Some((engine_state, stack)) = self.engine.clone() else {
            return;
        };
        let span = Span::unknown();
        let mut state = self.result_fields(span, None);
        if let Some(area) = suspend.area {
            let int = |n: u16| Value::int(i64::from(n), span);
            let rect = |r: Rect| {
                nu_protocol::record! {
                    "x" => int(r.x),
                    "y" => int(r.y),
                    "width" => int(r.width),
                    "height" => int(r.height),
                }
            };
            let mut area = rect(area);
            area.insert("screen", Value::record(rect(self.laid_out), span));
            state.insert("area", Value::record(area, span));
        }
        let outcome = hooks::run_hook(
            &engine_state,
            &stack,
            suspend.hook,
            Value::record(state, span),
        );
        // One list, so an error from the hook stays up past what follows.
        let mut items = vec![outcome];
        items.extend(suspend.rest);
        self.apply_outcome(HookOutcome::Many(items));
    }

    /// Forget every preview's picture so it is decoded and sent again:
    /// the terminal was lent to something else, which may have cleared them.
    pub fn reset_images(&mut self) {
        self.change_previews(|preview| preview.image = None);
        self.refresh_derived();
    }

    /// What a pending bind sequence can still become: the rest of each
    /// reachable chord with its label, for the key panel. A bind scoped
    /// to the focused widget hides a global one on the same keys.
    pub fn pending_keys(&self) -> Vec<(String, String)> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        let prefix = format!("{} ", self.pending.join(" "));
        let mut keys: Vec<(String, String)> = Vec::new();
        let scoped_first = self
            .app
            .binds
            .iter()
            .filter(|b| b.when.is_some() && b.when == self.focused)
            .chain(self.app.binds.iter().filter(|b| b.when.is_none()));
        for bind in scoped_first {
            if let Some(rest) = bind.chord.strip_prefix(&prefix)
                && !keys.iter().any(|(key, _)| key == rest)
            {
                keys.push((rest.to_string(), bind.label.clone().unwrap_or_default()));
            }
        }
        keys.sort();
        keys
    }

    /// Where the status line is, if the app has one.
    pub fn status_area(&self) -> Option<Rect> {
        self.app
            .iter()
            .find(|w| matches!(&w.kind, WidgetKind::Label(l) if l.slot == Slot::Status))
            .and_then(|w| self.areas.get(&w.id).copied())
    }

    // ----- events -------------------------------------------------------

    /// Assign areas, then bring derived values up to date: closures read
    /// their pane size, so they run after layout, and again after a resize
    /// changes it.
    pub fn layout(&mut self, area: Rect) {
        self.laid_out = area;
        assign_areas(self, area);
        self.refresh_derived();
    }

    pub fn enable_dialog(&mut self, screen: Rect, width: Option<u16>, height: Option<u16>) {
        let width = width.unwrap_or_else(|| (screen.width.saturating_mul(3) / 4).max(40));
        let height = height.unwrap_or_else(|| (screen.height.saturating_mul(3) / 4).max(12));
        let rect = clamp_dialog(
            Rect {
                x: screen.x + screen.width.saturating_sub(width) / 2,
                y: screen.y + screen.height.saturating_sub(height) / 2,
                width,
                height,
            },
            screen,
        );
        self.dialog = Some(DialogFrame {
            rect,
            screen,
            drag: None,
        });
    }

    /// Where widgets go: all of `frame`, or inside the dialog's border. A
    /// dialog keeps a minimum size, so on a small terminal it runs past the
    /// screen; the area stops at `frame`, or widgets would draw outside it.
    pub fn dialog_content_area(&self, frame: Rect) -> Rect {
        let Some(dialog) = &self.dialog else {
            return frame;
        };
        let area = dialog.rect;
        Rect {
            x: area.x.saturating_add(1),
            y: area.y.saturating_add(1),
            width: area.width.saturating_sub(2),
            height: area.height.saturating_sub(2),
        }
        .intersection(frame)
    }

    pub fn handle_event(&mut self, event: &Event) {
        match event {
            Event::Key(key)
                if key.kind == KeyEventKind::Press || key.kind == KeyEventKind::Repeat =>
            {
                self.handle_key(KeyPress::new(*key));
            }
            Event::Mouse(mouse) => self.handle_mouse(*mouse),
            Event::Resize(w, h) => {
                if let Some(dialog) = self.dialog.as_mut() {
                    dialog.screen = Rect {
                        x: 0,
                        y: 0,
                        width: *w,
                        height: *h,
                    };
                    dialog.rect = clamp_dialog(dialog.rect, dialog.screen);
                }
                // Pane sizes changed: the next layout pass re-runs the
                // closures that read them.
            }
            _ => {}
        }
    }

    /// Key routing: Ctrl+C, then `tui bind` hooks, then the focused widget,
    /// then the global keys (focus, pages, quit, submit).
    fn handle_key(&mut self, key: KeyPress) {
        if key.chord == "ctrl+c" {
            self.quit();
            return;
        }
        let capturing = self.is_capturing();
        // The chords typed so far: a pending sequence plus this key.
        let in_sequence = !self.pending.is_empty();
        let typed = if in_sequence {
            format!("{} {}", self.pending.join(" "), key.chord)
        } else {
            key.chord.clone()
        };
        // A bind without a modifier does not fire while typing, unless it
        // continues a sequence already begun. A bind scoped to the focused
        // widget beats a global one on the same chord. A scoped bind whose
        // hook returns nothing passes the key on.
        let (bind, continues) = if in_sequence || !capturing || key.has_modifier() {
            let candidates = || {
                self.app
                    .binds
                    .iter()
                    .filter(|b| b.when.is_none() || b.when == self.focused)
            };
            let exact = candidates()
                .find(|b| b.when.is_some() && b.chord == typed)
                .or_else(|| candidates().find(|b| b.chord == typed))
                .cloned();
            let longer = format!("{typed} ");
            (exact, candidates().any(|b| b.chord.starts_with(&longer)))
        } else {
            (None, false)
        };
        if let Some(bind) = bind {
            self.pending.clear();
            let scoped = bind.when.is_some();
            let outcome = self.hook_outcome(bind.closure);
            let pass_on = scoped && matches!(outcome, HookOutcome::Nothing);
            self.apply_outcome(outcome);
            if !pass_on {
                return;
            }
        } else if continues {
            // A longer sequence starts this way: wait for its next key.
            self.pending.push(key.chord);
            return;
        } else if in_sequence {
            // Nothing continues the sequence: it ends, taking this key with it.
            self.pending.clear();
            return;
        }
        // Page digits win over a `--capture-keys` table, but not over typing.
        if !capturing
            && let Some(n) = digit_page(&key.chord)
            && self.has_tabs()
            && n < self.pages().len()
        {
            self.apply(vec![Effect::Page(n)]);
            return;
        }
        if let Some(id) = self.focused.clone()
            && let Some(effects) = self.dispatch_key(&id, &key)
        {
            self.apply(effects);
            return;
        }
        if let Some(effects) = self.global_key(&key) {
            self.apply(effects);
            return;
        }
        // Movement keys the focused widget passed on move a list. A search box
        // moves the one whose selection Enter submits and keeps the focus, so
        // typing goes on; from anywhere else the first list takes the focus.
        if matches!(
            key.chord.as_str(),
            "up" | "k" | "down" | "j" | "pageup" | "pagedown" | "home" | "end"
        ) && let Some(id) = capturing
            .then(|| self.current_source())
            .flatten()
            .or_else(|| self.first_scrollable())
        {
            if !capturing {
                self.focused = Some(id.clone());
            }
            if let Some(effects) = self.dispatch_key(&id, &key) {
                self.apply(effects);
            }
        }
    }

    /// The first visible list or log, one the focused search box filters
    /// before any other.
    fn first_scrollable(&self) -> Option<String> {
        let scrollable: Vec<&Widget> = self
            .visible_widgets()
            .filter(|w| w.kind.is_scrollable())
            .collect();
        scrollable
            .iter()
            .find(|w| self.focus_filters(&w.id))
            .or(scrollable.first())
            .map(|w| w.id.clone())
    }

    /// Hand a key to widget `id`. The handler gets a copy of the state to
    /// change while the original stays in the map, so anything it asks the
    /// session (its rows, its filter, its expansion) still sees the state.
    fn dispatch_key(&mut self, id: &str, key: &KeyPress) -> Option<Vec<Effect>> {
        let kind = self.kind(id)?.clone();
        let mut state = self.states.get(id)?.clone();
        let result = kind.handle_key(id, &mut state, key, self);
        self.store_state(id, state);
        result
    }

    /// Put a handler's copy of the state back. Rows computed before it may
    /// be stale (a captured chord, an expansion); recompute on the next ask.
    fn store_state(&mut self, id: &str, state: WidgetState) {
        self.states.insert(id.to_string(), state);
        self.invalidate_rows();
    }

    fn global_key(&mut self, key: &KeyPress) -> Option<Vec<Effect>> {
        let chord = key.chord.as_str();
        // A search box passes its movement keys on while typing goes on, so
        // a `--bind` on one of them must not take it from the list.
        if !self.is_capturing()
            && let Some(id) = self.search_bound_to(chord)
        {
            return Some(vec![Effect::Focus(id)]);
        }
        // Alt+mnemonic opens a menu-bar item from anywhere.
        if let Some(letter) = chord.strip_prefix("alt+").and_then(single_char)
            && let Some((id, idx)) = self.menu_item_with_mnemonic(letter)
        {
            let kind = self.kind(&id)?.clone();
            let WidgetKind::Menu(menu) = kind else {
                return None;
            };
            let mut state = self.states.get(&id)?.clone();
            let mut effects = vec![Effect::Focus(id.clone())];
            if let Some(m) = state.as_menu_mut() {
                m.selected = idx;
                effects.extend(menu.open_or_activate(m, self));
            }
            self.store_state(&id, state);
            return Some(effects);
        }
        match chord {
            "tab" => Some(vec![Effect::FocusNext]),
            "shift+tab" => Some(vec![Effect::FocusPrev]),
            "q" | "esc" => Some(vec![Effect::Quit]),
            "[" | "ctrl+left" | "ctrl+shift+tab" => Some(vec![Effect::PagePrev]),
            "]" | "ctrl+right" | "ctrl+tab" => Some(vec![Effect::PageNext]),
            "enter" => Some(vec![Effect::Submit(self.selected_value())]),
            _ => None,
        }
    }

    /// The search box whose `--bind` matches `chord`.
    fn search_bound_to(&self, chord: &str) -> Option<String> {
        let wanted = normalize_bind(chord);
        self.app
            .iter()
            .find(|w| match &w.kind {
                WidgetKind::Search(s) => s
                    .bind
                    .as_deref()
                    .is_some_and(|b| normalize_bind(b) == wanted),
                _ => false,
            })
            .map(|w| w.id.clone())
    }

    fn menu_item_with_mnemonic(&self, letter: char) -> Option<(String, usize)> {
        self.app.iter().find_map(|w| match &w.kind {
            WidgetKind::Menu(menu) => menu
                .item_with_mnemonic(letter)
                .map(|idx| (w.id.clone(), idx)),
            _ => None,
        })
    }

    /// Apply effects in order. Effects may queue more (a hook may submit).
    pub fn apply(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            if self.outcome.is_some() {
                return;
            }
            // Filters and data change rows; the row cache must not outlive
            // them. Focus and page changes leave every widget's rows alone.
            if matches!(
                effect,
                Effect::Query | Effect::Capture(..) | Effect::Hook(_) | Effect::Selected(_)
            ) {
                self.invalidate_rows();
            }
            match effect {
                Effect::Focus(id) => {
                    if self.kind(&id).is_some_and(|k| k.is_focusable()) {
                        self.focused = Some(id);
                        self.refresh_derived();
                    }
                }
                Effect::FocusNext => self.focus_step(1),
                Effect::FocusPrev => self.focus_step(-1),
                Effect::LeaveText => match self.after_text_input() {
                    Some(id) => {
                        self.focused = Some(id);
                        self.refresh_derived();
                    }
                    // The text input is the only widget, as in a dialog that
                    // asks for one value: Esc quits, as it does elsewhere.
                    None if self.focusable_ids().len() <= 1 => self.quit(),
                    None => {}
                },
                Effect::Submit(selected) => {
                    self.outcome = Some(Outcome {
                        action: Action::Submit,
                        selected,
                    })
                }
                Effect::SubmitCurrent => {
                    self.outcome = Some(Outcome {
                        action: Action::Submit,
                        selected: self.current_selection(),
                    })
                }
                Effect::Quit => self.quit(),
                Effect::Selected(id) => {
                    self.refresh_derived();
                    // A select returned by an `--on-select` hook moves the
                    // highlight but runs no `--on-select` hook itself, or a
                    // hook that moves its own list would recurse.
                    if !self.in_on_select
                        && let Some(closure) = self.widget(&id).and_then(|w| w.on_select.clone())
                    {
                        self.in_on_select = true;
                        self.run_hook(closure);
                        self.in_on_select = false;
                    }
                }
                Effect::Query => {
                    self.clamp_all_lists();
                    self.refresh_derived();
                }
                Effect::Capture(id, chord) => {
                    match self.scoping_search(&id) {
                        Some(search) => {
                            if let Some(text) = self
                                .states
                                .get_mut(&search)
                                .and_then(WidgetState::as_text_mut)
                            {
                                *text = crate::widget::TextState::new(chord);
                            }
                        }
                        None => {
                            if let Some(list) =
                                self.states.get_mut(&id).and_then(WidgetState::as_list_mut)
                            {
                                list.captured = chord;
                            }
                        }
                    }
                    self.clamp_all_lists();
                    self.refresh_derived();
                }
                Effect::Hook(closure) => self.run_hook(closure),
                Effect::PageNext => self.set_page(self.page + 1),
                Effect::PagePrev => {
                    let n = self.pages().len();
                    self.set_page(self.page.checked_sub(1).unwrap_or(n.saturating_sub(1)))
                }
                Effect::Page(n) => self.set_page(n),
            }
        }
    }

    /// Where Esc from a text input lands: the list the input filters, else
    /// the first content widget, else any non-text widget (the menu bar).
    fn after_text_input(&self) -> Option<String> {
        let candidates: Vec<String> = self
            .focusable_ids()
            .into_iter()
            .filter(|id| self.kind(id).is_some_and(|k| !k.is_text_input()))
            .collect();
        let scoped = |id: &String| self.scoping_search(id) == self.focused;
        let content = |id: &String| self.kind(id).is_some_and(|k| !k.is_chrome());
        candidates
            .iter()
            .find(|id| scoped(id) && content(id))
            .or_else(|| candidates.iter().find(|id| content(id)))
            .or_else(|| candidates.first())
            .cloned()
    }

    fn focus_step(&mut self, step: isize) {
        let ids = self.focusable_ids();
        if ids.is_empty() {
            return;
        }
        let n = ids.len() as isize;
        let current = self
            .focused
            .as_ref()
            .and_then(|cur| ids.iter().position(|id| id == cur))
            .map(|i| i as isize);
        let next = match current {
            Some(i) => (i + step).rem_euclid(n),
            None if step > 0 => 0,
            None => n - 1,
        };
        self.focused = Some(ids[next as usize].clone());
        self.refresh_derived();
    }

    fn set_page(&mut self, page: usize) {
        let n = self.pages().len();
        if n == 0 {
            return;
        }
        self.page = page % n;
        self.focused = self.default_focus();
        self.refresh_derived();
    }

    fn quit(&mut self) {
        self.outcome = Some(Outcome {
            action: Action::Quit,
            selected: Value::nothing(Span::unknown()),
        });
    }

    // ----- mouse --------------------------------------------------------

    fn handle_mouse(&mut self, mouse: MouseEvent) {
        if self.handle_dialog_mouse(mouse) {
            return;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.dragging = None;
                if let Some(effects) = self.click_open_dropdown(mouse.column, mouse.row) {
                    self.apply(effects);
                    return;
                }
                let at = Position::new(mouse.column, mouse.row);
                if let Some(i) = self.tab_areas.iter().position(|area| area.contains(at)) {
                    self.apply(vec![Effect::Page(i)]);
                    return;
                }
                if let Some(handle) = self.handles.iter().find(|h| h.area.contains(at)) {
                    self.dragging = Some((handle.id.clone(), handle.index));
                    self.focused = Some(handle.id.clone());
                    return;
                }
                if let Some((id, area)) = self.hit_test(at)
                    && let Some(kind) = self.kind(&id).cloned()
                    && let Some(mut state) = self.states.get(&id).cloned()
                {
                    let effects = kind.click(&id, &mut state, area, mouse.column, mouse.row, self);
                    self.store_state(&id, state);
                    self.apply(effects);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some((id, index)) = self.dragging.clone() {
                    self.drag_handle(&id, index, mouse);
                }
            }
            MouseEventKind::Up(_) => self.dragging = None,
            MouseEventKind::ScrollDown => self.scroll_at(mouse.column, mouse.row, 1),
            MouseEventKind::ScrollUp => self.scroll_at(mouse.column, mouse.row, -1),
            _ => {}
        }
    }

    /// A click while a dropdown is open goes to the dropdown, or closes it.
    fn click_open_dropdown(&mut self, x: u16, y: u16) -> Option<Vec<Effect>> {
        let (id, menu) = self.app.iter().find_map(|w| match &w.kind {
            WidgetKind::Menu(menu)
                if self
                    .state(&w.id)
                    .and_then(WidgetState::as_menu)
                    .is_some_and(|m| m.open) =>
            {
                Some((w.id.clone(), menu.clone()))
            }
            _ => None,
        })?;
        let bar = *self.areas.get(&id)?;
        let mut state = self.states.get(&id)?.clone();
        let effects = match state
            .as_menu()
            .and_then(|m| menu.dropdown_rect(m, bar))
            .zip(state.as_menu_mut())
        {
            Some((rect, m)) => {
                let inside = rect.contains(Position::new(x, y));
                let effects = menu.click_dropdown(m, rect, x, y, self);
                inside.then_some(effects)
            }
            None => None,
        };
        self.store_state(&id, state);
        effects
    }

    fn handle_dialog_mouse(&mut self, mouse: MouseEvent) -> bool {
        let Some(dialog) = &self.dialog else {
            return false;
        };
        let close = dialog.close_area();
        let title = dialog.title_area();
        let resize = dialog.resize_area();
        let rect = dialog.rect;
        let screen = dialog.screen;
        let drag = dialog.drag;
        let at = Position::new(mouse.column, mouse.row);

        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if close.contains(at) {
                    self.quit();
                    return true;
                }
                if resize.contains(at) {
                    if let Some(dialog) = self.dialog.as_mut() {
                        dialog.drag = Some(DialogDrag::Resize);
                    }
                    return true;
                }
                if title.contains(at) {
                    if let Some(dialog) = self.dialog.as_mut() {
                        dialog.drag = Some(DialogDrag::Move {
                            grab_x: mouse.column.saturating_sub(rect.x),
                            grab_y: mouse.row.saturating_sub(rect.y),
                        });
                    }
                    return true;
                }
                !rect.contains(at)
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some(drag) = drag else {
                    return false;
                };
                let next = match drag {
                    DialogDrag::Move { grab_x, grab_y } => Rect {
                        x: mouse.column.saturating_sub(grab_x),
                        y: mouse.row.saturating_sub(grab_y),
                        width: rect.width,
                        height: rect.height,
                    },
                    DialogDrag::Resize => Rect {
                        x: rect.x,
                        y: rect.y,
                        width: mouse
                            .column
                            .saturating_sub(rect.x)
                            .saturating_add(1)
                            .max(20),
                        height: mouse.row.saturating_sub(rect.y).saturating_add(1).max(8),
                    },
                };
                if let Some(dialog) = self.dialog.as_mut() {
                    dialog.rect = clamp_dialog(next, screen);
                }
                true
            }
            MouseEventKind::Up(_) => self
                .dialog
                .as_mut()
                .is_some_and(|dialog| dialog.drag.take().is_some()),
            _ => false,
        }
    }

    fn drag_handle(&mut self, id: &str, index: usize, mouse: MouseEvent) {
        let Some(handle) = self
            .handles
            .iter()
            .find(|h| h.id == id && h.index == index)
            .cloned()
        else {
            return;
        };
        let at = match handle.direction {
            SplitDir::Horizontal => mouse.column,
            SplitDir::Vertical => mouse.row,
        };
        if let Some(split) = self.states.get_mut(id).and_then(WidgetState::as_split_mut) {
            SplitWidget::place_handle(split, handle.direction, index, handle.split_area, at);
        }
    }

    fn scroll_at(&mut self, x: u16, y: u16, delta: i32) {
        let id = self
            .hit_test(Position::new(x, y))
            .map(|(id, _)| id)
            .or_else(|| self.focused.clone());
        let Some(id) = id else {
            return;
        };
        if let Some(kind) = self.kind(&id).cloned()
            && let Some(mut state) = self.states.get(&id).cloned()
        {
            let effects = kind.scroll(&id, &mut state, delta, self);
            self.store_state(&id, state);
            self.apply(effects);
        }
    }

    /// The smallest non-container widget under the point.
    fn hit_test(&self, at: Position) -> Option<(String, Rect)> {
        self.areas
            .iter()
            .filter(|(id, area)| {
                area.contains(at) && !self.kind(id).is_some_and(|k| k.is_container())
            })
            .min_by_key(|(_, area)| area.width as u32 * area.height as u32)
            .map(|(id, area)| (id.clone(), *area))
    }

    // ----- styling ------------------------------------------------------

    pub fn style_computer(&self) -> Option<StyleComputer<'_>> {
        self.engine
            .as_ref()
            .map(|(engine_state, stack)| StyleComputer::from_config(engine_state, stack))
    }

    /// Whether `column` holds paths: one the data marks, `name` beside a
    /// `type` (as `ls` gives), or one of the table's own `--path-columns`.
    pub fn is_path_column(&self, column: &str, row: &Value, path_columns: &[String]) -> bool {
        if path_columns
            .iter()
            .chain(&self.app.path_columns)
            .any(|c| c == column)
        {
            return true;
        }
        column == "name" && row.as_record().ok().and_then(|r| r.get("type")).is_some()
    }

    /// The file a path cell stands for: the row's `name` when `path` is its
    /// file name (a `--path-columns` column of bare names beside the full
    /// paths `ls` gives), else `path` under `cwd`. The disk is not asked.
    /// ANSI codes a cell carries (`ansi`, `nu-highlight`) are no part of the
    /// file's name.
    fn disk_path(&self, row: &Value, path: &str) -> PathBuf {
        let path = nu_utils::strip_ansi_unlikely(path);
        let path: &str = &path;
        row.as_record()
            .ok()
            .and_then(|r| r.get("name"))
            .and_then(|name| name.as_str().ok())
            .map(|name| self.cwd.join(&*nu_utils::strip_ansi_unlikely(name)))
            .filter(|named| named.file_name() == Some(path.as_ref()))
            .unwrap_or_else(|| self.cwd.join(path))
    }

    /// The file behind the path `path` in `row`, not yet looked at.
    fn file_at<'a>(&self, row: &'a Value, path: &str) -> FileMeta<'a> {
        FileMeta {
            row,
            disk: self.disk_path(row, path),
            lstat: OnceCell::new(),
            target: OnceCell::new(),
            rule: OnceCell::new(),
        }
    }

    /// The file behind the cell of `row` under `column`; `None` for a cell
    /// that is not a path. `path_columns` are the table's `--path-columns`.
    /// A row that is not a record is its own cell, as [`Session::styled_cell`]
    /// reads it: a list of paths shows under the single `item` column.
    pub fn file_meta<'a>(
        &self,
        row: &'a Value,
        column: &str,
        path_columns: &[String],
    ) -> Option<FileMeta<'a>> {
        if !self.is_path_column(column, row, path_columns) {
            return None;
        }
        let path = match row {
            Value::Record { val, .. } => val.get(column)?,
            other => other,
        };
        Some(self.file_at(row, path.as_str().ok()?))
    }

    /// What the `file_styles` rules see of the file a path cell stands
    /// for. The disk decides where the file exists: its kind and, through a
    /// symlink, its target's mode. A row not on disk goes by its `type`
    /// column (`ls` gives `dir` or, with `--mime-type`, the mime). The mime
    /// is that column's where it holds one, else the name's guess.
    fn file_facts<'a>(&self, file: &FileMeta<'a>) -> FileFacts<'a> {
        let row_type = file
            .row
            .as_record()
            .ok()
            .and_then(|r| r.get("type"))
            .and_then(|t| t.as_str().ok());
        let target = file.target();
        let kind = match (file.lstat(), target) {
            (Some(meta), None) if meta.is_symlink() => FileKind::Orphan,
            (Some(meta), _) if meta.is_symlink() => FileKind::Symlink,
            (_, Some(target)) if target.is_dir() => FileKind::Dir,
            (None, _) if row_type == Some("dir") => FileKind::Dir,
            _ => FileKind::File,
        };
        let mime = match row_type {
            _ if kind == FileKind::Dir => None,
            Some(mime) if mime.contains('/') => Some(mime),
            _ => mime_guess::from_path(&file.disk).first_raw(),
        };
        FileFacts {
            kind,
            mime,
            ext: file
                .disk
                .extension()
                .map(|ext| ext.to_string_lossy().to_lowercase()),
            mode: target.and_then(mode_string),
        }
    }

    /// The `file_styles` rule for the file a path cell stands for, found
    /// once. With no rules, the file is not looked at.
    fn file_style<'a>(&'a self, file: &FileMeta<'a>) -> Option<&'a FileStyle> {
        *file.rule.get_or_init(|| {
            self.theme
                .has_file_styles()
                .then(|| self.theme.file_style(&self.file_facts(file)))
                .flatten()
        })
    }

    /// Style of a path cell: `LS_COLORS`', or `value_style`, the one its
    /// value has anywhere else, when `$env.config.ls.use_ls_colors` is off.
    /// What the file's `file_styles` rule sets goes over that. `value_style`
    /// is only called when its style is the one shown: it may run a
    /// `color_config` closure, and this runs for every path cell each frame.
    fn path_style<'a>(&'a self, file: &FileMeta<'a>, value_style: impl FnOnce() -> Style) -> Style {
        let base = if self.use_ls_colors {
            self.theme
                .path_cell(&file.disk, &self.ls_colors, || file.lstat())
        } else {
            value_style()
        };
        match self.file_style(file) {
            Some(rule) => self.theme.rule_cell(rule, base),
            None => base,
        }
    }

    pub fn format_value(&self, value: &Value) -> String {
        match value {
            Value::Nothing { .. } => String::new(),
            Value::String { val, .. } => val.clone(),
            other => match &self.engine {
                Some((engine_state, stack)) => {
                    other.to_abbreviated_string(stack.get_config(engine_state).as_ref())
                }
                None => other.to_abbreviated_string(&Config::default()),
            },
        }
    }

    /// Text and style of one table cell. `file` is the cell's
    /// [`Session::file_meta`]: a path cell is styled as its file.
    pub fn styled_cell<'a>(
        &'a self,
        row: &Value,
        column: &str,
        computer: Option<&StyleComputer>,
        file: Option<&FileMeta<'a>>,
    ) -> (String, Style) {
        let value = match row {
            Value::Record { val, .. } => val
                .get(column)
                .cloned()
                .unwrap_or_else(|| Value::nothing(Span::unknown())),
            other => other.clone(),
        };
        let text = self.format_value(&value);
        let value_style = || match computer {
            Some(computer) => self.theme.value_cell(&value, computer),
            None => self.theme.text(),
        };
        let style = match file {
            Some(file) => self.path_style(file, value_style),
            None => value_style(),
        };
        (text, style)
    }

    /// The file icon `--icons` puts before a path cell: its rule's `icon`,
    /// else devicons' as `table --icons` and `grid --icons` draw.
    pub fn path_icon<'a>(&'a self, file: &FileMeta<'a>) -> ratatui::text::Span<'static> {
        let icon = devicons::icon_for_file(&file.disk, &None);
        match self.file_style(file).filter(|rule| rule.icon().is_some()) {
            Some(rule) => ratatui::text::Span::styled(
                format!("{} ", rule.icon().unwrap_or_default()),
                self.theme.rule_icon(rule, icon.color),
            ),
            None => {
                ratatui::text::Span::styled(format!("{} ", icon.icon), self.theme.icon(icon.color))
            }
        }
    }

    /// Style of a tree node or list item: a path's colors for paths, else
    /// the value's type color. `computer` comes from
    /// [`Session::style_computer`], built once per frame rather than per row.
    pub fn row_style(&self, row: &Value, computer: Option<&StyleComputer>) -> Style {
        let value_style = || match computer {
            Some(computer) => self.theme.value_cell(row, computer),
            None => self.theme.text(),
        };
        if self.is_path_column("name", row, &[])
            && let Some(path) = crate::widgets::preview::row_path(row)
        {
            return self.path_style(&self.file_at(row, &path), value_style);
        }
        value_style()
    }

    // ----- results ------------------------------------------------------

    /// Text of the first search box with a query.
    fn active_query(&self) -> String {
        self.app
            .iter()
            .filter(|w| matches!(w.kind, WidgetKind::Search(_)))
            .filter_map(|w| self.state(&w.id).and_then(WidgetState::as_text))
            .map(|t| t.text.clone())
            .find(|q| !q.is_empty())
            .unwrap_or_default()
    }

    pub fn status_text(&self) -> String {
        self.status_segments().join("  ")
    }

    /// The status bar's pieces: the `--status` label's text, then the live
    /// bits (error, focus, filter, rows, page, keys).
    pub fn status_segments(&self) -> Vec<String> {
        let label = self.app.widgets.iter().find_map(|w| match &w.kind {
            WidgetKind::Label(l) if l.slot == Slot::Status => Some(l.text(&w.id, self)),
            _ => None,
        });
        let mut segments = self.live_status_bits();
        if let Some(text) = label {
            // Reset after the label, or a color it leaves on runs into the hints.
            let text = if segments.is_empty() {
                text
            } else {
                format!("{text}\x1b[0m")
            };
            segments.insert(0, text);
        }
        segments
    }

    fn live_status_bits(&self) -> Vec<String> {
        let mut bits = Vec::new();
        if let Some(err) = &self.error {
            bits.push(format!("error:{err}"));
        }
        if let Some(id) = &self.focused {
            bits.push(format!("focus:{id}"));
            if let Some(hint) = self
                .widget(id)
                .zip(self.state(id))
                .and_then(|(w, state)| w.kind.hint(id, state, self))
            {
                bits.push(hint);
            }
        }
        let query = self.active_query();
        if !query.is_empty() {
            bits.push(format!("filter:{query}"));
        }
        let n = as_list(&self.app.data).len();
        if n > 0 || self.stream_live {
            let live = if self.stream_live { " live" } else { "" };
            bits.push(format!("rows:{n}{live}"));
        }
        let pages = self.pages();
        if pages.len() > 1
            && let Some(page) = pages.get(self.page)
        {
            bits.push(format!(
                "page:{}/{} {}",
                self.page + 1,
                pages.len(),
                page.title
            ));
        }
        // Hints for the keys that do something here, unless a `tui bind`
        // took the key.
        let bound = |chord: &str| self.app.binds.iter().any(|b| b.chord == chord);
        let mut hints = Vec::new();
        if self.focusable_ids().len() > 1 && !bound("tab") {
            hints.push("tab:focus");
        }
        if pages.len() > 1 && !bound("[") {
            hints.push("[:page");
        }
        if !bound("q") {
            hints.push("q:quit");
        }
        if !hints.is_empty() {
            bits.push(hints.join("  "));
        }
        bits
    }

    /// The app context's shared keys: the record without `views`. Nothing
    /// when there is no context.
    pub fn shared_context(&self) -> Value {
        match self.app.context.as_record() {
            Ok(root) => {
                let mut shared = root.clone();
                shared.remove("views");
                Value::record(shared, Span::unknown())
            }
            Err(_) => Value::nothing(Span::unknown()),
        }
    }

    /// The context a widget's closure sees as `$ctx`, and `values.<id>`
    /// reports: the shared keys with its own `views.<id>` laid over.
    pub fn view_context(&self, id: &str) -> Value {
        match self.own_view_context(id) {
            Some(own) if !own.is_nothing() => merge_context(&self.shared_context(), own.clone()),
            _ => self.shared_context(),
        }
    }

    /// `views.<id>` of the app context: the part only that widget sees.
    fn own_view_context(&self, id: &str) -> Option<&Value> {
        self.app
            .context
            .as_record()
            .ok()?
            .get("views")?
            .as_record()
            .ok()?
            .get(id)
    }

    /// Replace `views.<id>` of the app context, making the records on the
    /// way as needed. Nothing removes it, and a `views` it leaves empty, so
    /// a pane with no context of its own leaves no trace in an app that
    /// never set one.
    fn set_view_context(&mut self, id: &str, value: Value) {
        if value.is_nothing() && self.own_view_context(id).is_none() {
            return;
        }
        let span = Span::unknown();
        let mut root = self.app.context.as_record().cloned().unwrap_or_default();
        let mut views = root
            .remove("views")
            .and_then(|views| views.as_record().ok().cloned())
            .unwrap_or_default();
        if value.is_nothing() {
            views.remove(id);
        } else {
            views.insert(id, value);
        }
        if !views.is_empty() {
            root.insert("views", Value::record(views, span));
        }
        self.app.context = if root.is_empty() {
            Value::nothing(span)
        } else {
            Value::record(root, span)
        };
    }

    /// `{action: context}`: merge `patch` into the app context, or with an
    /// id into that widget's `views.<id>`.
    fn patch_context(&mut self, id: Option<&str>, patch: Value) {
        match id {
            Some(id) => {
                let current = self
                    .own_view_context(id)
                    .cloned()
                    .unwrap_or_else(|| Value::nothing(Span::unknown()));
                self.set_view_context(id, merge_context(&current, patch));
            }
            None => self.app.context = merge_context(&self.app.context, patch),
        }
    }

    /// Whether a `tui label --status` bar shows the status line.
    pub fn has_status_bar(&self) -> bool {
        self.app
            .widgets
            .iter()
            .any(|w| matches!(&w.kind, WidgetKind::Label(l) if l.slot == Slot::Status))
    }

    /// The state record every hook receives and `tui run` returns:
    /// `{action, focused, selected, page, values, rows, live, context}`.
    /// `values` holds every widget's state by id; `context` is the app's
    /// record (`tui context`, `{action: context}`).
    pub fn state_record(&self, span: Span) -> Value {
        Value::record(self.result_fields(span, None), span)
    }

    pub fn result_fields(&self, span: Span, screen: Option<String>) -> Record {
        let mut rec = Record::new();
        let action = match self.outcome.as_ref().map(|o| o.action) {
            Some(Action::Submit) => "submit",
            Some(Action::Quit) => "quit",
            None => "render",
        };
        rec.insert("action", Value::string(action, span));
        rec.insert(
            "focused",
            Value::string(self.focused.clone().unwrap_or_default(), span),
        );
        let selected = self
            .outcome
            .as_ref()
            .map(|o| o.selected.clone())
            .unwrap_or_else(|| self.selected_value());
        rec.insert("selected", selected);
        rec.insert("page", Value::int(self.page as i64, span));
        let mut values = Record::new();
        for w in self.app.iter() {
            if let Some(state) = self.state(&w.id) {
                values.insert(w.id.clone(), w.kind.value(&w.id, state, self));
            }
        }
        rec.insert("values", Value::record(values, span));
        rec.insert(
            "rows",
            Value::int(as_list(&self.app.data).len() as i64, span),
        );
        rec.insert("live", Value::bool(self.stream_live, span));
        rec.insert("context", self.app.context.clone());
        if let Some(screen) = screen {
            rec.insert("screen", Value::string(screen, span));
        }
        rec
    }

    /// Resolved state for `tui debug`: the widget tree with layout rects,
    /// focusability, per-widget debug fields, search scope and source; the
    /// focus order; and the pages. Run `layout` first so rects exist.
    pub fn debug_record(&self, span: Span) -> Record {
        let extend = |w: &Widget, rec: &mut Record| {
            if let Some(area) = self.areas.get(&w.id) {
                let mut r = Record::new();
                r.insert("x", Value::int(area.x as i64, span));
                r.insert("y", Value::int(area.y as i64, span));
                r.insert("width", Value::int(area.width as i64, span));
                r.insert("height", Value::int(area.height as i64, span));
                rec.insert("rect", Value::record(r, span));
            }
            rec.insert("focusable", Value::bool(w.kind.is_focusable(), span));
            if let Some(state) = self.state(&w.id) {
                w.kind.debug(&w.id, state, self, rec);
            }
            if w.kind.is_scrollable() {
                rec.insert(
                    "search_scope",
                    match self.scoping_search(&w.id) {
                        Some(id) => Value::string(id, span),
                        None => Value::nothing(span),
                    },
                );
            }
            if w.follows_source() {
                rec.insert(
                    "source",
                    match self.source_id(&w.id) {
                        Some(id) => Value::string(id, span),
                        None => Value::nothing(span),
                    },
                );
            }
        };
        let mut rec = Record::new();
        rec.insert(
            "widgets",
            Value::list(
                self.app
                    .widgets
                    .iter()
                    .map(|w| widget_to_record(w, span, &extend))
                    .collect(),
                span,
            ),
        );
        let mut focus = Record::new();
        focus.insert(
            "order",
            Value::list(
                self.focusable_ids()
                    .into_iter()
                    .map(|id| Value::string(id, span))
                    .collect(),
                span,
            ),
        );
        focus.insert(
            "default",
            match self.default_focus() {
                Some(id) => Value::string(id, span),
                None => Value::nothing(span),
            },
        );
        rec.insert("focus", Value::record(focus, span));
        rec.insert(
            "pages",
            Value::list(
                self.pages()
                    .into_iter()
                    .map(|p| {
                        let mut r = Record::new();
                        r.insert("title", Value::string(p.title, span));
                        r.insert(
                            "id",
                            match p.id {
                                Some(id) => Value::string(id, span),
                                None => Value::nothing(span),
                            },
                        );
                        Value::record(r, span)
                    })
                    .collect(),
                span,
            ),
        );
        rec
    }
}

/// A bounded range becomes the list it stands for; anything else is kept.
fn expand_range(value: Value) -> Value {
    let span = value.span();
    match value {
        Value::Range { val, .. } if val.is_bounded() => Value::list(
            val.into_range_iter(span, nu_protocol::Signals::empty())
                .collect(),
            span,
        ),
        other => other,
    }
}

/// Append `values` to the list in `data`, dropping the oldest rows once it
/// is over `cap` (see [`trim_front`]). Returns how many rows were dropped.
fn append_capped(data: &mut Value, values: Vec<Value>, cap: usize) -> usize {
    // Take the list out rather than clone it: this runs on every poll tick
    // of a live stream.
    let span = data.span();
    let mut rows = match std::mem::replace(data, Value::nothing(span)) {
        Value::List { vals, .. } => vals.into_owned(),
        Value::Nothing { .. } => Vec::new(),
        other => vec![other],
    };
    rows.extend(values);
    let dropped = trim_front(&mut rows, cap);
    let span = rows.first().map(|v| v.span()).unwrap_or(span);
    *data = Value::list(rows, span);
    dropped
}

/// A hook's output as a data list: lists as they are, bounded ranges
/// expanded, `null` as no rows, and any other value as one row.
fn as_rows(value: Value) -> Value {
    match expand_range(value) {
        list @ Value::List { .. } => list,
        other if other.is_nothing() => Value::list(Vec::new(), other.span()),
        other => {
            let span = other.span();
            Value::list(vec![other], span)
        }
    }
}

/// The rows of a data value: a list's items, nothing for `null`, or the
/// value itself.
pub fn as_list(value: &Value) -> &[Value] {
    match value {
        Value::List { vals, .. } => vals,
        Value::Nothing { .. } => &[],
        other => std::slice::from_ref(other),
    }
}

fn digit_page(chord: &str) -> Option<usize> {
    let c = single_char(chord)?;
    (c.is_ascii_digit() && c != '0').then(|| (c as u8 - b'1') as usize)
}

pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widget::{Size, Source};
    use crate::widgets::r#box::BoxWidget;
    use crate::widgets::label::LabelWidget;
    use crate::widgets::menu::{MenuItem, MenuWidget};
    use crate::widgets::preview::PreviewWidget;
    use crate::widgets::search::SearchWidget;
    use crate::widgets::select::SelectWidget;
    use crate::widgets::split::SplitWidget;
    use crate::widgets::tab::TabWidget;
    use crate::widgets::table::TableWidget;
    use crate::widgets::tree::TreeWidget;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn label(id: &str, text: &str) -> Widget {
        Widget::new(
            id,
            WidgetKind::Label(LabelWidget {
                text: text.into(),
                slot: Slot::Content,
            }),
        )
    }

    fn table(id: &str, columns: &[&str]) -> Widget {
        Widget::new(
            id,
            WidgetKind::Table(TableWidget {
                columns: columns.iter().map(|s| s.to_string()).collect(),
                column_sizes: Vec::new(),
                capture_keys: false,
                multi: false,
                index: false,
                icons: false,
                path_columns: Vec::new(),
            }),
        )
    }

    fn search(id: &str, bind: Option<&str>) -> Widget {
        Widget::new(
            id,
            WidgetKind::Search(SearchWidget {
                placeholder: String::new(),
                bind: bind.map(str::to_string),
                fuzzy: false,
                case_sensitive: false,
                columns: Vec::new(),
            }),
        )
    }

    fn split(id: &str, direction: SplitDir, children: Vec<Widget>) -> Widget {
        let mut w = Widget::new(
            id,
            WidgetKind::Split(SplitWidget {
                direction,
                sizes: Vec::new(),
            }),
        );
        w.children = children;
        w
    }

    fn tab(id: &str, title: &str, children: Vec<Widget>) -> Widget {
        let mut w = Widget::new(
            id,
            WidgetKind::Tab(TabWidget {
                title: title.into(),
            }),
        );
        w.children = children;
        w
    }

    fn preview(id: &str) -> Widget {
        Widget::new(
            id,
            WidgetKind::Preview(PreviewWidget {
                max_bytes: 1024,
                ..PreviewWidget::default()
            }),
        )
    }

    fn record_from(pairs: &[(&str, &str)]) -> Record {
        let mut rec = Record::new();
        for (k, v) in pairs {
            rec.insert(*k, Value::test_string(*v));
        }
        rec
    }

    fn rows(names: &[&str]) -> Value {
        Value::test_list(
            names
                .iter()
                .map(|n| Value::test_record(record_from(&[("name", n)])))
                .collect(),
        )
    }

    fn app(widgets: Vec<Widget>, data: Value) -> TuiApp {
        let mut app = TuiApp::new();
        app.widgets = widgets;
        app.data = data;
        app
    }

    fn table_app() -> TuiApp {
        app(
            vec![search("search-0", Some("/")), table("table-0", &["name"])],
            rows(&["alpha", "beta", "gamma"]),
        )
    }

    #[test]
    fn a_status_label_color_stops_before_the_hints() {
        use ratatui::style::{Color, Style};
        // No reset after `keys`: without one the red would run into the hints.
        let status = Widget::new(
            "s",
            WidgetKind::Label(LabelWidget {
                text: "\x1b[31mkeys".into(),
                slot: Slot::Status,
            }),
        );
        let session = Session::new(app(vec![status, table("t", &["name"])], rows(&["a"])));
        let text = crate::widgets::ansi_to_text(&session.status_text(), Style::default());
        let fg_of = |needle: &str| {
            text.lines[0]
                .spans
                .iter()
                .find(|s| s.content.contains(needle))
                .map(|s| s.style.fg)
        };
        assert_eq!(fg_of("keys"), Some(Some(Color::Red)), "{text:?}");
        assert_eq!(fg_of("rows:1"), Some(None), "{text:?}");
    }

    fn press(session: &mut Session, code: KeyCode, mods: KeyModifiers) {
        session.handle_event(&Event::Key(KeyEvent::new(code, mods)));
    }

    fn key(session: &mut Session, c: char) {
        press(session, KeyCode::Char(c), KeyModifiers::NONE);
    }

    fn click(session: &mut Session, x: u16, y: u16) {
        session.handle_event(&Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }));
    }

    fn drag(session: &mut Session, x: u16, y: u16) {
        session.handle_event(&Event::Mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }));
    }

    fn selected_index(session: &Session, id: &str) -> usize {
        session
            .state(id)
            .and_then(WidgetState::as_list)
            .map(|l| l.highlight)
            .unwrap_or(usize::MAX)
    }

    fn frame() -> Rect {
        Rect::new(0, 0, 80, 24)
    }

    /// Streamed rows `from..to`, as ints.
    fn ints(from: usize, to: usize) -> Vec<Value> {
        (from..to).map(|i| Value::test_int(i as i64)).collect()
    }

    #[test]
    fn down_moves_table_selection() {
        let mut session = Session::new(table_app());
        assert_eq!(session.focused.as_deref(), Some("table-0"));
        press(&mut session, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(selected_index(&session, "table-0"), 1);
    }

    #[test]
    fn q_quits_when_not_editing() {
        let mut session = Session::new(table_app());
        key(&mut session, 'q');
        assert!(matches!(
            session.outcome.as_ref().map(|o| o.action),
            Some(Action::Quit)
        ));
    }

    #[test]
    fn q_types_when_search_focused() {
        let mut session = Session::new(table_app());
        key(&mut session, '/');
        assert_eq!(session.focused.as_deref(), Some("search-0"));
        key(&mut session, 'q');
        assert!(session.outcome.is_none());
        assert_eq!(session.filter_for("table-0").query, "q");
    }

    #[test]
    fn search_filters_table_and_esc_clears() {
        let mut session = Session::new(table_app());
        key(&mut session, '/');
        key(&mut session, 'b');
        key(&mut session, 'e');
        assert_eq!(session.rows("table-0").len(), 1);
        press(&mut session, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(session.rows("table-0").len(), 3);
        assert_eq!(session.focused.as_deref(), Some("search-0"));
        press(&mut session, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(session.focused.as_deref(), Some("table-0"));
    }

    #[test]
    fn tab_cycles_focus() {
        let mut session = Session::new(table_app());
        press(&mut session, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(session.focused.as_deref(), Some("search-0"));
        press(&mut session, KeyCode::BackTab, KeyModifiers::SHIFT);
        assert_eq!(session.focused.as_deref(), Some("table-0"));
    }

    #[test]
    fn enter_submits_selected_row() {
        let mut session = Session::new(table_app());
        press(&mut session, KeyCode::Down, KeyModifiers::NONE);
        press(&mut session, KeyCode::Enter, KeyModifiers::NONE);
        let outcome = session.outcome.clone().expect("outcome");
        assert_eq!(outcome.action, Action::Submit);
        let name = outcome
            .selected
            .as_record()
            .ok()
            .and_then(|r| r.get("name"))
            .and_then(|v| v.as_str().ok())
            .map(str::to_string);
        assert_eq!(name.as_deref(), Some("beta"));
    }

    #[test]
    fn enter_in_search_submits_filtered_row() {
        let mut session = Session::new(table_app());
        key(&mut session, '/');
        key(&mut session, 'g');
        press(&mut session, KeyCode::Enter, KeyModifiers::NONE);
        let outcome = session.outcome.clone().expect("outcome");
        let name = outcome
            .selected
            .as_record()
            .ok()
            .and_then(|r| r.get("name"))
            .and_then(|v| v.as_str().ok())
            .map(str::to_string);
        assert_eq!(name.as_deref(), Some("gamma"));
    }

    #[test]
    fn values_record_holds_every_widget_by_id() {
        let mut session = Session::new(table_app());
        press(&mut session, KeyCode::Down, KeyModifiers::NONE);
        let record = session.state_record(Span::test_data());
        let values = record
            .as_record()
            .ok()
            .and_then(|r| r.get("values"))
            .and_then(|v| v.as_record().ok())
            .cloned()
            .expect("values");
        assert_eq!(
            values.get("search-0").and_then(|v| v.as_str().ok()),
            Some("")
        );
        let index = values
            .get("table-0")
            .and_then(|v| v.as_record().ok())
            .and_then(|r| r.get("index"))
            .and_then(|v| v.as_int().ok());
        assert_eq!(index, Some(1));
    }

    fn keybindings_app(with_search: bool) -> TuiApp {
        let rows = Value::test_list(vec![
            Value::test_record(record_from(&[
                ("name", "history"),
                ("modifier", "control"),
                ("keycode", "char_r"),
            ])),
            Value::test_record(record_from(&[
                ("name", "clear"),
                ("modifier", "control"),
                ("keycode", "char_l"),
            ])),
        ]);
        let mut widgets = Vec::new();
        if with_search {
            widgets.push(search("search-0", None));
        }
        widgets.push(Widget::new(
            "table-0",
            WidgetKind::Table(TableWidget {
                columns: vec!["name".into()],
                column_sizes: Vec::new(),
                capture_keys: true,
                multi: false,
                index: false,
                icons: false,
                path_columns: Vec::new(),
            }),
        ));
        app(widgets, rows)
    }

    #[test]
    fn captured_chord_filters_rows_without_a_search_box() {
        let mut session = Session::new(keybindings_app(false));
        press(&mut session, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(session.rows("table-0").len(), 1);
        assert_eq!(session.filter_for("table-0").query, "ctrl+r");
    }

    #[test]
    fn captured_chord_goes_to_the_scoping_search_box() {
        let mut session = Session::new(keybindings_app(true));
        press(&mut session, KeyCode::Char('l'), KeyModifiers::CONTROL);
        let query = session
            .state("search-0")
            .and_then(WidgetState::as_text)
            .map(|t| t.text.clone());
        assert_eq!(query.as_deref(), Some("ctrl+l"));
        assert_eq!(session.rows("table-0").len(), 1);
    }

    #[test]
    fn preview_follows_table_selection_without_stealing_focus() {
        let mut session = Session::new(app(
            vec![split(
                "split-0",
                SplitDir::Horizontal,
                vec![table("table-0", &["name"]), preview("preview-0")],
            )],
            rows(&["one.txt", "two.txt"]),
        ));
        session.layout(frame());
        assert_eq!(session.focused.as_deref(), Some("table-0"));
        press(&mut session, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(session.focused.as_deref(), Some("table-0"));
        let title = session
            .state("preview-0")
            .and_then(WidgetState::as_preview)
            .map(|p| p.title.clone());
        assert_eq!(title.as_deref(), Some("two.txt"));
        assert_eq!(session.source_id("preview-0").as_deref(), Some("table-0"));
    }

    #[test]
    fn preview_follows_the_nearest_table_in_its_split() {
        let mut session = Session::new(app(
            vec![
                table("table-a", &["name"]),
                split(
                    "split-0",
                    SplitDir::Horizontal,
                    vec![table("table-b", &["name"]), preview("preview-0")],
                ),
            ],
            rows(&["x"]),
        ));
        session.focused = None;
        assert_eq!(session.source_id("preview-0").as_deref(), Some("table-b"));
    }

    #[test]
    fn followers_never_follow_each_other() {
        // Each table in the split is the other's nearest; the second skips
        // the first, which already follows it, and takes the outer table.
        let follower = |id: &str| {
            let mut widget = table(id, &["name"]);
            widget.source = Some(Source::default());
            widget
        };
        let mut session = Session::new(app(
            vec![
                table("table-a", &["name"]),
                split(
                    "split-0",
                    SplitDir::Horizontal,
                    vec![follower("table-b"), follower("table-c")],
                ),
            ],
            rows(&["x"]),
        ));
        session.focused = None;
        assert_eq!(session.source_id("table-b").as_deref(), Some("table-c"));
        assert_eq!(session.source_id("table-c").as_deref(), Some("table-a"));
        // Focus wins over nearness: the sibling follows the focused table,
        // which then takes the outer one.
        session.focused = Some("table-b".into());
        assert_eq!(session.source_id("table-c").as_deref(), Some("table-b"));
        assert_eq!(session.source_id("table-b").as_deref(), Some("table-a"));
    }

    #[test]
    fn child_data_wins_over_shared_data() {
        let mut detail = table("table-1", &["name"]);
        detail.data = Some(rows(&["own-a", "own-b", "own-c", "own-d"]));
        let session = Session::new(app(
            vec![split(
                "split-0",
                SplitDir::Horizontal,
                vec![table("table-0", &["name"]), detail],
            )],
            rows(&["shared"]),
        ));
        assert_eq!(session.rows("table-0").len(), 1);
        assert_eq!(session.rows("table-1").len(), 4);
    }

    #[test]
    fn descendants_inherit_a_containers_data() {
        let mut container = split(
            "split-0",
            SplitDir::Vertical,
            vec![table("table-0", &["name"]), table("table-1", &["name"])],
        );
        container.data = Some(rows(&["a", "b"]));
        let session = Session::new(app(vec![container], Value::test_nothing()));
        assert_eq!(session.rows("table-0").len(), 2);
        assert_eq!(session.rows("table-1").len(), 2);
    }

    #[test]
    fn from_without_closure_shows_the_source_row() {
        let mut follower = table("table-1", &["name"]);
        follower.source = Some(Source {
            from: Some("table-0".into()),
            closure: None,
            ..Source::default()
        });
        let mut session = Session::new(app(
            vec![split(
                "split-0",
                SplitDir::Horizontal,
                vec![table("table-0", &["name"]), follower],
            )],
            rows(&["first", "second"]),
        ));
        let name = |s: &Session| {
            s.rows("table-1")
                .first()
                .and_then(|v| v.as_record().ok().and_then(|r| r.get("name")).cloned())
                .and_then(|v| v.as_str().ok().map(str::to_string))
        };
        assert_eq!(name(&session).as_deref(), Some("first"));
        press(&mut session, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(name(&session).as_deref(), Some("second"));
    }

    #[test]
    fn dialog_close_button_quits() {
        let mut session = Session::new(table_app());
        session.enable_dialog(frame(), Some(40), Some(10));
        let close = session
            .dialog
            .as_ref()
            .map(|d| d.close_area())
            .expect("dialog");
        click(&mut session, close.x + 1, close.y);
        assert!(matches!(
            session.outcome.as_ref().map(|o| o.action),
            Some(Action::Quit)
        ));
    }

    #[test]
    fn dialog_text_draws_on_surface_with_terminal_foreground() {
        use ratatui::{Terminal, backend::TestBackend, style::Color};
        let mut session = Session::new(table_app());
        session.theme.surface = Color::Rgb(1, 2, 3);
        session.theme.backdrop = Color::Rgb(4, 5, 6);
        session.enable_dialog(frame(), Some(40), Some(10));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
        terminal
            .draw(|f| crate::render::render(f, &mut session))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let area = buffer.area;
        // `beta` is an unselected row: plain text over the surface.
        let (x, y) = (area.top()..area.bottom())
            .flat_map(|y| (area.left()..area.right()).map(move |x| (x, y)))
            .find(|&(x, y)| {
                (x..x + 4)
                    .filter_map(|x| buffer.cell((x, y)))
                    .map(|c| c.symbol())
                    .collect::<String>()
                    == "beta"
            })
            .expect("beta drawn");
        let cell = buffer.cell((x, y)).expect("cell");
        assert_eq!(cell.bg, Color::Rgb(1, 2, 3));
        assert_eq!(cell.fg, Color::Reset, "not the backdrop's muted fg");
        assert_eq!(buffer.cell((0, 0)).map(|c| c.bg), Some(Color::Rgb(4, 5, 6)));
    }

    #[test]
    fn table_cells_draw_ansi_colors_as_styles() {
        use ratatui::{Terminal, backend::TestBackend, style::Color};
        // The cyan row is second, so the selection style doesn't cover it.
        let data = rows(&["plain", "\x1b[36mcyan\x1b[0m"]);
        for colored in [true, false] {
            let mut session = Session::new(app(vec![table("table-0", &["name"])], data.clone()));
            session.theme.colored = colored;
            let mut terminal = Terminal::new(TestBackend::new(40, 8)).expect("terminal");
            terminal
                .draw(|f| crate::render::render(f, &mut session))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            let area = buffer.area;
            let (x, y) = (area.top()..area.bottom())
                .flat_map(|y| (area.left()..area.right()).map(move |x| (x, y)))
                .find(|&(x, y)| {
                    (x..x + 4)
                        .filter_map(|x| buffer.cell((x, y)))
                        .map(|c| c.symbol())
                        .collect::<String>()
                        == "cyan"
                })
                .expect("cyan drawn without its escapes");
            let fg = buffer.cell((x, y)).map(|c| c.fg);
            let expected = if colored { Color::Cyan } else { Color::Reset };
            assert_eq!(fg, Some(expected), "colored: {colored}");
        }
    }

    #[test]
    fn a_filtered_tree_draws_the_highlight_on_its_node() {
        use ratatui::{Terminal, backend::TestBackend};
        let fruit = ["apple", "banana", "cherry", "date"];
        let tree = WidgetKind::Tree(TreeWidget {
            walk: false,
            column: "name".into(),
            multi: false,
        });
        let mut session = Session::new(app(
            vec![search("search-0", None), Widget::new("tree-0", tree)],
            Value::test_list(fruit.map(Value::test_string).to_vec()),
        ));
        session.focused = Some("search-0".into());
        // `e` hides banana; Down moves from apple to cherry.
        key(&mut session, 'e');
        press(&mut session, KeyCode::Down, KeyModifiers::NONE);
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).expect("terminal");
        terminal
            .draw(|f| crate::render::render(f, &mut session))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let style_of = |name: &str| {
            let cells = |y| (0..40).filter_map(move |x| buffer.cell((x, y)));
            let (y, at) = (0..10)
                .find_map(|y| {
                    let line: Vec<&str> = cells(y).map(|c| c.symbol()).collect();
                    let at = (0..line.len()).find(|&x| line[x..].concat().starts_with(name))?;
                    Some((y, at))
                })
                .unwrap_or_else(|| panic!("{name} is not drawn"));
            cells(y).nth(at).map(|c| c.style())
        };
        assert_eq!(style_of("apple"), style_of("date"));
        assert_ne!(style_of("cherry"), style_of("apple"));
    }

    #[test]
    fn status_bar_draws_ansi_colors_as_styles() {
        use ratatui::{Terminal, backend::TestBackend, style::Color};
        for colored in [true, false] {
            let status = Widget::new(
                "status",
                WidgetKind::Label(LabelWidget {
                    text: "\x1b[31mred\x1b[0m".into(),
                    slot: Slot::Status,
                }),
            );
            let mut session = Session::new(app(vec![status], Value::test_nothing()));
            session.theme.colored = colored;
            let mut terminal = Terminal::new(TestBackend::new(40, 4)).expect("terminal");
            terminal
                .draw(|f| crate::render::render(f, &mut session))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            let line: String = (0..40)
                .filter_map(|x| buffer.cell((x, 3)))
                .map(|c| c.symbol())
                .collect();
            assert!(line.starts_with(" red "), "colored: {colored}: {line:?}");
            let fg = buffer.cell((1, 3)).map(|c| c.fg);
            let expected = if colored {
                Color::Red
            } else {
                session.theme.status().fg.unwrap_or(Color::Reset)
            };
            assert_eq!(fg, Some(expected), "colored: {colored}");
        }
    }

    #[test]
    fn a_nested_dialog_shows_the_tui_that_opened_it_around_it() {
        // The outer TUI's last frame, with text above and below the dialog.
        let mut outer = ratatui::buffer::Buffer::empty(Rect::new(0, 0, 40, 12));
        outer.set_string(0, 0, "outer title", Style::default());
        outer.set_string(0, 11, "outer status", Style::default());
        let mut session = Session::new(table_app());
        session.enable_dialog(Rect::new(0, 0, 40, 12), Some(20), Some(6));
        let alone = crate::render::render_to_string(&mut session, 40, 12).expect("render");
        assert!(!alone.contains("outer"), "{alone}");

        session.underlay = Some(outer);
        let nested = crate::render::render_to_string(&mut session, 40, 12).expect("render");
        let lines: Vec<&str> = nested.lines().collect();
        assert_eq!(lines.first().copied(), Some("outer title"), "{nested}");
        assert_eq!(lines.last().copied(), Some("outer status"), "{nested}");
    }

    #[test]
    fn dialog_title_drag_moves_and_corner_drag_resizes() {
        let mut session = Session::new(table_app());
        session.enable_dialog(frame(), Some(40), Some(10));
        let before = session.dialog.as_ref().map(|d| d.rect).expect("dialog");
        click(&mut session, before.x + 2, before.y);
        drag(&mut session, before.x + 7, before.y + 3);
        let moved = session.dialog.as_ref().map(|d| d.rect).expect("dialog");
        assert_eq!((moved.x, moved.y), (before.x + 5, before.y + 3));
        session.handle_event(&Event::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        }));
        let corner = session
            .dialog
            .as_ref()
            .map(|d| d.resize_area())
            .expect("dialog");
        click(&mut session, corner.x + 1, corner.y + 1);
        drag(&mut session, corner.x + 6, corner.y + 4);
        let resized = session.dialog.as_ref().map(|d| d.rect).expect("dialog");
        assert_eq!(resized.width, moved.width + 5);
        assert_eq!(resized.height, moved.height + 3);
    }

    #[test]
    fn tree_right_expands_nested_record() {
        let mut inner = Record::new();
        inner.insert("b", Value::test_int(1));
        let mut rec = Record::new();
        rec.insert("a", Value::test_record(inner));
        let mut session = Session::new(app(
            vec![Widget::new(
                "tree-0",
                WidgetKind::Tree(TreeWidget {
                    walk: false,
                    column: "name".into(),
                    multi: false,
                }),
            )],
            Value::test_record(rec),
        ));
        assert_eq!(session.rows("tree-0").len(), 1);
        press(&mut session, KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(session.rows("tree-0").len(), 2);
        press(&mut session, KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(session.rows("tree-0").len(), 1);
    }

    #[test]
    fn tab_digit_jumps_page_and_focus_follows() {
        let mut session = Session::new(app(
            vec![
                tab("tab-0", "one", vec![label("label-0", "ONE")]),
                tab("tab-1", "two", vec![table("table-0", &["name"])]),
            ],
            rows(&["x"]),
        ));
        assert_eq!(session.page, 0);
        key(&mut session, '2');
        assert_eq!(session.page, 1);
        assert_eq!(session.focused.as_deref(), Some("table-0"));
        key(&mut session, '9');
        assert_eq!(session.page, 1, "out-of-range digits are ignored");
    }

    #[test]
    fn box_is_a_bordered_group_not_a_page() {
        let mut boxed = Widget::new(
            "box-0",
            WidgetKind::Box(BoxWidget {
                title: "grp".into(),
            }),
        );
        boxed.children = vec![table("table-0", &["name"])];
        let mut session = Session::new(app(vec![boxed], rows(&["x"])));
        session.layout(frame());
        assert!(!session.has_tabs());
        let outer = session.areas["box-0"];
        let inner = session.areas["table-0"];
        assert_eq!(inner.x, outer.x + 1);
        assert_eq!(inner.width, outer.width - 2);
    }

    #[test]
    fn splitter_drag_resizes_first_child() {
        let mut session = Session::new(app(
            vec![split(
                "split-0",
                SplitDir::Horizontal,
                vec![table("table-0", &["name"]), table("table-1", &["name"])],
            )],
            rows(&["x"]),
        ));
        session.layout(frame());
        let handle = session.handles.first().cloned().expect("handle");
        click(&mut session, handle.area.x, handle.area.y);
        drag(&mut session, 20, handle.area.y);
        session.layout(frame());
        let left = session.areas["table-0"];
        assert!((18..=22).contains(&left.width), "got {left:?}");
    }

    /// A session holding one split, `split-0`, of two tables.
    fn two_panes(direction: SplitDir) -> Session {
        Session::new(app(
            vec![split(
                "split-0",
                direction,
                vec![table("table-0", &["name"]), table("table-1", &["name"])],
            )],
            rows(&["x"]),
        ))
    }

    /// First-child lengths after each of `presses` presses of `code` on a
    /// focused two-pane split drawn in `area`.
    fn nudge_lengths(direction: SplitDir, area: Rect, code: KeyCode, presses: usize) -> Vec<u16> {
        let mut session = two_panes(direction);
        session.layout(area);
        session.focused = Some("split-0".into());
        let len = |session: &Session| {
            let child = session.areas["table-0"];
            match direction {
                SplitDir::Horizontal => child.width,
                SplitDir::Vertical => child.height,
            }
        };
        let mut lengths = vec![len(&session)];
        for _ in 0..presses {
            press(&mut session, code, KeyModifiers::NONE);
            session.layout(area);
            lengths.push(len(&session));
        }
        lengths
    }

    #[test]
    fn arrow_keys_move_a_split_handle_one_cell_each_way() {
        // 81 columns and 40 rows are not multiples of 100: a one-percent
        // step used to round back to the same cell and stick.
        let wide = Rect::new(0, 0, 81, 24);
        let tall = Rect::new(0, 0, 80, 40);
        let cases = [
            (SplitDir::Horizontal, wide, KeyCode::Right, 40, 1),
            (SplitDir::Horizontal, wide, KeyCode::Left, 40, -1),
            (SplitDir::Vertical, tall, KeyCode::Down, 20, 1),
            (SplitDir::Vertical, tall, KeyCode::Up, 20, -1),
        ];
        for (direction, area, code, start, step) in cases {
            let lengths = nudge_lengths(direction, area, code, 5);
            let expected: Vec<u16> = (0..=5).map(|n| (start + step * n) as u16).collect();
            assert_eq!(lengths, expected, "{direction:?} {code:?}");
        }
    }

    #[test]
    fn arrow_keys_move_a_wide_split_handle_every_press() {
        // Past 100 cells a percent is more than a cell, so a press may skip
        // one, but it must always move.
        let area = Rect::new(0, 0, 250, 24);
        for code in [KeyCode::Right, KeyCode::Left] {
            let lengths = nudge_lengths(SplitDir::Horizontal, area, code, 5);
            for pair in lengths.windows(2) {
                assert!(pair[0].abs_diff(pair[1]) >= 1, "{code:?}: {lengths:?}");
                assert!(pair[0].abs_diff(pair[1]) <= 3, "{code:?}: {lengths:?}");
            }
        }
    }

    #[test]
    fn splitter_drag_lands_on_the_mouse_column() {
        let area = Rect::new(0, 0, 81, 24);
        let mut session = two_panes(SplitDir::Horizontal);
        session.layout(area);
        let handle = session.handles.first().cloned().expect("handle");
        click(&mut session, handle.area.x, handle.area.y);
        for column in [30, 42, 57] {
            drag(&mut session, column, handle.area.y);
            session.layout(area);
            assert_eq!(session.areas["table-0"].width, column);
        }
    }

    #[test]
    fn dragging_a_later_split_handle_lands_on_the_mouse_column() {
        // Fills before the dragged child shrink as it grows, and a percent
        // before it can end partway into a cell; both used to leave the
        // handle short of the pointer.
        let cases = [
            (vec![Size::Fill(1), Size::Fill(1), Size::Fill(1)], 60),
            (vec![Size::Percent(33), Size::Fill(1), Size::Fill(1)], 34),
        ];
        for (sizes, column) in cases {
            let tables = (0..3)
                .map(|i| table(&format!("table-{i}"), &["name"]))
                .collect();
            let mut w = split("split-0", SplitDir::Horizontal, tables);
            if let WidgetKind::Split(split) = &mut w.kind {
                split.sizes = sizes.clone();
            }
            let mut session = Session::new(app(vec![w], rows(&["x"])));
            session.layout(frame());
            let handle = session.handles[1].clone();
            click(&mut session, handle.area.x, handle.area.y);
            drag(&mut session, column, handle.area.y);
            session.layout(frame());
            assert_eq!(session.handles[1].area.x, column, "{sizes:?}");
        }
    }

    #[test]
    fn a_centred_split_handle_is_fifty_percent() {
        // 49%, 50% and 51% of 40 rows all end on row 20.
        let area = Rect::new(0, 0, 80, 40);
        let mut session = two_panes(SplitDir::Vertical);
        session.layout(area);
        let handle = session.handles.first().cloned().expect("handle");
        click(&mut session, handle.area.x, handle.area.y);
        drag(&mut session, handle.area.x, 20);
        let first = session
            .state("split-0")
            .and_then(WidgetState::as_split)
            .and_then(|split| split.sizes.first().copied());
        assert_eq!(first, Some(Size::Percent(50)));
    }

    #[test]
    fn arrow_keys_step_from_the_sizes_not_the_last_frame() {
        // Keys that arrive together are all handled before the next frame.
        let area = Rect::new(0, 0, 81, 24);
        let mut session = two_panes(SplitDir::Horizontal);
        session.layout(area);
        session.focused = Some("split-0".into());
        for _ in 0..3 {
            press(&mut session, KeyCode::Right, KeyModifiers::NONE);
        }
        session.layout(area);
        assert_eq!(session.areas["table-0"].width, 43);
    }

    #[test]
    fn arrow_keys_never_empty_a_pane() {
        // On short splits 95% plus the one-cell handle used to leave the
        // far pane no rows at all.
        for height in [8, 12, 15, 24] {
            let area = Rect::new(0, 0, 80, height);
            for (code, far) in [(KeyCode::Down, "table-1"), (KeyCode::Up, "table-0")] {
                let mut session = two_panes(SplitDir::Vertical);
                session.layout(area);
                session.focused = Some("split-0".into());
                for _ in 0..40 {
                    press(&mut session, code, KeyModifiers::NONE);
                    session.layout(area);
                }
                assert_eq!(session.areas[far].height, 1, "{height} rows, {code:?}");
            }
        }
    }

    #[test]
    fn split_sizes_honour_fixed_lengths() {
        let mut w = Widget::new(
            "split-0",
            WidgetKind::Split(SplitWidget {
                direction: SplitDir::Horizontal,
                sizes: vec![Size::Length(20), Size::Fill(1), Size::Fill(1)],
            }),
        );
        w.children = vec![
            table("table-0", &["name"]),
            table("table-1", &["name"]),
            table("table-2", &["name"]),
        ];
        let mut session = Session::new(app(vec![w], rows(&["x"])));
        session.layout(frame());
        assert_eq!(session.areas["table-0"].width, 20);
        assert_eq!(session.handles.len(), 2);
        let b = session.areas["table-1"].width;
        let c = session.areas["table-2"].width;
        assert!(b.abs_diff(c) <= 1, "fills share the rest: {b} vs {c}");
    }

    #[test]
    fn log_follows_the_tail_until_scrolled_up() {
        let mut session = Session::new(app(
            vec![Widget::new(
                "log-0",
                WidgetKind::Log(crate::widgets::log::LogWidget { max_lines: 100 }),
            )],
            Value::test_list((0..50).map(|i| Value::test_string(i.to_string())).collect()),
        ));
        session.layout(frame());
        session.append_values(&[], vec![Value::test_string("50")]);
        let log = |s: &Session| s.state("log-0").and_then(WidgetState::as_log).cloned();
        assert!(log(&session).is_some_and(|l| l.follow), "follows the tail");
        // 51 lines in a 22-row viewport: the tail sits at offset 29.
        press(&mut session, KeyCode::PageUp, KeyModifiers::NONE);
        let paused = log(&session).expect("log");
        assert_eq!(paused.scroll, 19);
        assert!(!paused.follow);
        press(&mut session, KeyCode::End, KeyModifiers::NONE);
        assert!(
            log(&session).is_some_and(|l| l.follow),
            "end resumes following"
        );
    }

    #[test]
    fn streamed_rows_do_not_move_the_table_highlight() {
        let mut session = Session::new(app(
            vec![table("table-0", &["name"])],
            Value::test_nothing(),
        ));
        session.append_values(&[], as_list(&rows(&["a"])).to_vec());
        session.append_values(&[], as_list(&rows(&["b", "c"])).to_vec());
        assert_eq!(selected_index(&session, "table-0"), 0);
        assert_eq!(session.rows("table-0").len(), 3);
    }

    fn button(id: &str, label: &str) -> Widget {
        Widget::new(
            id,
            WidgetKind::Button(crate::widgets::button::ButtonWidget {
                label: label.into(),
                action: None,
            }),
        )
    }

    #[test]
    fn adjacent_buttons_share_a_row() {
        let mut session = Session::new(app(
            vec![
                label("label-0", "Delete?"),
                button("button-0", "Yes"),
                button("button-1", "No"),
                table("table-0", &["name"]),
            ],
            rows(&["x"]),
        ));
        session.layout(frame());
        let yes = session.areas["button-0"];
        let no = session.areas["button-1"];
        assert_eq!(yes.y, 1);
        assert_eq!(no.y, 1, "same row");
        assert_eq!(no.x, yes.x + yes.width, "packed left to right");
        assert_eq!(session.areas["table-0"].y, 2, "the row is one line tall");
        session.focused = Some("button-0".into());
        press(&mut session, KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(session.focused.as_deref(), Some("button-1"));
    }

    #[test]
    fn a_split_of_fixed_leaves_takes_only_their_height() {
        let mut session = Session::new(app(
            vec![
                split(
                    "split-0",
                    SplitDir::Vertical,
                    vec![button("button-0", "Yes"), button("button-1", "No")],
                ),
                table("table-0", &["name"]),
            ],
            rows(&["x"]),
        ));
        session.layout(frame());
        assert_eq!(session.areas["split-0"].height, 2);
        assert_eq!(session.areas["button-0"].y, 0);
        assert_eq!(session.areas["button-1"].y, 1, "stacked, no handle gap");
        assert!(session.handles.is_empty(), "fixed splits are not resizable");
        assert_eq!(session.areas["table-0"].y, 2);
        // Not from the keyboard either.
        session.focused = Some("split-0".into());
        for code in [KeyCode::Down, KeyCode::Up] {
            press(&mut session, code, KeyModifiers::NONE);
            session.layout(frame());
            assert_eq!(session.areas["button-0"].height, 1, "{code:?}");
            assert_eq!(session.areas["button-1"].height, 1, "{code:?}");
        }
    }

    #[test]
    fn focus_flag_wins_over_the_default_order() {
        let mut boxed = search("search-0", None);
        boxed.focus = true;
        let mut session = Session::new(app(
            vec![boxed, table("table-0", &["name"])],
            rows(&["alpha", "beta"]),
        ));
        assert_eq!(session.focused.as_deref(), Some("search-0"));
        key(&mut session, 'b');
        assert_eq!(session.rows("table-0").len(), 1, "typing filters at once");
    }

    #[test]
    fn page_digits_beat_a_capturing_table() {
        let mut capturing = table("table-0", &["a"]);
        capturing.kind = WidgetKind::Table(TableWidget {
            columns: vec!["a".into()],
            column_sizes: Vec::new(),
            capture_keys: true,
            multi: false,
            index: false,
            icons: false,
            path_columns: Vec::new(),
        });
        let mut session = Session::new(app(
            vec![
                tab("tab-0", "one", vec![capturing]),
                tab("tab-1", "two", vec![label("label-0", "x")]),
            ],
            rows(&["r"]),
        ));
        key(&mut session, '2');
        assert_eq!(session.page, 1);
    }

    #[test]
    fn root_search_takes_a_chrome_slot_only_once() {
        let mut session = Session::new(table_app());
        session.layout(frame());
        assert_eq!(session.areas["search-0"].y, 0);
        assert_eq!(session.areas["search-0"].height, 3);
        assert_eq!(session.areas["table-0"].y, 3);
        let order = session.focusable_ids();
        assert_eq!(
            order.iter().filter(|id| *id == "search-0").count(),
            1,
            "the search box is one tab stop: {order:?}"
        );
    }

    fn menu_app() -> TuiApp {
        let items = vec![
            MenuItem::new(
                "&File",
                vec![
                    MenuItem::new("&Open", Vec::new(), None),
                    MenuItem::new("&Quit", Vec::new(), None),
                ],
                None,
            ),
            MenuItem::new("&Edit", Vec::new(), None),
        ];
        app(
            vec![
                Widget::new("menu-0", WidgetKind::Menu(MenuWidget { items })),
                table("table-0", &["name"]),
            ],
            rows(&["a", "b"]),
        )
    }

    #[test]
    fn alt_mnemonic_opens_dropdown_and_letter_submits_item() {
        let mut session = Session::new(menu_app());
        session.layout(frame());
        press(&mut session, KeyCode::Char('f'), KeyModifiers::ALT);
        assert!(
            session
                .state("menu-0")
                .and_then(WidgetState::as_menu)
                .is_some_and(|m| m.open)
        );
        key(&mut session, 'q');
        let selected = session.outcome.clone().expect("outcome").selected;
        let item = selected
            .as_record()
            .ok()
            .and_then(|r| r.get("item"))
            .and_then(|v| v.as_str().ok())
            .map(str::to_string);
        assert_eq!(item.as_deref(), Some("Quit"));
    }

    #[test]
    fn esc_closes_dropdown_without_quitting_and_plain_q_then_quits() {
        let mut session = Session::new(menu_app());
        press(&mut session, KeyCode::Char('f'), KeyModifiers::ALT);
        press(&mut session, KeyCode::Esc, KeyModifiers::NONE);
        assert!(session.outcome.is_none());
        assert!(
            !session
                .state("menu-0")
                .and_then(WidgetState::as_menu)
                .is_some_and(|m| m.open)
        );
        key(&mut session, 'q');
        assert!(session.outcome.is_some());
    }

    #[test]
    fn click_on_dropdown_border_closes_it_without_submitting() {
        for (x, y) in [(2, 1), (2, 4), (0, 2), (7, 3)] {
            let mut session = Session::new(menu_app());
            session.layout(frame());
            press(&mut session, KeyCode::Char('f'), KeyModifiers::ALT);
            click(&mut session, x, y);
            assert!(session.outcome.is_none(), "border cell ({x}, {y})");
            assert!(
                !session
                    .state("menu-0")
                    .and_then(WidgetState::as_menu)
                    .is_some_and(|m| m.open),
                "border cell ({x}, {y})"
            );
        }
    }

    #[test]
    fn bar_item_without_dropdown_submits_its_name() {
        let mut session = Session::new(menu_app());
        press(&mut session, KeyCode::Char('e'), KeyModifiers::ALT);
        let selected = session.outcome.clone().expect("outcome").selected;
        assert_eq!(selected.as_str().ok(), Some("Edit"));
    }

    #[test]
    fn nested_search_filters_only_its_container() {
        let mut session = Session::new(app(
            vec![split(
                "split-0",
                SplitDir::Horizontal,
                vec![
                    split(
                        "split-1",
                        SplitDir::Vertical,
                        vec![search("search-0", Some("/")), table("table-a", &["name"])],
                    ),
                    table("table-b", &["name"]),
                ],
            )],
            rows(&["alpha", "beta"]),
        ));
        key(&mut session, '/');
        key(&mut session, 'z');
        assert_eq!(session.rows("table-a").len(), 0);
        assert_eq!(session.rows("table-b").len(), 2);
        assert_eq!(
            session.scoping_search("table-a").as_deref(),
            Some("search-0")
        );
        assert_eq!(session.scoping_search("table-b"), None);
    }

    fn scroll_wheel(session: &mut Session, x: u16, y: u16, down: bool) {
        session.handle_event(&Event::Mouse(MouseEvent {
            kind: if down {
                MouseEventKind::ScrollDown
            } else {
                MouseEventKind::ScrollUp
            },
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }));
    }

    #[test]
    fn capturing_table_navigates_the_filtered_rows() {
        let mut session = Session::new(keybindings_app(false));
        press(&mut session, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(session.rows("table-0").len(), 1);
        // Only one row matches: Down must not move past it.
        press(&mut session, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(selected_index(&session, "table-0"), 0);
        press(&mut session, KeyCode::Enter, KeyModifiers::NONE);
        let name = session
            .outcome
            .clone()
            .expect("outcome")
            .selected
            .as_record()
            .ok()
            .and_then(|r| r.get("name"))
            .and_then(|v| v.as_str().ok())
            .map(str::to_string);
        assert_eq!(name.as_deref(), Some("history"));
    }

    fn nested_tree_app() -> TuiApp {
        let mut inner = Record::new();
        inner.insert("b", Value::test_int(1));
        inner.insert("c", Value::test_int(2));
        let mut rec = Record::new();
        rec.insert("a", Value::test_record(inner));
        rec.insert(
            "d",
            Value::test_list(vec![Value::test_int(3), Value::test_int(4)]),
        );
        app(
            vec![Widget::new(
                "tree-0",
                WidgetKind::Tree(TreeWidget {
                    walk: false,
                    column: "name".into(),
                    multi: false,
                }),
            )],
            Value::test_record(rec),
        )
    }

    #[test]
    fn tree_mouse_sees_expanded_rows() {
        let mut session = Session::new(nested_tree_app());
        session.layout(frame());
        press(&mut session, KeyCode::Right, KeyModifiers::NONE);
        assert_eq!(session.rows("tree-0").len(), 4);
        // Row 2 inside the border is `c` (a, b, c, d).
        click(&mut session, 3, 3);
        assert_eq!(selected_index(&session, "tree-0"), 2);
        for _ in 0..3 {
            scroll_wheel(&mut session, 3, 3, true);
        }
        assert_eq!(selected_index(&session, "tree-0"), 3);
    }

    #[test]
    fn shrinking_filter_pulls_the_viewport_back() {
        let mut session = Session::new(app(
            vec![
                search("search-0", Some("/")),
                Widget::new(
                    "select-0",
                    WidgetKind::Select(SelectWidget {
                        items: (0..30)
                            .map(|i| Value::test_string(format!("item-{i}")))
                            .collect(),
                        multi: false,
                        index: false,
                        display: None,
                    }),
                ),
            ],
            Value::test_nothing(),
        ));
        session.layout(Rect::new(0, 0, 30, 12));
        press(&mut session, KeyCode::End, KeyModifiers::NONE);
        let list = |s: &Session| s.state("select-0").and_then(WidgetState::as_list).cloned();
        assert!(
            list(&session).is_some_and(|l| l.scroll > 0),
            "scrolled down"
        );
        key(&mut session, '/');
        for c in "item-0".chars() {
            key(&mut session, c);
        }
        assert_eq!(session.rows("select-0").len(), 1);
        let after = list(&session).expect("list");
        assert_eq!((after.highlight, after.scroll), (0, 0));
    }

    #[test]
    fn trimming_a_live_stream_keeps_the_highlight_on_its_row() {
        let mut session = Session::new(app(
            vec![Widget::new(
                "table-0",
                WidgetKind::Table(TableWidget {
                    columns: vec!["item".into()],
                    column_sizes: Vec::new(),
                    capture_keys: false,
                    multi: true,
                    index: false,
                    icons: false,
                    path_columns: Vec::new(),
                }),
            )],
            Value::test_nothing(),
        ));
        let cap = session.app.stream_row_cap();
        let batch = cap / 8;
        session.append_values(&[], ints(0, cap));
        // Check the first row, then highlight and check the last.
        key(&mut session, ' ');
        press(&mut session, KeyCode::End, KeyModifiers::NONE);
        key(&mut session, ' ');
        let last = Some(Value::test_int(cap as i64 - 1));
        assert_eq!(session.row_of("table-0"), last);
        // Past the cap, rows are dropped a batch at a time, not one by one.
        session.append_values(&[], ints(cap, cap + 3));
        assert_eq!(session.rows("table-0").len(), cap + 3);
        // A batch more drops the oldest batch. The highlight and the check
        // stay on the same values; the check on row 0 went with it.
        session.append_values(&[], ints(cap + 3, cap + 3 + batch));
        assert_eq!(session.rows("table-0").len(), cap + 3);
        assert_eq!(session.row_of("table-0"), last);
        let checked = session
            .state("table-0")
            .and_then(WidgetState::as_list)
            .map(|l| l.checked.iter().copied().collect::<Vec<_>>())
            .unwrap_or_default();
        assert_eq!(checked, vec![cap - 1 - batch]);
    }

    #[test]
    fn a_child_lists_stream_fills_its_own_rows_and_keeps_their_highlight() {
        // `tui split [(1.. | tui table) (1.. | tui box [(tui table)])]`:
        // table-0 owns its list; table-1 shows its container's.
        let mut own = table("table-0", &[]);
        own.data = Some(Value::test_list(Vec::new()));
        let mut container = split("split-0", SplitDir::Vertical, vec![table("table-1", &[])]);
        container.data = Some(Value::test_list(Vec::new()));
        let mut session = Session::new(app(vec![own, container], rows(&["outer"])));
        let cap = session.app.stream_row_cap();
        let owners = ["table-0".to_string(), "split-0".to_string()];
        session.append_values(&owners, ints(0, cap));
        for id in ["table-0", "table-1"] {
            if let Some(list) = session
                .states
                .get_mut(id)
                .and_then(WidgetState::as_list_mut)
            {
                list.highlight = cap - 1;
            }
        }
        session.append_values(&owners, ints(cap, cap + cap / 8));
        for id in ["table-0", "table-1"] {
            assert_eq!(session.rows(id).len(), cap, "{id} dropped a batch");
            assert_eq!(
                session.row_of(id),
                Some(Value::test_int(cap as i64 - 1)),
                "{id} keeps its highlight"
            );
        }
        assert_eq!(as_list(&session.app.data).len(), 1, "shared data untouched");
    }

    #[test]
    fn a_hook_that_replaces_the_data_wins_over_the_stream() {
        let mut session = Session::new(app(vec![table("table-0", &["name"])], rows(&["a", "b"])));
        session.replace_data(rows(&["from hook"]));
        session.append_values(&[], as_list(&rows(&["streamed"])).to_vec());
        assert_eq!(session.rows("table-0").len(), 1);
    }

    #[test]
    fn esc_from_search_lands_on_the_list_it_filters_not_the_menu() {
        let mut widgets = menu_app().widgets;
        widgets.insert(1, search("search-0", Some("/")));
        let mut session = Session::new(app(widgets, rows(&["a", "b"])));
        key(&mut session, '/');
        assert_eq!(session.focused.as_deref(), Some("search-0"));
        press(&mut session, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(session.focused.as_deref(), Some("table-0"));
    }

    #[test]
    fn log_follow_keeps_the_newest_line_visible_when_lines_wrap() {
        let mut session = Session::new(app(
            vec![Widget::new(
                "log-0",
                WidgetKind::Log(crate::widgets::log::LogWidget { max_lines: 100 }),
            )],
            Value::test_list(
                (1..=20)
                    .map(|i| Value::test_string(format!("line-{i:02} {}", "x".repeat(60))))
                    .collect(),
            ),
        ));
        let screen = crate::render::render_to_string(&mut session, 40, 8).expect("render");
        assert!(screen.contains("line-20"), "newest line shown:\n{screen}");
        assert!(
            !screen.contains("line-15"),
            "old lines scrolled off:\n{screen}"
        );
    }

    #[test]
    fn source_closures_run_once_per_layout() {
        // A follower without an engine copies the source row; the derived
        // key records when that happened.
        let mut follower = table("table-1", &["name"]);
        follower.source = Some(Source {
            from: Some("table-0".into()),
            closure: None,
            ..Source::default()
        });
        let mut session = Session::new(app(
            vec![split(
                "split-0",
                SplitDir::Horizontal,
                vec![table("table-0", &["name"]), follower],
            )],
            rows(&["first", "second"]),
        ));
        assert!(
            session.derived("table-1").is_none(),
            "nothing before layout"
        );
        session.layout(frame());
        assert!(session.derived("table-1").is_some());
        let key_before = session.derived_key.get("table-1").cloned();
        session.layout(frame());
        assert_eq!(session.derived_key.get("table-1").cloned(), key_before);
        // A narrower frame is a new pane size, so the closure would re-run.
        session.layout(Rect::new(0, 0, 60, 24));
        assert_ne!(session.derived_key.get("table-1").cloned(), key_before);
    }

    #[test]
    fn select_multi_toggles_with_space() {
        let mut session = Session::new(app(
            vec![Widget::new(
                "select-0",
                WidgetKind::Select(SelectWidget {
                    items: vec![
                        Value::test_string("small"),
                        Value::test_string("medium"),
                        Value::test_string("large"),
                    ],
                    multi: true,
                    index: false,
                    display: None,
                }),
            )],
            Value::test_nothing(),
        ));
        key(&mut session, ' ');
        press(&mut session, KeyCode::Down, KeyModifiers::NONE);
        key(&mut session, ' ');
        press(&mut session, KeyCode::Enter, KeyModifiers::NONE);
        let selected = session.outcome.clone().expect("outcome").selected;
        let names: Vec<String> = selected
            .as_list()
            .expect("list")
            .iter()
            .filter_map(|v| v.as_str().ok().map(str::to_string))
            .collect();
        assert_eq!(names, vec!["small".to_string(), "medium".to_string()]);
    }

    #[test]
    fn trimming_a_filtered_stream_keeps_the_highlight_on_its_row() {
        let mut session = Session::new(app(
            vec![search("search-0", Some("/")), table("table-0", &["item"])],
            Value::test_nothing(),
        ));
        let cap = session.app.stream_row_cap();
        session.append_values(&[], ints(0, cap));
        // Show only rows with a 9, then highlight one near the end.
        key(&mut session, '/');
        key(&mut session, '9');
        press(&mut session, KeyCode::Tab, KeyModifiers::NONE);
        press(&mut session, KeyCode::End, KeyModifiers::NONE);
        press(&mut session, KeyCode::Up, KeyModifiers::NONE);
        let highlighted = session.row_of("table-0");
        assert!(highlighted.is_some());
        // The oldest batch goes, most of it hidden by the filter; the
        // highlight stays on its value.
        session.append_values(&[], ints(cap, cap + cap / 8));
        assert_eq!(session.row_of("table-0"), highlighted);
    }

    #[test]
    fn a_select_click_toggles_only_the_item_under_it() {
        let mut session = Session::new(app(
            vec![Widget::new(
                "select-0",
                WidgetKind::Select(SelectWidget {
                    items: vec![
                        Value::test_string("small"),
                        Value::test_string("medium"),
                        Value::test_string("large"),
                    ],
                    multi: true,
                    index: false,
                    display: None,
                }),
            )],
            Value::test_nothing(),
        ));
        session.layout(Rect::new(0, 0, 30, 12));
        let area = *session.areas.get("select-0").expect("select is laid out");
        let checked = |s: &Session| {
            s.state("select-0")
                .and_then(WidgetState::as_list)
                .map(|l| l.checked.iter().copied().collect::<Vec<_>>())
                .unwrap_or_default()
        };
        // The top border, and the empty space below the last item.
        click(&mut session, area.x + 2, area.y);
        click(&mut session, area.x + 2, area.y + 6);
        assert_eq!(checked(&session), Vec::<usize>::new());
        // The second item.
        click(&mut session, area.x + 2, area.y + 2);
        assert_eq!(checked(&session), vec![1]);
    }

    #[test]
    fn a_multi_select_click_emits_one_selected_effect() {
        let mut session = Session::new(app(
            vec![Widget::new(
                "select-0",
                WidgetKind::Select(SelectWidget {
                    items: vec![
                        Value::test_string("small"),
                        Value::test_string("medium"),
                        Value::test_string("large"),
                    ],
                    multi: true,
                    index: false,
                    display: None,
                }),
            )],
            Value::test_nothing(),
        ));
        session.layout(frame());
        let area = session.areas["select-0"];
        let kind = session.kind("select-0").cloned().expect("select");
        let mut state = session.state("select-0").cloned().expect("list state");
        let selected = |effects: &[Effect]| {
            effects
                .iter()
                .filter(|e| matches!(e, Effect::Selected(_)))
                .count()
        };
        // Clicking another item both moves the highlight and toggles its
        // check; only the highlight change is a Selected effect.
        let effects = kind.click("select-0", &mut state, area, 3, 3, &session);
        assert_eq!(selected(&effects), 1, "{effects:?}");
        // Clicking the same item again only toggles its check.
        let effects = kind.click("select-0", &mut state, area, 3, 3, &session);
        assert_eq!(selected(&effects), 0, "{effects:?}");
    }

    #[test]
    fn replaced_data_keeps_the_tree_checks_still_in_it() {
        let mut fields = Record::new();
        fields.insert("a", Value::test_int(1));
        fields.insert("b", Value::test_int(2));
        let mut session = Session::new(app(
            vec![Widget::new(
                "tree-0",
                WidgetKind::Tree(TreeWidget {
                    walk: false,
                    column: "name".into(),
                    multi: true,
                }),
            )],
            Value::test_list(vec![Value::test_record(fields), Value::test_string("c")]),
        ));
        let checked = |s: &Session| {
            let mut paths: Vec<String> = s
                .state("tree-0")
                .and_then(WidgetState::as_tree)
                .map(|t| t.checked.iter().cloned().collect())
                .unwrap_or_default();
            paths.sort();
            paths
        };
        // Check field `a` of item 0, and item 1.
        press(&mut session, KeyCode::Right, KeyModifiers::NONE);
        press(&mut session, KeyCode::Down, KeyModifiers::NONE);
        key(&mut session, ' ');
        press(&mut session, KeyCode::Down, KeyModifiers::NONE);
        press(&mut session, KeyCode::Down, KeyModifiers::NONE);
        key(&mut session, ' ');
        assert_eq!(checked(&session), ["0/a", "1"]);
        // Item 0 loses field `a`; item 1 is still there.
        let mut fields = Record::new();
        fields.insert("b", Value::test_int(2));
        session.replace_data(Value::test_list(vec![
            Value::test_record(fields),
            Value::test_string("c"),
        ]));
        assert_eq!(checked(&session), ["1"]);
        // Neither is left: Enter submits the highlighted node.
        session.replace_data(Value::test_list(vec![Value::test_string("only")]));
        assert_eq!(checked(&session), Vec::<String>::new());
        press(&mut session, KeyCode::Enter, KeyModifiers::NONE);
        let selected = session.outcome.clone().expect("outcome").selected;
        assert_eq!(selected, Value::test_list(vec![Value::test_string("only")]));
    }

    #[test]
    fn follower_checks_clear_only_when_the_followed_row_changes() {
        let mut follower = Widget::new(
            "table-1",
            WidgetKind::Table(TableWidget {
                columns: vec!["name".into()],
                column_sizes: Vec::new(),
                capture_keys: false,
                multi: true,
                index: false,
                path_columns: Vec::new(),
                icons: false,
            }),
        );
        follower.source = Some(Source {
            from: Some("table-0".into()),
            closure: None,
            ..Source::default()
        });
        let mut session = Session::new(app(
            vec![split(
                "split-0",
                SplitDir::Horizontal,
                vec![table("table-0", &["name"]), follower],
            )],
            rows(&["first", "second"]),
        ));
        session.layout(frame());
        let checks = |s: &Session| {
            s.state("table-1")
                .and_then(WidgetState::as_list)
                .map_or(0, |l| l.checked.len())
        };
        press(&mut session, KeyCode::Tab, KeyModifiers::NONE);
        key(&mut session, ' ');
        assert_eq!(checks(&session), 1);
        // A hook returning the same rows re-runs the source, but the
        // followed row is the same: the check stays. So it does on a resize.
        session.replace_data(rows(&["first", "second"]));
        assert_eq!(checks(&session), 1);
        session.layout(Rect::new(0, 0, 60, 24));
        assert_eq!(checks(&session), 1);
        // New data under the source's highlight is another row.
        session.replace_data(rows(&["other", "second"]));
        assert_eq!(checks(&session), 0);
    }

    /// An engine that colors without a terminal, with `ls_colors` set.
    fn colored_engine(config: Config, ls_colors: &str) -> (EngineState, Stack) {
        use nu_protocol::UseAnsiColoring;
        let mut engine_state = EngineState::new();
        // No terminal here; the tests are about the colors, not `auto`.
        engine_state.set_config(Config {
            use_ansi_coloring: UseAnsiColoring::True,
            ..config
        });
        let mut stack = Stack::new();
        stack.add_env_var("LS_COLORS".into(), Value::test_string(ls_colors));
        (engine_state, stack)
    }

    #[test]
    fn path_cells_follow_ls_colors_under_file_styles_rules() {
        use nu_protocol::record;
        use ratatui::style::{Color, Modifier};
        let s = Value::test_string;
        let row = Value::test_record(record! { "name" => s("."), "type" => s("dir") });
        let cell = |config: Config, rules: Vec<Value>| {
            let mut app = table_app();
            app.theme
                .insert("file_styles".into(), Value::test_list(rules));
            // The temp directory is sticky and world-writable on Linux, which
            // `LS_COLORS` colors by `tw`, `ow` or `st` rather than `di`.
            let engine = colored_engine(config, "di=31:tw=31:ow=31:st=31");
            let session = Session::with_engine(app, std::env::temp_dir(), Some(engine));
            let computer = session.style_computer();
            let file = session.file_meta(&row, "name", &[]);
            session
                .styled_cell(&row, "name", computer.as_ref(), file.as_ref())
                .1
        };
        let rule = |rule| vec![Value::test_record(rule)];
        assert_eq!(cell(Config::default(), Vec::new()).fg, Some(Color::Red));
        // A rule changes only what it sets.
        let blue = rule(record! { "kind" => s("dir"), "fg" => s("blue") });
        assert_eq!(cell(Config::default(), blue).fg, Some(Color::Blue));
        let icon = rule(record! { "kind" => s("dir"), "icon" => s("x") });
        assert_eq!(cell(Config::default(), icon).fg, Some(Color::Red));
        let underline = rule(record! { "kind" => s("dir"), "attr" => s("u") });
        let style = cell(Config::default(), underline);
        assert_eq!(
            (style.fg, style.add_modifier),
            (Some(Color::Red), Modifier::UNDERLINED)
        );
        // With `LS_COLORS`, the value's own style is never asked for: a
        // `color_config` closure would run for every path cell each frame.
        let engine = colored_engine(Config::default(), "di=31:tw=31:ow=31:st=31");
        let session = Session::with_engine(table_app(), std::env::temp_dir(), Some(engine));
        let mut asked = false;
        session.path_style(&session.file_at(&row, "."), || {
            asked = true;
            Style::default()
        });
        assert!(!asked);
        // Without `LS_COLORS`, a path is a string like any other.
        let mut config = Config::default();
        config.ls.use_ls_colors = false;
        config.color_config.insert("string".into(), s("purple"));
        assert_eq!(cell(config, Vec::new()).fg, Some(Color::Magenta));
    }

    #[test]
    fn a_path_cell_not_on_disk_does_not_take_the_rows_file() {
        use nu_protocol::record;
        use ratatui::style::Color;
        let s = Value::test_string;
        let row = Value::test_record(record! {
            "name" => s("."),
            "type" => s("dir"),
            "dest" => s("no-such-file.bak"),
        });
        let engine = colored_engine(Config::default(), "di=31:tw=31:ow=31:st=31");
        let session = Session::with_engine(table_app(), std::env::temp_dir(), Some(engine));
        let style = |column| {
            let file = session.file_meta(&row, column, &["dest".into()]);
            session.styled_cell(&row, column, None, file.as_ref()).1
        };
        assert_eq!(style("name").fg, Some(Color::Red));
        assert_eq!(style("dest"), session.theme.text());
    }

    #[test]
    fn a_path_cell_with_ansi_codes_is_styled_as_its_file() {
        use nu_protocol::record;
        use ratatui::style::Color;
        let s = Value::test_string;
        let row = Value::test_record(record! {
            "name" => s("\x1b[1m.\x1b[0m"),
            "type" => s("dir"),
        });
        let engine = colored_engine(Config::default(), "di=31:tw=31:ow=31:st=31");
        let session = Session::with_engine(table_app(), std::env::temp_dir(), Some(engine));
        let file = session.file_meta(&row, "name", &[]);
        let style = session.styled_cell(&row, "name", None, file.as_ref()).1;
        assert_eq!(style.fg, Some(Color::Red));
    }

    /// A list of plain strings marked as paths (`metadata set --path-columns
    /// [item]`) has no record to read the cell from: the row is the cell.
    #[test]
    fn a_string_row_in_a_path_column_is_styled_as_its_file() {
        use ratatui::style::Color;
        let row = Value::test_string(".");
        let engine = colored_engine(Config::default(), "di=31:tw=31:ow=31:st=31");
        let session = Session::with_engine(table_app(), std::env::temp_dir(), Some(engine));
        let file = session.file_meta(&row, "item", &["item".into()]);
        assert!(file.is_some());
        let style = session.styled_cell(&row, "item", None, file.as_ref()).1;
        assert_eq!(style.fg, Some(Color::Red));
    }

    /// Every path cell is styled each frame, so each look at the disk the
    /// cell does not need is one a slow mount pays for many times a second.
    #[test]
    fn the_disk_is_asked_only_for_what_a_path_cell_shows() {
        use nu_protocol::record;
        use ratatui::style::Color;
        let s = Value::test_string;
        let ls_colors = "di=31:tw=31:ow=31:st=31:*.png=33";
        let png = Value::test_record(record! { "name" => s("pic.png"), "type" => s("file") });
        let dir = Value::test_record(record! { "name" => s("."), "type" => s("dir") });
        let session = |engine, rules: Vec<Value>| {
            let mut app = table_app();
            app.theme
                .insert("file_styles".into(), Value::test_list(rules));
            Session::with_engine(app, std::env::temp_dir(), Some(engine))
        };

        // The name decides the color: the file is not looked at.
        let colored = session(colored_engine(Config::default(), ls_colors), Vec::new());
        let file = colored.file_meta(&png, "name", &[]).expect("a path cell");
        let style = colored.styled_cell(&png, "name", None, Some(&file)).1;
        assert_eq!(style.fg, Some(Color::Yellow));
        assert!(file.lstat.get().is_none());

        // A rule and a color share one look, and only a symlink has a
        // target to look at too.
        let rule = Value::test_record(record! { "kind" => s("dir"), "attr" => s("u") });
        let ruled = session(colored_engine(Config::default(), ls_colors), vec![rule]);
        let file = ruled.file_meta(&dir, "name", &[]).expect("a path cell");
        let style = ruled.styled_cell(&dir, "name", None, Some(&file)).1;
        assert_eq!(style.fg, Some(Color::Red));
        assert!(file.lstat.get().is_some());
        assert!(file.target.get().is_none());

        // With colors off and no rules there is nothing to look for. Off is
        // set, not left to `auto`: a test run with a terminal (a console on
        // Windows CI) would turn the colors on.
        let mut engine_state = EngineState::new();
        engine_state.set_config(Config {
            use_ansi_coloring: nu_protocol::UseAnsiColoring::False,
            ..Config::default()
        });
        let mut stack = Stack::new();
        stack.add_env_var("LS_COLORS".into(), s(ls_colors));
        let plain = session((engine_state, stack), Vec::new());
        let file = plain.file_meta(&dir, "name", &[]).expect("a path cell");
        plain.styled_cell(&dir, "name", None, Some(&file));
        assert!(file.lstat.get().is_none() && file.target.get().is_none());
    }

    #[test]
    fn highlighted_row_keeps_the_path_cells_attributes_to_itself() {
        use nu_protocol::record;
        use ratatui::style::{Color, Modifier};
        use ratatui::{Terminal, backend::TestBackend};
        let s = Value::test_string;
        let row = record! { "name" => s("."), "type" => s("dir"), "tag" => s("tag") };
        let app = app(
            vec![table("table-0", &["name", "tag"])],
            Value::test_list(vec![Value::test_record(row)]),
        );
        let engine = colored_engine(Config::default(), "di=4;31:tw=4;31:ow=4;31:st=4;31");
        let mut session = Session::with_engine(app, std::env::temp_dir(), Some(engine));
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).expect("terminal");
        terminal
            .draw(|f| crate::render::render(f, &mut session))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        // Below the frame and the header.
        let cell = |symbol: &str| {
            (0..buffer.area.width)
                .filter_map(|x| buffer.cell((x, 2)))
                .find(|cell| cell.symbol() == symbol)
                .expect("drawn")
        };
        let (name, tag) = (cell("."), cell("t"));
        assert_eq!((name.fg, tag.fg), (Color::Red, Color::Red));
        assert!(name.modifier.contains(Modifier::UNDERLINED));
        assert!(!tag.modifier.contains(Modifier::UNDERLINED));
    }
}
