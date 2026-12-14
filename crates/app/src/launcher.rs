//! The launcher (Prostor's Start, docs/fork/ROADMAP.md): a window of the resident Arke that the
//! taskbar's Start button opens (`instance::Request::Launcher`), over the bottom of the screen
//! the pointer is on.
//!
//! Opened, it shows what is at hand (the programs started from it most, else the usual ones) and
//! the documents opened lately; "All programs" lists Start's programs A to Z. Typing searches at
//! once: programs, the Control Panel's tasks, the power commands, files and folders of the whole
//! computer (Arke's index), and works out arithmetic. A name typed on the wrong keyboard layout
//! is found too. Enter opens the lit row, Ctrl+Shift+Enter as administrator, Esc closes; it
//! closes too when another window is clicked.
//!
//! The programs, the tasks and the documents are read off the UI thread each time it opens and
//! kept for the next time (`catalog.rs`), so it shows at once.

mod catalog;
mod find;

use std::path::{Path, PathBuf};

use crate::a11y::A11yExt as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnimationExt as _, AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle,
    Focusable, Global, HighlightStyle, KeyBinding, KeyUpEvent, RenderImage, SharedString,
    StyledText, Subscription, Task, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, actions, div, img, point, prelude::*, px, size, svg,
};
use rust_i18n::t;

use crate::assets::Icon;
use crate::explorer::Services;
use crate::platform::desk::{self as shell_desk, Panel, Power};
use crate::text_input::{InputEvent, TextInput};
use crate::theme::{self, UiFont as _};
use catalog::Catalog;

actions!(
    launcher,
    [
        LauncherUp,
        LauncherDown,
        LauncherPageUp,
        LauncherPageDown,
        LauncherAdmin
    ]
);

const CONTEXT: &str = "Launcher";

/// The launcher's size at 100 %.
const WIDTH: f32 = 680.;
const HEIGHT: f32 = 620.;
/// Its gap above the taskbar.
const GAP: f32 = 12.;

/// How many programs are at hand, in rows of [`AT_HAND_ROW`].
const AT_HAND: usize = 12;
const AT_HAND_ROW: usize = 6;
/// How many programs can be pinned in Prostor's Start.
const MAX_PINS: usize = 24;

/// Whether `target` is File Explorer's entry in Start (`shell:AppsFolder\Microsoft.Windows.Explorer`).
fn is_file_explorer(target: &str) -> bool {
    target
        .strip_prefix("shell:AppsFolder\\")
        .is_some_and(|id| id.eq_ignore_ascii_case("Microsoft.Windows.Explorer"))
}

/// How many of each kind a search lists.
const MAX_PROGRAMS: usize = 6;
const MAX_TASKS: usize = 5;
const MAX_COMMANDS: usize = 3;
const MAX_FILES: usize = 8;

/// Programs put at hand before anything was started from the launcher, when they are installed:
/// parts of their ids, in this order.
const USUAL: &[&str] = &[
    "Microsoft.Windows.Explorer",
    "WINWORD",
    "EXCEL",
    "OUTLOOK",
    "Chrome",
    "MSEdge",
    "Firefox",
    "Microsoft.WindowsNotepad",
    "notepad.exe",
    "Microsoft.WindowsCalculator",
    "calc.exe",
    "immersivecontrolpanel",
];

pub(crate) fn bind_keys(cx: &mut App) {
    let ctx = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", LauncherUp, ctx),
        KeyBinding::new("down", LauncherDown, ctx),
        KeyBinding::new("pageup", LauncherPageUp, ctx),
        KeyBinding::new("pagedown", LauncherPageDown, ctx),
        KeyBinding::new("ctrl-shift-enter", LauncherAdmin, ctx),
    ]);
}

/// The launcher's window while it is open, and whether the Search button opened it.
struct Open(Option<(WindowHandle<Launcher>, bool)>);

impl Global for Open {}

/// When the launcher last went because another window was clicked, and whether it was the
/// Search button's.
struct LeftOnClick(Option<(Instant, bool)>);

/// The texts searched for lately (a result was opened for them), latest first: the Search
/// button's page offers them again.
#[derive(Default)]
struct Searches(Vec<String>);

impl Global for Searches {}

/// How many searches the Search button's page offers.
const SEARCHES_KEPT: usize = 6;

impl Global for LeftOnClick {}

/// A Start click that arrives this soon after the launcher went on a click elsewhere is that
/// same click (pressing Start takes the focus first): it closed the launcher, as Start does.
const SAME_CLICK: Duration = Duration::from_millis(600);

/// Whether `path` is in Windows' own stores of its components (WinSxS, servicing, the installer's
/// cache, .NET's assemblies): copies nobody opens, which Windows' Start doesn't list either.
fn windows_own_store(path: &std::path::Path) -> bool {
    let Some(windows) = std::env::var_os("SystemRoot").map(std::path::PathBuf::from) else {
        return false;
    };
    [
        "WinSxS",
        "servicing",
        "Installer",
        "assembly",
        "SoftwareDistribution",
    ]
    .iter()
    .any(|store| {
        let store = windows.join(store);
        path.to_string_lossy()
            .to_lowercase()
            .starts_with(&store.to_string_lossy().to_lowercase())
    })
}

/// Reads the catalog in the background soon after the resident Prostor starts, so the first
/// Start press shows the programs at once (the shell's first read of them takes seconds).
pub(crate) fn warm(cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(3)).await;
        cx.update(|cx| {
            let catalog = Catalog::global(cx);
            let role = current_role(cx);
            catalog.update(cx, |catalog, cx| {
                catalog.set_role(&role);
                catalog.refresh(cx);
            });
        });
    })
    .detach();
}

/// Opens the launcher, or closes it when it is open (the Start button pressed again). `search`:
/// the Search button's, on its page of searches (no programs at hand); the other button pressed
/// while one is open turns it into the other's, as Windows' Start and Search do.
pub(crate) fn toggle(services: &Services, search: bool, cx: &mut App) {
    if let Some((handle, was_search)) = cx.try_global::<Open>().and_then(|o| o.0) {
        if was_search != search
            && handle
                .update(cx, |launcher, _, cx| launcher.start_on(search, cx))
                .is_ok()
        {
            cx.set_global(Open(Some((handle, search))));
            return;
        }
        if handle
            .update(cx, |_, window, _| window.remove_window())
            .is_ok()
        {
            cx.set_global(Open(None));
            return;
        }
    }
    let left = cx.try_global::<LeftOnClick>().and_then(|left| left.0);
    cx.set_global(LeftOnClick(None));
    // The click on the button that closed it (the other button's opens the other).
    if left.is_some_and(|(at, was_search)| was_search == search && at.elapsed() < SAME_CLICK) {
        return;
    }
    crate::resident::leave();
    let catalog = Catalog::global(cx);
    let role = current_role(cx);
    catalog.update(cx, |catalog, cx| {
        catalog.set_role(&role);
        catalog.refresh(cx);
    });
    let services = services.clone();
    let options = WindowOptions {
        // Placed in its screen's own pixels once it is open (`place`).
        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(WIDTH), px(HEIGHT)),
        })),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let opened = cx.open_window(options, move |window, cx| {
        place(window, cx);
        let start = if search { View::Find } else { View::Home };
        cx.new(|cx| Launcher::new(services, catalog, start, window, cx))
    });
    match opened {
        Ok(handle) => {
            cx.set_global(Open(Some((handle, search))));
            let _ = handle.update(cx, |_, window, _| {
                window.activate_window();
                if let Some(me) = crate::shell::window_ref(window) {
                    shell_desk::take_foreground(me);
                }
            });
        }
        Err(err) => log::error!("launcher: the window didn't open: {err}"),
    }
}

/// Puts the launcher by the taskbar's Start button on the screen the pointer is on: at the bottom
/// left above a bar at the bottom, at the top left under one at the top or beside one on the left,
/// at the top right beside one on the right.
fn place(window: &Window, cx: &mut App) {
    let (Some(me), Some(screen)) = (
        crate::shell::window_ref(window),
        shell_desk::screen_at_pointer().or_else(|| shell_desk::screens().into_iter().next()),
    ) else {
        return;
    };
    let scale = screen.scale;
    let at = |v: f32| (v * scale).round() as i32;
    let (left, top, right, bottom) = screen.work;
    let width = at(WIDTH).min(right - left);
    let height = at(HEIGHT).min(bottom - top - at(GAP) * 2);
    // By the Start button, which is at the bar's start (its left end, or its top in a column):
    // the launcher opens from it. The work area leaves the bar's strip out.
    let edge = crate::settings::SettingsStore::global(cx)
        .read(cx)
        .settings
        .taskbar_edge;
    let x = match edge {
        crate::settings::TaskbarEdge::Right => right - width - at(GAP),
        _ => left + at(GAP),
    };
    let y = match edge {
        crate::settings::TaskbarEdge::Bottom => bottom - height - at(GAP),
        _ => top + at(GAP),
    };
    shell_desk::place_bar(me, (x, y, x + width, y + height));
}

/// Where the launcher rises from: out of the taskbar's side.
fn rise_from(cx: &mut App) -> (f32, f32) {
    let distance = crate::motion::START_RISE;
    match crate::settings::SettingsStore::global(cx)
        .read(cx)
        .settings
        .taskbar_edge
    {
        crate::settings::TaskbarEdge::Bottom => (0., distance),
        crate::settings::TaskbarEdge::Top => (0., -distance),
        crate::settings::TaskbarEdge::Left => (-distance, 0.),
        crate::settings::TaskbarEdge::Right => (distance, 0.),
    }
}

/// What the launcher shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    /// What is at hand and the documents opened lately.
    Home,
    /// Every program, A to Z.
    AllPrograms,
    /// The power commands.
    Power,
    /// The roles, to switch to another.
    Roles,
    /// What the text finds.
    Search,
    /// The Search button's page: the texts searched for lately, the offer to search the whole
    /// computer when that is off, the network folders searched, the documents opened lately.
    Find,
}

/// What a row does.
#[derive(Clone, Debug, PartialEq)]
enum Action {
    /// Open a program, a task or a shell item by its parsing name.
    Open(String),
    /// Open a file with its program.
    File(PathBuf),
    /// Show a folder in Arke.
    Folder(PathBuf),
    /// Copy a result.
    Copy(String),
    /// A command (asks again before it does anything).
    Command(Command),
    /// Turn on the search of the whole computer.
    EnableIndex,
    /// Search for this text again.
    Query(String),
    /// Windows' own Start menu.
    WindowsStart,
    /// Make this role the current one.
    Role(String),
}

/// How a row's picture is drawn.
#[derive(Clone)]
enum Picture {
    Image(Arc<RenderImage>),
    Glyph(Icon),
}

/// A row of the launcher: a heading, or something to open.
#[derive(Clone)]
enum Row {
    Heading(SharedString),
    Item {
        title: SharedString,
        detail: Option<SharedString>,
        picture: Picture,
        highlights: Vec<std::ops::Range<usize>>,
        action: Action,
    },
}

/// The launcher.
pub(crate) struct Launcher {
    services: Services,
    catalog: Entity<Catalog>,
    input: Entity<TextInput>,
    view: View,
    /// What it opened on and goes back to: Home (Start) or Find (Search).
    start: View,
    rows: Vec<Row>,
    /// The lit row, among the rows that do something: none until a search or an arrow key.
    lit: Option<usize>,
    /// The lit tile of "At hand" (the arrows reach them from the box, before the rows).
    tile_lit: Option<usize>,
    /// A command chosen once: chosen again, it is done.
    armed: Option<Command>,
    /// When it was armed: chosen again sooner than [`ARM_PAUSE`] is a double click, not a yes.
    armed_at: Instant,
    /// Enter is down: the repeats of a held Enter choose nothing.
    enter_down: bool,
    /// Past the first frame, which is drawn before Windows shows the window: the launcher rises
    /// into place from the next one, the first one seen.
    shown: bool,
    /// The rows as drawn: only those in view (`gpui::list`), the lit one kept in view.
    rows_list: gpui::ListState,
    /// The view, the text and the number of rows the list was laid out for: another one starts
    /// it over at the top; icons coming in only draw it again where it is.
    rows_shape: (View, String, usize),
    /// Files and folders found for the text, and the search under way.
    found_files: Vec<arke_core::index::IndexHit>,
    files_state: FilesState,
    searching: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// Where the search of files stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FilesState {
    /// The search of the whole computer is off.
    Off,
    /// Its list of names is being made.
    Building,
    /// Ready.
    Ready,
}

impl Launcher {
    fn new(
        services: Services,
        catalog: Entity<Catalog>,
        start: View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| TextInput::new(t!("launcher.placeholder").to_string(), cx));
        let typed = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Changed => this.typed(cx),
            InputEvent::Confirm => {
                if !this.enter_down {
                    this.enter_down = true;
                    this.choose(false, window, cx);
                }
            }
            InputEvent::Cancel => this.escape(window, cx),
        });
        let follow = cx.observe(&catalog, |this, _, cx| this.lay_out(cx));
        // Another window clicked: the launcher goes, as Start does.
        let closes = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                // Gone for a press on the taskbar (Start's own, say), not for Alt+Tab or a
                // window that took the focus by itself.
                if shell_desk::pointer_on_taskbar() {
                    let search = this.start == View::Find;
                    cx.set_global(LeftOnClick(Some((Instant::now(), search))));
                }
                close(window, cx);
            }
        });
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        let mut this = Self {
            services,
            catalog,
            input,
            view: start,
            start,
            rows: Vec::new(),
            lit: None,
            tile_lit: None,
            armed: None,
            armed_at: Instant::now(),
            enter_down: false,
            shown: false,
            rows_list: gpui::ListState::new(0, gpui::ListAlignment::Top, px(200.)),
            rows_shape: (start, String::new(), usize::MAX),
            found_files: Vec::new(),
            files_state: FilesState::Off,
            searching: None,
            _subscriptions: vec![typed, follow, closes],
        };
        this.lay_out(cx);
        this
    }

    fn query(&self, cx: &App) -> String {
        self.input.read(cx).text().trim().to_owned()
    }

    /// The text changed: a search, or back to what was shown before it.
    fn typed(&mut self, cx: &mut Context<Self>) {
        self.armed = None;
        self.lit = None;
        self.tile_lit = None;
        let query = self.query(cx);
        if query.is_empty() {
            if self.view == View::Search {
                self.view = self.start;
            }
            self.found_files.clear();
            self.searching = None;
        } else {
            self.view = View::Search;
            // What Enter opens: the best match.
            self.lit = Some(0);
            self.search_files(query, cx);
        }
        self.lay_out(cx);
        // Nothing found but the offer to search the whole computer: Enter doesn't turn that on.
        let first = self.choosable().first().and_then(|&ix| self.rows.get(ix));
        if matches!(
            first,
            Some(Row::Item {
                action: Action::EnableIndex,
                ..
            })
        ) {
            self.lit = None;
        }
    }

    /// Asks Arke's index for files and folders named like `query`.
    fn search_files(&mut self, query: String, cx: &mut Context<Self>) {
        let search = crate::global_search::GlobalSearch::global(cx)
            .filter(|_| crate::global_search::GlobalSearch::local_service(cx).is_some());
        let Some(search) = search else {
            self.files_state = FilesState::Off;
            self.found_files.clear();
            return;
        };
        self.files_state = if search.read(cx).total_count().is_some() {
            FilesState::Ready
        } else {
            FilesState::Building
        };
        // Until the new answer comes, only the files found before that the text still names
        // stay (typing on narrows them; a changed word drops them).
        // Words with wildcards, filters (`ext:pdf`) and the other layout's finds aren't judged
        // here: only plain words, Ё as Е.
        let fold = |text: &str| text.to_lowercase().replace('ё', "е");
        let words: Vec<String> = query
            .split_whitespace()
            .filter(|w| !w.contains(['*', '?', ':']))
            .map(fold)
            .collect();
        self.found_files.retain(|hit| {
            let name = hit
                .path
                .file_name()
                .map_or_else(String::new, |n| fold(&n.to_string_lossy()));
            words.iter().all(|word| name.contains(word.as_str()))
        });
        let Some(task) = search.read(cx).search(query, MAX_FILES, false, cx) else {
            self.found_files.clear();
            return;
        };
        // A newer search replaces this one (dropping it stops it).
        self.searching = Some(cx.spawn(async move |this, cx| {
            let found = task.await;
            let _ = this.update(cx, |this, cx| {
                this.found_files = found
                    .exact
                    .into_iter()
                    .filter(|hit| !windows_own_store(&hit.path))
                    .collect();
                this.lay_out(cx);
            });
        }));
    }

    /// Lays the rows out for the view and the text, and asks for the icons they show.
    fn lay_out(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        self.rows = match self.view {
            View::Home => self.home_rows(cx),
            View::AllPrograms => self.all_rows(cx),
            View::Power => self.power_rows(),
            View::Roles => Self::role_rows(cx),
            View::Search => self.search_rows(&query, cx),
            View::Find => self.find_rows(cx),
        };
        let count = self.choosable().len();
        self.lit = self.lit.map(|lit| lit.min(count.saturating_sub(1)));
        let shape = (self.view, query, self.rows.len());
        if shape != self.rows_shape {
            self.rows_list.reset(self.rows.len());
            self.rows_shape = shape;
            // Laid out anew (files found came in, say): the lit row stays in view.
            if let Some(&row) = self
                .lit
                .and_then(|lit| self.choosable().get(lit).copied())
                .as_ref()
            {
                self.rows_list.scroll_to_reveal_item(row);
            }
        }
        // The icons, the tiles' and then the first rows' first: they show as they are read, a
        // few at a time.
        let tiles: Vec<String> = if self.view == View::Home {
            self.at_hand(cx)
                .into_iter()
                .map(|(_, target)| target)
                .collect()
        } else {
            Vec::new()
        };
        let targets: Vec<String> = tiles
            .into_iter()
            .chain(self.rows.iter().filter_map(|row| match row {
                Row::Item {
                    action: Action::Open(target),
                    ..
                } => Some(target.clone()),
                Row::Item {
                    action: Action::File(path) | Action::Folder(path),
                    ..
                } => Some(path.to_string_lossy().into_owned()),
                _ => None,
            }))
            .collect();
        self.catalog
            .update(cx, |catalog, cx| catalog.want_icons(targets, cx));
        cx.notify();
    }

    /// The programs at hand: the pinned ones in their order, then the ones started from here
    /// most, then the usual ones.
    fn at_hand(&self, cx: &App) -> Vec<(String, String)> {
        let catalog = self.catalog.read(cx);
        let name_of = |target: &str| {
            catalog
                .apps
                .iter()
                .find(|a| a.target() == target)
                .map(|a| a.name.clone())
        };
        let pins = pins(cx);
        let mut picked: Vec<(String, String)> = pins
            .iter()
            .filter_map(|target| {
                Some((
                    name_of(target).or_else(|| pin_name(target))?,
                    target.clone(),
                ))
            })
            .collect();
        let room = AT_HAND.max(picked.len());
        // All of the history, most used first: folders and documents in it don't count, so
        // they mustn't take the places of the programs before the filter.
        picked.extend(
            catalog
                .most_used(usize::MAX)
                .into_iter()
                .filter(|target| !pins.contains(target))
                .filter_map(|target| Some((name_of(&target)?, target)))
                .take(room.saturating_sub(picked.len())),
        );
        for part in USUAL {
            if picked.len() >= room {
                break;
            }
            if let Some(app) = catalog
                .apps
                .iter()
                .find(|a| a.id.to_lowercase().contains(&part.to_lowercase()))
                && !picked.iter().any(|(_, t)| *t == app.target())
            {
                picked.push((app.name.clone(), app.target()));
            }
        }
        picked
    }

    /// The Search button's page ([`View::Find`]).
    fn find_rows(&self, cx: &App) -> Vec<Row> {
        let mut rows = Vec::new();
        let searches = cx
            .try_global::<Searches>()
            .map_or_else(Vec::new, |s| s.0.clone());
        if !searches.is_empty() {
            rows.push(Row::Heading(t!("launcher.recent_searches").into()));
            rows.extend(searches.into_iter().map(|text| Row::Item {
                title: text.clone().into(),
                detail: None,
                picture: Picture::Glyph(Icon::Search),
                highlights: Vec::new(),
                action: Action::Query(text),
            }));
        }
        let index_on = crate::global_search::GlobalSearch::global(cx)
            .is_some_and(|_| crate::global_search::GlobalSearch::local_service(cx).is_some());
        if !index_on {
            rows.push(Row::Heading(t!("launcher.files").into()));
            rows.push(Row::Item {
                title: t!("launcher.index_off").into(),
                detail: Some(t!("launcher.index_off_detail").into()),
                picture: Picture::Glyph(Icon::Search),
                highlights: Vec::new(),
                action: Action::EnableIndex,
            });
        }
        rows.extend(self.home_rows(cx));
        rows
    }

    fn home_rows(&self, cx: &App) -> Vec<Row> {
        let catalog = self.catalog.read(cx);
        let mut rows = vec![Row::Heading(t!("launcher.recent").into())];
        rows.extend(catalog.recent.iter().map(|doc| {
            let folder = folder_of(&doc.path);
            let when = self.services.shell.format_time_short(doc.opened);
            Row::Item {
                title: name_of(&doc.path).into(),
                detail: Some(format!("{folder} · {when}").into()),
                picture: picture_of(catalog, &doc.path.to_string_lossy(), Icon::PageLine),
                highlights: Vec::new(),
                action: Action::File(doc.path.clone()),
            }
        }));
        // No documents opened lately (a new account, a fresh computer): every program instead of
        // an empty space.
        if catalog.recent.is_empty() {
            rows = vec![Row::Heading(t!("launcher.all_programs").into())];
            rows.extend(self.all_rows(cx));
        }
        let mut shares = Self::share_rows(cx);
        if !shares.is_empty() {
            // Before the long list of every program, after the documents.
            let at = if catalog.recent.is_empty() {
                0
            } else {
                rows.len()
            };
            shares.insert(0, Row::Heading(t!("launcher.shares").into()));
            rows.splice(at..at, shares);
        }
        rows
    }

    /// The network folders searched with the computer: whether their server answers, and how
    /// many names the search holds of each (an unreachable one is searched in its saved list).
    fn share_rows(cx: &App) -> Vec<Row> {
        let Some(search) = crate::global_search::GlobalSearch::global(cx) else {
            return Vec::new();
        };
        search
            .read(cx)
            .net
            .iter()
            .map(|share| {
                let count = share.status.count.unwrap_or(0).to_string();
                let detail = match (share.offline, share.status.count) {
                    (true, _) => t!("launcher.share_offline", count = count),
                    (false, Some(_)) => t!("launcher.share_ready", count = count),
                    (false, None) => t!("launcher.share_building"),
                };
                Row::Item {
                    title: share.root.to_string_lossy().into_owned().into(),
                    detail: Some(detail.into()),
                    picture: Picture::Glyph(Icon::NetDrive),
                    highlights: Vec::new(),
                    action: Action::Folder(share.root.clone()),
                }
            })
            .collect()
    }

    fn all_rows(&self, cx: &App) -> Vec<Row> {
        let catalog = self.catalog.read(cx);
        let mut rows = Vec::new();
        let mut letter: Option<char> = None;
        for app in &catalog.apps {
            let first = app
                .name
                .chars()
                .next()
                .map(|c| c.to_uppercase().next().unwrap_or(c));
            if first != letter {
                letter = first;
                if let Some(first) = first {
                    rows.push(Row::Heading(first.to_string().into()));
                }
            }
            let target = app.target();
            rows.push(Row::Item {
                title: app.name.clone().into(),
                detail: None,
                picture: picture_of(catalog, &target, Icon::Window),
                highlights: Vec::new(),
                action: Action::Open(target),
            });
        }
        rows
    }

    /// The roles, the current one marked.
    fn role_rows(cx: &App) -> Vec<Row> {
        let Some(settings) = settings_of(cx) else {
            return Vec::new();
        };
        let mut rows = vec![Row::Heading(t!("launcher.roles").into())];
        let now = settings.current_role();
        rows.extend(settings.role_names().into_iter().map(|name| {
            let current = name == now;
            Row::Item {
                title: name.clone().into(),
                detail: current.then(|| t!("launcher.role_current").into()),
                picture: Picture::Glyph(if current { Icon::Check } else { Icon::KfUser }),
                highlights: Vec::new(),
                action: Action::Role(name),
            }
        }));
        rows
    }

    fn power_rows(&self) -> Vec<Row> {
        let mut rows = vec![Row::Heading(t!("launcher.power").into())];
        rows.extend(
            COMMANDS
                .iter()
                .filter(|(c, _)| matches!(c, Command::Power(_) | Command::Settings | Command::Quit))
                .map(|&(command, glyph)| self.command_row(command, glyph, Vec::new())),
        );
        rows
    }

    fn command_row(
        &self,
        command: Command,
        glyph: Icon,
        highlights: Vec<std::ops::Range<usize>>,
    ) -> Row {
        let armed = self.armed == Some(command);
        Row::Item {
            title: command_name(command).into(),
            detail: armed.then(|| t!("launcher.confirm").into()),
            picture: Picture::Glyph(glyph),
            highlights,
            action: Action::Command(command),
        }
    }

    fn search_rows(&self, query: &str, cx: &App) -> Vec<Row> {
        let catalog = self.catalog.read(cx);
        let mut rows = Vec::new();
        // What was opened for this very text before ("пп"), first.
        let taught = catalog.taught(query).cloned();
        if let Some(row) = taught.as_ref().and_then(|t| Self::taught_row(catalog, t)) {
            rows.push(Row::Heading(t!("launcher.taught").into()));
            rows.push(row);
        }
        if let Some(value) = find::calculate(query) {
            let result = find::format_number(value, find::decimal_of(query));
            rows.push(Row::Heading(t!("launcher.calculator").into()));
            rows.push(Row::Item {
                title: format!("= {result}").into(),
                detail: Some(t!("launcher.copy_result").into()),
                picture: Picture::Glyph(Icon::Bolt),
                highlights: Vec::new(),
                action: Action::Copy(result),
            });
        }
        // Programs.
        let names: Vec<String> = catalog.apps.iter().map(|a| a.name.clone()).collect();
        let used: Vec<f64> = catalog
            .apps
            .iter()
            .map(|a| catalog.used(&a.target()))
            .collect();
        let programs = find::best(&names, &used, query, MAX_PROGRAMS);
        if !programs.is_empty() {
            rows.push(Row::Heading(t!("launcher.programs").into()));
            rows.extend(programs.into_iter().map(|m| {
                let app = &catalog.apps[m.index];
                let target = app.target();
                Row::Item {
                    title: app.name.clone().into(),
                    detail: None,
                    picture: picture_of(catalog, &target, Icon::Window),
                    highlights: m.highlights,
                    action: Action::Open(target),
                }
            }));
        }
        // The Control Panel's tasks.
        let names: Vec<String> = catalog.tasks.iter().map(|t| t.name.clone()).collect();
        let used: Vec<f64> = catalog
            .tasks
            .iter()
            .map(|t| catalog.used(&t.target))
            .collect();
        let tasks = find::best(&names, &used, query, MAX_TASKS);
        if !tasks.is_empty() {
            rows.push(Row::Heading(t!("launcher.settings").into()));
            rows.extend(tasks.into_iter().map(|m| {
                let task = &catalog.tasks[m.index];
                Row::Item {
                    title: task.name.clone().into(),
                    detail: None,
                    picture: picture_of(catalog, &task.target, Icon::Settings),
                    highlights: m.highlights,
                    action: Action::Open(task.target.clone()),
                }
            }));
        }
        // Commands.
        let names: Vec<String> = COMMANDS.iter().map(|&(c, _)| command_name(c)).collect();
        let commands = find::best(&names, &[], query, MAX_COMMANDS);
        if !commands.is_empty() {
            rows.push(Row::Heading(t!("launcher.commands").into()));
            rows.extend(commands.into_iter().map(|m| {
                let (command, glyph) = COMMANDS[m.index];
                self.command_row(command, glyph, m.highlights)
            }));
        }
        self.file_rows(catalog, &mut rows);
        rows
    }

    /// The row for `taught`, opened before for the text typed: a program or a task (by its
    /// target), a file or a folder (by its path; not looked at, a server may be away).
    fn taught_row(catalog: &Catalog, taught: &str) -> Option<Row> {
        for (mark, folder) in [(TAUGHT_FILE, false), (TAUGHT_FOLDER, true)] {
            if let Some(path) = taught.strip_prefix(mark) {
                let path = PathBuf::from(path);
                return Some(Row::Item {
                    title: name_of(&path).into(),
                    detail: Some(folder_of(&path).into()),
                    picture: picture_of(
                        catalog,
                        &path.to_string_lossy(),
                        if folder { Icon::Folder } else { Icon::PageLine },
                    ),
                    highlights: Vec::new(),
                    action: if folder {
                        Action::Folder(path)
                    } else {
                        Action::File(path)
                    },
                });
            }
        }
        let target = taught.strip_prefix(TAUGHT_OPEN)?;
        if let Some(app) = catalog.apps.iter().find(|a| a.target() == target) {
            return Some(Row::Item {
                title: app.name.clone().into(),
                detail: None,
                picture: picture_of(catalog, target, Icon::Window),
                highlights: Vec::new(),
                action: Action::Open(target.to_owned()),
            });
        }
        if let Some(task) = catalog.tasks.iter().find(|t| t.target == target) {
            return Some(Row::Item {
                title: task.name.clone().into(),
                detail: None,
                picture: picture_of(catalog, target, Icon::Settings),
                highlights: Vec::new(),
                action: Action::Open(target.to_owned()),
            });
        }
        None
    }

    /// The files and folders found, or why there are none yet.
    fn file_rows(&self, catalog: &Catalog, rows: &mut Vec<Row>) {
        match self.files_state {
            FilesState::Off => {
                rows.push(Row::Heading(t!("launcher.files").into()));
                rows.push(Row::Item {
                    title: t!("launcher.index_off").into(),
                    detail: Some(t!("launcher.index_off_detail").into()),
                    picture: Picture::Glyph(Icon::Search),
                    highlights: Vec::new(),
                    action: Action::EnableIndex,
                });
            }
            FilesState::Building | FilesState::Ready if !self.found_files.is_empty() => {
                rows.push(Row::Heading(t!("launcher.files").into()));
                rows.extend(self.found_files.iter().map(|hit| {
                    let name = name_of(&hit.path);
                    let folder = folder_of(&hit.path);
                    let fallback = if hit.is_dir {
                        Icon::Folder
                    } else {
                        Icon::PageLine
                    };
                    Row::Item {
                        title: name.into(),
                        detail: Some(folder.into()),
                        picture: picture_of(catalog, &hit.path.to_string_lossy(), fallback),
                        highlights: hit.highlights.clone(),
                        action: if hit.is_dir {
                            Action::Folder(hit.path.clone())
                        } else {
                            Action::File(hit.path.clone())
                        },
                    }
                }));
            }
            FilesState::Building => {
                rows.push(Row::Heading(t!("launcher.files").into()));
                rows.push(Row::Heading(t!("launcher.index_building").into()));
            }
            FilesState::Ready => {}
        }
    }

    /// The rows that do something, in order.
    fn choosable(&self) -> Vec<usize> {
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, r)| matches!(r, Row::Item { .. }))
            .map(|(ix, _)| ix)
            .collect()
    }

    fn up(&mut self, _: &LauncherUp, _: &mut Window, cx: &mut Context<Self>) {
        if !self.tiles_up(cx) {
            self.step_lit(-1, true, cx);
        }
    }

    fn down(&mut self, _: &LauncherDown, _: &mut Window, cx: &mut Context<Self>) {
        if !self.tiles_down(cx) {
            self.step_lit(1, true, cx);
        }
    }

    /// How many "At hand" tiles show (on the start page only).
    fn tile_count(&self, cx: &App) -> usize {
        if self.view == View::Home {
            self.at_hand(cx).len()
        } else {
            0
        }
    }

    /// Down among the tiles: from the box to the first, a row of tiles down, from the last row to
    /// the rows below. Whether the tiles took it.
    fn tiles_down(&mut self, cx: &mut Context<Self>) -> bool {
        let count = self.tile_count(cx);
        if count == 0 {
            return false;
        }
        match (self.tile_lit, self.lit) {
            (Some(tile), _) if tile + AT_HAND_ROW < count => {
                self.tile_lit = Some(tile + AT_HAND_ROW);
            }
            // Past the last row of tiles: on to the first row below.
            (Some(_), _) => {
                self.tile_lit = None;
                self.lit = None;
                return false;
            }
            (None, None) => self.tile_lit = Some(0),
            (None, Some(_)) => return false,
        }
        cx.notify();
        true
    }

    /// Up among the tiles: a row of tiles up, from the first row back to the box; from the first
    /// row below them to their last row. Whether the tiles took it.
    fn tiles_up(&mut self, cx: &mut Context<Self>) -> bool {
        let count = self.tile_count(cx);
        if count == 0 {
            return false;
        }
        match (self.tile_lit, self.lit) {
            (Some(tile), _) => self.tile_lit = tile.checked_sub(AT_HAND_ROW),
            (None, Some(0)) => {
                self.lit = None;
                self.tile_lit = Some((count - 1) / AT_HAND_ROW * AT_HAND_ROW);
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    /// Left and Right while a tile is lit move along the tiles; else they move in the box (taken
    /// before the box's own handling, which would move its caret).
    fn tile_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(tile) = self.tile_lit.filter(|_| self.view == View::Home) else {
            return;
        };
        let count = self.tile_count(cx);
        let next = if forward {
            Some(tile + 1).filter(|&t| t < count)
        } else {
            tile.checked_sub(1)
        };
        if let Some(next) = next {
            self.tile_lit = Some(next);
            cx.notify();
        }
        // The box's caret stays where it is.
        cx.stop_propagation();
    }

    fn page_up(&mut self, _: &LauncherPageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.step_lit(-PAGE, false, cx);
    }

    fn page_down(&mut self, _: &LauncherPageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.step_lit(PAGE, false, cx);
    }

    /// Lights the row `by` rows on (back when negative) among those that do something, around
    /// the ends when `wrap` (the arrows), else stopping there (a page); it is scrolled into view.
    fn step_lit(&mut self, by: isize, wrap: bool, cx: &mut Context<Self>) {
        let choosable = self.choosable();
        let Some(count) = isize::try_from(choosable.len()).ok().filter(|&c| c > 0) else {
            return;
        };
        let next = match self.lit.and_then(|lit| isize::try_from(lit).ok()) {
            None if by < 0 => count - 1,
            None => 0,
            Some(lit) if wrap => (lit + by).rem_euclid(count),
            Some(lit) => (lit + by).clamp(0, count - 1),
        };
        let next = usize::try_from(next).unwrap_or(0);
        self.lit = Some(next);
        if let Some(&row) = choosable.get(next) {
            self.rows_list.scroll_to_reveal_item(row);
        }
        cx.notify();
    }

    /// Enter came up: the next Enter is a new press, not a held key's repeat.
    fn key_up(&mut self, event: &KeyUpEvent, _: &mut Window, _: &mut Context<Self>) {
        if event.keystroke.key == "enter" {
            self.enter_down = false;
        }
    }

    fn admin(&mut self, _: &LauncherAdmin, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enter_down {
            self.enter_down = true;
            self.choose(true, window, cx);
        }
    }

    /// Esc: the text cleared first, then back to the start, then the launcher closed.
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.query(cx).is_empty() {
            // set_text reports no change: the rows go back to the page as typing would.
            self.input.update(cx, |input, cx| input.set_text("", cx));
            self.typed(cx);
        } else if self.view != self.start {
            self.view = self.start;
            self.lit = None;
            self.lay_out(cx);
        } else {
            close(window, cx);
        }
    }

    /// Enter (or a click): the lit row's action; `admin`: as administrator.
    fn choose(&mut self, admin: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tile) = self.tile_lit.filter(|_| self.view == View::Home) {
            if let Some((_, target)) = self.at_hand(cx).into_iter().nth(tile) {
                self.run(Action::Open(target), admin, window, cx);
            }
            return;
        }
        let Some(&row) = self
            .lit
            .and_then(|lit| self.choosable().get(lit).copied())
            .as_ref()
        else {
            return;
        };
        let Some(Row::Item { action, .. }) = self.rows.get(row).cloned() else {
            return;
        };
        self.run(action, admin, window, cx);
    }

    /// A command's row: power and the Recycle Bin after a second click (the first arms it),
    /// Prostor's settings at once, quitting Prostor after a second click.
    fn run_command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::Settings => {
                close(window, cx);
                let services = self.services.clone();
                cx.defer(move |cx| {
                    crate::app_windows::open_settings(cx, &services);
                });
            }
            Command::Quit if self.confirmed(Command::Quit) => {
                close(window, cx);
                cx.defer(|cx| {
                    crate::update_quiet::quit(crate::update_quiet::QuitReason::User, cx);
                });
            }
            // Chosen again at once: a double click, which is not a yes.
            command if self.armed == Some(command) && !self.confirmed(command) => {}
            command => {
                if self.confirmed(command) || !command.asks_first() {
                    close(window, cx);
                    cx.background_executor()
                        .spawn(async move {
                            let done = match command {
                                Command::Power(power) => shell_desk::power(power),
                                Command::EmptyRecycleBin => shell_desk::empty_recycle_bin(),
                                // Handled above, on the app's thread.
                                Command::Settings | Command::Quit => true,
                            };
                            if !done {
                                log::warn!("launcher: {command:?} refused");
                            }
                        })
                        .detach();
                } else {
                    self.arm(command, cx);
                }
            }
        }
    }

    /// The command waits for a second choice, for a while: then it is disarmed.
    fn arm(&mut self, command: Command, cx: &mut Context<Self>) {
        let at = Instant::now();
        self.armed = Some(command);
        self.armed_at = at;
        self.lay_out(cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ARM_HOLD).await;
            let _ = this.update(cx, |this, cx| {
                if this.armed == Some(command) && this.armed_at == at {
                    this.armed = None;
                    this.lay_out(cx);
                }
            });
        })
        .detach();
    }

    /// `command` was armed long enough ago for a second choice to be meant.
    fn confirmed(&self, command: Command) -> bool {
        self.armed == Some(command) && self.armed_at.elapsed() >= ARM_PAUSE
    }

    /// A window of Prostor's for File Explorer's entry `target`, as Win+E opens one.
    fn open_prostor(&mut self, target: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.catalog
            .update(cx, |catalog, cx| catalog.launched(target, cx));
        close(window, cx);
        let services = self.services.clone();
        cx.defer(move |cx| {
            let open = crate::instance::OpenRequest {
                path: None,
                bench: None,
                bench_out: None,
                launched_unix_ms: 0,
                page: None,
                new_window: false,
                from_handler: false,
            };
            crate::open_request::handle_open(cx, &services, open, std::time::Instant::now());
        });
    }

    fn run(&mut self, action: Action, admin: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Opened for a short text typed: that text shows it first next time.
        let typed = self.query(cx);
        let target = match &action {
            Action::Open(target) => Some(format!("{TAUGHT_OPEN}{target}")),
            Action::File(path) => Some(format!("{TAUGHT_FILE}{}", path.display())),
            Action::Folder(path) => Some(format!("{TAUGHT_FOLDER}{}", path.display())),
            _ => None,
        };
        if self.view == View::Search
            && let Some(target) = target
        {
            self.catalog
                .update(cx, |catalog, cx| catalog.teach(&typed, &target, cx));
            remember_search(&typed, cx);
        }
        match action {
            // File Explorer is Prostor in Prostor's launcher: Windows may start File Explorer
            // itself from its Start entry, past the folder handler (#1281).
            Action::Open(target) if !admin && is_file_explorer(&target) => {
                self.open_prostor(&target, window, cx);
            }
            Action::Open(target) => {
                self.catalog
                    .update(cx, |catalog, cx| catalog.launched(&target, cx));
                cx.background_executor()
                    .spawn(async move {
                        let started = if admin {
                            shell_desk::open_as_admin(&target)
                        } else {
                            shell_desk::open(&target)
                        };
                        if !started {
                            log::warn!("launcher: {target} didn't start");
                        }
                    })
                    .detach();
                close(window, cx);
            }
            Action::File(path) => {
                let shell = Arc::clone(&self.services.shell);
                cx.background_executor()
                    .spawn(async move {
                        if let Err(err) = shell.open(&path, None) {
                            log::warn!("launcher: {} didn't open: {err:?}", path.display());
                        }
                    })
                    .detach();
                close(window, cx);
            }
            Action::Folder(path) => {
                close(window, cx);
                let services = self.services.clone();
                cx.defer(move |cx| {
                    crate::open_request::open_target(
                        cx,
                        &services,
                        arke_core::takeover::Target::Folder(path),
                        &[],
                        None,
                    );
                });
            }
            Action::Copy(text) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                close(window, cx);
            }
            Action::Command(command) => self.run_command(command, window, cx),
            Action::EnableIndex => {
                crate::global_search::GlobalSearch::enable(cx);
                self.typed(cx);
            }
            Action::Query(text) => {
                self.input.update(cx, |input, cx| input.set_text(text, cx));
                self.typed(cx);
            }
            Action::WindowsStart => {
                close(window, cx);
                shell_desk::open_panel(Panel::Start);
            }
            Action::Role(name) => {
                let store = crate::settings::SettingsStore::global(cx);
                store.update(cx, |store, cx| store.update(|s| s.switch_role(&name), cx));
                self.catalog.update(cx, |catalog, cx| {
                    catalog.set_role(&name);
                    catalog.refresh(cx);
                });
                self.show(View::Home, cx);
            }
        }
    }

    /// Opened again by the other button: its page, with the box empty.
    fn start_on(&mut self, search: bool, cx: &mut Context<Self>) {
        self.start = if search { View::Find } else { View::Home };
        self.input.update(cx, |input, cx| input.set_text("", cx));
        self.found_files.clear();
        self.searching = None;
        self.tile_lit = None;
        self.show(self.start, cx);
    }

    fn show(&mut self, view: View, cx: &mut Context<Self>) {
        self.view = view;
        self.lit = None;
        self.armed = None;
        self.lay_out(cx);
    }
}

/// The least time between the two choices of a command: less is a double click or a slip.
const ARM_PAUSE: Duration = Duration::from_millis(400);
/// How long an armed command waits for its second choice.
const ARM_HOLD: Duration = Duration::from_secs(5);
/// How many rows Page Up and Page Down move the lit row by.
const PAGE: isize = 8;

/// A command the launcher runs once it is chosen twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Power(Power),
    EmptyRecycleBin,
    /// Prostor's settings.
    Settings,
    /// Quit Prostor (its taskbar and desktop with it; Windows' come back).
    Quit,
}

impl Command {
    /// Whether it asks first (a second click): everything but opening the settings.
    const fn asks_first(self) -> bool {
        !matches!(self, Self::Settings)
    }
}

/// Arke's settings, once loaded.
/// The programs pinned in Prostor's Start, in order.
fn pins(cx: &App) -> Vec<String> {
    settings_of(cx).map_or_else(Vec::new, |s| s.start_pins.clone())
}

/// Whether `target` is pinned in Prostor's Start.
fn is_pinned(target: &str, cx: &App) -> bool {
    settings_of(cx).is_some_and(|s| s.start_pins.iter().any(|p| p == target))
}

/// Pins `target` in Prostor's Start (at the end), or unpins it.
fn toggle_pin(target: &str, cx: &mut App) {
    let Some(store) = crate::settings::SettingsStore::try_global(cx) else {
        return;
    };
    let target = target.to_owned();
    store.update(cx, |store, cx| {
        store.update(
            |s| {
                if let Some(at) = s.start_pins.iter().position(|p| *p == target) {
                    s.start_pins.remove(at);
                } else if s.start_pins.len() < MAX_PINS {
                    s.start_pins.push(target);
                }
            },
            cx,
        );
    });
}

/// Whether `target` is a program that can be pinned: an app of Start's list or a program's file
/// (not a Control Panel task or a Settings page).
fn pinnable(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    lower.starts_with("shell:appsfolder\\")
        || (Path::new(target).is_absolute()
            && [".exe", ".lnk"].iter().any(|ext| lower.ends_with(ext)))
}

/// A pin the catalog has no program for: a file's name without its extension (a program pinned
/// by its path); `None` for anything else (an app no longer installed).
fn pin_name(target: &str) -> Option<String> {
    let path = Path::new(target);
    path.is_absolute()
        .then(|| path.file_stem())
        .flatten()
        .map(|s| s.to_string_lossy().into_owned())
}

/// The pin button over a program (shown while the pointer is on it): pins it in Prostor's
/// Start or unpins it.
fn pin_button(
    id: (&'static str, usize),
    target: String,
    group: SharedString,
    cx: &mut Context<Launcher>,
) -> AnyElement {
    let pinned = is_pinned(&target, cx);
    let label = if pinned {
        t!("launcher.unpin")
    } else {
        t!("launcher.pin")
    };
    div()
        .id(id)
        .flex_none()
        .p(theme::s_4())
        .rounded(theme::r_4())
        .invisible()
        .group_hover(group, gpui::Styled::visible)
        .hover(|s| s.bg(theme::wash()))
        .a11y(gpui::Role::Button, label.to_string())
        .child(crate::assets::tinted(
            Icon::Pin,
            theme::scaled_px(14.),
            if pinned {
                theme::signal()
            } else {
                theme::text_muted()
            },
        ))
        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            toggle_pin(&target, cx);
            cx.notify();
        }))
        .into_any_element()
}

fn settings_of(cx: &App) -> Option<&crate::settings::Settings> {
    crate::settings::SettingsStore::try_global(cx).map(|store| &store.read(cx).settings)
}

/// The role now, "" without roles (Settings › roles off, or none named).
fn current_role(cx: &App) -> String {
    settings_of(cx).map_or_else(String::new, crate::settings::Settings::current_role)
}

/// The footer's line about roles: the current one, or a call to pick one; `None` without roles.
fn role_line(cx: &App) -> Option<String> {
    let settings = settings_of(cx)?;
    if !settings.roles_on || settings.role_names().is_empty() {
        return None;
    }
    let role = settings.current_role();
    Some(if role.is_empty() {
        t!("launcher.pick_role").into_owned()
    } else {
        t!("launcher.role_line", name = role).into_owned()
    })
}

/// How a remembered short name's target starts: a program or task, a file, a folder.
const TAUGHT_OPEN: &str = "open|";
const TAUGHT_FILE: &str = "file|";
const TAUGHT_FOLDER: &str = "folder|";

/// The commands and their pictures, in the order the launcher lists them.
const COMMANDS: [(Command, Icon); 9] = [
    (Command::Power(Power::Lock), Icon::Lock),
    (Command::Power(Power::SwitchUser), Icon::KfUserFill),
    (Command::Power(Power::Sleep), Icon::Clock),
    (Command::Power(Power::SignOut), Icon::KfUser),
    (Command::Power(Power::Restart), Icon::Refresh),
    (Command::Power(Power::ShutDown), Icon::Power),
    (Command::EmptyRecycleBin, Icon::Trash),
    (Command::Settings, Icon::Settings),
    (Command::Quit, Icon::WinClose),
];

fn command_name(command: Command) -> String {
    match command {
        Command::Power(Power::Lock) => t!("launcher.lock"),
        Command::Power(Power::SwitchUser) => t!("launcher.switch_user"),
        Command::Power(Power::Sleep) => t!("launcher.sleep"),
        Command::Power(Power::SignOut) => t!("launcher.sign_out"),
        Command::Power(Power::Restart) => t!("launcher.restart"),
        Command::Power(Power::ShutDown) => t!("launcher.shut_down"),
        Command::EmptyRecycleBin => t!("launcher.empty_recycle_bin"),
        Command::Settings => t!("taskbar.prostor_settings"),
        Command::Quit => t!("taskbar.quit_prostor"),
    }
    .into_owned()
}

/// A path's name, for showing.
fn name_of(path: &std::path::Path) -> String {
    path.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

/// The folder a path is in, for showing.
fn folder_of(path: &std::path::Path) -> String {
    path.parent()
        .map_or_else(String::new, |p| p.to_string_lossy().into_owned())
}

/// `target`'s icon once read, else `glyph`.
fn picture_of(catalog: &Catalog, target: &str, glyph: Icon) -> Picture {
    catalog
        .icon(target)
        .map_or(Picture::Glyph(glyph), Picture::Image)
}

/// Notes `text` as searched for (a result was opened for it): first on the Search button's page,
/// once, whatever its case.
fn remember_search(text: &str, cx: &mut App) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let searches = &mut cx.default_global::<Searches>().0;
    let lower = text.to_lowercase();
    searches.retain(|s| s.to_lowercase() != lower);
    searches.insert(0, text.to_owned());
    searches.truncate(SEARCHES_KEPT);
}

/// Closes the launcher's window; the resident Arke goes back to the background when no other
/// window is open.
fn close(window: &mut Window, cx: &mut App) {
    window.remove_window();
    cx.set_global(Open(None));
    cx.defer(crate::resident::enter_without_window);
}

impl Focusable for Launcher {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl Launcher {
    fn picture(picture: &Picture, side: gpui::Pixels) -> AnyElement {
        match picture {
            Picture::Image(image) => img(Arc::clone(image))
                .size(side)
                .flex_none()
                .into_any_element(),
            Picture::Glyph(glyph) => crate::assets::tinted(*glyph, side, theme::text_muted()),
        }
    }

    /// A row: its picture, its name with what matched marked, what it is, and its key when lit.
    fn row(ix: usize, row: &Row, lit_row: Option<usize>, cx: &mut Context<Self>) -> AnyElement {
        match row {
            Row::Heading(text) => div()
                .px(theme::s_16())
                .pt(theme::s_12())
                .pb(theme::s_4())
                .text_size(theme::fs_12())
                .font_weight(theme::FW_STRONG)
                .text_color(theme::text_subtle())
                .child(text.clone())
                .into_any_element(),
            Row::Item {
                title,
                detail,
                picture,
                highlights,
                action,
            } => {
                let on = lit_row == Some(ix);
                let group = SharedString::from(format!("launcher-row-{ix}"));
                let pin = match action {
                    Action::Open(target) if pinnable(target) => Some(pin_button(
                        ("launcher-row-pin", ix),
                        target.clone(),
                        group.clone(),
                        cx,
                    )),
                    _ => None,
                };
                let mark = HighlightStyle {
                    color: Some(theme::signal().into()),
                    font_weight: Some(theme::FW_STRONG),
                    ..HighlightStyle::default()
                };
                let marks: Vec<(std::ops::Range<usize>, HighlightStyle)> = highlights
                    .iter()
                    .filter(|r| r.end <= title.len())
                    .map(|r| (r.clone(), mark))
                    .collect();
                div()
                    .id(("launcher-row", ix))
                    .group(group)
                    .mx(theme::s_8())
                    .px(theme::s_8())
                    .py(theme::s_6())
                    .flex()
                    .items_center()
                    .gap(theme::s_12())
                    .rounded(theme::r_8())
                    .cursor_pointer()
                    .when(on, |d| d.bg(theme::list_selection(true)))
                    .when(!on, |d| d.hover(|s| s.bg(theme::wash())))
                    .child(Self::picture(picture, theme::scaled_px(24.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .child(StyledText::new(title.clone()).with_highlights(marks)),
                            )
                            .children(detail.clone().map(|detail| {
                                div()
                                    .truncate()
                                    .text_size(theme::fs_12())
                                    .text_color(theme::text_subtle())
                                    .child(detail)
                            })),
                    )
                    .children(pin)
                    .when(on, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(theme::fs_12())
                                .text_color(theme::text_subtle())
                                .child(t!("launcher.enter").to_string()),
                        )
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if let Some(lit) = this.choosable().iter().position(|&r| r == ix) {
                            this.lit = Some(lit);
                            this.choose(false, window, cx);
                        }
                    }))
                    .into_any_element()
            }
        }
    }

    /// The programs at hand, as tiles: their icon over their name.
    fn tiles(&self, cx: &mut Context<Self>) -> AnyElement {
        let picked = self.at_hand(cx);
        let catalog = self.catalog.read(cx);
        let tiles: Vec<(String, String, Picture)> = picked
            .into_iter()
            .map(|(name, target)| {
                let picture = picture_of(catalog, &target, Icon::Window);
                (name, target, picture)
            })
            .collect();
        let targets: Vec<String> = tiles.iter().map(|(_, t, _)| t.clone()).collect();
        self.catalog
            .update(cx, |catalog, cx| catalog.want_icons(targets, cx));
        let rows: Vec<AnyElement> = tiles
            .chunks(AT_HAND_ROW)
            .enumerate()
            .map(|(r, chunk)| {
                div()
                    .flex()
                    .gap(theme::s_4())
                    .children(
                        chunk
                            .iter()
                            .enumerate()
                            .map(|(c, (name, target, picture))| {
                                let ix = r * AT_HAND_ROW + c;
                                let group = SharedString::from(format!("launcher-tile-{ix}"));
                                let pin = pin_button(
                                    ("launcher-tile-pin", ix),
                                    target.clone(),
                                    group.clone(),
                                    cx,
                                );
                                let target = target.clone();
                                div()
                                    .id(("launcher-tile", ix))
                                    .group(group)
                                    .relative()
                                    .w(theme::scaled_px(100.))
                                    .py(theme::s_8())
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap(theme::s_6())
                                    .rounded(theme::r_8())
                                    .cursor_pointer()
                                    .when(self.tile_lit == Some(ix), |d| {
                                        d.bg(theme::list_selection(true))
                                    })
                                    .hover(|s| s.bg(theme::wash()))
                                    .child(Self::picture(picture, theme::scaled_px(32.)))
                                    .child(
                                        div()
                                            .w_full()
                                            .px(theme::s_4())
                                            .text_size(theme::fs_12())
                                            .text_center()
                                            .line_clamp(2)
                                            .child(name.clone()),
                                    )
                                    .child(div().absolute().top_0().right_0().child(pin))
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.run(
                                                Action::Open(target.clone()),
                                                false,
                                                window,
                                                cx,
                                            );
                                        },
                                    ))
                            }),
                    )
                    .into_any_element()
            })
            .collect();
        div()
            .px(theme::s_8())
            .flex()
            .flex_col()
            .gap(theme::s_4())
            .children(rows)
            .into_any_element()
    }

    /// A heading with a link on its right ("All programs", "Back").
    fn heading(
        text: SharedString,
        link: Option<(SharedString, View)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .px(theme::s_16())
            .pt(theme::s_12())
            .pb(theme::s_4())
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(theme::fs_13())
                    .font_weight(theme::FW_STRONG)
                    .child(text),
            )
            .children(link.map(|(label, view)| {
                div()
                    .id(SharedString::from(format!("launcher-link-{view:?}")))
                    .px(theme::s_8())
                    .py(theme::s_2())
                    .rounded(theme::r_4())
                    .text_size(theme::fs_12())
                    .text_color(theme::signal())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::wash()))
                    .child(label)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.show(view, cx)))
            }))
            .into_any_element()
    }

    /// The bottom line: Windows' own Start, the power commands.
    fn footer(cx: &mut Context<Self>) -> AnyElement {
        let link = |id: &'static str, glyph: Icon, label: String| {
            div()
                .id(id)
                .px(theme::s_8())
                .py(theme::s_4())
                .flex()
                .items_center()
                .gap(theme::s_6())
                .rounded(theme::r_4())
                .cursor_pointer()
                .hover(|s| s.bg(theme::wash()))
                .child(crate::assets::tinted(
                    glyph,
                    theme::icon(),
                    theme::text_muted(),
                ))
                .child(label)
        };
        div()
            .px(theme::s_8())
            .py(theme::s_6())
            .flex()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(theme::line())
            .text_size(theme::fs_12())
            .text_color(theme::text_muted())
            .child(
                link(
                    "launcher-windows-start",
                    Icon::WindowStart,
                    t!("launcher.windows_start").to_string(),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.run(Action::WindowsStart, false, window, cx);
                })),
            )
            .child(match role_line(cx) {
                Some(role) => link("launcher-role", Icon::KfUser, role)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.show(View::Roles, cx)))
                    .into_any_element(),
                None => div()
                    .child(t!("launcher.hint").to_string())
                    .into_any_element(),
            })
            .child(
                link(
                    "launcher-power",
                    Icon::Power,
                    t!("launcher.power").to_string(),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.show(View::Power, cx))),
            )
            .into_any_element()
    }
}

impl Launcher {
    /// What the view shows over its rows: a heading (and the tiles at hand, on Home).
    fn over_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match self.view {
            View::Home => vec![
                Self::heading(
                    t!("launcher.at_hand").into(),
                    Some((t!("launcher.all_programs").into(), View::AllPrograms)),
                    cx,
                ),
                self.tiles(cx),
            ],
            View::AllPrograms => vec![Self::heading(
                t!("launcher.all_programs").into(),
                Some((t!("launcher.back").into(), View::Home)),
                cx,
            )],
            View::Power => vec![Self::heading(
                t!("launcher.power").into(),
                Some((t!("launcher.back").into(), View::Home)),
                cx,
            )],
            View::Roles => vec![Self::heading(
                t!("launcher.roles").into(),
                Some((t!("launcher.back").into(), View::Home)),
                cx,
            )],
            View::Search | View::Find => Vec::new(),
        }
    }
}

impl Render for Launcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let first = !self.shown;
        let rise = rise_from(cx);
        if first {
            self.shown = true;
            window.request_animation_frame();
        }
        // The box keeps the keys after a click on a heading or a view's button.
        let typing = self.input.read(cx).focus_handle(cx);
        if !typing.is_focused(window) {
            window.focus(&typing, cx);
        }
        // Only the rows in view are drawn (All programs has hundreds).
        let rows = gpui::list(
            self.rows_list.clone(),
            cx.processor(|this, ix: usize, _, cx| {
                let lit_row = this.lit.and_then(|lit| this.choosable().get(lit).copied());
                match this.rows.get(ix).cloned() {
                    Some(row) => Self::row(ix, &row, lit_row, cx),
                    None => div().into_any_element(),
                }
            }),
        )
        .size_full();
        let top = self.over_rows(cx);
        let empty = self.view == View::Search && self.choosable().is_empty();
        div()
            .id("launcher")
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::admin))
            .on_key_up(cx.listener(Self::key_up))
            .capture_action(cx.listener(|this, _: &crate::text_input::Left, _, cx| {
                this.tile_step(false, cx);
            }))
            .capture_action(cx.listener(|this, _: &crate::text_input::Right, _, cx| {
                this.tile_step(true, cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .border_1()
            .border_color(theme::line())
            .overflow_hidden()
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(
                div()
                    .m(theme::s_12())
                    .h(theme::scaled_px(44.))
                    .px(theme::s_12())
                    .flex()
                    .items_center()
                    .gap(theme::s_12())
                    .rounded(theme::r_8())
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::line_strong())
                    .text_size(theme::fs_15())
                    .child(
                        svg()
                            .path(Icon::Search.path())
                            .size(theme::icon_lg())
                            .flex_none()
                            .text_color(theme::signal()),
                    )
                    .child(div().flex_1().min_w_0().child(self.input.clone())),
            )
            .children(top)
            .child(
                div()
                    .id("launcher-rows")
                    .flex_1()
                    .min_h_0()
                    .pb(theme::s_8())
                    .when(empty, |d| {
                        d.child(
                            div()
                                .px(theme::s_16())
                                .py(theme::s_12())
                                .text_color(theme::text_subtle())
                                .child(t!("launcher.no_match").to_string()),
                        )
                    })
                    .when(!empty, |d| d.child(rows)),
            )
            .child(Self::footer(cx))
            .when(first && crate::motion::enabled(), |d| d.opacity(0.))
            // As Start: it rises out of the taskbar's side, fading in, and lands softly.
            .with_animation(
                if first { "launcher-first" } else { "launcher-enter" },
                crate::motion::rise(),
                move |el, t| crate::motion::slide_in(el, t, rise.0, rise.1),
            )
    }
}
