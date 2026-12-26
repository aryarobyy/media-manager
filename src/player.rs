use std::{
    cell::{Cell, RefCell},
    cmp::Reverse,
    collections::{hash_map::DefaultHasher, BinaryHeap, VecDeque},
    ffi::{CStr, CString, OsStr},
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use adw::prelude::*;
use glib::{Uri, UriFlags};
use gtk::{gdk, gio};

use crate::{
    activity::{self, Activity, Controls},
    db::{Db, FileStamp, RecentPlay},
    mpv::{self, cstr, EndReason, Event, Mpv, Property},
    ops::Feedback,
};

const RESUME_TIMEOUT: Duration = Duration::from_secs(3);
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(10);
const OVERLAY_TIMEOUT: Duration = Duration::from_secs(2);
const SPEED_STEP: f64 = 0.1;
const MIN_SPEED: f64 = 0.1;
const MAX_SPEED: f64 = 100.0;
const PREVIEW_REFINE_DELAY: Duration = Duration::from_millis(180);
const PREVIEW_BUCKET_SECONDS: u64 = 2;
const PREVIEW_DECODE_TIMEOUT: Duration = Duration::from_secs(5);
const PREVIEW_CACHE_FRAMES: usize = 12;
const PREVIEW_WIDTH: i32 = 160;
const PREVIEW_HEIGHT: i32 = 90;
const PREVIEW_JPEG_BYTES: u64 = 64 * 1024;
const PREVIEW_DISK_FRAMES: usize = 1024;

const PLAYBACK_ACTIONS: &[(&str, &[&CStr])] = &[
    ("pause", &[cstr!("set"), cstr!("pause"), cstr!("yes")]),
    ("frame-backward", &[cstr!("frame-back-step")]),
    ("frame-forward", &[cstr!("frame-step")]),
    ("chapter-previous", &[cstr!("add"), cstr!("chapter"), cstr!("-1")]),
    ("chapter-next", &[cstr!("add"), cstr!("chapter"), cstr!("1")]),
    ("audio-previous", &[cstr!("cycle"), cstr!("aid"), cstr!("down")]),
    ("audio-next", &[cstr!("cycle"), cstr!("aid"), cstr!("up")]),
    ("subtitle-toggle", &[cstr!("cycle"), cstr!("sub-visibility")]),
    ("subtitle-previous", &[cstr!("cycle"), cstr!("sid"), cstr!("down")]),
    ("subtitle-next", &[cstr!("cycle"), cstr!("sid"), cstr!("up")]),
    ("subtitle-seek-backward", &[cstr!("sub-seek"), cstr!("-1")]),
    ("subtitle-seek-forward", &[cstr!("sub-seek"), cstr!("1")]),
    ("subtitle-earlier", &[cstr!("add"), cstr!("sub-delay"), cstr!("-0.1")]),
    ("subtitle-later", &[cstr!("add"), cstr!("sub-delay"), cstr!("0.1")]),
    ("subtitle-up", &[cstr!("add"), cstr!("sub-pos"), cstr!("-1")]),
    ("subtitle-down", &[cstr!("add"), cstr!("sub-pos"), cstr!("1")]),
    ("subtitle-larger", &[cstr!("add"), cstr!("sub-scale"), cstr!("0.1")]),
    ("subtitle-smaller", &[cstr!("add"), cstr!("sub-scale"), cstr!("-0.1")]),
    ("screenshot", &[cstr!("screenshot")]),
    ("ab-loop", &[cstr!("ab-loop")]),
    ("deinterlace", &[cstr!("cycle"), cstr!("deinterlace")]),
    ("pan-left", &[cstr!("add"), cstr!("video-pan-x"), cstr!("-0.01")]),
    ("pan-right", &[cstr!("add"), cstr!("video-pan-x"), cstr!("0.01")]),
    ("pan-up", &[cstr!("add"), cstr!("video-pan-y"), cstr!("-0.01")]),
    ("pan-down", &[cstr!("add"), cstr!("video-pan-y"), cstr!("0.01")]),
    ("rotate-clockwise", &[
        cstr!("cycle-values"), cstr!("video-rotate"),
        cstr!("0"), cstr!("90"), cstr!("180"), cstr!("270"),
    ]),
    ("rotate-counterclockwise", &[
        cstr!("cycle-values"), cstr!("!reverse"), cstr!("video-rotate"),
        cstr!("0"), cstr!("90"), cstr!("180"), cstr!("270"),
    ]),
    ("contrast-up", &[cstr!("add"), cstr!("contrast"), cstr!("1")]),
    ("contrast-down", &[cstr!("add"), cstr!("contrast"), cstr!("-1")]),
    ("contrast-reset", &[cstr!("set"), cstr!("contrast"), cstr!("0")]),
    ("brightness-up", &[cstr!("add"), cstr!("brightness"), cstr!("1")]),
    ("brightness-down", &[cstr!("add"), cstr!("brightness"), cstr!("-1")]),
    ("brightness-reset", &[cstr!("set"), cstr!("brightness"), cstr!("0")]),
    ("gamma-up", &[cstr!("add"), cstr!("gamma"), cstr!("1")]),
    ("gamma-down", &[cstr!("add"), cstr!("gamma"), cstr!("-1")]),
    ("gamma-reset", &[cstr!("set"), cstr!("gamma"), cstr!("0")]),
    ("saturation-up", &[cstr!("add"), cstr!("saturation"), cstr!("1")]),
    ("saturation-down", &[cstr!("add"), cstr!("saturation"), cstr!("-1")]),
    ("saturation-reset", &[cstr!("set"), cstr!("saturation"), cstr!("0")]),
    ("zoom-in", &[cstr!("add"), cstr!("video-zoom"), cstr!("0.1")]),
    ("zoom-out", &[cstr!("add"), cstr!("video-zoom"), cstr!("-0.1")]),
    ("zoom-reset", &[cstr!("set"), cstr!("video-zoom"), cstr!("0")]),
];

fn player_menu(items: &[(&str, &str)]) -> gio::Menu {
    let menu = gio::Menu::new();
    for (label, action) in items {
        menu.append(Some(label), Some(&format!("player.{action}")));
    }
    menu
}

fn context_menu(speed: &gio::Menu) -> gtk::PopoverMenu {
    let menu = player_menu(&[
        ("Play/Pause (Space / Backspace)", "play-pause"),
        ("Next (Shift+.)", "next"),
        ("Previous (Shift+,)", "previous"),
    ]);
    menu.append_submenu(Some("Playback speed"), speed);
    menu.append_section(None, &player_menu(&[
        ("Open file (Ctrl+O)", "open-file"),
        ("Open URL (Ctrl+Shift+O)", "open-url"),
    ]));

    let video = player_menu(&[
        ("Deinterlace (D)", "deinterlace"),
        ("Zoom in (Ctrl++)", "zoom-in"),
        ("Zoom out (Ctrl+-)", "zoom-out"),
        ("Reset zoom (Ctrl+0)", "zoom-reset"),
        ("Screenshot (S)", "screenshot"),
        ("Rotate clockwise (Ctrl+R)", "rotate-clockwise"),
        ("Rotate counterclockwise (Ctrl+E)", "rotate-counterclockwise"),
        ("Pan left (Ctrl+Alt+←)", "pan-left"),
        ("Pan right (Ctrl+Alt+→)", "pan-right"),
        ("Pan up (Ctrl+Alt+↑)", "pan-up"),
        ("Pan down (Ctrl+Alt+↓)", "pan-down"),
    ]);
    video.append_submenu(Some("Adjustments"), &player_menu(&[
        ("Increase contrast (1)", "contrast-up"),
        ("Decrease contrast (2)", "contrast-down"),
        ("Reset contrast (Ctrl+1)", "contrast-reset"),
        ("Increase brightness (3)", "brightness-up"),
        ("Decrease brightness (4)", "brightness-down"),
        ("Reset brightness (Ctrl+3)", "brightness-reset"),
        ("Increase gamma (5)", "gamma-up"),
        ("Decrease gamma (6)", "gamma-down"),
        ("Reset gamma (Ctrl+5)", "gamma-reset"),
        ("Increase saturation (7)", "saturation-up"),
        ("Decrease saturation (8)", "saturation-down"),
        ("Reset saturation (Ctrl+7)", "saturation-reset"),
    ]));
    let tracks = gio::Menu::new();
    tracks.append_submenu(Some("Video"), &video);
    tracks.append_submenu(Some("Audio"), &player_menu(&[
        ("Mute (M)", "mute"),
        ("Volume up (9)", "volume-up"),
        ("Volume down (0)", "volume-down"),
        ("Next track (Shift+3)", "audio-next"),
        ("Previous track (Shift+2)", "audio-previous"),
    ]));
    tracks.append_submenu(Some("Subtitles"), &player_menu(&[
        ("Add external subtitle (Alt+S)", "subtitle-add"),
        ("Larger (Ctrl+Z)", "subtitle-larger"),
        ("Smaller (Ctrl+X)", "subtitle-smaller"),
        ("Move up (R)", "subtitle-up"),
        ("Move down (Shift+R)", "subtitle-down"),
        ("Earlier (Z)", "subtitle-earlier"),
        ("Later (Shift+Z)", "subtitle-later"),
        ("Toggle subtitles (Ctrl+S)", "subtitle-toggle"),
        ("Next track (J)", "subtitle-next"),
        ("Previous track (Shift+J)", "subtitle-previous"),
    ]));
    menu.append_section(None, &tracks);
    gtk::PopoverMenu::from_model(Some(&menu))
}

#[derive(Clone, PartialEq, Eq)]
struct StreamUrl {
    address: String,
    host: String,
}

impl StreamUrl {
    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.chars().any(|ch| ch.is_control() || ch.is_whitespace() || ch == '\\') {
            return None;
        }
        let (_, location) = text.split_once("://")?;
        let uri = Uri::parse(text, UriFlags::ENCODED).ok()?;
        let scheme = uri.scheme();
        if !matches!(scheme.as_str(), "http" | "https") {
            return None;
        }
        let host = uri.host().filter(|host| !host.is_empty())?.to_string();
        // Retain the exact path and query for signed URLs.
        Some(Self { address: format!("{scheme}://{location}"), host })
    }
}

fn prompt_stream_url(parent: &impl IsA<gtk::Widget>, open: impl Fn(StreamUrl) + 'static) {
    let dialog = adw::AlertDialog::new(
        Some("Buka URL Video"),
        Some("Masukkan tautan langsung HTTP atau HTTPS ke video atau stream HLS."),
    );
    let entry = gtk::Entry::builder()
        .placeholder_text("https://…")
        .input_purpose(gtk::InputPurpose::Url)
        .activates_default(true)
        .build();
    entry.update_property(&[gtk::accessible::Property::Label("URL Video")]);
    dialog.set_extra_child(Some(&entry));
    dialog.add_response("cancel", "Batal");
    dialog.add_response("open", "Buka");
    dialog.set_response_appearance("open", adw::ResponseAppearance::Suggested);
    dialog.set_response_enabled("open", false);
    dialog.set_default_response(Some("open"));
    dialog.set_close_response("cancel");
    let weak_dialog = dialog.downgrade();
    entry.connect_changed(move |entry| {
        if let Some(dialog) = weak_dialog.upgrade() {
            dialog.set_response_enabled("open", StreamUrl::parse(&entry.text()).is_some());
        }
    });
    dialog.connect_response(Some("open"), move |_, _| {
        if let Some(url) = StreamUrl::parse(&entry.text()) {
            open(url);
        }
    });
    dialog.present(Some(parent));
}

#[derive(Clone, PartialEq, Eq)]
enum MediaSource {
    File(PathBuf),
    Stream(StreamUrl),
}

impl MediaSource {
    fn local_path(&self) -> Option<&Path> {
        match self {
            Self::File(path) => Some(path),
            Self::Stream(_) => None,
        }
    }

    fn is_stream(&self) -> bool {
        matches!(self, Self::Stream(_))
    }

    fn title(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::File(path) => video_name(path),
            Self::Stream(url) => (&url.host[..]).into(),
        }
    }
}

#[derive(Default)]
pub struct LibraryPlayer {
    window: glib::WeakRef<adw::Window>,
    player: RefCell<Weak<Player>>,
}

impl LibraryPlayer {
    pub fn open(
        &self,
        parent: &adw::ApplicationWindow,
        grid: &gtk::GridView,
        db: Rc<Db>,
        feedback: Feedback,
        activity: &Rc<Activity>,
        paths: Vec<PathBuf>,
        path: PathBuf,
        recent: bool,
    ) {
        self.show(parent, grid, db, feedback, activity, |player| {
            player.open_paths(paths, path, recent);
        });
    }

    pub fn open_url_prompt(
        self: &Rc<Self>,
        parent: &adw::ApplicationWindow,
        grid: &gtk::GridView,
        db: Rc<Db>,
        feedback: Feedback,
        activity: &Rc<Activity>,
    ) {
        let playback = Rc::downgrade(self);
        let weak_parent = parent.downgrade();
        let weak_grid = grid.downgrade();
        let activity = activity.clone();
        prompt_stream_url(parent, move |url| {
            if let (Some(playback), Some(parent), Some(grid)) =
                (playback.upgrade(), weak_parent.upgrade(), weak_grid.upgrade())
            {
                playback.show(&parent, &grid, db.clone(), feedback.clone(), &activity, |player| {
                    player.open_stream(url);
                });
            }
        });
    }

    fn show(
        &self,
        parent: &adw::ApplicationWindow,
        grid: &gtk::GridView,
        db: Rc<Db>,
        feedback: Feedback,
        activity: &Rc<Activity>,
        open: impl FnOnce(&Player),
    ) {
        let current = self.player.borrow().upgrade().filter(|player| !player.closed.get());
        if let (Some(window), Some(player)) = (self.window.upgrade(), current) {
            open(&player);
            window.present();
            return;
        }
        let Some(app) = parent.application() else {
            feedback("Could not open the video player");
            return;
        };
        let window = adw::Window::builder()
            .application(&app)
            .default_width(900)
            .default_height(560)
            .width_request(360)
            .height_request(240)
            .build();
        // The library stays hidden when a file was opened from outside the app.
        if parent.is_visible() {
            window.set_transient_for(Some(parent));
            window.set_destroy_with_parent(true);
        }
        let player = Player::new(&window, db, feedback, activity);
        let weak_grid = grid.downgrade();
        window.connect_close_request({
            let player = player.clone();
            move |_| {
                player.closed.set(true);
                player.release();
                // Detach while the window is alive; GTK reports criticals if this waits for Drop.
                player.context_menu.unparent();
                if let Some(grid) = weak_grid.upgrade() {
                    grid.grab_focus();
                }
                glib::Propagation::Proceed
            }
        });
        self.window.set(Some(&window));
        self.player.replace(Rc::downgrade(&player));
        open(&player);
        window.present();
        player.area.grab_focus();
    }

    pub fn close(&self) {
        if let Some(window) = self.window.upgrade() {
            self.window.set(None);
            window.close();
        }
    }

    pub fn path_changed(
        &self,
        old: &Path,
        destination: Option<&Path>,
        stamps: Option<(FileStamp, FileStamp)>,
    ) {
        let Some(player) = self.player.borrow().upgrade() else { return };
        let mut state = player.state.borrow_mut();
        if state.next.as_ref().and_then(MediaSource::local_path) == Some(old) {
            state.next = destination.map(|path| MediaSource::File(path.to_path_buf()));
        }
        let playlist_index = state.playlist.iter().position(|path| path.as_path() == old);
        if let Some(index) = playlist_index {
            if let Some(path) = destination {
                state.playlist[index] = path.to_path_buf();
            } else {
                state.playlist.remove(index);
                if state.current == Some(index) {
                    state.removed_current = Some(index);
                } else if let Some(gap) = state.removed_current.as_mut() {
                    if index < *gap {
                        *gap -= 1;
                    }
                }
                state.current = state.current.and_then(|current| match current.cmp(&index) {
                    std::cmp::Ordering::Less => Some(current),
                    std::cmp::Ordering::Equal => None,
                    std::cmp::Ordering::Greater => Some(current - 1),
                });
            }
        }
        let mut media_changed = false;
        if let Some(media) = state.media.as_mut().filter(|media| media.source.local_path() == Some(old)) {
            media_changed = true;
            if let Some(path) = destination {
                media.source = MediaSource::File(path.to_path_buf());
                media.stamp = stamps.filter(|(before, _)| Some(*before) == media.stamp)
                    .map(|(_, after)| after);
                media.recent_saved = None;
                player.set_title(&video_name(path));
            } else {
                media.trashed = true;
                media.stamp = None;
            }
        }
        drop(state);
        if playlist_index.is_some() {
            player.refresh_playlist();
        }
        if media_changed {
            player.preview.reset();
            player.item_controls.bind(destination.map(Path::to_path_buf));
        }
    }
}

struct Media {
    source: MediaSource,
    stamp: Option<FileStamp>,
    load_id: u64,
    entry: Option<i64>,
    loaded: Option<Instant>,
    started: bool,
    ready: bool,
    ended: bool,
    trashed: bool,
    stop_pending: bool,
    resume: Option<f64>,
    resume_from_recent: bool,
    time: Option<f64>,
    duration: Option<f64>,
    seekable: Option<bool>,
    has_subtitle: bool,
    chapter: i64,
    chapters: i64,
    buffering: bool,
    seek: Option<Seek>,
    last_saved: Option<i64>,
    last_checkpoint: Instant,
    last_observed_time: Option<f64>,
    last_observed_duration: Option<f64>,
    recent_saved: Option<(i64, i64)>,
}

impl Media {
    fn can_reopen(&self) -> bool {
        self.ended && !self.trashed && (self.ready || self.source.is_stream())
    }
}

struct Seek {
    id: u64,
    target: f64,
    deadline: Instant,
    resume: bool,
    replied: bool,
    seeking: bool,
    restarted: bool,
    observed_position: bool,
}

struct State {
    playlist: Vec<PathBuf>,
    current: Option<usize>,
    removed_current: Option<usize>,
    next: Option<MediaSource>,
    media: Option<Media>,
    paused: bool,
    volume: f64,
    muted: bool,
    speed: f64,
    pending_speed: Option<(u64, f64)>,
}

impl State {
    fn requested_speed(&self) -> f64 {
        self.pending_speed.map_or(self.speed, |(_, speed)| speed)
    }

    fn neighbor(&self, forward: bool) -> Option<&PathBuf> {
        let index = match (self.current, forward) {
            (Some(index), true) => index + 1,
            (Some(index), false) => index.checked_sub(1)?,
            (None, true) => self.removed_current.unwrap_or(0),
            (None, false) => self.removed_current?.checked_sub(1)?,
        };
        self.playlist.get(index)
    }
}

struct Player {
    window: glib::WeakRef<adw::Window>,
    db: Rc<Db>,
    feedback: Feedback,
    activity: Rc<Activity>,
    recent_playlist: Cell<bool>,
    engine: RefCell<Option<Mpv>>,
    state: RefCell<State>,
    id: Cell<u64>,
    closed: Cell<bool>,
    timer: RefCell<Option<glib::SourceId>>,
    syncing: Cell<bool>,
    scrub: Cell<Option<u64>>,
    seek_pointer_x: Cell<Option<f64>>,
    preview: SeekPreview,
    volume_drag: Cell<bool>,
    last_interaction: Cell<Instant>,
    area: gtk::GLArea,
    header: adw::HeaderBar,
    header_visible: Cell<bool>,
    context_menu: gtk::PopoverMenu,
    status: gtk::Label,
    content: gtk::Box,
    revealer: gtk::Revealer,
    panel: gtk::Box,
    seek: gtk::Scale,
    time: gtk::Label,
    play: gtk::Button,
    previous: gtk::Button,
    next: gtk::Button,
    playlist_toggle: gtk::ToggleButton,
    playlist_panel: gtk::Revealer,
    playlist_view: gtk::ListView,
    playlist_selection: gtk::SingleSelection,
    playlist_names: gtk::StringList,
    mute: gtk::Button,
    volume: gtk::Scale,
    speed: gtk::MenuButton,
    fullscreen: gtk::Button,
    item_controls: Rc<Controls>,
}

impl Player {
    fn new(window: &adw::Window, db: Rc<Db>, feedback: Feedback, activity: &Rc<Activity>) -> Rc<Self> {
        let header = adw::HeaderBar::new();
        let title = adw::WindowTitle::new("", "");
        window.bind_property("title", &title, "title").sync_create().build();
        header.set_title_widget(Some(&title));

        let area = gtk::GLArea::new();
        // GTK 4.14 can attach a different texture on each snapshot. Paint
        // every snapshot, including GTK redraws between mpv frame callbacks.
        area.set_auto_render(true);
        area.set_allowed_apis(gdk::GLAPI::GL);
        area.set_required_version(3, 3);
        area.set_hexpand(true);
        area.set_vexpand(true);
        area.set_focusable(true);

        let surface = gtk::Overlay::new();
        surface.add_css_class("player-surface");
        surface.set_child(Some(&area));

        let status = gtk::Label::new(None);
        status.set_halign(gtk::Align::Center);
        status.set_valign(gtk::Align::Center);
        status.set_margin_start(16);
        status.set_margin_end(16);
        status.set_wrap(true);
        status.set_can_target(false);
        status.add_css_class("player-status");
        surface.add_overlay(&status);
        surface.set_clip_overlay(&status, true);

        let seek = scale(1.0, "Seek");
        // The timeline uses its own preview popover for pointer feedback.
        seek.set_has_tooltip(false);
        let preview = SeekPreview::new(&seek);
        let time = gtk::Label::new(Some("0:00 / 0:00"));
        time.add_css_class("numeric");
        let play = gtk::Button::new();
        let previous = gtk::Button::new();
        button_label(&previous, "media-skip-backward-symbolic", "Previous video (Shift+,)");
        let next = gtk::Button::new();
        button_label(&next, "media-skip-forward-symbolic", "Next video (Shift+. or N)");
        let playlist_toggle = gtk::ToggleButton::builder()
            .icon_name("view-list-symbolic")
            .tooltip_text("Playlist (P)")
            .build();
        playlist_toggle.update_property(&[gtk::accessible::Property::Label("Playlist (P)")]);
        let mute = gtk::Button::new();
        let volume = scale(100.0, "Volume");
        volume.set_size_request(80, -1);
        volume.set_value(100.0);
        let speed = gtk::MenuButton::new();
        speed.set_tooltip_text(Some("Playback speed ([ / ])"));
        let speed_menu = player_menu(&[
            ("Faster (])", "speed-up"),
            ("Slower ([)", "speed-down"),
            ("Normal speed", "speed-reset"),
        ]);
        let context_menu = context_menu(&speed_menu);
        context_menu.set_parent(&area);
        speed.set_menu_model(Some(&speed_menu));
        let fullscreen = gtk::Button::new();
        button_label(&fullscreen, "view-fullscreen-symbolic", "Fullscreen (F)");

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.append(&previous);
        row.append(&play);
        row.append(&next);
        row.append(&time);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        row.append(&spacer);
        row.append(&mute);
        row.append(&volume);
        row.append(&speed);
        row.append(&playlist_toggle);
        row.append(&fullscreen);
        let panel = gtk::Box::new(gtk::Orientation::Vertical, 4);
        panel.add_css_class("player-controls");
        let item_controls = Controls::new(activity, false);
        let timeline_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        seek.set_hexpand(true);
        timeline_row.append(&seek);
        timeline_row.append(&item_controls.widget);
        panel.append(&timeline_row);
        panel.append(&row);
        let revealer = gtk::Revealer::new();
        revealer.set_valign(gtk::Align::End);
        revealer.set_transition_type(gtk::RevealerTransitionType::SlideUp);
        revealer.set_reveal_child(true);
        revealer.set_child(Some(&panel));
        surface.add_overlay(&revealer);
        surface.set_measure_overlay(&revealer, true);

        let playlist_names = gtk::StringList::new(&[]);
        let playlist_selection = gtk::SingleSelection::new(Some(playlist_names.clone()));
        playlist_selection.set_autoselect(false);
        playlist_selection.set_can_unselect(true);
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            // Activation changes playback; moving list focus alone doesn't change the highlight.
            item.set_selectable(false);
            let title = gtk::Label::builder()
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .margin_start(8)
                .margin_end(8)
                .margin_top(6)
                .margin_bottom(6)
                .build();
            item.set_child(Some(&title));
        });
        factory.connect_bind(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            let Some(name) = item.item().and_downcast::<gtk::StringObject>() else { return };
            let Some(title) = item.child().and_downcast::<gtk::Label>() else { return };
            title.set_label(&name.string());
            title.set_tooltip_text(Some(&name.string()));
        });
        let playlist_view = gtk::ListView::new(Some(playlist_selection.clone()), Some(factory));
        playlist_view.set_single_click_activate(true);
        playlist_view.update_property(&[gtk::accessible::Property::Label("Playlist")]);
        let playlist_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .width_request(260)
            .child(&playlist_view)
            .build();
        let playlist_panel = gtk::Revealer::builder()
            .hexpand(false)
            .transition_type(gtk::RevealerTransitionType::SlideLeft)
            .child(&playlist_scroll)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        content.append(&surface);
        content.append(&playlist_panel);

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&content));
        window.set_content(Some(&toolbar));

        let player = Rc::new(Self {
            window: window.downgrade(), db, feedback,
            activity: activity.clone(),
            recent_playlist: Cell::new(false),
            engine: RefCell::new(None),
            state: RefCell::new(State {
                playlist: Vec::new(), current: None, removed_current: None, next: None, media: None,
                paused: true, volume: 100.0, muted: false, speed: 1.0, pending_speed: None,
            }),
            id: Cell::new(0),
            closed: Cell::new(false),
            timer: RefCell::new(None),
            syncing: Cell::new(false),
            scrub: Cell::new(None),
            seek_pointer_x: Cell::new(None),
            preview,
            volume_drag: Cell::new(false),
            last_interaction: Cell::new(Instant::now()),
            header_visible: Cell::new(true), context_menu,
            area, header, status, content, revealer, panel, seek, time, play, previous, next,
            playlist_toggle, playlist_panel, playlist_view: playlist_view.clone(),
            playlist_selection, playlist_names, mute, volume, speed, fullscreen, item_controls,
        });
        let weak = Rc::downgrade(&player);
        playlist_view.connect_activate(move |_, index| {
            if let Some(player) = weak.upgrade() {
                let path = player.state.borrow().playlist.get(index as usize).cloned();
                if let Some(path) = path {
                    player.request(path);
                }
            }
        });
        player.connect(window);
        player.sync_controls();
        player
    }

    fn connect(self: &Rc<Self>, window: &adw::Window) {
        let weak = Rc::downgrade(self);
        self.area.connect_realize(move |_| {
            if let Some(player) = weak.upgrade() {
                player.realize();
            }
        });
        let weak = Rc::downgrade(self);
        self.area.connect_unrealize(move |_| {
            if let Some(player) = weak.upgrade() {
                player.release();
            }
        });
        let weak = Rc::downgrade(self);
        self.area.connect_render(move |area, _| {
            if let Some(player) = weak.upgrade() {
                let result = player.engine.borrow().as_ref().map(|engine| {
                    let scale = area.scale_factor();
                    engine.draw(area.width() * scale, area.height() * scale)
                });
                if let Some(Err(error)) = result {
                    player.set_status(&format!("Could not render video: {error}"));
                }
            }
            glib::Propagation::Stop
        });
        self.area.connect_notify_local(Some("scale-factor"), |area, _| area.queue_render());

        let actions = gio::SimpleActionGroup::new();
        window.insert_action_group("player", Some(&actions));
        self.add_action(&actions, "play-pause", |p| p.play_pause());
        self.add_action(&actions, "seek-backward", |p| p.seek_relative(-5.0));
        self.add_action(&actions, "seek-forward", |p| p.seek_relative(5.0));
        self.add_action(&actions, "seek-backward-medium", |p| p.seek_relative(-15.0));
        self.add_action(&actions, "seek-forward-medium", |p| p.seek_relative(15.0));
        self.add_action(&actions, "seek-backward-long", |p| p.seek_relative(-30.0));
        self.add_action(&actions, "seek-forward-long", |p| p.seek_relative(30.0));
        self.add_action(&actions, "restart", |p| p.restart());
        self.add_action(&actions, "stop", |p| p.stop());
        self.add_action(&actions, "resume-position", |p| p.seek_to_resume());
        self.add_action(&actions, "speed-down", |p| p.step_speed(-SPEED_STEP));
        self.add_action(&actions, "speed-reset", |p| p.set_speed(1.0));
        self.add_action(&actions, "speed-up", |p| p.step_speed(SPEED_STEP));
        self.add_action(&actions, "volume-up", |p| p.change_volume(p.volume.value() + 5.0));
        self.add_action(&actions, "volume-down", |p| p.change_volume(p.volume.value() - 5.0));
        self.add_action(&actions, "mute", |p| p.command(&[cstr!("osd-msg"), cstr!("cycle"), cstr!("mute")]));
        self.add_action(&actions, "previous", |p| p.navigate(false));
        self.add_action(&actions, "next", |p| p.navigate(true));
        self.add_action(&actions, "playlist", |p| {
            if p.playlist_toggle.is_sensitive() {
                p.playlist_toggle.set_active(!p.playlist_toggle.is_active());
            }
        });
        self.add_action(&actions, "open-file", |p| p.choose_file(false));
        self.add_action(&actions, "subtitle-add", |p| p.choose_file(true));
        self.add_action(&actions, "open-url", |p| {
            let Some(window) = p.window.upgrade() else { return };
            let weak = Rc::downgrade(p);
            prompt_stream_url(&window, move |url| {
                if let Some(player) = weak.upgrade().filter(|player| !player.closed.get()) {
                    player.open_stream(url);
                }
            });
        });
        self.add_action(&actions, "quit", |p| {
            // The library's close handler closes the player and checkpoints playback.
            if let Some(window) = p.window.upgrade() {
                let main = window.transient_for().unwrap_or_else(|| window.upcast());
                // Closing now would destroy the window that is still handling this key.
                glib::idle_add_local_once(move || main.close());
            }
        });
        self.add_action(&actions, "header", |p| {
            p.header_visible.set(!p.header_visible.get());
            if let Some(window) = p.window.upgrade() {
                p.header.set_visible(p.header_visible.get() && !window.is_fullscreen());
            }
        });
        self.add_action(&actions, "context-menu", |p| {
            p.popup_menu(p.area.width() / 2, p.area.height() / 2);
        });
        self.add_action(&actions, "fullscreen", |p| p.toggle_fullscreen());
        self.add_action(&actions, "exit-fullscreen", |p| {
            if let Some(window) = p.window.upgrade() {
                window.unfullscreen();
            }
        });
        for &(name, command) in PLAYBACK_ACTIONS {
            let command: Vec<_> = std::iter::once(cstr!("osd-msg")).chain(command.iter().copied()).collect();
            self.add_action(&actions, name, move |p| p.media_command(&command));
        }
        self.play.set_action_name(Some("player.play-pause"));
        self.previous.set_action_name(Some("player.previous"));
        self.next.set_action_name(Some("player.next"));
        self.mute.set_action_name(Some("player.mute"));
        self.fullscreen.set_action_name(Some("player.fullscreen"));
        self.playlist_toggle.bind_property("active", &self.playlist_panel, "reveal-child")
            .sync_create()
            .build();

        let weak = Rc::downgrade(self);
        window.connect_notify_local(Some("fullscreened"), move |window, _| {
            if let Some(player) = weak.upgrade() {
                let full = window.is_fullscreen();
                player.header.set_visible(player.header_visible.get() && !full);
                let (icon, label) = if full {
                    ("view-restore-symbolic", "Exit fullscreen (Esc)")
                } else {
                    ("view-fullscreen-symbolic", "Fullscreen (F)")
                };
                button_label(&player.fullscreen, icon, label);
                player.reveal();
            }
        });

        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        let last = Cell::new((f64::NAN, f64::NAN));
        motion.connect_motion(move |_, x, y| {
            // Layout changes under a still pointer can also report motion.
            if last.replace((x, y)) == (x, y) {
                return;
            }
            if let Some(player) = weak.upgrade() {
                player.reveal();
            }
        });
        self.content.add_controller(motion);

        let video_click = gtk::GestureClick::new();
        video_click.set_button(0);
        let weak = Rc::downgrade(self);
        video_click.connect_pressed(move |gesture, count, _, _| {
            if let Some(player) = weak.upgrade() {
                player.area.grab_focus();
                player.reveal();
                match gesture.current_button() {
                    gdk::BUTTON_PRIMARY => {
                        // React on the first press; the second one undoes it and goes fullscreen.
                        player.play_pause();
                        if count % 2 == 0 {
                            player.toggle_fullscreen();
                        }
                    }
                    gdk::BUTTON_MIDDLE => { let _ = player.area.activate_action("player.mute", None); }
                    8 => player.seek_relative(-5.0),
                    9 => player.seek_relative(5.0),
                    _ => {}
                }
            }
        });
        // Open on release: the menu's grab would swallow it and leave the gesture stuck.
        let weak = Rc::downgrade(self);
        video_click.connect_released(move |gesture, _, x, y| {
            if let Some(player) = weak.upgrade().filter(|_| gesture.current_button() == gdk::BUTTON_SECONDARY) {
                player.popup_menu(x as i32, y as i32);
            }
        });
        self.area.add_controller(video_click);
        let weak = Rc::downgrade(self);
        self.context_menu.connect_closed(move |_| {
            if let Some(player) = weak.upgrade() {
                player.reveal();
            }
        });

        let scroll = gtk::EventControllerScroll::new(
            gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE,
        );
        let weak = Rc::downgrade(self);
        scroll.connect_scroll(move |_, _, y| {
            let Some(player) = weak.upgrade() else { return glib::Propagation::Proceed };
            if y != 0.0 && player.volume.is_sensitive() {
                player.change_volume(player.volume.value() - 5.0 * y.signum());
            }
            glib::Propagation::Stop
        });
        self.area.add_controller(scroll);

        let tab = gtk::EventControllerKey::new();
        tab.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        tab.connect_key_pressed(move |_, key, _, modifiers| {
            let Some(player) = weak.upgrade() else { return glib::Propagation::Proceed };
            // Scales also bind Page Up/Down. Keep chapter navigation available from controls.
            if player.context_menu.is_visible() {
                return glib::Propagation::Proceed;
            }
            if matches!(key, gdk::Key::Page_Up | gdk::Key::Page_Down | gdk::Key::Menu)
                || (matches!(key, gdk::Key::Left | gdk::Key::Right)
                    && modifiers.intersects(gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::CONTROL_MASK))
                || (key == gdk::Key::Escape && player.preview.is_visible())
            {
                return player.key(key, modifiers);
            }
            if matches!(key, gdk::Key::Tab | gdk::Key::ISO_Left_Tab) {
                if !player.revealer.reveals_child() {
                    player.reveal();
                    player.seek.grab_focus();
                    if !player.seek.has_focus() {
                        player.fullscreen.grab_focus();
                    }
                    return glib::Propagation::Stop;
                }
                player.reveal();
            }
            glib::Propagation::Proceed
        });
        window.add_controller(tab);

        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            weak.upgrade().map_or(glib::Propagation::Proceed, |player| player.key(key, modifiers))
        });
        window.add_controller(keys);
        let weak = Rc::downgrade(self);
        activity::connect_shortcuts(window, move |edit| {
            weak.upgrade().is_some_and(|player| {
                if matches!(edit, activity::Edit::Favorite) && player.item_controls.edit(edit) {
                    player.reveal();
                    true
                } else {
                    false
                }
            })
        });

        self.connect_scrub();
        self.connect_preview();
        let weak = Rc::downgrade(self);
        self.seek.connect_value_changed(move |scale| {
            if let Some(player) = weak.upgrade().filter(|p| !p.syncing.get()) {
                player.reveal();
                if player.scrub.get().is_some() {
                    player.show_time(scale.value());
                    player.preview_scrub_value();
                } else {
                    player.seek_to(scale.value());
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.volume.connect_value_changed(move |scale| {
            if let Some(player) = weak.upgrade().filter(|p| !p.syncing.get()) {
                player.change_volume(scale.value());
            }
        });
        let drag = gtk::GestureClick::new();
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        drag.connect_pressed(move |_, _, _, _| {
            if let Some(player) = weak.upgrade() {
                player.volume_drag.set(true);
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_end(move |_, _| {
            if let Some(player) = weak.upgrade() {
                player.volume_drag.set(false);
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_cancel(move |_, _| {
            if let Some(player) = weak.upgrade() {
                player.volume_drag.set(false);
            }
        });
        self.volume.add_controller(drag);
    }

    fn add_action(self: &Rc<Self>, group: &gio::SimpleActionGroup, name: &str, run: impl Fn(&Rc<Self>) + 'static) {
        let action = gio::SimpleAction::new(name, None);
        let weak = Rc::downgrade(self);
        action.connect_activate(move |_, _| {
            if let Some(player) = weak.upgrade() {
                player.reveal();
                run(&player);
            }
        });
        group.add_action(&action);
    }

    fn popup_menu(&self, x: i32, y: i32) {
        self.preview.dismiss();
        self.context_menu.set_pointing_to(Some(&gdk::Rectangle::new(x, y, 1, 1)));
        self.context_menu.popup();
    }

    fn choose_file(self: &Rc<Self>, subtitle: bool) {
        let Some(window) = self.window.upgrade() else { return };
        let filter = gtk::FileFilter::new();
        let session = if subtitle {
            let state = self.state.borrow();
            let Some(media) = state.media.as_ref().filter(|m| m.ready && !m.ended) else { return };
            filter.set_name(Some("Subtitles"));
            for suffix in ["srt", "ass", "ssa", "sub", "vtt"] {
                filter.add_suffix(suffix);
            }
            Some(media.load_id)
        } else {
            filter.set_name(Some("Videos"));
            filter.add_mime_type("video/*");
            None
        };
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::new();
        dialog.set_filters(Some(&filters));
        let weak = Rc::downgrade(self);
        dialog.open(Some(&window), gio::Cancellable::NONE, move |result| {
            let Some(player) = weak.upgrade().filter(|p| !p.closed.get()) else { return };
            let file = match result {
                Ok(file) => file,
                Err(error) => {
                    if !error.matches(gtk::DialogError::Dismissed) && !error.matches(gtk::DialogError::Cancelled) {
                        eprintln!("Could not select a file: {error}");
                        (player.feedback)("Could not select a file");
                    }
                    return;
                }
            };
            let Some(path) = file.path() else {
                (player.feedback)("Choose a local file");
                return;
            };
            if let Some(id) = session {
                if player.state.borrow().media.as_ref().is_some_and(|m| m.load_id == id) {
                    if let Ok(path) = CString::new(path.as_os_str().as_encoded_bytes()) {
                        player.media_command(&[cstr!("sub-add"), &path, cstr!("select")]);
                    }
                }
            } else {
                player.recent_playlist.set(false);
                player.state.borrow_mut().playlist = vec![path.clone()];
                player.refresh_playlist();
                player.request(path);
            }
            player.area.grab_focus();
        });
    }

    fn connect_scrub(self: &Rc<Self>) {
        let events = gtk::EventControllerLegacy::new();
        events.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        events.connect_event(move |_, event| {
            let Some(player) = weak.upgrade() else { return glib::Propagation::Proceed };
            let primary = event.downcast_ref::<gdk::ButtonEvent>()
                .is_some_and(|event| event.button() == gdk::BUTTON_PRIMARY);
            match event.event_type() {
                gdk::EventType::ButtonPress if primary => player.begin_scrub(),
                gdk::EventType::TouchBegin => player.begin_scrub(),
                gdk::EventType::ButtonRelease if primary => player.finish_scrub(),
                gdk::EventType::TouchEnd => player.finish_scrub(),
                gdk::EventType::TouchCancel => {
                    player.scrub.set(None);
                    player.preview.dismiss();
                    player.sync_controls();
                }
                _ => {}
            }
            glib::Propagation::Proceed
        });
        self.seek.add_controller(events);
    }

    fn begin_scrub(self: &Rc<Self>) {
        self.scrub.set(self.state.borrow().media.as_ref().map(|media| media.load_id));
        self.reveal();
        if !self.preview.is_visible() {
            self.preview_scrub_value();
        }
    }

    fn finish_scrub(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let session = self.scrub.get();
        // Let GtkScale process the final pointer value before committing it.
        glib::idle_add_local_once(move || {
            if let Some(player) = weak.upgrade().filter(|p| session.is_some() && p.scrub.get() == session) {
                player.scrub.set(None);
                if player.seek_pointer_x.get().is_none() {
                    player.preview.dismiss();
                }
                player.seek_to(player.seek.value());
                player.sync_controls();
            }
        });
    }

    fn connect_preview(self: &Rc<Self>) {
        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_enter(move |_, x, _| {
            if let Some(player) = weak.upgrade() {
                player.preview_pointer(x);
            }
        });
        let weak = Rc::downgrade(self);
        motion.connect_motion(move |_, x, _| {
            if let Some(player) = weak.upgrade() {
                player.preview_pointer(x);
            }
        });
        let weak = Rc::downgrade(self);
        motion.connect_leave(move |_| {
            if let Some(player) = weak.upgrade() {
                player.seek_pointer_x.set(None);
                if player.scrub.get().is_none() {
                    player.preview.dismiss();
                }
            }
        });
        self.seek.add_controller(motion);
    }

    fn preview_pointer(self: &Rc<Self>, x: f64) {
        self.seek_pointer_x.set(Some(x));
        if !self.seek.is_sensitive() {
            return;
        }
        if self.scrub.get().is_some() {
            self.show_preview(self.seek.value(), x);
            return;
        }
        let range = self.seek.range_rect();
        let width = f64::from(range.width());
        if width <= 0.0 {
            return;
        }
        let fraction = ((x - f64::from(range.x())) / width).clamp(0.0, 1.0);
        self.show_preview(self.timeline_fraction(fraction) * self.seek.adjustment().upper(), x);
    }

    fn preview_scrub_value(self: &Rc<Self>) {
        if !self.seek.is_sensitive() {
            return;
        }
        let position = self.seek.value();
        let range = self.seek.range_rect();
        let fraction = self.timeline_fraction(position / self.seek.adjustment().upper());
        let x = self.seek_pointer_x.get()
            .unwrap_or(f64::from(range.x()) + f64::from(range.width()) * fraction);
        self.show_preview(position, x);
    }

    fn timeline_fraction(&self, fraction: f64) -> f64 {
        let rtl = self.seek.is_flippable() && self.seek.direction() == gtk::TextDirection::Rtl;
        if self.seek.is_inverted() ^ rtl { 1.0 - fraction } else { fraction }
    }

    fn show_preview(self: &Rc<Self>, position: f64, x: f64) {
        let target = self.state.borrow().media.as_ref().and_then(|media| {
            if !media.ready || media.ended || media.trashed || media.source.is_stream()
                || media.seekable != Some(true)
            {
                return None;
            }
            // The final bucket must start before EOF, including exact multiples of two seconds.
            let seconds = position.min((media.duration? - 0.001).max(0.0)) as u64;
            Some(PreviewKey { session: media.load_id, bucket: seconds / PREVIEW_BUCKET_SECONDS })
        });
        let Some(target) = target else { return };
        let range = self.seek.range_rect();
        self.preview.time.set_label(&crate::format_time(position as u64));
        self.preview.popover.set_pointing_to(Some(&gdk::Rectangle::new(
            x.clamp(0.0, f64::from(self.seek.width().max(0))) as i32, range.y(), 1, 1,
        )));
        if !self.preview.is_visible() {
            self.preview.popover.popup();
        }
        self.reveal();
        if self.preview.request.replace(Some(target)) == Some(target) {
            return;
        }
        self.preview.cancel_timer();
        if let Some(job) = self.preview.job.borrow().as_ref().filter(|job| job.refine) {
            job.cancel();
        }
        if self.preview.shown.get().is_some_and(|shown| {
            shown.session != target.session || shown.bucket.abs_diff(target.bucket) > 1
        }) {
            self.preview.clear_image();
        }
        self.fetch_preview(false);
    }

    fn fetch_preview(self: &Rc<Self>, refine: bool) {
        if self.closed.get() {
            return;
        }
        let Some(target) = self.preview.request.get() else { return };
        if self.preview.show_cached(target) || self.preview.job.borrow().is_some() {
            return;
        }
        let source = self.state.borrow().media.as_ref().and_then(|media| {
            let path = media.source.local_path()?;
            (media.load_id == target.session && !media.ended && !media.trashed)
                .then(|| (path.to_path_buf(), media.stamp))
        });
        let Some((path, Some(stamp))) = source else { return };
        let job = Rc::new(PreviewJob::new(refine));
        self.preview.job.replace(Some(job.clone()));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let exact = refine || target.bucket == 0;
            let frame = seek_frame(path, stamp, target.bucket, exact, &job).await;
            let Some(player) = weak.upgrade() else { return };
            player.preview.job.take();
            if job.cancelled.get() || player.preview.request.get() != Some(target) {
                player.fetch_preview(false);
                return;
            }
            let mut exact = exact;
            if let Some((texture, accurate)) = frame {
                player.preview.show_frame(target, &texture);
                if accurate {
                    player.preview.remember_frame(target, texture);
                    exact = true;
                }
            }
            if !exact {
                let weak = Rc::downgrade(&player);
                player.preview.timer.replace(Some(glib::timeout_add_local_once(PREVIEW_REFINE_DELAY, move || {
                    if let Some(player) = weak.upgrade() {
                        let _ = player.preview.timer.take();
                        player.fetch_preview(true);
                    }
                })));
            }
        });
    }

    fn key(self: &Rc<Self>, key: gdk::Key, modifiers: gdk::ModifierType) -> glib::Propagation {
        use gdk::{Key, ModifierType as Mods};

        if modifiers.intersects(Mods::SUPER_MASK | Mods::META_MASK | Mods::HYPER_MASK) {
            return glib::Propagation::Proceed;
        }
        let Some(window) = self.window.upgrade() else { return glib::Propagation::Proceed };
        let focus = gtk::prelude::GtkWindowExt::focus(&window);
        if focus.as_ref().is_some_and(|widget| {
            widget.is::<gtk::Editable>() || widget.ancestor(gtk::Popover::static_type()).is_some()
        }) {
            return glib::Propagation::Proceed;
        }
        let shift = modifiers.contains(Mods::SHIFT_MASK);
        let control = modifiers.contains(Mods::CONTROL_MASK);
        let alt = modifiers.contains(Mods::ALT_MASK);
        let action = match (control, alt, shift, key) {
            (true, false, true, Key::o | Key::O) => "open-url",
            (true, false, false, Key::o | Key::O) => "open-file",
            (true, false, false, Key::q | Key::Q) => "quit",
            (true, false, false, Key::h | Key::H) => "header",
            (false, true, false, Key::s | Key::S) => "subtitle-add",
            (true, true, false, Key::Left) => "pan-left",
            (true, true, false, Key::Right) => "pan-right",
            (true, true, false, Key::Up) => "pan-up",
            (true, true, false, Key::Down) => "pan-down",
            (true, false, true, Key::p | Key::P) => "resume-position",
            (true, false, _, Key::plus | Key::KP_Add) => "zoom-in",
            (true, false, false, Key::minus | Key::KP_Subtract) => "zoom-out",
            (true, false, false, Key::_0 | Key::KP_0) => "zoom-reset",
            (true, false, false, Key::_1 | Key::KP_1) => "contrast-reset",
            (true, false, false, Key::_3 | Key::KP_3) => "brightness-reset",
            (true, false, false, Key::_5 | Key::KP_5) => "gamma-reset",
            (true, false, false, Key::_7 | Key::KP_7) => "saturation-reset",
            (true, false, false, Key::Left | Key::Right) => {
                let selected = self.state.borrow().media.as_ref().is_some_and(|m| m.has_subtitle);
                match (selected, key == Key::Right) {
                    (true, true) => "subtitle-seek-forward",
                    (true, false) => "subtitle-seek-backward",
                    (false, true) => "seek-forward",
                    (false, false) => "seek-backward",
                }
            }
            (true, false, false, Key::s | Key::S) => "subtitle-toggle",
            (true, false, false, Key::z | Key::Z) => "subtitle-larger",
            (true, false, false, Key::x | Key::X) => "subtitle-smaller",
            (true, false, false, Key::r | Key::R) => "rotate-clockwise",
            (true, false, false, Key::e | Key::E) => "rotate-counterclockwise",
            (false, false, true, Key::Left) => "seek-backward-medium",
            (false, false, true, Key::Right) => "seek-forward-medium",
            (false, false, true, Key::comma | Key::less) => "previous",
            (false, false, true, Key::period | Key::greater) => "next",
            (false, false, true, Key::_2 | Key::at) => "audio-previous",
            (false, false, true, Key::_3 | Key::numbersign) => "audio-next",
            (false, false, true, Key::j | Key::J) => "subtitle-previous",
            (false, false, true, Key::z | Key::Z) => "subtitle-later",
            (false, false, true, Key::r | Key::R) => "subtitle-down",
            (false, false, false, Key::space)
                if !focus.as_ref().is_some_and(|widget| widget.is::<gtk::Button>()) => "play-pause",
            (false, false, false, Key::AudioPlay | Key::BackSpace) => "play-pause",
            (false, false, false, Key::AudioPause) => "pause",
            (false, false, false, Key::AudioStop | Key::Stop) => "stop",
            (false, false, false, Key::AudioPrev) => "previous",
            (false, false, false, Key::AudioNext | Key::n | Key::N) => "next",
            (false, false, false, Key::_1 | Key::KP_1) => "contrast-up",
            (false, false, false, Key::_2 | Key::KP_2) => "contrast-down",
            (false, false, false, Key::_3 | Key::KP_3) => "brightness-up",
            (false, false, false, Key::_4 | Key::KP_4) => "brightness-down",
            (false, false, false, Key::_5 | Key::KP_5) => "gamma-up",
            (false, false, false, Key::_6 | Key::KP_6) => "gamma-down",
            (false, false, false, Key::_7 | Key::KP_7) => "saturation-up",
            (false, false, false, Key::_8 | Key::KP_8) => "saturation-down",
            (false, false, false, Key::_9 | Key::KP_9) => "volume-up",
            (false, false, false, Key::_0 | Key::KP_0) => "volume-down",
            (false, false, false, Key::s | Key::S) => "screenshot",
            (false, false, false, Key::Menu) => "context-menu",
            (false, false, false, Key::F5) => "restart",
            (false, false, false, Key::comma) => "frame-backward",
            (false, false, false, Key::period) => "frame-forward",
            (false, false, false, Key::Page_Down) => "chapter-previous",
            (false, false, false, Key::Page_Up) => {
                let state = self.state.borrow();
                let Some(media) = state.media.as_ref().filter(|m| m.ready && !m.ended) else {
                    return glib::Propagation::Stop;
                };
                let Some(action) = page_up_action(media.chapter, media.chapters) else {
                    return glib::Propagation::Stop;
                };
                action
            }
            (false, false, false, Key::bracketleft) => "speed-down",
            (false, false, false, Key::bracketright) => "speed-up",
            (false, false, false, Key::f | Key::F) => "fullscreen",
            (false, false, false, Key::m | Key::M) => "mute",
            (false, false, false, Key::p | Key::P) => "playlist",
            (false, false, false, Key::l | Key::L) => "ab-loop",
            (false, false, false, Key::d | Key::D) => "deinterlace",
            (false, false, false, Key::j | Key::J) => "subtitle-next",
            (false, false, false, Key::z | Key::Z) => "subtitle-earlier",
            (false, false, false, Key::r | Key::R) => "subtitle-up",
            (false, false, false, Key::Escape) if self.preview.is_visible() => {
                self.preview.dismiss();
                return glib::Propagation::Stop;
            }
            (false, false, false, Key::Escape) if window.is_fullscreen() => "exit-fullscreen",
            (false, false, false, Key::Left | Key::Right | Key::Up | Key::Down)
                if !focus.as_ref().is_some_and(|widget| widget.is::<gtk::Scale>()) => match key {
                    Key::Left => "seek-backward",
                    Key::Right => "seek-forward",
                    Key::Up => "seek-forward-long",
                    _ => "seek-backward-long",
                },
            _ => return glib::Propagation::Proceed,
        };
        let _ = window.activate_action(&format!("player.{action}"), None);
        glib::Propagation::Stop
    }

    fn realize(self: &Rc<Self>) {
        self.area.make_current();
        let result = self.area.error().map_or_else(
            || self.area.context().ok_or_else(|| "No GTK OpenGL context".to_owned()),
            |error| Err(error.to_string()),
        );
        let result = result.and_then(|context| {
            let target = gio::SimpleAction::new("mpv-wakeup", Some(glib::VariantTy::UINT32));
            let weak = Rc::downgrade(self);
            target.connect_activate(move |_, flags| {
                let Some(player) = weak.upgrade() else { return };
                let flags = flags.and_then(|flags| flags.get::<u32>()).unwrap_or(0);
                if flags & mpv::FRAME != 0 {
                    player.area.queue_render();
                }
                if flags & mpv::EVENTS != 0 {
                    player.drain();
                }
            });
            let mpv = Mpv::new(context, target)?;
            for property in [Property::Pause, Property::Volume, Property::Mute, Property::Speed] {
                mpv.observe(0, property)?;
            }
            Ok(mpv)
        });
        match result {
            Ok(mpv) => {
                self.engine.replace(Some(mpv));
                let weak = Rc::downgrade(self);
                self.timer.replace(Some(glib::timeout_add_local(Duration::from_millis(200), move || {
                    let Some(player) = weak.upgrade() else { return glib::ControlFlow::Break };
                    player.tick();
                    glib::ControlFlow::Continue
                })));
                self.area.queue_render();
                self.start_next();
            }
            Err(error) => {
                self.set_status(&format!("Could not initialize the video player: {error}"));
                (self.feedback)("Could not initialize the video player");
            }
        }
        self.sync_controls();
    }

    fn release(&self) {
        self.context_menu.popdown();
        self.preview.reset();
        self.seek_pointer_x.set(None);
        if let Some(timer) = self.timer.borrow_mut().take() {
            timer.remove();
        }
        self.read_events();
        let mut state = self.state.borrow_mut();
        if let Some(mut media) = state.media.take() {
            self.checkpoint(&mut media, true);
            if !self.closed.get() && !media.trashed && !media.ended && state.next.is_none() {
                state.next = Some(media.source);
            }
        }
        self.scrub.set(None);
        self.volume_drag.set(false);
        state.pending_speed = None;
        self.item_controls.bind(None);
        // Renderer::drop makes its own GL context current before freeing it.
        drop(self.engine.borrow_mut().take());
    }

    fn open_paths(&self, mut paths: Vec<PathBuf>, path: PathBuf, recent: bool) {
        self.recent_playlist.set(recent);
        if !paths.contains(&path) {
            paths.push(path.clone());
        }
        {
            let mut state = self.state.borrow_mut();
            state.playlist = paths;
            state.current = state.playlist.iter().position(|item| item == &path);
            state.removed_current = None;
        }
        self.refresh_playlist();
        self.request(path);
    }

    fn open_stream(&self, url: StreamUrl) {
        self.recent_playlist.set(false);
        self.state.borrow_mut().playlist.clear();
        self.playlist_toggle.set_active(false);
        self.request_source(MediaSource::Stream(url));
        self.refresh_playlist();
        self.area.grab_focus();
    }

    fn refresh_playlist(&self) {
        {
            let state = self.state.borrow();
            let names: Vec<_> = state.playlist.iter().map(|path| video_name(path)).collect();
            let names: Vec<_> = names.iter().map(|name| name.as_ref()).collect();
            self.playlist_names.splice(0, self.playlist_names.n_items(), &names);
        }
        self.sync_playlist();
    }

    fn sync_playlist(&self) {
        let (current, has_previous, has_next, has_playlist) = {
            let state = self.state.borrow();
            (state.current, state.neighbor(false).is_some(), state.neighbor(true).is_some(),
                !state.playlist.is_empty())
        };
        let selected = current.map_or(gtk::INVALID_LIST_POSITION, |index| index as u32);
        if self.playlist_selection.selected() != selected {
            self.playlist_selection.set_selected(selected);
            if current.is_some() {
                self.playlist_view.scroll_to(selected, gtk::ListScrollFlags::empty(), None);
            }
        }
        self.previous.set_sensitive(has_previous);
        self.next.set_sensitive(has_next);
        self.playlist_toggle.set_sensitive(has_playlist);
    }

    fn navigate(&self, forward: bool) {
        let path = self.state.borrow().neighbor(forward).cloned();
        if let Some(path) = path {
            self.request(path);
        }
    }

    fn request(&self, path: PathBuf) {
        self.request_source(MediaSource::File(path));
    }

    fn request_source(&self, source: MediaSource) {
        self.read_events();
        let mut state = self.state.borrow_mut();
        let already_open = state.media.as_ref().is_some_and(|media| {
            media.source == source && !media.ended && !media.trashed && !media.stop_pending
        });
        state.current = source.local_path().and_then(|path| {
            state.playlist.iter().position(|item| item.as_path() == path)
        });
        state.removed_current = None;
        state.next = (!already_open).then_some(source);
        if state.next.is_some() {
            if let Some(media) = state.media.as_mut().filter(|media| {
                media.source.is_stream() && !media.ready && !media.ended && !media.stop_pending
            }) {
                self.stop_opening_stream(media);
            }
        }
        drop(state);
        self.sync_playlist();
        self.start_next();
    }

    fn start_next(&self) {
        self.load_next(true);
    }

    fn load_next(&self, resume_playback: bool) {
        let engine = self.engine.borrow();
        let Some(engine) = engine.as_ref() else {
            if !self.area.is_realized() {
                let stream = self.state.borrow().next.as_ref().is_some_and(MediaSource::is_stream);
                self.set_status(if stream { "Opening stream…" } else { "Loading video…" });
            }
            return;
        };
        let mut state = self.state.borrow_mut();
        if state.media.as_ref().is_some_and(|media| !media.ready && !media.ended) {
            return;
        }
        let Some(source) = state.next.take() else { return };
        let path = source.local_path();
        let stream = source.is_stream();
        state.current = path.and_then(|path| state.playlist.iter().position(|item| item.as_path() == path));
        state.removed_current = None;
        self.set_title(&source.title());
        self.set_status(if stream { "Opening stream…" } else { "Loading video…" });
        // The scrub thumb is uncommitted. Checkpoint the last observed playback position.
        self.scrub.set(None);
        if let Some(mut old) = state.media.take() {
            self.checkpoint(&mut old, true);
            engine.unobserve(old.load_id);
        }
        let stamp = path.and_then(FileStamp::read);
        let saved_resume = path.zip(stamp).and_then(|(path, stamp)| {
            self.db_result(self.db.resume_position(path, stamp)).flatten()
        });
        let recent = path.zip(stamp).filter(|_| self.recent_playlist.get()).and_then(|(path, stamp)| {
            self.activity.pending_play(path, stamp)
                .or_else(|| self.db.recent_play_of(path).map_err(|error| {
                    eprintln!("Could not read recent playback for {}: {error}", path.display());
                }).ok().flatten())
                .filter(|play| play.stamp == stamp)
        });
        let resume_ms = recent.map_or(saved_resume, |play| {
            (!play.finished && play.position_ms >= 5000)
                .then_some(play.position_ms)
        });
        let resume = resume_ms.filter(|_| resume_playback).map(|ms| ms as f64 / 1000.0);
        let load_id = self.next_id();
        state.paused = true;
        let controls_path = path.map(Path::to_path_buf);
        let load = match &source {
            MediaSource::File(path) => engine.load(load_id, path),
            MediaSource::Stream(url) => engine.load_stream(load_id, &url.address),
        };
        match load {
            Ok(()) => {
                state.media = Some(Media {
                    source, stamp, load_id, resume,
                    resume_from_recent: recent.is_some(),
                    entry: None, loaded: None, started: false, ready: false, ended: false,
                    trashed: false, stop_pending: false, time: None, duration: None, seekable: None,
                    has_subtitle: false, chapter: -1, chapters: 0,
                    buffering: false,
                    seek: None,
                    last_saved: saved_resume, last_checkpoint: Instant::now(),
                    last_observed_time: None, last_observed_duration: None, recent_saved: None,
                });
            }
            Err(error) => {
                let _ = engine.command(0, &[cstr!("stop")]);
                let what = if stream { "stream" } else { "video" };
                self.set_status(&format!("Could not open {what}: {error}"));
            }
        }
        let controls_path = state.media.as_ref().and(controls_path);
        drop(state);
        self.item_controls.widget.set_visible(!stream);
        self.item_controls.bind(controls_path);
        self.preview.reset();
        self.reveal();
        self.sync_playlist();
        self.sync_controls();
    }

    fn drain(&self) {
        let was_paused = self.state.borrow().paused;
        self.read_events();
        self.advance();
        if !was_paused {
            let mut state = self.state.borrow_mut();
            if state.paused {
                if let Some(media) = state.media.as_mut() {
                    self.checkpoint(media, false);
                }
            }
        }
        self.start_next();
        self.sync_controls();
    }

    fn read_events(&self) {
        loop {
            let event = self.engine.borrow().as_ref().and_then(Mpv::next_event);
            let Some(event) = event else { break };
            self.handle_event(event);
        }
    }

    fn handle_event(&self, event: Event) {
        let mut state = self.state.borrow_mut();
        match event {
            Event::Property(0, Property::Pause, Some(value)) => {
                state.paused = value != 0.0;
                if state.paused {
                    self.reveal();
                }
                return;
            }
            Event::Property(0, Property::Volume, Some(value)) if value.is_finite() => {
                state.volume = value;
                return;
            }
            Event::Property(0, Property::Mute, Some(value)) => {
                state.muted = value != 0.0;
                return;
            }
            Event::Property(0, Property::Speed, Some(value)) if value.is_finite() => {
                state.speed = value;
                return;
            }
            Event::Command(id, error) if state.pending_speed.is_some_and(|(pending, _)| id == pending) => {
                if let Some((_, speed)) = state.pending_speed.take() {
                    if error < 0 {
                        eprintln!("Could not set playback speed: {}", mpv::error_string(error));
                    } else {
                        state.speed = speed;
                    }
                }
                return;
            }
            Event::Command(0, error) if error < 0 => {
                eprintln!("Player command failed: {}", mpv::error_string(error));
                return;
            }
            _ => {}
        }
        let Some(media) = state.media.as_mut().filter(|media| !media.ended) else { return };
        match event {
            Event::Start(entry) if media.entry.is_none() => {
                media.entry = Some(entry);
                if media.stop_pending {
                    self.stop_opening_stream(media);
                }
            }
            Event::Loaded if media.entry.is_some() && media.loaded.is_none() => {
                media.loaded = Some(Instant::now());
                if let Some(engine) = self.engine.borrow().as_ref() {
                    for property in [
                        Property::Time, Property::Duration, Property::Seekable,
                        Property::Sid, Property::Chapter, Property::Chapters,
                    ] {
                        if let Err(error) = engine.observe(media.load_id, property) {
                            eprintln!("Could not observe playback property: {error}");
                        }
                    }
                    if media.source.is_stream() {
                        if let Err(error) = engine.observe(media.load_id, Property::CachePaused) {
                            eprintln!("Could not observe stream buffering: {error}");
                        }
                    }
                }
            }
            Event::Property(id, property, value) if id == media.load_id => {
                let value = value.filter(|value| value.is_finite());
                match property {
                    Property::Time => {
                        media.time = value.filter(|value| *value >= 0.0);
                        // Keep the last committed position if playback closes during a seek.
                        if media.seek.is_none() && media.time.is_some() {
                            media.last_observed_time = media.time;
                        }
                        if let Some(seek) = media.seek.as_mut() {
                            seek.observed_position = seek.seeking && media.time.is_some();
                        }
                    }
                    Property::Duration => {
                        media.duration = value.filter(|value| *value > 0.0);
                        if media.duration.is_some() {
                            media.last_observed_duration = media.duration;
                        }
                    }
                    Property::Sid => media.has_subtitle = value.is_some_and(|sid| sid > 0.0),
                    Property::Chapter => media.chapter = value.unwrap_or(-1.0) as i64,
                    Property::Chapters => media.chapters = value.unwrap_or(0.0) as i64,
                    Property::Seekable => media.seekable = value.map(|value| value != 0.0),
                    Property::CachePaused if media.source.is_stream() => {
                        media.buffering = value.is_some_and(|value| value != 0.0);
                        if media.ready {
                            self.set_status(if media.buffering { "Buffering stream…" } else { "" });
                        }
                    }
                    _ => {}
                }
            }
            Event::Seek if media.loaded.is_some() => {
                if let Some(seek) = media.seek.as_mut() {
                    seek.seeking = true;
                    seek.observed_position = false;
                }
            }
            Event::Restart if media.loaded.is_some() => {
                media.started = true;
                if let Some(seek) = media.seek.as_mut() {
                    seek.restarted = seek.seeking;
                }
            }
            Event::Command(id, error) if id == media.load_id && error < 0 => {
                media.ended = true;
                let _ = self.send(0, &[cstr!("stop")]);
                let what = if media.source.is_stream() { "stream" } else { "video" };
                self.set_status(&format!("Could not open {what}: {}", mpv::error_string(error)));
            }
            Event::Command(id, error) if media.seek.as_ref().is_some_and(|seek| seek.id == id) => {
                if error < 0 {
                    eprintln!("Player seek failed: {}", mpv::error_string(error));
                    if let Some(seek) = media.seek.as_mut() {
                        seek.deadline = Instant::now();
                    }
                } else if let Some(seek) = media.seek.as_mut() {
                    seek.replied = true;
                }
            }
            Event::End(entry, reason) if media.entry == Some(entry) => {
                let stream = media.source.is_stream();
                let eof = matches!(reason, EndReason::Eof);
                let position = media.seek.as_ref().map(|seek| seek.target).or(media.time);
                let finished = eof && media.ready && position.zip(media.duration)
                    .map_or(true, |(position, duration)| duration - position <= 5.0);
                self.checkpoint_recent(media, true, finished);
                match reason {
                    EndReason::Eof if stream => self.set_status("Stream ended"),
                    EndReason::Eof if finished => {
                        self.clear_resume(media);
                        self.set_status("End of video");
                    }
                    EndReason::Eof => self.set_status("Video ended before the expected duration"),
                    EndReason::Error(error) => {
                        let what = if stream { "stream" } else { "video" };
                        self.set_status(&format!("Could not play {what}: {}", mpv::error_string(error)));
                    }
                    EndReason::Other => self.set_status("Playback stopped"),
                }
                media.ended = true;
                self.scrub.set(None);
                if eof && !stream && !self.closed.get() && state.next.is_none() {
                    state.next = state.neighbor(true).cloned().map(MediaSource::File);
                }
            }
            Event::Shutdown | Event::Overflow => {
                self.checkpoint_recent(media, true, false);
                media.ended = true;
                let _ = self.send(0, &[cstr!("stop")]);
                self.set_status("Playback was interrupted");
            }
            _ => {}
        }
    }

    fn advance(&self) {
        let mut state = self.state.borrow_mut();
        let replacing = state.next.is_some();
        let Some(media) = state.media.as_mut().filter(|media| !media.ended) else { return };
        let Some(loaded) = media.loaded else { return };
        if media.stop_pending && !replacing {
            return;
        }
        if replacing && !media.ready {
            // The load is identified now. Leave it paused when a newer request is waiting.
            media.ended = true;
            return;
        }
        if let Some(seek) = media.seek.as_ref() {
            let reached = seek.replied && seek.restarted && seek.observed_position && media.time
                .is_some_and(|actual| (actual - seek.target).abs() < 2.0);
            if !reached && Instant::now() < seek.deadline {
                return;
            }
            let resume = seek.resume;
            media.seek = None;
            if !reached {
                media.time = None;
                if resume {
                    self.begin_seek(media, 0.0, false);
                }
            } else if media.time.is_some() {
                media.last_observed_time = media.time;
            }
            if resume {
                self.start_playback(media);
            }
        } else if !media.ready {
            let resume = media.resume.filter(|target| {
                let margin = if media.resume_from_recent { 0.0 } else { 5.0 };
                media.duration.is_some_and(|duration| duration - target > margin)
            });
            if media.resume.is_some() && media.seekable != Some(false)
                && loaded.elapsed() < RESUME_TIMEOUT
                && (!media.started || media.seekable.is_none() || media.duration.is_none())
            {
                return;
            }
            if media.started && media.seekable == Some(true) {
                if let Some(target) = resume {
                    if self.begin_seek(media, target, true) {
                        return;
                    }
                }
            }
            self.start_playback(media);
        }
    }

    fn start_playback(&self, media: &mut Media) {
        media.ready = true;
        if let Err(error) = self.send(0, &[cstr!("set"), cstr!("pause"), cstr!("no")]) {
            self.set_status(&format!("Could not start playback: {error}"));
        } else {
            self.set_status(if media.buffering { "Buffering stream…" } else { "" });
            self.checkpoint_recent(media, false, false);
        }
    }

    fn tick(&self) {
        self.advance();
        self.start_next();
        {
            let mut state = self.state.borrow_mut();
            if let Some(media) = state.media.as_mut().filter(|media| !media.source.is_stream()) {
                if media.last_checkpoint.elapsed() >= CHECKPOINT_INTERVAL {
                    media.last_checkpoint = Instant::now();
                    self.checkpoint(media, false);
                }
            }
        }
        let Some(window) = self.window.upgrade() else { return };
        let state = self.state.borrow();
        let playing = !state.paused && state.media.as_ref().is_some_and(|m| m.ready && !m.ended);
        let visible = !playing
            || self.scrub.get().is_some() || self.volume_drag.get()
            || self.context_menu.is_visible()
            || self.speed.popover().is_some_and(|popover| popover.is_visible())
            || self.last_interaction.get().elapsed() < OVERLAY_TIMEOUT;
        if !visible && self.revealer.reveals_child() {
            self.preview.dismiss();
            // Don't leave the focus on a hidden button, where Space would press it.
            if gtk::prelude::GtkWindowExt::focus(&window).is_some_and(|focus| focus.is_ancestor(&self.panel)) {
                self.area.grab_focus();
            }
        }
        self.show_controls(visible);
        drop(state);
        self.sync_controls();
    }

    fn checkpoint(&self, media: &mut Media, leaving: bool) {
        self.checkpoint_recent(media, leaving, false);
        let Some(path) = media.source.local_path() else { return };
        if !media.ready || media.ended || media.seek.is_some() || self.scrub.get() == Some(media.load_id) {
            return;
        }
        let (Some(time), Some(duration), Some(stamp)) = (media.time, media.duration, media.stamp) else {
            return;
        };
        let position = milliseconds(time.min(duration));
        let duration = milliseconds(duration);
        if position < 5000 || duration - position <= 5000 {
            if leaving && self.clear_resume(media) {
                media.last_saved = None;
                media.resume = None;
            }
        } else if media.last_saved != Some(position) && FileStamp::read(path) == Some(stamp)
            && self.db_result(self.db.save_resume(path, stamp, position, duration)).is_some()
        {
            media.last_saved = Some(position);
            media.resume = Some(position as f64 / 1000.0);
            media.last_checkpoint = Instant::now();
        }
    }

    fn checkpoint_recent(&self, media: &mut Media, leaving: bool, finished: bool) {
        if !media.ready || media.ended || media.trashed
            || !leaving && (media.seek.is_some() || self.scrub.get() == Some(media.load_id))
        {
            return;
        }
        let Some((path, stamp)) = media.source.local_path().zip(media.stamp) else { return };
        let duration_ms = media.last_observed_duration.map_or(0, milliseconds);
        let mut position_ms = media.last_observed_time.map_or(0, milliseconds);
        if duration_ms > 0 {
            position_ms = if finished { duration_ms } else { position_ms.min(duration_ms) };
        }
        if !finished && media.recent_saved == Some((position_ms, duration_ms)) {
            return;
        }
        let last_played_ms = SystemTime::now().duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as i64);
        self.activity.record(path.to_path_buf(), RecentPlay {
            stamp, last_played_ms, position_ms, duration_ms, finished,
        });
        media.recent_saved = Some((position_ms, duration_ms));
    }

    fn clear_resume(&self, media: &Media) -> bool {
        media.source.local_path().zip(media.stamp).is_some_and(|(path, stamp)| {
            self.db_result(self.db.clear_resume(path, stamp)).is_some()
        })
    }

    fn db_result<T>(&self, result: rusqlite::Result<T>) -> Option<T> {
        result.map_err(|error| {
            eprintln!("Playback resume: {error}");
            (self.feedback)("Could not update video resume position");
        }).ok()
    }

    fn sync_controls(&self) {
        self.syncing.set(true);
        let state = self.state.borrow();
        let media = state.media.as_ref().filter(|media| media.ready && !media.ended);
        let duration = media.and_then(|media| media.duration).unwrap_or(0.0);
        let stream = state.media.as_ref().is_some_and(|media| media.source.is_stream());
        let can_seek = duration > 0.0 && media.is_some_and(|media| media.seekable == Some(true));
        self.seek.set_sensitive(can_seek);
        self.play.set_sensitive(state.media.as_ref().is_some_and(|media| {
            (media.ready && !media.ended) || media.can_reopen()
        }));
        self.speed.set_sensitive(media.is_some());
        self.sync_speed_label(state.requested_speed());
        let has_engine = self.engine.borrow().is_some();
        self.volume.set_sensitive(has_engine);
        self.mute.set_sensitive(has_engine);
        if self.scrub.get().is_none() {
            let time = media.and_then(|media| {
                media.seek.as_ref().map(|seek| seek.target).or(media.time)
            }).unwrap_or(0.0);
            self.seek.set_range(0.0, if can_seek { duration } else { 1.0 });
            self.seek.set_value(time);
            self.set_time_label(time, (!stream || duration > 0.0).then_some(duration));
        }
        if !self.volume_drag.get() {
            self.volume.set_value(state.volume);
        }
        if state.paused || media.is_none() {
            button_label(&self.play, "media-playback-start-symbolic", "Play (Space)");
        } else {
            button_label(&self.play, "media-playback-pause-symbolic", "Pause (Space)");
        }
        if state.muted {
            button_label(&self.mute, "audio-volume-muted-symbolic", "Unmute (M)");
        } else {
            button_label(&self.mute, "audio-volume-high-symbolic", "Mute (M)");
        }
        drop(state);
        if !can_seek {
            self.preview.dismiss();
        }
        self.syncing.set(false);
    }

    fn show_time(&self, position: f64) {
        let duration = self.state.borrow().media.as_ref().and_then(|media| media.duration);
        self.set_time_label(position, duration);
    }

    fn set_time_label(&self, position: f64, duration: Option<f64>) {
        let position = crate::format_time(position as u64);
        let duration = duration.map_or_else(|| "—".to_owned(), |duration| crate::format_time(duration as u64));
        self.time.set_label(&format!("{position} / {duration}"));
    }

    fn next_id(&self) -> u64 {
        let id = self.id.get() + 1;
        self.id.set(id);
        id
    }

    fn begin_seek(&self, media: &mut Media, target: f64, resume: bool) -> bool {
        let id = self.next_id();
        let engine = self.engine.borrow();
        let Some(engine) = engine.as_ref() else { return false };
        if let Err(error) = engine.seek(id, target) {
            eprintln!("Could not seek: {error}");
            return false;
        }
        media.seek = Some(Seek {
            id, target, resume, deadline: Instant::now() + RESUME_TIMEOUT,
            replied: false, seeking: false, restarted: false, observed_position: false,
        });
        true
    }

    fn seek_to(&self, position: f64) {
        let mut state = self.state.borrow_mut();
        if let Some(media) = state.media.as_mut().filter(|m| m.ready && !m.ended && m.seekable == Some(true)) {
            if let Some(duration) = media.duration {
                let position = position.clamp(0.0, duration);
                if media.seek.is_some()
                    || !media.time.is_some_and(|time| (time - position).abs() < 0.001)
                {
                    self.begin_seek(media, position, false);
                }
            }
        }
        drop(state);
        self.sync_controls();
    }

    fn seek_relative(&self, offset: f64) {
        let target = self.state.borrow().media.as_ref().and_then(|media| {
            media.seek.as_ref().map(|seek| seek.target).or(media.time)
        });
        if let Some(target) = target {
            self.seek_to(target + offset);
        }
    }

    fn seek_to_resume(&self) {
        let position = self.state.borrow().media.as_ref().and_then(|media| {
            media.resume.or_else(|| media.last_saved.map(|position| position as f64 / 1000.0))
        });
        if let Some(position) = position {
            self.seek_to(position);
        }
    }

    fn play_pause(&self) {
        self.reveal();
        if let Some(source) = self.stopped_source() {
            self.request_source(source);
        } else {
            self.media_command(&[cstr!("cycle"), cstr!("pause")]);
        }
    }

    fn stop(&self) {
        let mut state = self.state.borrow_mut();
        if let Some(media) = state.media.as_mut().filter(|media| {
            !media.ended && (media.ready || media.source.is_stream())
        }) {
            if media.ready {
                self.checkpoint(media, true);
                self.command(&[cstr!("stop")]);
            } else if !media.stop_pending {
                self.stop_opening_stream(media);
            }
        }
    }

    fn stop_opening_stream(&self, media: &mut Media) {
        // An entry removed before START_FILE has no END_FILE to release the load gate.
        media.stop_pending = true;
        if media.entry.is_some() {
            if let Err(error) = self.send(0, &[cstr!("stop")]) {
                media.stop_pending = false;
                eprintln!("Could not interrupt stream opening: {error}");
            }
        }
    }

    fn restart(&self) {
        let source = self.stopped_source().or_else(|| {
            self.state.borrow().media.as_ref()
                .filter(|media| {
                    media.ready && !media.ended && media.source.is_stream()
                        && (media.seekable != Some(true) || media.duration.is_none())
                })
                .map(|media| media.source.clone())
        });
        if let Some(source) = source {
            self.state.borrow_mut().next = Some(source);
            self.load_next(false);
        } else {
            self.seek_to(0.0);
        }
    }

    fn stopped_source(&self) -> Option<MediaSource> {
        self.state.borrow().media.as_ref()
            .filter(|media| media.can_reopen())
            .map(|media| media.source.clone())
    }

    fn media_command(&self, command: &[&CStr]) {
        if self.state.borrow().media.as_ref().is_some_and(|m| m.ready && !m.ended) {
            self.command(command);
        }
    }

    fn step_speed(&self, delta: f64) {
        let speed = self.state.borrow().requested_speed();
        self.set_speed(stepped_speed(speed, delta));
    }

    fn set_speed(&self, speed: f64) {
        self.reveal();
        let speed = speed.clamp(MIN_SPEED, MAX_SPEED);
        let mut state = self.state.borrow_mut();
        if !state.media.as_ref().is_some_and(|media| media.ready && !media.ended)
            || speed == state.requested_speed()
        {
            return;
        }
        let id = self.next_id();
        let value = CString::new(speed.to_string()).expect("number contains no NUL");
        match self.send(id, &[cstr!("osd-msg"), cstr!("set"), cstr!("speed"), &value]) {
            Ok(()) => {
                state.pending_speed = Some((id, speed));
                self.sync_speed_label(speed);
            }
            Err(error) => eprintln!("Could not set playback speed: {error}"),
        }
    }

    fn sync_speed_label(&self, speed: f64) {
        let label = format!("{speed}×");
        if self.speed.label().as_deref() != Some(label.as_str()) {
            self.speed.set_label(&label);
            self.speed.update_property(&[gtk::accessible::Property::Label(
                &format!("Playback speed {label}"),
            )]);
        }
    }

    fn change_volume(&self, volume: f64) {
        self.reveal();
        let volume = volume.clamp(0.0, 100.0);
        if let Ok(value) = CString::new(format!("{volume:.0}")) {
            self.state.borrow_mut().volume = volume;
            self.command(&[cstr!("osd-msg"), cstr!("set"), cstr!("volume"), &value]);
            self.sync_controls();
        }
    }

    fn send(&self, id: u64, args: &[&CStr]) -> Result<(), String> {
        self.engine.borrow().as_ref().ok_or_else(|| "Player is unavailable".to_owned())?
            .command(id, args)
    }

    fn command(&self, args: &[&CStr]) {
        if let Err(error) = self.send(0, args) {
            eprintln!("Player command failed: {error}");
        }
    }

    fn toggle_fullscreen(&self) {
        if let Some(window) = self.window.upgrade() {
            self.area.grab_focus();
            if window.is_fullscreen() {
                window.unfullscreen();
            } else {
                window.fullscreen();
            }
        }
    }

    fn reveal(&self) {
        self.last_interaction.set(Instant::now());
        self.show_controls(true);
    }

    /// The pointer hides and returns together with the controls.
    fn show_controls(&self, visible: bool) {
        if self.revealer.reveals_child() != visible {
            self.revealer.set_reveal_child(visible);
            let cursor = if visible { None } else { gdk::Cursor::from_name("none", None) };
            self.content.set_cursor(cursor.as_ref());
            // GTK loses track of a pointer that stays still while the menu closes,
            // so also set it on the window. Fullscreen only: the header keeps its pointer.
            if let Some(window) = self.window.upgrade() {
                if let Some(surface) = window.surface() {
                    surface.set_cursor(cursor.as_ref().filter(|_| window.is_fullscreen()));
                }
            }
        }
    }

    fn set_title(&self, title: &str) {
        if let Some(window) = self.window.upgrade() {
            window.set_title(Some(title));
        }
    }

    fn set_status(&self, message: &str) {
        self.status.set_label(message);
        self.status.set_visible(!message.is_empty());
    }
}

fn video_name(path: &Path) -> std::borrow::Cow<'_, str> {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy()
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PreviewKey {
    session: u64,
    bucket: u64,
}

struct SeekPreview {
    popover: gtk::Popover,
    picture: gtk::Picture,
    time: gtk::Label,
    request: Cell<Option<PreviewKey>>,
    shown: Cell<Option<PreviewKey>>,
    timer: RefCell<Option<glib::SourceId>>,
    job: RefCell<Option<Rc<PreviewJob>>>,
    frames: RefCell<VecDeque<(PreviewKey, gdk::Texture)>>,
}

impl SeekPreview {
    fn new(seek: &gtk::Scale) -> Self {
        let picture = gtk::Picture::builder()
            .width_request(PREVIEW_WIDTH)
            .height_request(PREVIEW_HEIGHT)
            .content_fit(gtk::ContentFit::Contain)
            .build();
        let time = gtk::Label::new(None);
        time.add_css_class("numeric");
        let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
        content.append(&picture);
        content.append(&time);
        let popover = gtk::Popover::builder()
            .autohide(false)
            .can_target(false)
            .position(gtk::PositionType::Top)
            .child(&content)
            .build();
        popover.set_parent(seek);
        Self {
            popover, picture, time,
            request: Cell::new(None),
            shown: Cell::new(None),
            timer: RefCell::new(None),
            job: RefCell::new(None),
            frames: RefCell::new(VecDeque::new()),
        }
    }

    fn is_visible(&self) -> bool {
        self.popover.is_visible()
    }

    fn cancel_timer(&self) {
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
    }

    fn clear_image(&self) {
        self.shown.set(None);
        self.picture.set_paintable(None::<&gdk::Texture>);
    }

    fn show_frame(&self, key: PreviewKey, frame: &gdk::Texture) {
        self.shown.set(Some(key));
        self.picture.set_paintable(Some(frame));
    }

    fn show_cached(&self, key: PreviewKey) -> bool {
        let mut frames = self.frames.borrow_mut();
        let Some(index) = frames.iter().position(|(cached, _)| *cached == key) else { return false };
        let Some(item) = frames.remove(index) else { return false };
        let frame = item.1.clone();
        frames.push_back(item);
        drop(frames);
        self.show_frame(key, &frame);
        true
    }

    fn remember_frame(&self, key: PreviewKey, frame: gdk::Texture) {
        let mut frames = self.frames.borrow_mut();
        if frames.len() == PREVIEW_CACHE_FRAMES {
            frames.pop_front();
        }
        frames.push_back((key, frame));
    }

    fn dismiss(&self) {
        if self.is_visible() {
            self.popover.popdown();
        }
        self.request.set(None);
        self.cancel_timer();
        if let Some(job) = self.job.borrow().as_ref() {
            job.cancel();
        }
        self.clear_image();
    }

    fn reset(&self) {
        self.dismiss();
        self.frames.borrow_mut().clear();
    }
}

impl Drop for SeekPreview {
    fn drop(&mut self) {
        self.cancel_timer();
        if let Some(job) = self.job.get_mut().as_ref() {
            job.cancel();
        }
        if self.popover.parent().is_some() {
            self.popover.unparent();
        }
    }
}

struct PreviewJob {
    refine: bool,
    cancelled: Cell<bool>,
    process: RefCell<Option<gio::Subprocess>>,
}

impl PreviewJob {
    fn new(refine: bool) -> Self {
        Self { refine, cancelled: Cell::new(false), process: RefCell::new(None) }
    }

    fn cancel(&self) {
        if !self.cancelled.replace(true) {
            if let Some(process) = self.process.borrow().as_ref() {
                process.force_exit();
            }
        }
    }

    async fn decode(&self, path: &Path, bucket: u64, exact: bool) -> Option<glib::Bytes> {
        if self.cancelled.get() {
            return None;
        }
        let start = (bucket * PREVIEW_BUCKET_SECONDS).to_string();
        let threads = if exact { "4" } else { "2" };
        let mut args = vec![
            "ffmpeg", "-nostdin", "-loglevel", "error", "-filter_threads", "1",
            "-ss", &start, "-threads:v", threads,
        ];
        if !exact {
            // Offer a keyframe while an exact seek would still be decoding intervening frames.
            args.extend(["-noaccurate_seek", "-skip_frame", "nokey"]);
        }
        args.push("-i");
        let mut args: Vec<&OsStr> = args.into_iter().map(OsStr::new).collect();
        args.push(path.as_os_str());
        let scale = format!(
            "scale={PREVIEW_WIDTH}:{PREVIEW_HEIGHT}:force_original_aspect_ratio=decrease:force_divisible_by=2"
        );
        args.extend([
            "-map", "0:V:0", "-frames:v", "1", "-vf", &scale,
            "-c:v", "mjpeg", "-threads", "1", "-f", "image2pipe", "pipe:1",
        ].into_iter().map(OsStr::new));
        let process = gio::Subprocess::newv(
            &args,
            gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE,
        ).ok()?;
        self.process.replace(Some(process.clone()));
        let output = crate::thumb::tool_output(&process, PREVIEW_DECODE_TIMEOUT).await;
        self.process.take();
        let bytes = output?;
        (!bytes.is_empty() && bytes.len() as u64 <= PREVIEW_JPEG_BYTES
            && !self.cancelled.get()).then_some(bytes)
    }
}

async fn seek_frame(
    path: PathBuf,
    stamp: FileStamp,
    bucket: u64,
    exact: bool,
    job: &PreviewJob,
) -> Option<(gdk::Texture, bool)> {
    let root = glib::user_cache_dir().join("media-manager").join("seek");
    let cache_root = root.clone();
    let cache_source = path.clone();
    let (cached, texture) = gio::spawn_blocking(move || {
        let metadata = fs::metadata(&cache_source).ok()?;
        if FileStamp::from_metadata(&metadata) != Some(stamp) {
            return None;
        }
        let mut hash = DefaultHasher::new();
        cache_source.hash(&mut hash);
        metadata.len().hash(&mut hash);
        metadata.modified().ok()?.hash(&mut hash);
        let cached = cache_root
            .join(format!("{:016x}", hash.finish())).join(format!("{bucket}.jpg"));
        let texture = fs::symlink_metadata(&cached).ok()
            .filter(|meta| meta.is_file() && meta.len() <= PREVIEW_JPEG_BYTES)
            .and_then(|_| gdk::Texture::from_filename(&cached).ok())
            .filter(|frame| frame.width() <= PREVIEW_WIDTH && frame.height() <= PREVIEW_HEIGHT);
        Some((cached, texture))
    }).await.ok().flatten()?;
    if let Some(texture) = texture {
        return Some((texture, true));
    }

    let bytes = job.decode(&path, bucket, exact).await?;
    let (texture, saved) = gio::spawn_blocking(move || {
        if FileStamp::read(&path) != Some(stamp) {
            return None;
        }
        let texture = gdk::Texture::from_bytes(&bytes).ok()?;
        let saved = exact && save_preview(&cached, bucket, &bytes);
        Some((texture, saved))
    }).await.ok().flatten()?;
    if saved {
        schedule_preview_prune(root);
    }
    Some((texture, exact))
}

fn save_preview(cached: &Path, bucket: u64, bytes: &[u8]) -> bool {
    let Some(dir) = cached.parent() else { return false };
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    static TEMP_ID: AtomicU64 = AtomicU64::new(0);
    let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let temporary = dir.join(format!(".{bucket}-{}-{id}.jpg", std::process::id()));
    if fs::write(&temporary, bytes).and_then(|()| fs::rename(&temporary, cached)).is_ok() {
        return true;
    }
    let _ = fs::remove_file(temporary);
    false
}

fn schedule_preview_prune(root: PathBuf) {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    static PRUNING: AtomicBool = AtomicBool::new(false);
    // Sweep on the first write and then periodically without delaying the frame display.
    if WRITES.fetch_add(1, Ordering::Relaxed) % 32 != 0 || PRUNING.swap(true, Ordering::Relaxed) {
        return;
    }
    glib::spawn_future_local(async move {
        let _ = gio::spawn_blocking(move || prune_preview_cache(&root)).await;
        PRUNING.store(false, Ordering::Relaxed);
    });
}

fn prune_preview_cache(root: &Path) {
    let Ok(sources) = fs::read_dir(root) else { return };
    let mut newest = BinaryHeap::new();
    for source in sources.flatten() {
        let name = source.file_name();
        if !source.file_type().is_ok_and(|kind| kind.is_dir())
            || !name.to_str().is_some_and(|name| name.len() == 16 && name.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            continue;
        }
        let Ok(frames) = fs::read_dir(source.path()) else { continue };
        for frame in frames.flatten() {
            let path = frame.path();
            if path.extension() != Some(OsStr::new("jpg"))
                || !path.file_stem().and_then(OsStr::to_str).is_some_and(|stem| stem.parse::<u64>().is_ok())
            {
                continue;
            }
            let Ok(meta) = frame.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let expired = if meta.len() > PREVIEW_JPEG_BYTES {
                Some(path)
            } else {
                newest.push(Reverse((meta.modified().unwrap_or(UNIX_EPOCH), path)));
                if newest.len() <= PREVIEW_DISK_FRAMES {
                    continue;
                }
                newest.pop().map(|Reverse((_, path))| path)
            };
            let Some(expired) = expired else { continue };
            if fs::remove_file(&expired).is_ok() {
                if let Some(source_dir) = expired.parent() {
                    let _ = fs::remove_dir(source_dir);
                }
            }
        }
    }
}

fn scale(max: f64, label: &str) -> gtk::Scale {
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, max, 1.0);
    scale.set_draw_value(false);
    scale.set_tooltip_text(Some(label));
    scale.update_property(&[gtk::accessible::Property::Label(label)]);
    scale
}

fn button_label(button: &gtk::Button, icon: &str, label: &str) {
    if button.icon_name().as_deref() == Some(icon) {
        return;
    }
    button.set_icon_name(icon);
    button.set_tooltip_text(Some(label));
    button.update_property(&[gtk::accessible::Property::Label(label)]);
}

fn milliseconds(seconds: f64) -> i64 {
    (seconds * 1000.0).round() as i64
}

fn page_up_action(chapter: i64, chapters: i64) -> Option<&'static str> {
    (chapters > 0).then(|| if chapter == chapters - 1 { "next" } else { "chapter-next" })
}

/// Snaps to one decimal so repeated steps do not drift to 1.2000000000000002.
fn stepped_speed(speed: f64, delta: f64) -> f64 {
    (((speed + delta) * 10.0).round() / 10.0).clamp(MIN_SPEED, MAX_SPEED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_up_only_advances_files_on_the_last_chapter() {
        assert_eq!(page_up_action(-1, 0), None);
        assert_eq!(page_up_action(-1, 1), Some("chapter-next"));
        assert_eq!(page_up_action(0, 2), Some("chapter-next"));
        assert_eq!(page_up_action(1, 2), Some("next"));
    }

    #[test]
    fn speed_steps_stay_on_tenths_within_limits() {
        let mut speed = 1.0;
        for expected in ["1.1", "1.2", "1.3", "1.4"] {
            speed = stepped_speed(speed, SPEED_STEP);
            assert_eq!(speed.to_string(), expected);
        }
        for _ in 0..40 {
            speed = stepped_speed(speed, -SPEED_STEP);
        }
        assert_eq!(speed, MIN_SPEED);
        assert!(stepped_speed(speed, SPEED_STEP) > speed);
        for _ in 0..1000 {
            speed = stepped_speed(speed, SPEED_STEP);
        }
        assert_eq!(speed, MAX_SPEED);
        assert_eq!(stepped_speed(speed, -SPEED_STEP).to_string(), "99.9");
    }
}
