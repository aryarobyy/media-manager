use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::Duration,
};

use gtk::{gdk, glib, prelude::*};

use crate::{activity::{self, Activity, Controls}, db::RecentPlay, scan, thumb};

pub type MenuFn = Rc<dyn Fn(&gtk::Widget, PathBuf) -> Option<gtk::Popover>>;
pub type VideoFn = Rc<dyn Fn(&gtk::GridView, PathBuf)>;

pub struct Grid {
    pub scrolled: gtk::ScrolledWindow,
    pub view: gtk::GridView,
    pub model: gtk::StringList,
    pub selection: gtk::SingleSelection,
    pub clear_durations: Rc<dyn Fn()>,
    pub cancel_hover: Rc<dyn Fn()>,
    pub recent: Rc<RefCell<HashMap<String, RecentPlay>>>,
}

#[derive(Default)]
struct Previews {
    active: RefCell<Option<Preview>>,
    durations: RefCell<HashMap<String, i64>>,
    metas: RefCell<HashMap<String, thumb::VideoMeta>>,
    meta_epoch: Cell<u64>,
}

struct Preview {
    tile: Weak<Tile>,
    media: gtk::MediaFile,
    surface: gdk::Surface,
    notify: glib::SignalHandlerId,
}

impl Previews {
    fn stop(&self) {
        let preview = self.active.borrow_mut().take();
        if let Some(preview) = preview {
            preview.media.disconnect(preview.notify);
            preview.media.pause();
            if let Some(tile) = preview.tile.upgrade() {
                tile.video.set_visible(false);
                tile.video.set_paintable(Option::<&gdk::Paintable>::None);
            }
            preview.media.unrealize(&preview.surface);
            preview.media.clear();
        }
    }

    fn stop_for(&self, tile: &Rc<Tile>) {
        let owns_preview = self.active.borrow().as_ref().is_some_and(|preview| {
            preview.tile.as_ptr() == Rc::as_ptr(tile)
        });
        if owns_preview {
            self.stop();
        }
    }

    fn update(&self, tile: &Tile, path: &str, media: &gtk::MediaFile) {
        let is_current = self
            .active
            .borrow()
            .as_ref()
            .is_some_and(|preview| preview.media == *media);
        if !is_current {
            return;
        }
        let duration = media.duration();
        if duration > 0 {
            self.durations.borrow_mut().insert(path.to_owned(), duration);
            tile.set_duration(Some(duration));
        }
        if media.is_ended() || media.error().is_some() {
            self.stop();
        } else if media.is_prepared() {
            if !media.has_video() {
                self.stop();
            } else if !tile.video.is_visible() {
                // The GTK media backend has created its player by this point.
                media.set_muted(true);
                tile.video.set_visible(true);
                media.play();
            }
        }
    }
}

struct Tile {
    path: RefCell<Option<String>>,
    generation: Cell<u64>,
    hover_timer: RefCell<Option<glib::SourceId>>,
    menu: glib::WeakRef<gtk::Popover>,
    container: gtk::Box,
    thumbnail: gtk::Picture,
    video: gtk::Picture,
    placeholder: gtk::Image,
    caption: gtk::Label,
    badge: gtk::Box,
    duration: gtk::Label,
    resolution: gtk::Label,
    controls: Rc<Controls>,
    hovered: Cell<bool>,
    progress: gtk::ProgressBar,
    recent: Cell<Option<RecentPlay>>,
}

impl Tile {
    fn new(item: &gtk::ListItem, activity: &Rc<Activity>) -> (Rc<Self>, gtk::Box, gtk::Overlay) {
        let tile = gtk::Box::new(gtk::Orientation::Vertical, 0);
        tile.add_css_class("media-tile");
        tile.set_halign(gtk::Align::Center);
        tile.set_valign(gtk::Align::Start);

        let frame = gtk::Overlay::new();
        frame.add_css_class("media-frame");
        frame.set_overflow(gtk::Overflow::Hidden);
        let measure = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        measure.set_can_target(false);
        frame.set_child(Some(&measure));

        let placeholder = gtk::Image::builder()
            .accessible_role(gtk::AccessibleRole::Presentation)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .can_target(false)
            .pixel_size(32)
            .build();
        frame.add_overlay(&placeholder);

        let picture = || {
            let picture = gtk::Picture::builder()
                .accessible_role(gtk::AccessibleRole::Presentation)
                .content_fit(gtk::ContentFit::Cover)
                .can_shrink(true)
                .can_target(false)
                .halign(gtk::Align::Fill)
                .valign(gtk::Align::Fill)
                .visible(false)
                .build();
            frame.add_overlay(&picture);
            picture
        };
        let thumbnail = picture();
        let video = picture();

        let badge = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .can_target(false)
            .halign(gtk::Align::End)
            .valign(gtk::Align::End)
            .visible(false)
            .build();
        badge.add_css_class("video-badge");
        let play = gtk::Image::builder()
            .icon_name("media-playback-start-symbolic")
            .pixel_size(14)
            .can_target(false)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        let duration = gtk::Label::builder()
            .can_target(false)
            .visible(false)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        duration.set_single_line_mode(true);
        duration.add_css_class("video-duration");
        badge.append(&play);
        badge.append(&duration);
        frame.add_overlay(&badge);

        let resolution = gtk::Label::builder()
            .can_target(false)
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .visible(false)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        resolution.set_single_line_mode(true);
        resolution.add_css_class("video-badge");
        resolution.add_css_class("video-resolution");
        frame.add_overlay(&resolution);

        let progress = gtk::ProgressBar::builder()
            .halign(gtk::Align::Fill)
            .valign(gtk::Align::End)
            .can_target(false)
            .visible(false)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        progress.add_css_class("recent-progress");
        frame.add_overlay(&progress);

        let controls = Controls::new(activity, true);
        controls.widget.set_halign(gtk::Align::Start);
        controls.widget.set_valign(gtk::Align::Start);
        frame.add_overlay(&controls.widget);

        let caption = gtk::Label::new(None);
        caption.add_css_class("media-caption");
        caption.set_ellipsize(gtk::pango::EllipsizeMode::End);
        caption.set_width_chars(1);
        caption.set_max_width_chars(1);
        caption.set_xalign(0.0);
        caption.set_single_line_mode(true);
        tile.append(&frame);
        tile.append(&caption);
        item.set_child(Some(&tile));

        let widgets = Rc::new(Self {
            path: RefCell::new(None),
            generation: Cell::new(0),
            hover_timer: RefCell::new(None),
            menu: glib::WeakRef::new(),
            container: tile.clone(),
            thumbnail,
            video,
            placeholder,
            caption,
            badge,
            duration,
            resolution,
            controls,
            hovered: Cell::new(false),
            progress,
            recent: Cell::new(None),
        });
        (widgets, tile, frame)
    }

    fn matches(&self, path: &str, generation: u64) -> bool {
        self.generation.get() == generation && self.path.borrow().as_deref() == Some(path)
    }

    fn set_duration(&self, duration: Option<i64>) {
        if self.recent.get().is_some() {
            return;
        }
        let text = duration.map_or_else(String::new, format_duration);
        self.duration.set_label(&text);
        self.duration.set_visible(duration.is_some());
    }

    fn set_resolution(&self, text: Option<&str>) {
        self.resolution.set_label(text.unwrap_or(""));
        self.resolution.set_visible(text.is_some());
    }

    fn apply_meta(&self, name: &str, meta: &thumb::VideoMeta, hover_duration: Option<i64>) {
        if self.recent.get().is_none() && meta.duration_secs > 0.0 && meta.duration_secs.is_finite() {
            let formatted = crate::format_time(meta.duration_secs as u64);
            self.duration.set_label(&formatted);
            self.duration.set_visible(true);
        } else {
            self.set_duration(hover_duration);
        }
        let res = format_resolution_badge(meta.width, meta.height);
        self.set_resolution(res.as_deref());
        let tooltip = format_video_tooltip(name, meta, hover_duration);
        self.set_tooltip(&tooltip);
    }

    fn set_tooltip(&self, summary: &str) {
        let tooltip = match self.recent.get() {
            Some(play) if play.finished => format!("{summary}\nWatched"),
            Some(play) if play.duration_ms > 0 => format!(
                "{summary}\nStopped at {} / {}",
                format_position(play.position_ms), format_position(play.duration_ms),
            ),
            Some(play) => format!("{summary}\nStopped at {}", format_position(play.position_ms)),
            None => summary.to_owned(),
        };
        self.container.set_tooltip_text(Some(&tooltip));
    }

    fn bind(
        self: &Rc<Self>, item: &gtk::ListItem, previews: &Rc<Previews>,
        recent: &RefCell<HashMap<String, RecentPlay>>,
    ) {
        let Some(value) = item.item().and_downcast::<gtk::StringObject>() else {
            return;
        };
        let path_str = value.string().to_string();
        let path = PathBuf::from(&path_str);
        let kind = scan::kind_of(&path);
        let is_video = kind == Some(scan::Kind::Video);
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        self.path.replace(Some(path_str.clone()));
        self.controls.bind(Some(path.clone()));
        let play = recent.borrow().get(&path_str).copied();
        self.recent.set(play);
        self.progress.set_visible(play.is_some());
        if let Some(play) = play {
            let fraction = if play.finished {
                1.0
            } else if play.duration_ms > 0 {
                (play.position_ms as f64 / play.duration_ms as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            self.progress.set_fraction(fraction);
            self.duration.set_label(&if play.finished {
                "Watched".to_owned()
            } else {
                format_position(play.position_ms)
            });
            self.duration.set_visible(true);
        }

        let name = path.file_name().map_or_else(
            || path_str.clone(),
            |name| name.to_string_lossy().into_owned(),
        );
        self.caption.set_label(&name);
        self.set_tooltip(&name);
        let media_kind = if is_video { "Video" } else { "Photo" };
        item.set_accessible_label(&format!("{name}, {media_kind}"));

        self.placeholder.set_icon_name(Some(if is_video {
            "video-x-generic-symbolic"
        } else {
            "image-x-generic-symbolic"
        }));
        self.placeholder.set_visible(true);
        self.badge.set_visible(is_video);
        self.set_resolution(None);

        if is_video {
            let cached_meta = previews.metas.borrow().get(&path_str).cloned();
            let hover_duration = previews.durations.borrow().get(&path_str).copied();
            if let Some(meta) = cached_meta {
                self.apply_meta(&name, &meta, hover_duration);
            } else {
                self.set_duration(hover_duration);
                let weak = Rc::downgrade(self);
                let weak_previews = Rc::downgrade(previews);
                let expected_path = path_str.clone();
                let meta_name = name;
                let epoch = previews.meta_epoch.get();
                thumb::request_meta(path.clone(), move |meta| {
                    let (Some(tile), Some(meta)) = (weak.upgrade(), meta) else {
                        return;
                    };
                    let mut hover_duration = None;
                    if let Some(previews) = weak_previews.upgrade() {
                        if previews.meta_epoch.get() == epoch {
                            previews.metas.borrow_mut().insert(expected_path.clone(), meta.clone());
                            hover_duration = previews.durations.borrow().get(&expected_path).copied();
                        }
                    }
                    if tile.matches(&expected_path, generation) {
                        tile.apply_meta(&meta_name, &meta, hover_duration);
                    }
                });
            }
        } else {
            self.set_duration(None);
        }

        if let Some(kind) = kind {
            let weak = Rc::downgrade(self);
            thumb::request(path, kind, move |thumbnail| {
                let (Some(tile), Some(path)) = (weak.upgrade(), thumbnail) else {
                    return;
                };
                if tile.matches(&path_str, generation) {
                    if let Ok(texture) = gdk::Texture::from_filename(path) {
                        tile.thumbnail.set_paintable(Some(&texture));
                        tile.thumbnail.set_visible(true);
                        tile.placeholder.set_visible(false);
                    }
                }
            });
        }
    }

    fn cancel_hover(self: &Rc<Self>, previews: &Previews) {
        if let Some(id) = self.hover_timer.borrow_mut().take() {
            id.remove();
        }
        previews.stop_for(self);
    }

    fn close_menu(&self) {
        let menu = self.menu.upgrade();
        self.menu.set(None);
        if let Some(menu) = menu {
            menu.popdown();
        }
    }

    fn unbind(self: &Rc<Self>, item: &gtk::ListItem, previews: &Previews) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.path.replace(None);
        self.recent.set(None);
        self.progress.set_visible(false);
        self.set_hovered(false);
        self.controls.bind(None);
        self.cancel_hover(previews);
        self.close_menu();
        self.thumbnail.set_paintable(Option::<&gdk::Paintable>::None);
        self.thumbnail.set_visible(false);
        self.placeholder.set_icon_name(None);
        self.placeholder.set_visible(false);
        self.badge.set_visible(false);
        self.set_duration(None);
        self.set_resolution(None);
        self.caption.set_label("");
        self.container.set_tooltip_text(None);
        item.set_accessible_label("");
    }

    fn set_hovered(&self, hovered: bool) {
        self.hovered.set(hovered);
        self.controls.set_hovered(hovered);
    }

    fn start_hover(self: &Rc<Self>, frame: &gtk::Overlay, previews: &Rc<Previews>) {
        let Some(path) = self.path.borrow().clone() else {
            return;
        };
        if scan::kind_of(Path::new(&path)) != Some(scan::Kind::Video)
            || !animations_enabled(frame)
            || !in_active_window(frame)
        {
            return;
        }
        self.cancel_hover(previews);
        let generation = self.generation.get();
        let weak_tile = Rc::downgrade(self);
        let weak_frame = frame.downgrade();
        let weak_previews = Rc::downgrade(previews);
        let id = glib::timeout_add_local_once(Duration::from_millis(150), move || {
            let (Some(tile), Some(frame), Some(previews)) = (
                weak_tile.upgrade(),
                weak_frame.upgrade(),
                weak_previews.upgrade(),
            ) else {
                return;
            };
            tile.hover_timer.borrow_mut().take();
            if tile.matches(&path, generation) && frame.is_mapped()
                && animations_enabled(&frame) && in_active_window(&frame)
            {
                if let Some(surface) = frame.native().and_then(|native| native.surface()) {
                    tile.play_preview(&previews, surface, path, generation);
                }
            }
        });
        self.hover_timer.replace(Some(id));
    }

    fn play_preview(
        self: &Rc<Self>,
        previews: &Rc<Previews>,
        surface: gdk::Surface,
        path: String,
        generation: u64,
    ) {
        previews.stop();

        let media = gtk::MediaFile::new();
        media.set_loop(true);
        media.realize(&surface);
        self.video.set_paintable(Some(&media));

        let weak_tile = Rc::downgrade(self);
        let weak_previews = Rc::downgrade(previews);
        let expected_path = path.clone();
        let notify = media.connect_notify_local(None, move |media, property| {
            if !matches!(property.name(), "duration" | "prepared" | "has-video" | "ended" | "error") {
                return;
            }
            if let (Some(tile), Some(previews)) = (weak_tile.upgrade(), weak_previews.upgrade()) {
                if tile.matches(&expected_path, generation) {
                    previews.update(&tile, &expected_path, media);
                }
            }
        });
        previews.active.replace(Some(Preview {
            tile: Rc::downgrade(self),
            media: media.clone(),
            surface,
            notify,
        }));
        media.set_filename(Some(Path::new(&path)));
        previews.update(self, &path, &media);
    }
}

fn animations_enabled(widget: &impl IsA<gtk::Widget>) -> bool {
    widget.settings().property::<bool>("gtk-enable-animations")
}

fn format_duration(microseconds: i64) -> String {
    crate::format_time((microseconds.max(0) / 1_000_000) as u64)
}

fn format_position(milliseconds: i64) -> String {
    crate::format_time((milliseconds.max(0) / 1000) as u64)
}

fn format_resolution_badge(width: u32, height: u32) -> Option<String> {
    if width == 0 || height == 0 {
        return None;
    }
    let short = width.min(height);
    let long = width.max(height);
    let label = if long >= 7680 || short >= 4320 {
        "8K".to_owned()
    } else if long >= 3840 || short >= 2160 {
        "4K".to_owned()
    } else if long >= 2560 || short >= 1440 {
        "1440p".to_owned()
    } else if long >= 1920 || short >= 1080 {
        "1080p".to_owned()
    } else if long >= 1280 || short >= 720 {
        "720p".to_owned()
    } else if short >= 480 {
        "480p".to_owned()
    } else if short >= 360 {
        "360p".to_owned()
    } else {
        format!("{short}p")
    };
    Some(label)
}

fn format_video_tooltip(
    name: &str,
    meta: &thumb::VideoMeta,
    hover_duration: Option<i64>,
) -> String {
    let mut details = Vec::new();
    if meta.width > 0 && meta.height > 0 {
        if let Some(badge) = format_resolution_badge(meta.width, meta.height) {
            details.push(format!("{}×{} ({badge})", meta.width, meta.height));
        } else {
            details.push(format!("{}×{}", meta.width, meta.height));
        }
    }
    if !meta.codec.is_empty() {
        details.push(meta.codec.clone());
    }
    if meta.duration_secs > 0.0 && meta.duration_secs.is_finite() {
        details.push(crate::format_time(meta.duration_secs as u64));
    } else if let Some(us) = hover_duration {
        details.push(format_duration(us));
    }
    if details.is_empty() {
        name.to_owned()
    } else {
        format!("{name}\n{}", details.join(" • "))
    }
}

fn in_active_window(widget: &impl IsA<gtk::Widget>) -> bool {
    widget.root().and_downcast::<gtk::Window>().is_some_and(|window| window.is_active())
}

pub fn build(
    window: &adw::ApplicationWindow, on_menu: MenuFn, open_video: VideoFn,
    feedback: crate::ops::Feedback, activity: &Rc<Activity>,
) -> Grid {
    let model = gtk::StringList::new(&[]);
    let selection = gtk::SingleSelection::new(Some(model.clone()));
    selection.set_autoselect(false);
    selection.set_can_unselect(true);
    let factory = gtk::SignalListItemFactory::new();
    let tiles = Rc::new(RefCell::new(HashMap::<usize, Rc<Tile>>::new()));
    let previews = Rc::new(Previews::default());
    let recent = Rc::new(RefCell::new(HashMap::new()));

    {
        let (tiles, previews, selection) = (tiles.clone(), previews.clone(), selection.downgrade());
        let activity = activity.clone();
        factory.connect_setup(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            let (tile, container, frame) = Tile::new(item, &activity);

            let hover = gtk::EventControllerMotion::new();
            let weak_tile = Rc::downgrade(&tile);
            hover.connect_enter(move |_, _, _| {
                if let Some(tile) = weak_tile.upgrade() {
                    tile.set_hovered(true);
                }
            });
            let weak_tile = Rc::downgrade(&tile);
            hover.connect_leave(move |_| {
                if let Some(tile) = weak_tile.upgrade() {
                    tile.set_hovered(false);
                }
            });
            let weak_tile = Rc::downgrade(&tile);
            hover.connect_motion(move |_, _, _| {
                if let Some(tile) = weak_tile.upgrade().filter(|tile| !tile.hovered.get()) {
                    tile.set_hovered(true);
                }
            });
            container.add_controller(hover);

            let motion = gtk::EventControllerMotion::new();
            let weak_tile = Rc::downgrade(&tile);
            let weak_previews = Rc::downgrade(&previews);
            motion.connect_enter(move |controller, _, _| {
                if let (Some(tile), Some(previews), Some(frame)) = (
                    weak_tile.upgrade(),
                    weak_previews.upgrade(),
                    controller.widget().and_downcast::<gtk::Overlay>(),
                ) {
                    tile.start_hover(&frame, &previews);
                }
            });
            let weak_tile = Rc::downgrade(&tile);
            let weak_previews = Rc::downgrade(&previews);
            motion.connect_leave(move |_| {
                if let (Some(tile), Some(previews)) = (weak_tile.upgrade(), weak_previews.upgrade()) {
                    tile.cancel_hover(&previews);
                }
            });
            frame.add_controller(motion);

            let click = gtk::GestureClick::new();
            click.set_button(3);
            let weak_tile = Rc::downgrade(&tile);
            let weak_item = item.downgrade();
            let selection = selection.clone();
            let on_menu = on_menu.clone();
            click.connect_pressed(move |gesture, _, _, _| {
                let (Some(tile), Some(item), Some(selection), Some(anchor)) = (
                    weak_tile.upgrade(),
                    weak_item.upgrade(),
                    selection.upgrade(),
                    gesture.widget(),
                ) else {
                    return;
                };
                let position = item.position();
                let Some(value) = selection.item(position).and_downcast::<gtk::StringObject>() else {
                    return;
                };
                let path = value.string();
                let generation = tile.generation.get();
                if tile.matches(path.as_str(), generation) {
                    selection.set_selected(position);
                    if let Some(menu) = on_menu(&anchor, PathBuf::from(path.as_str())) {
                        tile.menu.set(Some(&menu));
                    }
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                }
            });
            container.add_controller(click);

            let weak_tile = Rc::downgrade(&tile);
            let weak_previews = Rc::downgrade(&previews);
            frame.connect_unmap(move |_| {
                if let (Some(tile), Some(previews)) = (weak_tile.upgrade(), weak_previews.upgrade()) {
                    tile.cancel_hover(&previews);
                    tile.set_hovered(false);
                    tile.close_menu();
                }
            });

            tiles.borrow_mut().insert(item.as_ptr() as usize, tile);
        });
    }

    {
        let (tiles, previews, recent) = (tiles.clone(), previews.clone(), recent.clone());
        factory.connect_bind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            let tile = tiles.borrow().get(&(item.as_ptr() as usize)).cloned();
            if let Some(tile) = tile {
                tile.bind(item, &previews, &recent);
            }
        });
    }
    {
        let (tiles, previews) = (tiles.clone(), previews.clone());
        factory.connect_unbind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            let tile = tiles.borrow().get(&(item.as_ptr() as usize)).cloned();
            if let Some(tile) = tile {
                tile.unbind(item, &previews);
            }
        });
    }
    {
        let (tiles, previews) = (tiles.clone(), previews.clone());
        factory.connect_teardown(move |_, item| {
            let tile = tiles.borrow_mut().remove(&(item.as_ptr() as usize));
            if let Some(tile) = tile {
                tile.cancel_hover(&previews);
                tile.close_menu();
            }
        });
    }

    let view = gtk::GridView::new(Some(selection.clone()), Some(factory));
    view.add_css_class("media-grid");
    view.set_orientation(gtk::Orientation::Vertical);
    view.set_min_columns(1);
    view.set_max_columns(16);
    view.set_single_click_activate(false);
    {
        let (tiles, weak_window, view, selection) =
            (tiles.clone(), window.downgrade(), view.downgrade(), selection.downgrade());
        let activity = activity.clone();
        activity::connect_shortcuts(window, move |edit| {
            let (Some(window), Some(view)) = (weak_window.upgrade(), view.upgrade()) else { return false };
            if !view.is_mapped() {
                return false;
            }
            let focus = gtk::prelude::GtkWindowExt::focus(&window);
            if focus.as_ref().is_some_and(|focus| {
                focus.is::<gtk::Editable>() || focus.ancestor(gtk::Popover::static_type()).is_some()
            }) {
                return false;
            }
            let tile = {
                let tiles = tiles.borrow();
                tiles.values().find(|tile| tile.hovered.get() && tile.container.is_mapped()
                    && tile.path.borrow().is_some())
                    .or_else(|| tiles.values().find(|tile| {
                        focus.as_ref().is_some_and(|focus| tile.container.parent().is_some_and(|cell| {
                            *focus == cell || focus.is_ancestor(&cell)
                        }))
                    }))
                    .cloned()
            };
            if let Some(tile) = tile {
                return tile.controls.edit(edit);
            }
            if focus.as_ref().is_some_and(|focus| {
                focus == view.upcast_ref::<gtk::Widget>() || focus.is_ancestor(&view)
            }) {
                if let Some(item) = selection.upgrade().and_then(|selection| selection.selected_item())
                    .and_downcast::<gtk::StringObject>()
                {
                    activity.edit(PathBuf::from(item.string().as_str()), edit);
                    return true;
                }
            }
            false
        });
    }
    let cancel_hover: Rc<dyn Fn()> = {
        let (tiles, previews) = (tiles.clone(), previews.clone());
        Rc::new(move || {
            for tile in tiles.borrow().values() {
                tile.cancel_hover(&previews);
            }
        })
    };
    {
        let previews = previews.clone();
        view.connect_unmap(move |_| {
            let bound_tiles: Vec<_> = tiles.borrow().values().cloned().collect();
            for tile in bound_tiles {
                tile.cancel_hover(&previews);
                tile.close_menu();
            }
        });
    }
    {
        let model = model.downgrade();
        let cancel_hover = cancel_hover.clone();
        view.connect_activate(move |view, position| {
            if let Some(path) = model.upgrade().and_then(|model| model.string(position)) {
                let path = PathBuf::from(path.as_str());
                if scan::kind_of(&path) == Some(scan::Kind::Video) {
                    cancel_hover();
                    open_video(view, path);
                } else {
                    crate::ops::open_with_system(&path, &feedback);
                }
            }
        });
    }

    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .vexpand(true)
        .hexpand(true)
        .child(&view)
        .build();

    Grid {
        scrolled,
        view,
        model,
        selection,
        recent,
        clear_durations: Rc::new(move || {
            previews.durations.borrow_mut().clear();
            previews.metas.borrow_mut().clear();
            previews.meta_epoch.set(previews.meta_epoch.get().wrapping_add(1));
        }),
        cancel_hover,
    }
}
