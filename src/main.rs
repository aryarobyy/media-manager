mod db;
mod grid;
mod mpv;
mod ops;
mod player;
mod scan;
mod thumb;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
};

type Refresh = Rc<dyn Fn()>;
type SourceRows = Vec<(glib::WeakRef<gtk::ListBoxRow>, Source)>;

#[derive(Clone, PartialEq, Eq)]
enum Source {
    Folder(PathBuf),
    Album(String),
    Tag(String),
}

impl Source {
    fn title(&self) -> String {
        match self {
            Self::Folder(path) => folder_name(path),
            Self::Album(name) | Self::Tag(name) => name.clone(),
        }
    }

    fn paths(&self, db: &db::Db) -> rusqlite::Result<Vec<PathBuf>> {
        match self {
            Self::Folder(dir) => Ok(scan::scan(dir, true).into_iter().map(|m| m.path).collect()),
            Self::Album(name) => db.album_items(name),
            Self::Tag(name) => db.tag_items(name),
        }
    }

    fn empty_status(&self) -> Status {
        match self {
            Self::Folder(_) => Status {
                icon: "folder-symbolic",
                title: "No media to show",
                description: "Choose a folder containing photos or videos.",
                action: Some(StatusAction::Open),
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
    let start = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .or_else(|| glib::user_special_dir(glib::UserDirectory::Pictures))
        .unwrap_or_else(glib::home_dir);
    let start = if start.is_absolute() {
        start
    } else {
        std::env::current_dir().expect("current media folder").join(start)
    };
    let app = adw::Application::builder()
        .application_id("id.local.MediaManager")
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
    let library = Rc::new(glib::WeakRef::<adw::ApplicationWindow>::new());
    let playback = Rc::new(player::LibraryPlayer::default());
    app.connect_activate(move |app| {
        if let Some(window) = library.upgrade() {
            if let Some(active) = app.active_window().filter(|active| active.is_visible()) {
                active.present();
                return;
            }
            window.present();
        } else {
            build_ui(app, start.clone(), &library, playback.clone());
        }
    });
    app.run_with_args(&[] as &[&str]);
}

fn build_ui(
    app: &adw::Application,
    start: PathBuf,
    library: &Rc<glib::WeakRef<adw::ApplicationWindow>>,
    playback: Rc<player::LibraryPlayer>,
) {
    let db = Rc::new(db::Db::open_default().expect("db"));
    let folder = Rc::new(RefCell::new(start));
    let source = Rc::new(RefCell::new(Source::Folder(folder.borrow().clone())));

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

    let feedback: ops::Feedback = {
        let toasts = toasts.downgrade();
        Rc::new(move |message| {
            if let Some(toasts) = toasts.upgrade() {
                let toast = adw::Toast::new(message);
                toast.set_use_markup(false);
                toasts.add_toast(toast);
            }
        })
    };

    // The grid needs the menu callback before its model and the refresh callback exist.
    let refresh_slot = Rc::new(RefCell::new(None::<Refresh>));
    let menus = Rc::new(ops::ItemMenu::default());
    let path_changed: ops::PathChanged = {
        let playback = playback.clone();
        Rc::new(move |old, destination, stamps| playback.path_changed(old, destination, stamps))
    };
    let on_menu: grid::MenuFn = {
        let (db, slot, menus, feedback) = (
            db.clone(),
            refresh_slot.clone(),
            menus.clone(),
            feedback.clone(),
        );
        Rc::new(move |anchor, path| {
            let refresh = slot.borrow().clone()?;
            ops::show_menu(
                anchor, path, db.clone(), refresh, feedback.clone(), path_changed.clone(), &menus,
            )
        })
    };
    let open_video: grid::VideoFn = {
        let (window, db, feedback) = (window.downgrade(), db.clone(), feedback.clone());
        Rc::new(move |grid, path| {
            if let Some(window) = window.upgrade() {
                playback.open(&window, grid, db.clone(), feedback.clone(), path);
            }
        })
    };
    let grid = grid::build(on_menu.clone(), open_video, feedback.clone());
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
    toolbar.set_content(Some(&stack));
    let content = adw::NavigationPage::new(&toolbar, &source.borrow().title());
    split.set_content(Some(&content));
    split.set_show_content(true);
    let condition = adw::BreakpointCondition::parse("max-width: 680sp").expect("breakpoint condition");
    let breakpoint = adw::Breakpoint::new(condition);
    breakpoint.add_setter(&split, "collapsed", Some(&true.to_value()));
    window.add_breakpoint(breakpoint);

    let status_action = Rc::new(Cell::new(None::<StatusAction>));
    let refresh: Refresh = {
        let (db, source, status_action) = (db.clone(), source.clone(), status_action.clone());
        let (content, stack, status, status_button, dropdown) = (
            content.downgrade(),
            stack.downgrade(),
            status.downgrade(),
            status_button.downgrade(),
            dropdown.downgrade(),
        );
        let (model, selection) = (grid.model.downgrade(), grid.selection.downgrade());
        let clear_durations = grid.clear_durations.clone();
        Rc::new(move || {
            let (
                Some(content),
                Some(stack),
                Some(status),
                Some(status_button),
                Some(dropdown),
                Some(model),
                Some(selection),
            ) = (
                content.upgrade(),
                stack.upgrade(),
                status.upgrade(),
                status_button.upgrade(),
                dropdown.upgrade(),
                model.upgrade(),
                selection.upgrade(),
            ) else {
                return;
            };

            let active = source.borrow().clone();
            let title = active.title();
            content.set_title(&title);
            let filter = match dropdown.selected() {
                1 => Some(scan::Kind::Image),
                2 => Some(scan::Kind::Video),
                _ => None,
            };
            let mut visible = Vec::new();
            let message = match active.paths(&db) {
                Err(error) => {
                    eprintln!("Could not load collection {title}: {error}");
                    Some(Status::query_error())
                }
                Ok(paths) if paths.is_empty() => Some(active.empty_status()),
                Ok(paths) => {
                    visible.extend(paths.into_iter().filter_map(|path| {
                        filter
                            .map_or(true, |kind| scan::kind_of(&path) == Some(kind))
                            .then(|| path.to_string_lossy().into_owned())
                    }));
                    filter.filter(|_| visible.is_empty()).map(Status::filtered)
                }
            };

            menus.close();
            selection.set_selected(gtk::INVALID_LIST_POSITION);
            clear_durations();
            let paths: Vec<_> = visible.iter().map(String::as_str).collect();
            model.splice(0, model.n_items(), &paths);
            if let Some(message) = message {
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
                status_action.set(message.action);
                if let Some(action) = message.action {
                    status_button.set_label(match action {
                        StatusAction::Open => "Open Folder",
                        StatusAction::ShowAll => "Show All",
                        StatusAction::Retry => "Retry",
                    });
                }
                status_button.set_visible(message.action.is_some());
                stack.set_visible_child_name("status");
            } else {
                status_action.set(None);
                stack.set_visible_child_name("grid");
            }
        })
    };

    let rows = Rc::new(RefCell::new(SourceRows::new()));
    let new_album = new_album_row(db.clone(), refresh_slot.clone(), feedback.clone());
    sidebar.append(&new_album);
    let refresh_all: Refresh = {
        let (sidebar, new_album) = (sidebar.downgrade(), new_album.downgrade());
        let (db, folder, source, rows, refresh) =
            (db.clone(), folder.clone(), source.clone(), rows.clone(), refresh.clone());
        Rc::new(move || {
            if let (Some(sidebar), Some(new_album)) = (sidebar.upgrade(), new_album.upgrade()) {
                let directory = folder.borrow().clone();
                let mut active = source.borrow().clone();
                rows.borrow_mut().clear();
                let (rebuilt, tags_loaded) = rebuild_sidebar(&sidebar, &new_album, &db, &directory);
                if tags_loaded
                    && matches!(&active, Source::Tag(_))
                    && !rebuilt.iter().any(|(_, candidate)| *candidate == active)
                {
                    active = Source::Folder(directory);
                    *source.borrow_mut() = active.clone();
                }
                let selected = rebuilt
                    .iter()
                    .find(|(_, candidate)| *candidate == active)
                    .and_then(|(row, _)| row.upgrade());
                *rows.borrow_mut() = rebuilt;
                sidebar.select_row(selected.as_ref());
            }
            refresh();
        })
    };
    *refresh_slot.borrow_mut() = Some(refresh_all.clone());

    {
        let (source, refresh) = (source.clone(), refresh.clone());
        sidebar.connect_row_selected(move |_, row| {
            let Some(row) = row else {
                return;
            };
            let selected = rows.borrow().iter().find_map(|(candidate, source)| {
                (candidate.upgrade().as_ref() == Some(row)).then(|| source.clone())
            });
            if let Some(selected) = selected {
                if *source.borrow() != selected {
                    *source.borrow_mut() = selected;
                    refresh();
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
        let (split, refresh_all) = (split.downgrade(), refresh_all.clone());
        open.connect_clicked(move |button| {
            let window = button.root().and_downcast::<gtk::Window>();
            let (split, folder, source, refresh, feedback) = (
                split.clone(),
                folder.clone(),
                source.clone(),
                refresh_all.clone(),
                feedback.clone(),
            );
            gtk::FileDialog::new().select_folder(
                window.as_ref(),
                gio::Cancellable::NONE,
                move |result| {
                    if let Some(dir) = ops::local_folder(result, &feedback) {
                        *folder.borrow_mut() = dir.clone();
                        *source.borrow_mut() = Source::Folder(dir);
                        refresh();
                        if let Some(split) = split.upgrade() {
                            split.set_show_content(true);
                        }
                    }
                },
            );
        });
    }
    {
        let refresh = refresh.clone();
        dropdown.connect_selected_notify(move |_| refresh());
    }
    {
        let (open, dropdown) = (open.downgrade(), dropdown.downgrade());
        status_button.connect_clicked(move |_| match status_action.get() {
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
            Some(StatusAction::Retry) => refresh(),
            None => {}
        });
    }

    connect_item_actions(&grid, &item_actions, on_menu);
    refresh_all();
    window.present();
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
    db: &db::Db,
    folder: &Path,
) -> (SourceRows, bool) {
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
                let full_path = std::env::current_dir().map_or_else(
                    |_| path.clone(),
                    |cwd| cwd.join(path),
                );
                row.set_tooltip_text(Some(&full_path.to_string_lossy()));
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

    add_row("Folder", None, true);
    add_row(&folder_name(folder), Some(Source::Folder(folder.to_owned())), true);
    add_row("Albums", None, true);
    match db.albums() {
        Ok(albums) => {
            for name in albums {
                add_row(&name, Some(Source::Album(name.clone())), true);
            }
        }
        Err(error) => eprintln!("Could not list albums: {error}"),
    }
    add_row("Tags", None, false);
    let tags_loaded = match db.tags() {
        Ok(tags) => {
            for name in tags {
                add_row(&name, Some(Source::Tag(name.clone())), false);
            }
            true
        }
        Err(error) => {
            eprintln!("Could not list tags: {error}");
            false
        }
    };
    (rows, tags_loaded)
}

fn new_album_row(
    db: Rc<db::Db>,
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
        match db.create_album(name) {
            Ok(()) => {
                entry.set_text("");
                if let Some(popover) = weak.upgrade() {
                    popover.popdown();
                }
                let refresh = refresh_slot.borrow().clone();
                if let Some(refresh) = refresh {
                    refresh();
                }
            }
            Err(error) => {
                eprintln!("Could not create album {name}: {error}");
                feedback("Could not create the album");
            }
        }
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
