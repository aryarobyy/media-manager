use std::{
    cell::{Cell, RefCell},
    collections::hash_map::DefaultHasher,
    ffi::{CStr, CString},
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::{Rc, Weak},
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use crate::{
    activity::{self, Activity, Controls},
    db::{Db, FileStamp, RecentPlay},
    mpv::{self, cstr, EndReason, Event, Mpv, Property},
    ops::Feedback,
    scan::{kind_of, Kind},
};

const RESUME_TIMEOUT: Duration = Duration::from_secs(3);
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(10);
const OVERLAY_TIMEOUT: Duration = Duration::from_secs(2);
const PREVIEW_DELAY: Duration = Duration::from_millis(120);
const PREVIEW_BUCKET_SECONDS: u64 = 2;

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
        path: PathBuf,
        recent: bool,
    ) {
        let current = self.player.borrow().upgrade().filter(|player| !player.closed.get());
        if let (Some(window), Some(player)) = (self.window.upgrade(), current) {
            player.open_from_grid(grid, path, recent);
            window.present();
            return;
        }
        let Some(app) = parent.application() else {
            feedback("Could not open the video player");
            return;
        };
        let window = adw::Window::builder()
            .application(&app)
            .transient_for(parent)
            .destroy_with_parent(true)
            .default_width(900)
            .default_height(560)
            .width_request(360)
            .height_request(240)
            .build();
        let player = Player::new(&window, db, feedback, activity);
        let weak_grid = grid.downgrade();
        window.connect_close_request({
            let player = player.clone();
            move |_| {
                player.closed.set(true);
                player.release();
                if let Some(grid) = weak_grid.upgrade() {
                    grid.grab_focus();
                }
                glib::Propagation::Proceed
            }
        });
        self.window.set(Some(&window));
        self.player.replace(Rc::downgrade(&player));
        player.open_from_grid(grid, path, recent);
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
        if state.next.as_deref() == Some(old) {
            state.next = destination.map(Path::to_path_buf);
        }
        let playlist_index = state.playlist.iter().position(|path| path.as_path() == old);
        if let Some(index) = playlist_index {
            if let Some(path) = destination {
                state.playlist[index] = path.to_path_buf();
            } else {
                state.playlist.remove(index);
                state.current = state.current.and_then(|current| match current.cmp(&index) {
                    std::cmp::Ordering::Less => Some(current),
                    std::cmp::Ordering::Equal => None,
                    std::cmp::Ordering::Greater => Some(current - 1),
                });
            }
        }
        let mut media_changed = false;
        if let Some(media) = state.media.as_mut().filter(|media| media.path.as_path() == old) {
            media_changed = true;
            if let Some(path) = destination {
                media.path = path.to_path_buf();
                media.stamp = stamps.filter(|(before, _)| Some(*before) == media.stamp)
                    .map(|(_, after)| after);
                media.recent_saved = None;
                player.set_title(path);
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
            player.preview.dismiss();
            player.item_controls.bind(destination.map(Path::to_path_buf));
        }
    }
}

struct Media {
    path: PathBuf,
    stamp: Option<FileStamp>,
    load_id: u64,
    entry: Option<i64>,
    loaded: Option<Instant>,
    started: bool,
    ready: bool,
    ended: bool,
    trashed: bool,
    resume: Option<f64>,
    resume_from_recent: bool,
    time: Option<f64>,
    duration: Option<f64>,
    seekable: Option<bool>,
    seek: Option<Seek>,
    last_saved: Option<i64>,
    last_checkpoint: Instant,
    last_observed_time: Option<f64>,
    last_observed_duration: Option<f64>,
    recent_saved: Option<(i64, i64)>,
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
    next: Option<PathBuf>,
    media: Option<Media>,
    paused: bool,
    volume: f64,
    muted: bool,
}

impl State {
    fn neighbor(&self, forward: bool) -> Option<&PathBuf> {
        let index = match (self.current, forward) {
            (Some(index), true) => index + 1,
            (Some(index), false) => index.checked_sub(1)?,
            (None, true) => 0,
            (None, false) => return None,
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
    status: gtk::Label,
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
        button_label(&previous, "media-skip-backward-symbolic", "Previous video (P / Page Up)");
        let next = gtk::Button::new();
        button_label(&next, "media-skip-forward-symbolic", "Next video (N / Page Down)");
        let playlist_toggle = gtk::ToggleButton::builder()
            .icon_name("view-list-symbolic")
            .tooltip_text("Playlist (L)")
            .build();
        playlist_toggle.update_property(&[gtk::accessible::Property::Label("Playlist (L)")]);
        let mute = gtk::Button::new();
        let volume = scale(100.0, "Volume");
        volume.set_size_request(80, -1);
        volume.set_value(100.0);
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
                playlist: Vec::new(), current: None, next: None, media: None,
                paused: true, volume: 100.0, muted: false,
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
            area, header, status, revealer, panel, seek, time, play, previous, next,
            playlist_toggle, playlist_panel, playlist_view: playlist_view.clone(),
            playlist_selection, playlist_names, mute, volume, fullscreen, item_controls,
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
        player.connect(window, &surface);
        player.sync_controls();
        player
    }

    fn connect(self: &Rc<Self>, window: &adw::Window, surface: &gtk::Overlay) {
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
        self.add_action(&actions, "volume-up", |p| p.change_volume(p.volume.value() + 5.0));
        self.add_action(&actions, "volume-down", |p| p.change_volume(p.volume.value() - 5.0));
        self.add_action(&actions, "mute", |p| p.command(&[cstr!("cycle"), cstr!("mute")]));
        self.add_action(&actions, "previous", |p| p.navigate(false));
        self.add_action(&actions, "next", |p| p.navigate(true));
        self.add_action(&actions, "playlist", |p| {
            p.playlist_toggle.set_active(!p.playlist_toggle.is_active());
        });
        self.add_action(&actions, "fullscreen", |p| p.toggle_fullscreen());
        self.add_action(&actions, "exit-fullscreen", |p| {
            if let Some(window) = p.window.upgrade() {
                window.unfullscreen();
            }
        });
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
                player.header.set_visible(!full);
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
        motion.connect_motion(move |_, _, _| {
            if let Some(player) = weak.upgrade() {
                player.reveal();
            }
        });
        surface.add_controller(motion);

        let focus_video = gtk::GestureClick::new();
        let area = self.area.downgrade();
        focus_video.connect_pressed(move |_, _, _, _| {
            if let Some(area) = area.upgrade() {
                area.grab_focus();
            }
        });
        self.area.add_controller(focus_video);

        let tab = gtk::EventControllerKey::new();
        tab.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        tab.connect_key_pressed(move |_, key, _, modifiers| {
            let Some(player) = weak.upgrade() else { return glib::Propagation::Proceed };
            // Scales and the playlist also bind Page Up/Down. Navigation wins in the player.
            if matches!(key, gdk::Key::Page_Up | gdk::Key::Page_Down)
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
                if player.item_controls.edit(edit) {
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

    fn add_action(self: &Rc<Self>, group: &gio::SimpleActionGroup, name: &str, run: fn(&Self)) {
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
            if !media.ready || media.ended || media.trashed || media.seekable != Some(true) {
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
        self.preview.clear_image();
        self.preview.cancel_timer();
        let weak = Rc::downgrade(self);
        self.preview.timer.replace(Some(glib::timeout_add_local_once(PREVIEW_DELAY, move || {
            if let Some(player) = weak.upgrade() {
                let _ = player.preview.timer.take();
                player.fetch_preview();
            }
        })));
    }

    fn fetch_preview(self: &Rc<Self>) {
        if self.preview.busy.get() || self.preview.timer.borrow().is_some() || self.closed.get() {
            return;
        }
        let Some(target) = self.preview.request.get() else { return };
        let source = self.state.borrow().media.as_ref().and_then(|media| {
            (media.load_id == target.session && !media.ended && !media.trashed)
                .then(|| (media.path.clone(), media.stamp))
        });
        let Some((path, stamp)) = source else { return };
        self.preview.busy.set(true);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let frame = gio::spawn_blocking(move || seek_frame(&path, stamp, target.bucket))
                .await
                .ok()
                .flatten();
            let Some(player) = weak.upgrade() else { return };
            player.preview.busy.set(false);
            if player.preview.request.get() == Some(target) {
                player.preview.cancel_timer();
                player.preview.picture.set_paintable(frame.as_ref());
            } else {
                player.fetch_preview();
            }
        });
    }

    fn key(&self, key: gdk::Key, modifiers: gdk::ModifierType) -> glib::Propagation {
        if modifiers.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK
            | gdk::ModifierType::SUPER_MASK | gdk::ModifierType::META_MASK | gdk::ModifierType::HYPER_MASK)
        {
            return glib::Propagation::Proceed;
        }
        let Some(window) = self.window.upgrade() else { return glib::Propagation::Proceed };
        let focus = gtk::prelude::GtkWindowExt::focus(&window);
        if focus.as_ref().is_some_and(|widget| widget.is::<gtk::Entry>()) {
            return glib::Propagation::Proceed;
        }
        let action = match key {
            gdk::Key::space if !focus.as_ref().is_some_and(|widget| widget.is::<gtk::Button>()) => "play-pause",
            gdk::Key::f | gdk::Key::F => "fullscreen",
            gdk::Key::m | gdk::Key::M => "mute",
            gdk::Key::l | gdk::Key::L => "playlist",
            gdk::Key::n | gdk::Key::N | gdk::Key::Page_Down => "next",
            gdk::Key::p | gdk::Key::P | gdk::Key::Page_Up => "previous",
            gdk::Key::Escape if self.preview.is_visible() => {
                self.preview.dismiss();
                return glib::Propagation::Stop;
            }
            gdk::Key::Escape if window.is_fullscreen() => "exit-fullscreen",
            gdk::Key::Left | gdk::Key::Right | gdk::Key::Up | gdk::Key::Down
                if !focus.as_ref().is_some_and(|widget| widget.is::<gtk::Scale>()) => match key {
                    gdk::Key::Left => "seek-backward",
                    gdk::Key::Right => "seek-forward",
                    gdk::Key::Up => "volume-up",
                    _ => "volume-down",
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
            for property in [Property::Pause, Property::Volume, Property::Mute] {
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
        self.preview.dismiss();
        self.seek_pointer_x.set(None);
        if let Some(timer) = self.timer.borrow_mut().take() {
            timer.remove();
        }
        self.read_events();
        let mut state = self.state.borrow_mut();
        if let Some(mut media) = state.media.take() {
            self.checkpoint(&mut media, true);
            if !self.closed.get() && !media.trashed && !media.ended && state.next.is_none() {
                state.next = Some(media.path);
            }
        }
        self.scrub.set(None);
        self.volume_drag.set(false);
        self.item_controls.bind(None);
        // Renderer::drop makes its own GL context current before freeing it.
        drop(self.engine.borrow_mut().take());
    }

    fn open_from_grid(&self, grid: &gtk::GridView, path: PathBuf, recent: bool) {
        self.recent_playlist.set(recent);
        let mut paths: Vec<_> = grid.model().into_iter().flat_map(|model| {
            (0..model.n_items()).filter_map(move |index| {
                let item = model.item(index).and_downcast::<gtk::StringObject>()?;
                let path = PathBuf::from(item.string().as_str());
                (kind_of(&path) == Some(Kind::Video)).then_some(path)
            })
        }).collect();
        if !paths.contains(&path) {
            paths.push(path.clone());
        }
        {
            let mut state = self.state.borrow_mut();
            state.playlist = paths;
            state.current = state.playlist.iter().position(|item| item == &path);
        }
        self.refresh_playlist();
        self.request(path);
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
        let (current, has_previous, has_next) = {
            let state = self.state.borrow();
            (state.current, state.neighbor(false).is_some(), state.neighbor(true).is_some())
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
    }

    fn navigate(&self, forward: bool) {
        let path = self.state.borrow().neighbor(forward).cloned();
        if let Some(path) = path {
            self.request(path);
        }
    }

    fn request(&self, path: PathBuf) {
        self.read_events();
        let mut state = self.state.borrow_mut();
        let already_open = state.media.as_ref().is_some_and(|media| {
            media.path == path && !media.ended && !media.trashed
        });
        state.current = state.playlist.iter().position(|item| item == &path);
        state.next = (!already_open).then_some(path);
        drop(state);
        self.sync_playlist();
        self.start_next();
    }

    fn start_next(&self) {
        let engine = self.engine.borrow();
        let Some(engine) = engine.as_ref() else {
            if !self.area.is_realized() {
                self.set_status("Loading video…");
            }
            return;
        };
        let mut state = self.state.borrow_mut();
        if state.media.as_ref().is_some_and(|media| !media.ready && !media.ended) {
            return;
        }
        let Some(path) = state.next.take() else { return };
        state.current = state.playlist.iter().position(|item| item == &path);
        self.set_title(&path);
        self.set_status("Loading video…");
        // The scrub thumb is uncommitted. Checkpoint the last observed playback position.
        self.scrub.set(None);
        if let Some(mut old) = state.media.take() {
            self.checkpoint(&mut old, true);
            engine.unobserve(old.load_id);
        }
        let stamp = FileStamp::read(&path);
        let saved_resume = stamp.and_then(|stamp| {
            self.db_result(self.db.resume_position(&path, stamp)).flatten()
        });
        let recent = stamp.filter(|_| self.recent_playlist.get()).and_then(|stamp| {
            self.activity.pending_play(&path, stamp)
                .or_else(|| self.db.recent_play_of(&path).map_err(|error| {
                    eprintln!("Could not read recent playback for {}: {error}", path.display());
                }).ok().flatten())
                .filter(|play| play.stamp == stamp)
        });
        let resume_ms = recent.map_or(saved_resume, |play| {
            (!play.finished && play.position_ms >= 5000)
                .then_some(play.position_ms)
        });
        let resume = resume_ms.map(|ms| ms as f64 / 1000.0);
        let load_id = self.next_id();
        state.paused = true;
        let controls_path = path.clone();
        match engine.load(load_id, &path) {
            Ok(()) => {
                state.media = Some(Media {
                    path, stamp, load_id, resume,
                    resume_from_recent: recent.is_some(),
                    entry: None, loaded: None, started: false, ready: false, ended: false,
                    trashed: false, time: None, duration: None, seekable: None, seek: None,
                    last_saved: saved_resume, last_checkpoint: Instant::now(),
                    last_observed_time: None, last_observed_duration: None, recent_saved: None,
                });
            }
            Err(error) => {
                let _ = engine.command(0, &[cstr!("stop")]);
                self.set_status(&format!("Could not open video: {error}"));
            }
        }
        let controls_path = state.media.as_ref().map(|_| controls_path);
        drop(state);
        self.item_controls.bind(controls_path);
        self.preview.dismiss();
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
            Event::Command(0, error) if error < 0 => {
                eprintln!("Player command failed: {}", mpv::error_string(error));
                return;
            }
            _ => {}
        }
        let Some(media) = state.media.as_mut().filter(|media| !media.ended) else { return };
        match event {
            Event::Start(entry) if media.entry.is_none() => media.entry = Some(entry),
            Event::Loaded if media.entry.is_some() && media.loaded.is_none() => {
                media.loaded = Some(Instant::now());
                if let Some(engine) = self.engine.borrow().as_ref() {
                    for property in [Property::Time, Property::Duration, Property::Seekable] {
                        if let Err(error) = engine.observe(media.load_id, property) {
                            eprintln!("Could not observe playback property: {error}");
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
                    Property::Seekable => media.seekable = value.map(|value| value != 0.0),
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
                self.set_status(&format!("Could not open video: {}", mpv::error_string(error)));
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
                let eof = matches!(reason, EndReason::Eof);
                let position = media.seek.as_ref().map(|seek| seek.target).or(media.time);
                let finished = eof && media.ready && position.zip(media.duration)
                    .map_or(true, |(position, duration)| duration - position <= 5.0);
                self.checkpoint_recent(media, true, finished);
                match reason {
                    EndReason::Eof if finished => {
                        self.clear_resume(media);
                        self.set_status("End of video");
                    }
                    EndReason::Eof => self.set_status("Video ended before the expected duration"),
                    EndReason::Error(error) => {
                        self.set_status(&format!("Could not play video: {}", mpv::error_string(error)));
                    }
                    EndReason::Other => self.set_status("Playback stopped"),
                }
                media.ended = true;
                self.scrub.set(None);
                if eof && !self.closed.get() && state.next.is_none() {
                    state.next = state.neighbor(true).cloned();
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
            self.set_status("");
            self.checkpoint_recent(media, false, false);
        }
    }

    fn tick(&self) {
        self.advance();
        self.start_next();
        {
            let mut state = self.state.borrow_mut();
            if let Some(media) = state.media.as_mut() {
                if media.last_checkpoint.elapsed() >= CHECKPOINT_INTERVAL {
                    media.last_checkpoint = Instant::now();
                    self.checkpoint(media, false);
                }
            }
        }
        let Some(window) = self.window.upgrade() else { return };
        let controls_focused = gtk::prelude::GtkWindowExt::focus(&window)
            .is_some_and(|focus| focus.is_ancestor(&self.panel));
        let state = self.state.borrow();
        let playing = !state.paused && state.media.as_ref().is_some_and(|m| m.ready && !m.ended);
        self.revealer.set_reveal_child(!window.is_fullscreen() || !playing || controls_focused
            || self.scrub.get().is_some() || self.volume_drag.get() || self.preview.is_visible()
            || self.last_interaction.get().elapsed() < OVERLAY_TIMEOUT);
        drop(state);
        self.sync_controls();
    }

    fn checkpoint(&self, media: &mut Media, leaving: bool) {
        self.checkpoint_recent(media, leaving, false);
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
            }
        } else if media.last_saved != Some(position) && FileStamp::read(&media.path) == Some(stamp)
            && self.db_result(self.db.save_resume(&media.path, stamp, position, duration)).is_some()
        {
            media.last_saved = Some(position);
            media.last_checkpoint = Instant::now();
        }
    }

    fn checkpoint_recent(&self, media: &mut Media, leaving: bool, finished: bool) {
        if !media.ready || media.ended || media.trashed
            || !leaving && (media.seek.is_some() || self.scrub.get() == Some(media.load_id))
        {
            return;
        }
        let Some(stamp) = media.stamp else { return };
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
        self.activity.record(media.path.clone(), RecentPlay {
            stamp, last_played_ms, position_ms, duration_ms, finished,
        });
        media.recent_saved = Some((position_ms, duration_ms));
    }

    fn clear_resume(&self, media: &Media) -> bool {
        media.stamp.is_some_and(|stamp| {
            self.db_result(self.db.clear_resume(&media.path, stamp)).is_some()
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
        let can_seek = duration > 0.0 && media.is_some_and(|media| media.seekable == Some(true));
        self.seek.set_sensitive(can_seek);
        self.play.set_sensitive(media.is_some());
        let has_engine = self.engine.borrow().is_some();
        self.volume.set_sensitive(has_engine);
        self.mute.set_sensitive(has_engine);
        if self.scrub.get().is_none() {
            let time = media.and_then(|media| {
                media.seek.as_ref().map(|seek| seek.target).or(media.time)
            }).unwrap_or(0.0);
            self.seek.set_range(0.0, if can_seek { duration } else { 1.0 });
            self.seek.set_value(time);
            self.set_time_label(time, duration);
        }
        if !self.volume_drag.get() {
            self.volume.set_value(state.volume);
        }
        if state.paused {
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
        let duration = self.state.borrow().media.as_ref().and_then(|media| media.duration).unwrap_or(0.0);
        self.set_time_label(position, duration);
    }

    fn set_time_label(&self, position: f64, duration: f64) {
        self.time.set_label(&format!("{} / {}", crate::format_time(position as u64), crate::format_time(duration as u64)));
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

    fn play_pause(&self) {
        if self.state.borrow().media.as_ref().is_some_and(|m| m.ready && !m.ended) {
            self.command(&[cstr!("cycle"), cstr!("pause")]);
        }
    }

    fn change_volume(&self, volume: f64) {
        self.reveal();
        let volume = volume.clamp(0.0, 100.0);
        if let Ok(value) = CString::new(format!("{volume:.0}")) {
            self.state.borrow_mut().volume = volume;
            self.command(&[cstr!("set"), cstr!("volume"), &value]);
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
        self.revealer.set_reveal_child(true);
    }

    fn set_title(&self, path: &Path) {
        if let Some(window) = self.window.upgrade() {
            window.set_title(Some(&video_name(path)));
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
    timer: RefCell<Option<glib::SourceId>>,
    busy: Cell<bool>,
}

impl SeekPreview {
    fn new(seek: &gtk::Scale) -> Self {
        let picture = gtk::Picture::builder()
            .width_request(160)
            .height_request(90)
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
            timer: RefCell::new(None),
            busy: Cell::new(false),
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
        self.picture.set_paintable(None::<&gdk::Texture>);
    }

    fn dismiss(&self) {
        if self.is_visible() {
            self.popover.popdown();
        }
        self.request.set(None);
        self.cancel_timer();
        self.clear_image();
    }
}

impl Drop for SeekPreview {
    fn drop(&mut self) {
        self.cancel_timer();
        if self.popover.parent().is_some() {
            self.popover.unparent();
        }
    }
}

fn seek_frame(path: &Path, stamp: Option<FileStamp>, bucket: u64) -> Option<gdk::Texture> {
    // The player can close and reopen before a worker exits. Serialize FFmpeg across windows too.
    static FFMPEG: Mutex<()> = Mutex::new(());
    let metadata = fs::metadata(path).ok()?;
    if stamp.is_none() || FileStamp::read(path) != stamp {
        return None;
    }
    let mut hash = DefaultHasher::new();
    path.hash(&mut hash);
    metadata.len().hash(&mut hash);
    metadata.modified().ok()?.hash(&mut hash);
    let dir = glib::user_cache_dir().join("media-manager").join("seek")
        .join(format!("{:016x}", hash.finish()));
    let cached = dir.join(format!("{bucket}.jpg"));
    if let Ok(texture) = gdk::Texture::from_filename(&cached) {
        return Some(texture);
    }

    let _ffmpeg = FFMPEG.lock().ok()?;
    let start = (bucket * PREVIEW_BUCKET_SECONDS).to_string();
    let output = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-ss", &start, "-i"])
        .arg(path)
        .args([
            "-map", "0:V:0", "-frames:v", "1", "-vf", "scale=160:-2",
            "-c:v", "mjpeg", "-threads", "1", "-f", "image2pipe", "pipe:1",
        ])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.is_empty() || FileStamp::read(path) != stamp {
        return None;
    }
    let bytes = glib::Bytes::from_owned(output.stdout);
    let texture = gdk::Texture::from_bytes(&bytes).ok()?;
    if fs::create_dir_all(&dir).is_ok() {
        let temporary = dir.join(format!(".{bucket}-{}.jpg", std::process::id()));
        if fs::write(&temporary, bytes.as_ref()).and_then(|()| fs::rename(&temporary, &cached)).is_err() {
            let _ = fs::remove_file(temporary);
        }
    }
    Some(texture)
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
