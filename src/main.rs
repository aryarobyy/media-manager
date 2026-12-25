mod activity;
mod db;
mod defaults;
mod fsops;
mod grid;
mod mpv;
mod ops;
mod photo;
mod player;
mod scan;
mod thumb;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    sync::{mpsc, Arc},
    time::Duration,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    rc::Rc,
};

type Refresh = Rc<dyn Fn()>;
type SourceRows = Vec<(glib::WeakRef<gtk::ListBoxRow>, Source)>;

#[derive(Clone, PartialEq, Eq)]
enum Source {
    Folder(PathBuf),
    Month(scan::Month),
    Empty,
    Album(String),
    Tag(String),
    Favorites,
    TopRated,
    Recent,
}

impl Source {
    fn title(&self) -> String {
        match self {
            Self::Folder(path) => folder_name(path),
            Self::Month(month) => month.title(),
            Self::Empty => "Library".to_owned(),
            Self::Album(name) | Self::Tag(name) => name.clone(),
            Self::Favorites => "Favorites".to_owned(),
            Self::TopRated => "Top rated".to_owned(),
            Self::Recent => "Recently played".to_owned(),
        }
    }

    fn empty_status(&self) -> Status {
        match self {
            Self::Folder(_) | Self::Empty => Status {
                icon: "folder-symbolic",
                title: "No media to show",
                description: "Choose a folder containing photos or videos.",
                action: Some(StatusAction::Open),
            },
            Self::Month(_) => Status {
                icon: "x-office-calendar-symbolic",
                title: "No media this month",
                description: "Choose another month in the Timeline.",
                action: None,
            },
            Self::Album(_) => Status {
                icon: "folder-pictures-symbolic",
                title: "This album is empty",
                description: "Select an item and choose Add to album from its menu.",
                action: None,
            },
            Self::Tag(_) => Status {
                icon: "edit-tag-symbolic",
                title: "No items with this tag",
                description: "Select an item and choose Add tag from its menu.",
                action: None,
            },
            Self::Favorites => Status {
                icon: "emblem-favorite-symbolic",
                title: "No favorites yet",
                description: "Use the heart button or press H on an item.",
                action: None,
            },
            Self::TopRated => Status {
                icon: "starred-symbolic",
                title: "No top-rated items yet",
                description: "Rate an item four or five stars to see it here.",
                action: None,
            },
            Self::Recent => Status {
                icon: "document-open-recent-symbolic",
                title: "No recently played videos",
                description: "Videos you play will appear here.",
                action: None,
            },
        }
    }
}

#[derive(Clone, Copy)]
enum StatusAction {
    Open,
    ShowAll,
    Retry,
}

struct Status {
    icon: &'static str,
    title: &'static str,
    description: &'static str,
    action: Option<StatusAction>,
}

impl Status {
    fn filtered(kind: scan::Kind) -> Self {
        let (icon, title) = match kind {
            scan::Kind::Image => ("image-x-generic-symbolic", "No photos to show"),
            scan::Kind::Video => ("video-x-generic-symbolic", "No videos to show"),
        };
        Self {
            icon,
            title,
            description: "Switch to All to see every item in this source.",
            action: Some(StatusAction::ShowAll),
        }
    }

    fn query_error() -> Self {
        Self {
            icon: "dialog-warning-symbolic",
            title: "Could not load this collection",
            description: "Try loading the collection again.",
            action: Some(StatusAction::Retry),
        }
    }
}

fn main() {
    let app = adw::Application::builder()
        .application_id("id.local.MediaManager")
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    app.connect_startup(|_| {
        gtk::Window::set_default_icon_name("id.local.MediaManager");
        mpv::use_numeric_c_locale();
        let provider = gtk::CssProvider::new();
        provider.load_from_string(include_str!("style.css"));
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });
    let launcher = Rc::new(Launcher::default());
    app.connect_activate({
        let launcher = launcher.clone();
        move |app| launcher.request(app, Launch::Library)
    });
    app.connect_open(move |app, files, _| {
        // Several selected files open as one: the viewers already walk through the folder.
        match files.first().and_then(|file| file.path()) {
            Some(path) => launcher.request(app, Launch::Path(path)),
            None => launcher.request(app, Launch::Library),
        }
    });
    // A file opened from outside never shows the library, so closing its viewer must end the app.
    app.connect_window_removed(|app, _| {
        let app = app.downgrade();
        glib::idle_add_local_once(move || {
            let windows = app.upgrade().map(|app| app.windows()).unwrap_or_default();
            if windows.iter().all(|window| !window.is_visible()) {
                windows.iter().for_each(|window| window.destroy());
            }
        });
    });
    app.run();
}

enum Launch {
    Library,
    Path(PathBuf),
}

#[derive(Default)]
struct Launcher {
    library: Rc<glib::WeakRef<adw::ApplicationWindow>>,
    playback: Rc<player::LibraryPlayer>,
    opening: Cell<bool>,
    pending: RefCell<Vec<Launch>>,
}

impl Launcher {
    fn request(self: &Rc<Self>, app: &adw::Application, launch: Launch) {
        self.pending.borrow_mut().push(launch);
        if self.library.upgrade().is_some() {
            self.run_pending(app);
        } else if !self.opening.replace(true) {
            let (launcher, app) = (self.clone(), app.clone());
            let hold = app.hold();
            let _task = glib::spawn_future_local(async move {
                match gio::spawn_blocking(open_library).await {
                    Ok(Ok((db, reads, default))) => {
                        build_ui(&app, default, &launcher.library, launcher.playback.clone(), db, reads);
                    }
                    Ok(Err(error)) => eprintln!("Could not open the library: {error}"),
                    Err(_) => eprintln!("Could not open the library: worker failed"),
                }
                launcher.opening.set(false);
                launcher.run_pending(&app);
                drop(hold);
            });
        }
    }

    fn run_pending(&self, app: &adw::Application) {
        let pending = self.pending.take();
        let Some(window) = self.library.upgrade() else { return };
        for launch in pending {
            match launch {
                Launch::Library if !window.is_visible() => {
                    window.present();
                    let _ = gtk::prelude::WidgetExt::activate_action(&window, "win.first-run", None);
                }
                Launch::Library => app.active_window().filter(|active| active.is_visible())
                    .unwrap_or_else(|| window.clone().upcast()).present(),
                Launch::Path(path) => {
                    let bytes = path.as_os_str().as_bytes().to_variant();
                    let _ = gtk::prelude::WidgetExt::activate_action(&window, "win.open-path", Some(&bytes));
                }
            }
        }
    }
}

fn open_library() -> rusqlite::Result<(db::Db, db::Db, Option<PathBuf>)> {
    let db = db::Db::open_default()?;
    if !db.folders_initialized()? {
        let home = glib::home_dir();
        let mut folders = Vec::<db::Folder>::new();
        for directory in [glib::UserDirectory::Pictures, glib::UserDirectory::Videos] {
            if let Some(path) = glib::user_special_dir(directory).filter(|path| path.is_dir()) {
                if !folders.iter().any(|folder| folder.path == path) {
                    let recursive = path.canonicalize().unwrap_or_else(|_| path.clone()) != home;
                    folders.push(db::Folder { path, recursive });
                }
            }
        }
        if folders.is_empty() {
            folders.push(db::Folder { path: home, recursive: false });
        }
        db.seed_folders(&folders)?;
    }
    let default = db.default_folder()?;
    Ok((db, db::Db::connect_default()?, default))
}

fn build_ui(
    app: &adw::Application,
    default: Option<PathBuf>,
    library: &Rc<glib::WeakRef<adw::ApplicationWindow>>,
    playback: Rc<player::LibraryPlayer>,
    db: db::Db,
    reads: db::Db,
) {
    let db = Rc::new(db);
    let source = default.map_or(Source::Empty, Source::Folder);

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Media Manager")
        .default_width(1100)
        .default_height(700)
        .width_request(360)
        .height_request(420)
        .build();
    library.set(Some(&window));
    window.connect_close_request({
        let library = library.clone();
        let playback = playback.clone();
        // GtkApplication owns the library until close. Drop the activation reference immediately.
        move |_| {
            library.set(None);
            playback.close();
            glib::Propagation::Proceed
        }
    });
    let toasts = adw::ToastOverlay::new();
    let split = adw::NavigationSplitView::new();
    split.set_min_sidebar_width(200.0);
    split.set_max_sidebar_width(240.0);
    split.set_sidebar_width_fraction(0.22);
    toasts.set_child(Some(&split));
    window.set_content(Some(&toasts));

    let show_toast: ops::ShowToast = {
        let toasts = toasts.downgrade();
        Rc::new(move |toast| {
            if let Some(toasts) = toasts.upgrade() {
                toasts.add_toast(toast);
            }
        })
    };
    let feedback: ops::Feedback = {
        let show_toast = show_toast.clone();
        Rc::new(move |message| {
            let toast = adw::Toast::new(message);
            toast.set_use_markup(false);
            show_toast(toast);
        })
    };

    // The grid needs the menu callback before its model and the refresh callback exist.
    let refresh_slot = Rc::new(RefCell::new(None::<Refresh>));
    let state_slot = Rc::new(RefCell::new(std::rc::Weak::<Library>::new()));
    let activity = {
        let state = state_slot.clone();
        activity::Activity::new(feedback.clone(), move |change| {
            let Some(state) = state.borrow().upgrade() else { return };
            let reload = match (&*state.source.borrow(), change) {
                (Source::Favorites, activity::Change::Meta { before, after }) => {
                    before.favorite != after.favorite
                }
                (Source::TopRated, activity::Change::Meta { before, after }) => {
                    before.rating != after.rating && before.rating.max(after.rating) >= activity::TOP_RATING
                }
                (Source::Recent, activity::Change::Recent) => true,
                _ => false,
            };
            if reload {
                state.load_source();
            }
        })
    };
    let menus = Rc::new(ops::ItemMenu::default());
    let path_changed: ops::PathChanged = {
        let playback = playback.clone();
        Rc::new(move |old, destination, stamps| playback.path_changed(old, destination, stamps))
    };
    let on_menu: grid::MenuFn = {
        let (slot, menus, feedback) = (refresh_slot.clone(), menus.clone(), feedback.clone());
        let show_toast = show_toast.clone();
        let path_changed = path_changed.clone();
        let activity = activity.clone();
        Rc::new(move |anchor, path| {
            let refresh = slot.borrow().clone()?;
            ops::show_menu(
                anchor, path, refresh, feedback.clone(), path_changed.clone(),
                show_toast.clone(), &menus, &activity,
            )
        })
    };
    let open_item: grid::OpenFn = {
        let (window, db, feedback) = (window.downgrade(), db.clone(), feedback.clone());
        let (activity, state) = (activity.clone(), state_slot.clone());
        let playback = playback.clone();
        Rc::new(move |grid, path| {
            if let Some(window) = window.upgrade() {
                let recent = state.borrow().upgrade()
                    .is_some_and(|state| *state.source.borrow() == Source::Recent);
                if scan::kind_of(&path) == Some(scan::Kind::Video) {
                    let paths = grid::paths_of(grid, scan::Kind::Video);
                    playback.open(&window, grid, db.clone(), feedback.clone(), &activity, paths, path, recent);
                } else {
                    photo::open(&window, grid::paths_of(grid, scan::Kind::Image), path);
                }
            }
        })
    };
    let grid = grid::build(&window, on_menu.clone(), open_item, &activity);
    let cancel_hover = grid.cancel_hover.clone();
    window.connect_is_active_notify(move |window| {
        if !window.is_active() {
            cancel_hover();
        }
    });

    let sidebar = gtk::ListBox::new();
    sidebar.add_css_class("navigation-sidebar");
    sidebar.set_activate_on_single_click(true);
    let side_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&sidebar)
        .build();
    let side_toolbar = adw::ToolbarView::new();
    side_toolbar.add_top_bar(&adw::HeaderBar::new());
    side_toolbar.set_content(Some(&side_scroll));
    let library = adw::NavigationPage::new(&side_toolbar, "Library");
    split.set_sidebar(Some(&library));

    let dropdown = gtk::DropDown::from_strings(&["All", "Photos", "Videos"]);
    dropdown.update_property(&[gtk::accessible::Property::Label("Media type")]);
    let item_actions = icon_button("view-more-symbolic", "Item actions");
    item_actions.set_sensitive(false);
    let controls = make_controls(&dropdown, &item_actions, &grid.view);

    let open = icon_button("folder-open-symbolic", "Open Folder");
    let header = adw::HeaderBar::new();
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("Search library"));
    search.set_width_chars(10);
    search.set_max_width_chars(16);
    search.add_css_class("library-search");
    header.pack_start(&search);
    let menu = gio::Menu::new();
    menu.append(Some("Buka URL Video"), Some("win.open-video-url"));
    menu.append(Some("Pengaturan folder"), Some("win.folder-settings"));
    menu.append(Some("Jadikan app utama"), Some("win.make-default"));
    let header_menu = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .tooltip_text("Library menu")
        .menu_model(&menu)
        .build();
    header.pack_end(&header_menu);
    header.pack_end(&open);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.add_top_bar(&controls);
    let menus_on_unmap = Rc::downgrade(&menus);
    toolbar.connect_unmap(move |_| {
        if let Some(menus) = menus_on_unmap.upgrade() {
            menus.close();
        }
    });

    let status = adw::StatusPage::new();
    let status_button = gtk::Button::new();
    status_button.add_css_class("suggested-action");
    status_button.set_halign(gtk::Align::Center);
    status.set_child(Some(&status_button));
    let stack = gtk::Stack::builder()
        .hhomogeneous(false)
        .vhomogeneous(false)
        .transition_type(gtk::StackTransitionType::None)
        .build();
    stack.add_named(&grid.scrolled, Some("grid"));
    stack.add_named(&status, Some("status"));
    let loading = gtk::Box::new(gtk::Orientation::Vertical, 12);
    loading.add_css_class("library-loading");
    loading.set_valign(gtk::Align::Center);
    loading.set_halign(gtk::Align::Center);
    let spinner = gtk::Spinner::new();
    spinner.set_halign(gtk::Align::Center);
    loading.append(&spinner);
    loading.append(&gtk::Label::new(Some("Loading library…")));
    stack.add_named(&loading, Some("loading"));
    toolbar.set_content(Some(&stack));
    let content = adw::NavigationPage::new(&toolbar, &source.title());
    split.set_content(Some(&content));
    split.set_show_content(true);
    let condition = adw::BreakpointCondition::parse("max-width: 680sp").expect("breakpoint condition");
    let breakpoint = adw::Breakpoint::new(condition);
    breakpoint.add_setter(&split, "collapsed", Some(&true.to_value()));
    window.add_breakpoint(breakpoint);

    let new_album = new_album_row(refresh_slot.clone(), feedback.clone());
    sidebar.append(&new_album);
    let (watch, events) = start_monitor_worker();
    let state = Rc::new(Library {
        reads: RefCell::new(Some(reads)), source: RefCell::new(source),
        opened: RefCell::new(None), generation: Cell::new(0), render_generation: Cell::new(0),
        scan_running: Cell::new(false), catalog_generation: Cell::new(0), catalog_valid: Cell::new(false),
        catalog: RefCell::new(None), loaded: RefCell::new(None), rows: RefCell::new(Vec::new()),
        watched: RefCell::new(Vec::new()), watch, pending_moves: RefCell::new(Vec::new()),
        debounce: RefCell::new(None),
        status_action: Cell::new(None), menus, feedback, path_changed,
        sidebar: sidebar.downgrade(), new_album: new_album.downgrade(),
        content: content.downgrade(), stack: stack.downgrade(), spinner: spinner.downgrade(),
        status: status.downgrade(), status_button: status_button.downgrade(),
        dropdown: dropdown.downgrade(), search: search.downgrade(),
        model: grid.model.downgrade(), selection: grid.selection.downgrade(),
        clear_durations: grid.clear_durations.clone(),
        recent: grid.recent.clone(),
    });
    *state_slot.borrow_mut() = Rc::downgrade(&state);

    *refresh_slot.borrow_mut() = Some({
        let state = Rc::downgrade(&state);
        Rc::new(move || {
            if let Some(state) = state.upgrade() {
                state.refresh();
            }
        })
    });
    {
        let state = state.clone();
        sidebar.connect_row_selected(move |_, row| {
            let Some(row) = row else { return };
            let selected = state.rows.borrow().iter().find_map(|(candidate, source)| {
                (candidate.upgrade().as_ref() == Some(row)).then(|| source.clone())
            });
            if let Some(selected) = selected {
                if *state.source.borrow() != selected {
                    *state.source.borrow_mut() = selected;
                    state.load_source();
                }
            }
        });
    }
    {
        let split = split.downgrade();
        sidebar.connect_row_activated(move |_, _| {
            if let Some(split) = split.upgrade() {
                split.set_show_content(true);
            }
        });
    }
    {
        let (state, split) = (Rc::downgrade(&state), split.downgrade());
        open.connect_clicked(move |button| {
            let window = button.root().and_downcast::<gtk::Window>();
            let (state, split) = (state.clone(), split.clone());
            // GTK's FileDialog returns a GIO file because std has no native folder picker.
            gtk::FileDialog::new().select_folder(
                window.as_ref(), gio::Cancellable::NONE, move |result| {
                    let Some(state) = state.upgrade() else { return };
                    if let Some(dir) = ops::local_folder(result, &state.feedback) {
                        *state.opened.borrow_mut() = Some(dir.clone());
                        *state.source.borrow_mut() = Source::Folder(dir);
                        state.refresh();
                        if let Some(split) = split.upgrade() {
                            split.set_show_content(true);
                        }
                    }
                },
            );
        });
    }
    {
        let state = Rc::downgrade(&state);
        dropdown.connect_selected_notify(move |_| {
            if let Some(state) = state.upgrade() {
                state.render();
            }
        });
    }
    {
        let state = Rc::downgrade(&state);
        search.connect_search_changed(move |_| {
            if let Some(state) = state.upgrade() {
                state.render();
            }
        });
    }
    let focus_search = gio::SimpleAction::new("focus-search", None);
    let weak_search = search.downgrade();
    let weak_split = split.downgrade();
    focus_search.connect_activate(move |_, _| {
        if let (Some(search), Some(split)) = (weak_search.upgrade(), weak_split.upgrade()) {
            split.set_show_content(true);
            search.grab_focus();
        }
    });
    window.add_action(&focus_search);
    app.set_accels_for_action("win.focus-search", &["<Control>f"]);

    let open_url = gio::SimpleAction::new("open-video-url", None);
    {
        let (window, grid_view) = (window.downgrade(), grid.view.downgrade());
        let cancel_hover = grid.cancel_hover.clone();
        let (db, activity, feedback) = (db.clone(), activity.clone(), state.feedback.clone());
        let playback = playback.clone();
        open_url.connect_activate(move |_, _| {
            if let (Some(window), Some(grid_view)) = (window.upgrade(), grid_view.upgrade()) {
                cancel_hover();
                playback.open_url_prompt(&window, &grid_view, db.clone(), feedback.clone(), &activity);
            }
        });
    }
    window.add_action(&open_url);
    app.set_accels_for_action("win.open-video-url", &["<Control><Shift>o"]);

    let folder_settings = gio::SimpleAction::new("folder-settings", None);
    {
        let (state, window) = (Rc::downgrade(&state), window.downgrade());
        folder_settings.connect_activate(move |_, _| {
            if let (Some(state), Some(window)) = (state.upgrade(), window.upgrade()) {
                show_folder_settings(&state, &window);
            }
        });
    }
    window.add_action(&folder_settings);

    let make_default = gio::SimpleAction::new("make-default", None);
    {
        let (window, feedback) = (window.downgrade(), state.feedback.clone());
        make_default.connect_activate(move |_, _| {
            if let Some(window) = window.upgrade() {
                defaults::ask(&window, feedback.clone());
            }
        });
    }
    window.add_action(&make_default);

    let first_run = gio::SimpleAction::new("first-run", None);
    {
        let (window, db, feedback) = (window.downgrade(), db.clone(), state.feedback.clone());
        first_run.connect_activate(move |_, _| {
            let (window, db, feedback) = (window.clone(), db.clone(), feedback.clone());
            let _task = glib::spawn_future_local(async move {
                if !defaults::should_ask().await {
                    return;
                }
                let Some(window) = window.upgrade() else { return };
                match db.first_prompt("default-app") {
                    Ok(true) => defaults::ask(&window, feedback),
                    Ok(false) => {}
                    Err(error) => eprintln!("Could not remember the first-run question: {error}"),
                }
            });
        });
    }
    window.add_action(&first_run);

    // A file or folder handed over by the desktop or the command line.
    let open_path = gio::SimpleAction::new("open-path", Some(&<Vec<u8>>::static_variant_type()));
    {
        let (state, window, grid_view) = (Rc::downgrade(&state), window.downgrade(), grid.view.downgrade());
        let (db, activity) = (db.clone(), activity.clone());
        open_path.connect_activate(move |_, bytes| {
            let Some(path) = bytes.and_then(|bytes| bytes.get::<Vec<u8>>()) else { return };
            let path = PathBuf::from(std::ffi::OsStr::from_bytes(&path));
            let (state, window, grid_view) = (state.clone(), window.clone(), grid_view.clone());
            let (playback, db, activity) = (playback.clone(), db.clone(), activity.clone());
            let _task = glib::spawn_future_local(async move {
                let target = path.clone();
                let found = gio::spawn_blocking(move || {
                    if target.is_dir() {
                        return (true, None);
                    }
                    let kind = target.is_file().then(|| scan::opened_kind(&target)).flatten();
                    (false, kind.map(|kind| {
                        let siblings = target.parent().map(|folder| scan::scan(folder, false)).unwrap_or_default();
                        let paths = siblings.media.into_iter().filter(|media| media.kind == kind);
                        (kind, paths.map(|media| media.path).collect::<Vec<_>>())
                    }))
                }).await;
                let (Some(state), Some(window), Some(grid_view)) =
                    (state.upgrade(), window.upgrade(), grid_view.upgrade()) else { return };
                match found {
                    Ok((_, Some((scan::Kind::Video, paths)))) => {
                        let feedback = state.feedback.clone();
                        playback.open(&window, &grid_view, db, feedback, &activity, paths, path, false);
                    }
                    Ok((_, Some((scan::Kind::Image, paths)))) => photo::open(&window, paths, path),
                    Ok((true, None)) => {
                        *state.opened.borrow_mut() = Some(path.clone());
                        *state.source.borrow_mut() = Source::Folder(path);
                        if window.is_visible() {
                            state.refresh();
                        }
                        window.present();
                    }
                    _ => {
                        window.present();
                        (state.feedback)("Could not open this item");
                    }
                }
            });
        });
    }
    window.add_action(&open_path);

    {
        let (open, dropdown) = (open.downgrade(), dropdown.downgrade());
        let state = Rc::downgrade(&state);
        status_button.connect_clicked(move |_| {
            let Some(state) = state.upgrade() else { return };
            match state.status_action.get() {
                Some(StatusAction::Open) => {
                    if let Some(open) = open.upgrade() {
                        open.emit_clicked();
                    }
                }
                Some(StatusAction::ShowAll) => {
                    if let Some(dropdown) = dropdown.upgrade() {
                        dropdown.set_selected(0);
                    }
                }
                Some(StatusAction::Retry) => state.refresh(),
                None => {}
            }
        });
    }

    connect_item_actions(&grid, &item_actions, on_menu);
    {
        let state = Rc::downgrade(&state);
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let Some(state) = state.upgrade() else { return glib::ControlFlow::Break };
            state.handle_monitor_events(&events);
            glib::ControlFlow::Continue
        });
    }
    // Skip loading the library while it stays hidden behind a file opened from outside.
    let loaded = Cell::new(false);
    window.connect_map(move |_| {
        if !loaded.replace(true) {
            state.refresh();
        }
    });
}

fn icon_button(icon: &str, label: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(label));
    button.update_property(&[gtk::accessible::Property::Label(label)]);
    button
}

fn format_time(seconds: u64) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, (seconds / 60) % 60, seconds % 60);
    if hours == 0 {
        format!("{minutes}:{seconds:02}")
    } else {
        format!("{hours}:{minutes:02}:{seconds:02}")
    }
}

fn make_controls(
    dropdown: &gtk::DropDown,
    item_actions: &gtk::Button,
    grid: &gtk::GridView,
) -> gtk::Box {
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    controls.add_css_class("library-controls");
    controls.append(dropdown);
    controls.append(item_actions);

    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    controls.append(&spacer);
    controls.append(&gtk::Image::from_icon_name("view-grid-symbolic"));

    let zoom = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 2.0, 1.0);
    zoom.set_increments(1.0, 1.0);
    zoom.set_value(1.0);
    zoom.set_digits(0);
    zoom.set_value_pos(gtk::PositionType::Right);
    zoom.set_draw_value(true);
    zoom.set_width_request(112);
    zoom.set_tooltip_text(Some("Thumbnail size"));
    zoom.update_property(&[gtk::accessible::Property::Label("Thumbnail size")]);
    zoom.set_format_value_func(|_, value| {
        match value.round() as i32 {
            0 => "Small",
            2 => "Large",
            _ => "Medium",
        }
        .to_owned()
    });
    let weak_grid = grid.downgrade();
    zoom.connect_value_changed(move |scale| {
        if let Some(grid) = weak_grid.upgrade() {
            grid.remove_css_class("zoom-small");
            grid.remove_css_class("zoom-large");
            match scale.value().round() as i32 {
                0 => grid.add_css_class("zoom-small"),
                2 => grid.add_css_class("zoom-large"),
                _ => {}
            }
        }
    });
    controls.append(&zoom);
    controls
}

fn connect_item_actions(grid: &grid::Grid, button: &gtk::Button, on_menu: grid::MenuFn) {
    let weak_button = button.downgrade();
    grid.selection.connect_selected_item_notify(move |selection| {
        if let Some(button) = weak_button.upgrade() {
            button.set_sensitive(selection.selected_item().is_some());
        }
    });
    let selection = grid.selection.downgrade();
    button.connect_clicked(move |button| {
        if let Some(item) = selection
            .upgrade()
            .and_then(|selection| selection.selected_item())
            .and_downcast::<gtk::StringObject>()
        {
            on_menu(button.upcast_ref(), PathBuf::from(item.string().as_str()));
        }
    });

    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let button = button.downgrade();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        if key == gdk::Key::Menu
            || (key == gdk::Key::F10 && modifiers.contains(gdk::ModifierType::SHIFT_MASK))
        {
            if let Some(button) = button.upgrade().filter(|button| button.is_sensitive()) {
                button.emit_clicked();
                return glib::Propagation::Stop;
            }
        }
        glib::Propagation::Proceed
    });
    grid.view.add_controller(keys);
}

fn folder_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn rebuild_sidebar(
    sidebar: &gtk::ListBox,
    new_album: &gtk::ListBoxRow,
    folders: &[db::Folder],
    opened: Option<&Path>,
    months: impl DoubleEndedIterator<Item = scan::Month>,
    albums: &[String],
    tags: &[String],
) -> SourceRows {
    let mut index = 0;
    while let Some(row) = sidebar.row_at_index(index) {
        if row == *new_album {
            index += 1;
        } else {
            sidebar.remove(&row);
        }
    }

    let mut rows = Vec::new();
    let mut add_row = |title: &str, source: Option<Source>, before_new_album: bool| {
        let label = gtk::Label::new(Some(title));
        label.set_xalign(0.0);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_margin_start(8);
        label.set_margin_end(8);
        label.set_margin_top(4);
        label.set_margin_bottom(4);

        let row = gtk::ListBoxRow::new();
        row.set_child(Some(&label));
        if let Some(source) = source {
            if let Source::Folder(path) = &source {
                row.set_tooltip_text(Some(&path.to_string_lossy()));
            }
            rows.push((row.downgrade(), source));
        } else {
            label.add_css_class("heading");
            row.set_selectable(false);
            row.set_activatable(false);
            row.set_focusable(false);
        }
        if before_new_album {
            sidebar.insert(&row, new_album.index());
        } else {
            sidebar.append(&row);
        }
    };

    add_row("Collections", None, true);
    for source in [Source::Favorites, Source::TopRated, Source::Recent] {
        add_row(&source.title(), Some(source), true);
    }
    add_row("Folder", None, true);
    for folder in folders {
        add_row(&folder_name(&folder.path), Some(Source::Folder(folder.path.clone())), true);
    }
    if let Some(path) = opened.filter(|path| !folders.iter().any(|folder| folder.path == *path)) {
        add_row(&folder_name(path), Some(Source::Folder(path.to_owned())), true);
    }
    add_row("Timeline", None, true);
    for month in months.rev() {
        add_row(&month.title(), Some(Source::Month(month)), true);
    }
    add_row("Albums", None, true);
    for name in albums {
        add_row(name, Some(Source::Album(name.clone())), true);
    }
    add_row("Tags", None, false);
    for name in tags {
        add_row(name, Some(Source::Tag(name.clone())), false);
    }
    rows
}

fn new_album_row(
    refresh_slot: Rc<RefCell<Option<Refresh>>>,
    feedback: ops::Feedback,
) -> gtk::ListBoxRow {
    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("Album name"));
    let popover = gtk::Popover::new();
    popover.set_child(Some(&entry));
    let weak = popover.downgrade();
    entry.connect_activate(move |entry| {
        let text = entry.text();
        let name = text.trim();
        if name.is_empty() {
            return;
        }
        let name = name.to_owned();
        let (entry, popover) = (entry.downgrade(), weak.clone());
        let (refresh_slot, feedback) = (refresh_slot.clone(), feedback.clone());
        let _task = glib::spawn_future_local(async move {
            match ops::with_db(move |db| db.create_album(&name)).await {
                Ok(()) => {
                    if let Some(entry) = entry.upgrade() {
                        entry.set_text("");
                    }
                    if let Some(popover) = popover.upgrade() {
                        popover.popdown();
                    }
                    if let Some(refresh) = refresh_slot.borrow().as_ref() {
                        refresh();
                    }
                }
                Err(error) => {
                    eprintln!("Could not create the album: {error}");
                    feedback("Could not create the album");
                }
            }
        });
    });

    let button = gtk::MenuButton::builder()
        .label("+ New album")
        .popover(&popover)
        .has_frame(false)
        .build();
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&button));
    row.set_selectable(false);
    row.set_activatable(false);
    row.set_focusable(false);
    row
}

struct Library {
    reads: RefCell<Option<db::Db>>,
    source: RefCell<Source>,
    opened: RefCell<Option<PathBuf>>,
    generation: Cell<u64>,
    render_generation: Cell<u64>,
    scan_running: Cell<bool>,
    catalog_generation: Cell<u64>,
    catalog_valid: Cell<bool>,
    catalog: RefCell<Option<Arc<Catalog>>>,
    loaded: RefCell<Option<Rc<Loaded>>>,
    rows: RefCell<SourceRows>,
    watched: RefCell<Vec<PathBuf>>,
    watch: mpsc::Sender<Vec<PathBuf>>,
    pending_moves: RefCell<Vec<MonitorMove>>,
    debounce: RefCell<Option<glib::SourceId>>,
    status_action: Cell<Option<StatusAction>>,
    menus: Rc<ops::ItemMenu>,
    feedback: ops::Feedback,
    path_changed: ops::PathChanged,
    sidebar: glib::WeakRef<gtk::ListBox>,
    new_album: glib::WeakRef<gtk::ListBoxRow>,
    content: glib::WeakRef<adw::NavigationPage>,
    stack: glib::WeakRef<gtk::Stack>,
    spinner: glib::WeakRef<gtk::Spinner>,
    status: glib::WeakRef<adw::StatusPage>,
    status_button: glib::WeakRef<gtk::Button>,
    dropdown: glib::WeakRef<gtk::DropDown>,
    search: glib::WeakRef<gtk::SearchEntry>,
    model: glib::WeakRef<gtk::StringList>,
    selection: glib::WeakRef<gtk::SingleSelection>,
    clear_durations: Rc<dyn Fn()>,
    recent: Rc<RefCell<HashMap<String, db::RecentPlay>>>,
}

impl Library {
    fn refresh(self: &Rc<Self>) {
        self.catalog_generation.set(self.catalog_generation.get() + 1);
        self.catalog_valid.set(false);
        self.load_source();
    }

    fn load_source(self: &Rc<Self>) {
        self.generation.set(self.generation.get() + 1);
        self.render_generation.set(self.render_generation.get() + 1);
        self.loaded.take();
        self.clear_grid();
        if let Some(content) = self.content.upgrade() {
            content.set_title(&self.source.borrow().title());
        }
        if let Some(stack) = self.stack.upgrade() {
            stack.set_visible_child_name("loading");
        }
        if let Some(spinner) = self.spinner.upgrade() {
            spinner.start();
        }
        self.start_scan();
    }

    fn start_scan(self: &Rc<Self>) {
        if self.scan_running.replace(true) {
            return;
        }
        let generation = self.generation.get();
        let catalog_generation = self.catalog_generation.get();
        let source = self.source.borrow().clone();
        let opened = self.opened.borrow().clone();
        let previous_catalog = self.catalog.borrow().clone();
        let cached = previous_catalog.clone().filter(|_| self.catalog_valid.get());
        let reads = self.reads.take();
        let watch = self.watch.clone();
        let existing_watches = self.watched.borrow().clone();
        let moves = self.pending_moves.take();
        let weak = Rc::downgrade(self);
        let _task = glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                let reads = reads.map_or_else(db::Db::connect_default, Ok)?;
                let moved = apply_monitor_moves(&reads, previous_catalog.as_deref(), moves);
                let result = load_library(&reads, source, opened, cached, watch, existing_watches);
                Ok::<_, rusqlite::Error>((reads, moved, result))
            }).await;
            let Some(state) = weak.upgrade() else { return };
            let result = match result {
                Ok(Ok((reads, moved, result))) => {
                    state.reads.replace(Some(reads));
                    for (old, new, stamps, update) in moved {
                        if let Err(error) = update {
                            eprintln!("Could not update links for {}: {error}", old.display());
                            (state.feedback)("File renamed, but links could not be updated");
                        }
                        (state.path_changed)(&old, Some(&new), stamps);
                    }
                    result.map_err(|error| error.to_string())
                }
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err("library scan worker failed".to_owned()),
            };
            state.scan_running.set(false);
            if generation != state.generation.get() {
                if catalog_generation == state.catalog_generation.get() {
                    if let Ok((catalog, ..)) = &result {
                        state.catalog.replace(Some(catalog.clone()));
                        state.catalog_valid.set(true);
                    }
                }
                state.start_scan();
                return;
            }
            match result {
                Ok((catalog, loaded, albums, tags)) => {
                    state.catalog.replace(Some(catalog.clone()));
                    state.catalog_valid.set(true);
                    let opened_is_configured = state.opened.borrow().as_ref().is_some_and(|opened| {
                        catalog.folders.iter().any(|folder| *opened == folder.path)
                    });
                    if opened_is_configured {
                        state.opened.take();
                    }
                    state.install_watches(catalog.watch_paths(&loaded.source, state.opened.borrow().as_ref()));
                    *state.source.borrow_mut() = loaded.source.clone();
                    if let Some(content) = state.content.upgrade() {
                        content.set_title(&loaded.source.title());
                    }
                    state.update_sidebar(&catalog, &albums, &tags);
                    state.loaded.replace(Some(Rc::new(loaded)));
                    state.render();
                }
                Err(error) => {
                    eprintln!("Could not load the library: {error}");
                    state.show_status(Status::query_error());
                }
            }
        });
    }

    fn update_sidebar(&self, catalog: &Catalog, albums: &[String], tags: &[String]) {
        let (Some(sidebar), Some(new_album)) = (self.sidebar.upgrade(), self.new_album.upgrade()) else {
            return;
        };
        self.rows.borrow_mut().clear();
        let rows = rebuild_sidebar(
            &sidebar, &new_album, &catalog.folders, self.opened.borrow().as_deref(),
            catalog.timeline.keys().copied(), albums, tags,
        );
        let selected = rows.iter()
            .find(|(_, candidate)| *candidate == *self.source.borrow())
            .and_then(|(row, _)| row.upgrade());
        *self.rows.borrow_mut() = rows;
        sidebar.select_row(selected.as_ref());
    }

    fn clear_grid(&self) {
        self.menus.close();
        if let Some(selection) = self.selection.upgrade() {
            selection.set_selected(gtk::INVALID_LIST_POSITION);
        }
        (self.clear_durations)();
        if let Some(model) = self.model.upgrade() {
            model.splice(0, model.n_items(), &[]);
        }
    }

    fn render(self: &Rc<Self>) {
        let (Some(loaded), Some(dropdown), Some(search), Some(stack)) = (
            self.loaded.borrow().clone(), self.dropdown.upgrade(), self.search.upgrade(), self.stack.upgrade(),
        ) else { return };
        let generation = self.render_generation.get() + 1;
        self.render_generation.set(generation);
        self.clear_grid();
        self.recent.replace(loaded.recent.clone());
        let filter = match dropdown.selected() {
            1 => Some(scan::Kind::Image),
            2 => Some(scan::Kind::Video),
            _ => None,
        };
        let query = search.text().trim().to_lowercase();
        let items = match &loaded.items {
            Ok(items) => items,
            Err(error) => {
                eprintln!("Could not load {}: {error}", loaded.source.title());
                self.show_status(Status::query_error());
                return;
            }
        };
        if items.is_empty() {
            self.show_status(loaded.source.empty_status());
            return;
        }
        self.status_action.set(None);
        let weak = Rc::downgrade(self);
        let stack = stack.downgrade();
        let _task = glib::spawn_future_local(async move {
            let Ok(items) = &loaded.items else { return };
            // Feed large listings in batches so input and redraw can interleave.
            for batch in items.chunks(1024) {
                let Some(state) = weak.upgrade().filter(|state| state.render_generation.get() == generation) else {
                    return;
                };
                let Some(model) = state.model.upgrade() else { return };
                let visible: Vec<_> = batch.iter()
                    .filter(|item| filter.is_none() || item.kind == filter)
                    .filter(|item| query.is_empty() || item.matches(&query))
                    .map(|item| item.path.as_str())
                    .collect();
                if !visible.is_empty() {
                    let first = model.n_items() == 0;
                    model.splice(model.n_items(), 0, &visible);
                    if first {
                        if let Some(spinner) = state.spinner.upgrade() {
                            spinner.stop();
                        }
                        if let Some(stack) = stack.upgrade() {
                            stack.set_visible_child_name("grid");
                        }
                    }
                }
                drop(state);
                glib::timeout_future(Duration::from_millis(1)).await;
            }
            let Some(state) = weak.upgrade().filter(|state| state.render_generation.get() == generation) else {
                return;
            };
            if state.model.upgrade().is_some_and(|model| model.n_items() == 0) {
                if !query.is_empty() {
                    state.show_status(Status {
                        icon: "system-search-symbolic",
                        title: "No search results",
                        description: "Try a different filename, folder name, or tag.",
                        action: None,
                    });
                } else if let Some(kind) = filter {
                    state.show_status(Status::filtered(kind));
                }
            }
        });
    }

    fn show_status(&self, message: Status) {
        let (Some(stack), Some(status), Some(button)) =
            (self.stack.upgrade(), self.status.upgrade(), self.status_button.upgrade())
        else { return };
        if let Some(spinner) = self.spinner.upgrade() {
            spinner.stop();
        }
        let icon = if message.icon == "edit-tag-symbolic"
            && !gtk::IconTheme::for_display(&status.display()).has_icon(message.icon)
        {
            "user-bookmarks-symbolic"
        } else {
            message.icon
        };
        status.set_icon_name(Some(icon));
        status.set_title(message.title);
        status.set_description(Some(message.description));
        self.status_action.set(message.action);
        if let Some(action) = message.action {
            button.set_label(match action {
                StatusAction::Open => "Open Folder",
                StatusAction::ShowAll => "Show All",
                StatusAction::Retry => "Retry",
            });
        }
        button.set_visible(message.action.is_some());
        stack.set_visible_child_name("status");
    }

    fn install_watches(&self, paths: Vec<PathBuf>) {
        let _ = self.watch.send(paths.clone());
        self.watched.replace(paths);
    }

    fn handle_monitor_events(self: &Rc<Self>, events: &mpsc::Receiver<MonitorEvent>) {
        let mut needs_scan = false;
        for event in events.try_iter().take(1024) {
            needs_scan = true;
            if let MonitorEvent::Moved(moved) = event {
                if !self.menus.is_busy(&moved.old) && !self.menus.is_busy(&moved.new) {
                    self.pending_moves.borrow_mut().push(moved);
                }
            }
        }
        if needs_scan {
            if let Some(timeout) = self.debounce.take() {
                timeout.remove();
            }
            let weak = Rc::downgrade(self);
            let timeout = glib::timeout_add_local_once(Duration::from_millis(500), move || {
                if let Some(state) = weak.upgrade() {
                    state.debounce.take();
                    state.refresh();
                }
            });
            self.debounce.replace(Some(timeout));
        }
    }
}

struct Catalog {
    folders: Vec<db::Folder>,
    media: HashMap<PathBuf, Vec<Arc<scan::Media>>>,
    timeline: BTreeMap<scan::Month, Vec<Arc<scan::Media>>>,
    directories: HashMap<PathBuf, Vec<PathBuf>>,
    stamps: HashMap<PathBuf, db::FileStamp>,
}

impl Catalog {
    fn build(folders: Vec<db::Folder>, opened: Option<PathBuf>) -> Self {
        let mut media = HashMap::new();
        let mut directories = HashMap::new();
        let mut timeline = BTreeMap::<_, Vec<_>>::new();
        let mut known = BTreeMap::<PathBuf, Arc<scan::Media>>::new();
        let mut stamps = HashMap::new();
        let opened = opened.as_ref().filter(|path| !folders.iter().any(|folder| &folder.path == *path));
        let roots = folders.iter().map(|folder| (&folder.path, folder.recursive))
            .chain(opened.map(|path| (path, true)));
        for (path, recursive) in roots {
            let result = scan::scan(path, recursive);
            let items = result.media.into_iter().map(|item| {
                known.entry(item.path.clone()).or_insert_with(|| Arc::new(item)).clone()
            }).collect();
            media.insert(path.clone(), items);
            directories.insert(path.clone(), result.directories);
        }
        for item in known.into_values() {
            if let Some(month) = item.month {
                timeline.entry(month).or_default().push(item.clone());
            }
            if let Some(stamp) = item.stamp {
                stamps.insert(item.path.clone(), stamp);
            }
        }
        Self { folders, media, timeline, directories, stamps }
    }

    fn watch_paths(&self, source: &Source, opened: Option<&PathBuf>) -> Vec<PathBuf> {
        let current = match source {
            Source::Folder(path) => self.directories.get_key_value(path).map(|(path, _)| path),
            _ => None,
        };
        let roots: Vec<_> = current.into_iter()
            .chain(opened.filter(|path| Some(*path) != current))
            .chain(self.folders.iter().map(|folder| &folder.path))
            .filter(|path| self.directories.get(*path).is_some_and(|dirs| !dirs.is_empty()))
            .collect();
        let mut added = HashSet::new();
        roots.iter().copied()
            .chain(roots.iter().flat_map(|path| self.directories.get(*path).into_iter().flatten()))
            .filter(|path| added.insert((*path).clone()))
            .take(scan::MAX_WATCHES)
            .cloned().collect()
    }
}

struct Loaded {
    source: Source,
    items: rusqlite::Result<Vec<SearchItem>>,
    recent: HashMap<String, db::RecentPlay>,
}

struct SearchItem {
    path: String,
    kind: Option<scan::Kind>,
    filename: String,
    folder: String,
    tags: Vec<String>,
}

impl SearchItem {
    fn new(path: &Path, kind: Option<scan::Kind>, tags: Option<&Vec<String>>) -> Self {
        let lower = |part: Option<&std::ffi::OsStr>| {
            part.map_or_else(String::new, |name| name.to_string_lossy().to_lowercase())
        };
        Self {
            path: path.to_string_lossy().into_owned(),
            kind,
            filename: lower(path.file_name()),
            folder: lower(path.parent().and_then(Path::file_name)),
            tags: tags.into_iter().flatten().map(|tag| tag.to_lowercase()).collect(),
        }
    }

    fn matches(&self, query: &str) -> bool {
        self.filename.contains(query) || self.folder.contains(query)
            || self.tags.iter().any(|tag| tag.contains(query))
    }
}

type LibraryLoad = (Arc<Catalog>, Loaded, Vec<String>, Vec<String>);

fn load_library(
    db: &db::Db, mut source: Source, opened: Option<PathBuf>, cached: Option<Arc<Catalog>>,
    watch: mpsc::Sender<Vec<PathBuf>>, existing_watches: Vec<PathBuf>,
) -> rusqlite::Result<LibraryLoad> {
    let catalog = match cached {
        Some(catalog) => catalog,
        None => {
            let folders = db.folders()?;
            // Start watching roots before traversal, including on the first scan.
            let mut roots: Vec<_> = opened.iter().cloned()
                .chain(folders.iter().map(|folder| folder.path.clone())).collect();
            roots.extend(existing_watches);
            let mut seen = HashSet::new();
            roots.retain(|path| seen.insert(path.clone()));
            roots.truncate(scan::MAX_WATCHES);
            let _ = watch.send(roots);
            Arc::new(Catalog::build(folders, opened))
        }
    };
    let albums = db.albums()?;
    let tags = db.tags()?;
    let fallback = || db.default_folder().map(|path| path.map_or(Source::Empty, Source::Folder));
    if matches!(&source, Source::Tag(name) if !tags.contains(name))
        || matches!(&source, Source::Folder(path) if !catalog.media.contains_key(path))
        || matches!(&source, Source::Month(month) if !catalog.timeline.contains_key(month))
        || matches!(&source, Source::Empty if !catalog.folders.is_empty())
    {
        source = fallback()?;
    }
    let index = db.tags_by_path()?;
    let indexed = |items: Option<&Vec<Arc<scan::Media>>>| {
        items.into_iter().flatten().map(|item| {
            SearchItem::new(&item.path, Some(item.kind), index.get(&item.path))
        }).collect()
    };
    let collection = |paths: Vec<PathBuf>| {
        paths.into_iter().map(|path| {
            SearchItem::new(&path, scan::kind_of(&path), index.get(&path))
        }).collect()
    };
    let mut recent = HashMap::new();
    let items = match &source {
        Source::Folder(path) => Ok(indexed(catalog.media.get(path))),
        Source::Month(month) => Ok(indexed(catalog.timeline.get(month))),
        Source::Album(name) => db.album_items(name).map(collection),
        Source::Tag(name) => db.tag_items(name).map(collection),
        Source::Favorites => db.favorites().map(collection),
        Source::TopRated => db.rated_at_least(activity::TOP_RATING).map(collection),
        Source::Recent => db.recent_plays().map(|plays| {
            plays.into_iter().filter_map(|(path, play)| {
                if scan::kind_of(&path) != Some(scan::Kind::Video)
                    || db::FileStamp::read(&path) != Some(play.stamp)
                {
                    return None;
                }
                let item = SearchItem::new(&path, Some(scan::Kind::Video), index.get(&path));
                recent.insert(item.path.clone(), play);
                Some(item)
            }).collect()
        }),
        Source::Empty => Ok(Vec::new()),
    };
    Ok((catalog, Loaded { source, items, recent }, albums, tags))
}

struct MonitorMove {
    old: PathBuf,
    new: PathBuf,
    after: Option<db::FileStamp>,
    directory: bool,
}

enum MonitorEvent {
    Changed,
    Moved(MonitorMove),
}

type AppliedMove = (PathBuf, PathBuf, Option<(db::FileStamp, db::FileStamp)>, rusqlite::Result<()>);

fn apply_monitor_moves(
    db: &db::Db, catalog: Option<&Catalog>, moves: Vec<MonitorMove>,
) -> Vec<AppliedMove> {
    let mut seen = HashSet::new();
    let mut stamps = HashMap::new();
    let mut applied = Vec::new();
    for MonitorMove { old, new, after, directory } in moves {
        if !seen.insert((old.clone(), new.clone())) {
            continue;
        }
        let known_directory = after.is_none() && catalog.is_some_and(|catalog| {
            catalog.directories.values().flatten().any(|path| *path == old)
        });
        if directory || known_directory {
            match db.rename_directory(&old, &new) {
                Ok(paths) => {
                    for (old, new) in paths {
                        let stamp = db::FileStamp::read(&new).map(|stamp| (stamp, stamp));
                        applied.push((old, new, stamp, Ok(())));
                    }
                }
                Err(error) => applied.push((old, new, None, Err(error))),
            }
            continue;
        }
        let before = stamps.remove(&old)
            .or_else(|| catalog.and_then(|catalog| catalog.stamps.get(&old).copied()))
            .or(after);
        let after = after.or(before);
        if let Some(after) = after {
            stamps.insert(new.clone(), after);
        }
        let stamps = before.zip(after);
        let update = db.rename_path(&old, &new, stamps);
        applied.push((old, new, stamps, update));
    }
    applied
}

fn start_monitor_worker() -> (mpsc::Sender<Vec<PathBuf>>, mpsc::Receiver<MonitorEvent>) {
    let (watch_tx, watch_rx) = mpsc::channel::<Vec<PathBuf>>();
    let (event_tx, event_rx) = mpsc::channel();
    let _thread = std::thread::spawn(move || {
        let context = glib::MainContext::new();
        let result = context.with_thread_default(|| {
            context.block_on(async move {
                let mut monitors = HashMap::<PathBuf, gio::FileMonitor>::new();
                loop {
                    let mut paths = None;
                    loop {
                        match watch_rx.try_recv() {
                            Ok(latest) => paths = Some(latest),
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => return,
                        }
                    }
                    if let Some(paths) = paths {
                        monitors.retain(|path, monitor| {
                            if paths.contains(path) {
                                true
                            } else {
                                monitor.cancel();
                                false
                            }
                        });
                        for path in paths {
                            if monitors.contains_key(&path) {
                                continue;
                            }
                            // GIO watches directory changes because std has no filesystem monitor.
                            let file = gio::File::for_path(&path);
                            match file.monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) {
                                Ok(monitor) => {
                                    let send = event_tx.clone();
                                    monitor.connect_changed(move |_, file, other, event| {
                                        let pair = match event {
                                            gio::FileMonitorEvent::MovedIn => other.and_then(|other| other.path()).zip(file.path()),
                                            gio::FileMonitorEvent::Renamed | gio::FileMonitorEvent::MovedOut =>
                                                file.path().zip(other.and_then(|other| other.path())),
                                            _ => None,
                                        };
                                        let event = match pair {
                                            Some((old, new)) => {
                                                let metadata = std::fs::metadata(&new).ok();
                                                let directory = metadata.as_ref().is_some_and(|metadata| metadata.is_dir());
                                                let after = metadata.as_ref().and_then(db::FileStamp::from_metadata);
                                                MonitorEvent::Moved(MonitorMove { old, new, after, directory })
                                            }
                                            None => MonitorEvent::Changed,
                                        };
                                        let _ = send.send(event);
                                    });
                                    monitors.insert(path, monitor);
                                }
                                Err(error) => eprintln!("Could not monitor {}: {error}", path.display()),
                            }
                        }
                    }
                    glib::timeout_future(Duration::from_millis(100)).await;
                }
            })
        });
        if let Err(error) = result {
            eprintln!("Could not start folder monitoring: {error}");
        }
    });
    (watch_tx, event_rx)
}

fn show_folder_settings(state: &Rc<Library>, window: &adw::ApplicationWindow) {
    let dialog = adw::PreferencesDialog::new();
    dialog.set_title("Pengaturan folder");
    dialog.set_search_enabled(false);
    let page = adw::PreferencesPage::new();
    page.set_title("Folder");
    dialog.add(&page);

    let controls = adw::PreferencesGroup::new();
    let add = gtk::Button::with_label("Add Folder…");
    controls.set_header_suffix(Some(&add));
    controls.set_title("Library folders");
    page.add(&controls);

    let settings = Rc::new(FolderSettings {
        state: Rc::downgrade(state),
        window: window.downgrade(),
        page: page.downgrade(),
        group: glib::WeakRef::new(),
        add: add.downgrade(),
        busy: Cell::new(false),
    });
    add.connect_clicked({
        let settings = settings.clone();
        move |_| {
            let Some(window) = settings.window.upgrade() else { return };
            let settings = settings.clone();
            // GTK's FileDialog returns a GIO file because std has no native folder picker.
            gtk::FileDialog::new().select_folder(Some(&window), gio::Cancellable::NONE, move |result| {
                let Some(state) = settings.state.upgrade() else { return };
                if let Some(path) = ops::local_folder(result, &state.feedback) {
                    settings.change(true, "Could not add the folder", move |db| db.add_folder(&path));
                }
            });
        }
    });
    settings.change(false, "Could not load library folders", |_| Ok(()));
    dialog.present(Some(window));
}

struct FolderSettings {
    state: std::rc::Weak<Library>,
    window: glib::WeakRef<adw::ApplicationWindow>,
    page: glib::WeakRef<adw::PreferencesPage>,
    group: glib::WeakRef<adw::PreferencesGroup>,
    add: glib::WeakRef<gtk::Button>,
    busy: Cell<bool>,
}

impl FolderSettings {
    fn populate(self: &Rc<Self>, folders: Vec<db::Folder>, default: Option<PathBuf>) {
        let Some(page) = self.page.upgrade() else { return };
        let group = adw::PreferencesGroup::new();
        if let Some(old) = self.group.upgrade() {
            page.remove(&old);
        }
        self.group.set(Some(&group));
        page.add(&group);

        if folders.is_empty() {
            group.set_description(Some("Add a folder to start your library."));
            return;
        }

        let default_row = adw::ComboRow::new();
        default_row.set_title("Default start folder");
        let names = gtk::StringList::new(&[]);
        for folder in &folders {
            names.append(&folder.path.to_string_lossy());
        }
        default_row.set_model(Some(&names));
        let selected = folders.iter().position(|folder| Some(&folder.path) == default.as_ref());
        default_row.set_selected(selected.map_or(gtk::INVALID_LIST_POSITION, |index| index as u32));
        default_row.connect_selected_notify({
            let settings = self.clone();
            let paths: Vec<_> = folders.iter().map(|folder| folder.path.clone()).collect();
            move |row| {
                if let Some(path) = paths.get(row.selected() as usize) {
                    let path = path.clone();
                    settings.change(false, "Could not change the default folder", move |db| db.set_default_folder(&path));
                }
            }
        });
        group.add(&default_row);

        for folder in folders {
            let row = adw::ActionRow::new();
            row.set_use_markup(false);
            row.set_title(&folder_name(&folder.path));
            row.set_subtitle(&folder.path.to_string_lossy());

            let recursive = gtk::Switch::new();
            recursive.set_valign(gtk::Align::Center);
            recursive.set_active(folder.recursive);
            let label = gtk::Label::new(Some("Include subfolders"));
            recursive.update_property(&[gtk::accessible::Property::Label("Include subfolders")]);
            row.add_suffix(&label);
            row.add_suffix(&recursive);
            recursive.connect_active_notify({
                let (settings, path) = (self.clone(), folder.path.clone());
                move |toggle| {
                    let (path, active) = (path.clone(), toggle.is_active());
                    settings.change(true, "Could not update the folder", move |db| db.set_folder_recursive(&path, active));
                }
            });

            let remove = icon_button("user-trash-symbolic", "Remove from library");
            remove.set_valign(gtk::Align::Center);
            row.add_suffix(&remove);
            remove.connect_clicked({
                let settings = self.clone();
                move |_| {
                    let path = folder.path.clone();
                    settings.change(true, "Could not remove the folder", move |db| db.remove_folder(&path));
                }
            });
            group.add(&row);
        }
    }

    fn change(
        self: &Rc<Self>, refresh: bool, message: &'static str,
        action: impl FnOnce(&db::Db) -> rusqlite::Result<()> + Send + 'static,
    ) {
        if self.busy.replace(true) {
            return;
        }
        if let Some(group) = self.group.upgrade() {
            group.set_sensitive(false);
        }
        if let Some(add) = self.add.upgrade() {
            add.set_sensitive(false);
        }
        let settings = self.clone();
        let _task = glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                let db = db::Db::connect_default()?;
                let edited = action(&db);
                let folders = db.folders().and_then(|folders| Ok((folders, db.default_folder()?)));
                Ok::<_, rusqlite::Error>((edited, folders))
            }).await;
            settings.busy.set(false);
            if let Some(add) = settings.add.upgrade() {
                add.set_sensitive(true);
            }
            if let Some(group) = settings.group.upgrade() {
                group.set_sensitive(true);
            }
            let Some(state) = settings.state.upgrade() else { return };
            match result {
                Ok(Ok((edited, folders))) => {
                    match edited {
                        Ok(()) if refresh => state.refresh(),
                        Ok(()) => {}
                        Err(error) => {
                            eprintln!("{message}: {error}");
                            (state.feedback)(message);
                        }
                    }
                    match folders {
                        Ok((folders, default)) => settings.populate(folders, default),
                        Err(error) => {
                            eprintln!("Could not load library folders: {error}");
                            (state.feedback)("Could not load library folders");
                        }
                    }
                }
                Ok(Err(error)) => {
                    eprintln!("{message}: {error}");
                    (state.feedback)(message);
                }
                Err(_) => (state.feedback)(message),
            }
        });
    }
}
