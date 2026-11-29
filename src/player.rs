use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, CString},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use crate::{
    db::{Db, FileStamp},
    mpv::{self, cstr, EndReason, Event, Mpv, Property},
    ops::Feedback,
};

const RESUME_TIMEOUT: Duration = Duration::from_secs(3);
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(10);
const OVERLAY_TIMEOUT: Duration = Duration::from_secs(2);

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
        path: PathBuf,
    ) {
        let current = self.player.borrow().upgrade().filter(|player| !player.closed.get());
        if let (Some(window), Some(player)) = (self.window.upgrade(), current) {
            player.request(path);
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
        let player = Player::new(&window, db, feedback);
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
        player.request(path);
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
        if let Some(media) = state.media.as_mut().filter(|media| media.path.as_path() == old) {
            if let Some(path) = destination {
                media.path = path.to_path_buf();
                media.stamp = stamps.filter(|(before, _)| Some(*before) == media.stamp)
                    .map(|(_, after)| after);
                player.set_title(path);
            } else {
                media.trashed = true;
                media.stamp = None;
            }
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
    time: Option<f64>,
    duration: Option<f64>,
    seekable: Option<bool>,
    seek: Option<Seek>,
    last_saved: Option<i64>,
    last_checkpoint: Instant,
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
    next: Option<PathBuf>,
    media: Option<Media>,
    paused: bool,
    volume: f64,
    muted: bool,
}

struct Player {
    window: glib::WeakRef<adw::Window>,
    db: Rc<Db>,
    feedback: Feedback,
    engine: RefCell<Option<Mpv>>,
    state: RefCell<State>,
    id: Cell<u64>,
    closed: Cell<bool>,
    timer: RefCell<Option<glib::SourceId>>,
    syncing: Cell<bool>,
    scrub: Cell<Option<u64>>,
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
    mute: gtk::Button,
    volume: gtk::Scale,
    fullscreen: gtk::Button,
}

impl Player {
    fn new(window: &adw::Window, db: Rc<Db>, feedback: Feedback) -> Rc<Self> {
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
        let time = gtk::Label::new(Some("0:00 / 0:00"));
        time.add_css_class("numeric");
        let play = gtk::Button::new();
        let mute = gtk::Button::new();
        let volume = scale(100.0, "Volume");
        volume.set_size_request(80, -1);
        volume.set_value(100.0);
        let fullscreen = gtk::Button::new();
        button_label(&fullscreen, "view-fullscreen-symbolic", "Fullscreen (F)");

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.append(&play);
        row.append(&time);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        row.append(&spacer);
        row.append(&mute);
        row.append(&volume);
        row.append(&fullscreen);
        let panel = gtk::Box::new(gtk::Orientation::Vertical, 4);
        panel.add_css_class("player-controls");
        panel.append(&seek);
        panel.append(&row);
        let revealer = gtk::Revealer::new();
        revealer.set_valign(gtk::Align::End);
        revealer.set_transition_type(gtk::RevealerTransitionType::SlideUp);
        revealer.set_reveal_child(true);
        revealer.set_child(Some(&panel));
        surface.add_overlay(&revealer);
        surface.set_measure_overlay(&revealer, true);

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&surface));
        window.set_content(Some(&toolbar));

        let player = Rc::new(Self {
            window: window.downgrade(), db, feedback,
            engine: RefCell::new(None),
            state: RefCell::new(State { next: None, media: None, paused: true, volume: 100.0, muted: false }),
            id: Cell::new(0),
            closed: Cell::new(false),
            timer: RefCell::new(None),
            syncing: Cell::new(false),
            scrub: Cell::new(None),
            volume_drag: Cell::new(false),
            last_interaction: Cell::new(Instant::now()),
            area, header, status, revealer, panel, seek, time, play, mute, volume, fullscreen,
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
        self.add_action(&actions, "fullscreen", |p| p.toggle_fullscreen());
        self.add_action(&actions, "exit-fullscreen", |p| {
            if let Some(window) = p.window.upgrade() {
                window.unfullscreen();
            }
        });
        self.play.set_action_name(Some("player.play-pause"));
        self.mute.set_action_name(Some("player.mute"));
        self.fullscreen.set_action_name(Some("player.fullscreen"));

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
        tab.connect_key_pressed(move |_, key, _, _| {
            if let Some(player) = weak.upgrade().filter(|_| {
                matches!(key, gdk::Key::Tab | gdk::Key::ISO_Left_Tab)
            }) {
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

        self.connect_scrub();
        let weak = Rc::downgrade(self);
        self.seek.connect_value_changed(move |scale| {
            if let Some(player) = weak.upgrade().filter(|p| !p.syncing.get()) {
                player.reveal();
                if player.scrub.get().is_some() {
                    player.show_time(scale.value());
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
                    player.sync_controls();
                }
                _ => {}
            }
            glib::Propagation::Proceed
        });
        self.seek.add_controller(events);
    }

    fn begin_scrub(&self) {
        self.scrub.set(self.state.borrow().media.as_ref().map(|media| media.load_id));
        self.reveal();
    }

    fn finish_scrub(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let session = self.scrub.get();
        // Let GtkScale process the final pointer value before committing it.
        glib::idle_add_local_once(move || {
            if let Some(player) = weak.upgrade().filter(|p| session.is_some() && p.scrub.get() == session) {
                player.scrub.set(None);
                player.seek_to(player.seek.value());
                player.sync_controls();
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
        // Renderer::drop makes its own GL context current before freeing it.
        drop(self.engine.borrow_mut().take());
    }

    fn request(&self, path: PathBuf) {
        self.read_events();
        let mut state = self.state.borrow_mut();
        let already_open = state.media.as_ref().is_some_and(|media| {
            media.path == path && !media.ended && !media.trashed
        });
        state.next = (!already_open).then_some(path);
        drop(state);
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
        self.set_title(&path);
        self.set_status("Loading video…");
        if let Some(mut old) = state.media.take() {
            self.checkpoint(&mut old, true);
            engine.unobserve(old.load_id);
        }
        self.scrub.set(None);
        let stamp = FileStamp::read(&path);
        let resume = stamp.and_then(|stamp| {
            self.db_result(self.db.resume_position(&path, stamp)).flatten()
                .map(|ms| ms as f64 / 1000.0)
        });
        let load_id = self.next_id();
        state.paused = true;
        match engine.load(load_id, &path) {
            Ok(()) => {
                state.media = Some(Media {
                    path, stamp, load_id, resume,
                    entry: None, loaded: None, started: false, ready: false, ended: false,
                    trashed: false, time: None, duration: None, seekable: None, seek: None,
                    last_saved: resume.map(milliseconds), last_checkpoint: Instant::now(),
                });
            }
            Err(error) => {
                let _ = engine.command(0, &[cstr!("stop")]);
                self.set_status(&format!("Could not open video: {error}"));
            }
        }
        drop(state);
        self.reveal();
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
                        if let Some(seek) = media.seek.as_mut() {
                            seek.observed_position = seek.seeking && media.time.is_some();
                        }
                    }
                    Property::Duration => media.duration = value.filter(|value| *value > 0.0),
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
                let position = media.seek.as_ref().map(|seek| seek.target).or(media.time);
                match reason {
                    EndReason::Eof if media.ready && position.zip(media.duration)
                        .map_or(true, |(position, duration)| duration - position <= 5.0) =>
                    {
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
            }
            Event::Shutdown | Event::Overflow => {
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
            }
            if resume {
                self.start_playback(media);
            }
        } else if !media.ready {
            let resume = media.resume.filter(|target| {
                media.duration.is_some_and(|duration| duration - target > 5.0)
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
            || self.scrub.get().is_some() || self.volume_drag.get()
            || self.last_interaction.get().elapsed() < OVERLAY_TIMEOUT);
        drop(state);
        self.sync_controls();
    }

    fn checkpoint(&self, media: &mut Media, leaving: bool) {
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
            window.set_title(Some(&path.file_name().unwrap_or(path.as_os_str()).to_string_lossy()));
        }
    }

    fn set_status(&self, message: &str) {
        self.status.set_label(message);
        self.status.set_visible(!message.is_empty());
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
