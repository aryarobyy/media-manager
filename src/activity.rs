use std::{
    cell::{Cell, RefCell},
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
};

use gtk::{gdk, gio, glib, prelude::*};
use rusqlite::{Transaction, TransactionBehavior};

use crate::{
    db::{FileStamp, ItemMeta, RecentPlay},
    ops::{with_db, Feedback},
};

pub const TOP_RATING: u8 = 4;

#[derive(Clone, Copy)]
pub enum Edit {
    Favorite,
    Rating(u8),
}

pub enum Change {
    Meta { before: ItemMeta, after: ItemMeta },
    Recent,
}

#[derive(Clone)]
enum Job {
    Edit(PathBuf, Edit),
    Recent(PathBuf, RecentPlay),
}

pub struct Activity {
    controls: RefCell<Vec<Weak<Controls>>>,
    jobs: RefCell<VecDeque<Job>>,
    feedback: Feedback,
    changed: Box<dyn Fn(Change)>,
}

impl Activity {
    pub fn new(feedback: Feedback, changed: impl Fn(Change) + 'static) -> Rc<Self> {
        Rc::new(Self {
            controls: RefCell::new(Vec::new()),
            jobs: RefCell::new(VecDeque::new()),
            feedback,
            changed: Box::new(changed),
        })
    }

    pub fn edit(self: &Rc<Self>, path: PathBuf, edit: Edit) {
        self.enqueue(Job::Edit(path, edit));
    }

    pub fn record(self: &Rc<Self>, path: PathBuf, play: RecentPlay) {
        self.enqueue(Job::Recent(path, play));
    }

    pub fn pending_play(&self, path: &Path, stamp: FileStamp) -> Option<RecentPlay> {
        self.jobs.borrow().iter().rev().find_map(|job| match job {
            Job::Recent(saved_path, play) if saved_path.as_path() == path && play.stamp == stamp => Some(*play),
            _ => None,
        })
    }

    fn enqueue(self: &Rc<Self>, job: Job) {
        let mut jobs = self.jobs.borrow_mut();
        let start = jobs.is_empty();
        jobs.push_back(job);
        drop(jobs);
        if !start {
            return;
        }
        let activity = self.clone();
        let hold = gio::Application::default().map(|app| app.hold());
        let _task = glib::spawn_future_local(async move {
            loop {
                let job = activity.jobs.borrow().front().cloned();
                let Some(job) = job else { break };
                let (path, result) = match job {
                    Job::Edit(path, edit) => {
                        let target = path.clone();
                        let result = with_db(move |db| {
                            let transaction = Transaction::new_unchecked(&db.0, TransactionBehavior::Immediate)?;
                            if FileStamp::read(&target).is_none() {
                                return Ok(None);
                            }
                            let before = db.meta_of(&target)?;
                            match edit {
                                Edit::Favorite => db.set_favorite(&target, !before.favorite)?,
                                Edit::Rating(value) => db.set_rating(
                                    &target, if value == before.rating { 0 } else { value },
                                )?,
                            }
                            let after = db.meta_of(&target)?;
                            transaction.commit()?;
                            Ok(Some(Change::Meta { before, after }))
                        }).await;
                        (path, result)
                    }
                    Job::Recent(path, play) => {
                        let target = path.clone();
                        let result = with_db(move |db| {
                            Ok(db.save_recent_play(&target, play)?.then_some(Change::Recent))
                        }).await;
                        (path, result)
                    }
                };
                match result {
                    Ok(Some(change)) => {
                        if let Change::Meta { after, .. } = &change {
                            let controls: Vec<_> = activity.controls.borrow().iter()
                                .filter_map(Weak::upgrade).collect();
                            for controls in controls {
                                if controls.path.borrow().as_deref() == Some(path.as_path()) {
                                    controls.revision.set(controls.revision.get().wrapping_add(1));
                                    controls.meta.set(*after);
                                    controls.sync();
                                }
                            }
                        }
                        (activity.changed)(change);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        eprintln!("Could not save media activity for {}: {error}", path.display());
                        (activity.feedback)("Could not save media activity");
                    }
                }
                activity.jobs.borrow_mut().pop_front();
            }
            drop(hold);
        });
    }
}

pub struct Controls {
    pub widget: gtk::Box,
    activity: Rc<Activity>,
    path: RefCell<Option<PathBuf>>,
    revision: Cell<u64>,
    meta: Cell<ItemMeta>,
    compact: bool,
    hovered: Cell<bool>,
    heart: gtk::Button,
    stars: gtk::Box,
    star_labels: Vec<gtk::Label>,
}

impl Controls {
    pub fn new(activity: &Rc<Activity>, compact: bool) -> Rc<Self> {
        let orientation = if compact { gtk::Orientation::Vertical } else { gtk::Orientation::Horizontal };
        let widget = gtk::Box::new(orientation, 2);
        widget.add_css_class("item-meta");
        let heart = gtk::Button::new();
        heart.set_halign(gtk::Align::Start);
        widget.append(&heart);
        let stars = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let labels: Vec<_> = (1..=5).map(|rating| {
            let button = gtk::Button::new();
            let label = gtk::Label::new(Some("☆"));
            let mut description = format!("Toggle {rating}-star rating");
            if compact {
                description.push_str(&format!(" ({rating})"));
            }
            button.set_child(Some(&label));
            button.set_tooltip_text(Some(&description));
            button.update_property(&[gtk::accessible::Property::Label(&description)]);
            if compact {
                button.set_focusable(false);
            }
            stars.append(&button);
            (button, label)
        }).collect();
        widget.append(&stars);
        if compact {
            widget.add_css_class("tile-meta");
            heart.set_focusable(false);
        }

        let controls = Rc::new(Self {
            widget, activity: activity.clone(), path: RefCell::new(None),
            revision: Cell::new(0), meta: Cell::new(ItemMeta::default()), compact,
            hovered: Cell::new(false), heart, stars,
            star_labels: labels.iter().map(|(_, label)| label.clone()).collect(),
        });
        let weak = Rc::downgrade(&controls);
        controls.heart.connect_clicked(move |_| {
            if let Some(controls) = weak.upgrade() {
                controls.edit(Edit::Favorite);
            }
        });
        for (index, (button, _)) in labels.into_iter().enumerate() {
            let weak = Rc::downgrade(&controls);
            button.connect_clicked(move |_| {
                if let Some(controls) = weak.upgrade() {
                    controls.edit(Edit::Rating(index as u8 + 1));
                }
            });
        }
        {
            let mut registered = activity.controls.borrow_mut();
            registered.retain(|controls| controls.strong_count() > 0);
            registered.push(Rc::downgrade(&controls));
        }
        controls.sync();
        controls
    }

    pub fn bind(self: &Rc<Self>, path: Option<PathBuf>) {
        let revision = self.revision.get().wrapping_add(1);
        self.revision.set(revision);
        self.path.replace(path.clone());
        self.meta.set(ItemMeta::default());
        self.sync();
        let Some(path) = path else { return };
        let weak = Rc::downgrade(self);
        let _task = glib::spawn_future_local(async move {
            let current = || weak.upgrade().filter(|controls| controls.revision.get() == revision);
            if current().is_none() {
                return;
            }
            let result = with_db(move |db| db.meta_of(&path)).await;
            if let Some(controls) = current() {
                match result {
                    Ok(meta) => {
                        controls.meta.set(meta);
                        controls.sync();
                    }
                    Err(error) => eprintln!("Could not read item rating and favorite: {error}"),
                }
            }
        });
    }

    pub fn set_hovered(&self, hovered: bool) {
        self.hovered.set(hovered);
        self.sync();
    }

    pub fn edit(&self, edit: Edit) -> bool {
        let Some(path) = self.path.borrow().clone() else { return false };
        self.activity.edit(path, edit);
        true
    }

    fn sync(&self) {
        let bound = self.path.borrow().is_some();
        let ItemMeta { favorite, rating } = self.meta.get();
        let hovered = self.hovered.get();
        self.widget.set_sensitive(bound);
        let show_heart = !self.compact || bound && (hovered || favorite);
        self.heart.set_opacity(if show_heart { 1.0 } else { 0.0 });
        self.heart.set_can_target(show_heart);
        self.stars.set_visible(!self.compact || bound && (hovered || rating > 0));
        self.heart.set_label(if favorite { "♥" } else { "♡" });
        let description = if favorite { "Remove favorite (H)" } else { "Add favorite (H)" };
        self.heart.set_tooltip_text(Some(description));
        self.heart.update_property(&[gtk::accessible::Property::Label(description)]);
        for (index, label) in self.star_labels.iter().enumerate() {
            label.set_label(if index < usize::from(rating) { "★" } else { "☆" });
        }
    }
}

pub fn connect_shortcuts(window: &impl IsA<gtk::Window>, edit: impl Fn(Edit) -> bool + 'static) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let held = Rc::new(RefCell::new(HashSet::new()));
    keys.connect_key_pressed({
        let held = held.clone();
        let window = window.upcast_ref::<gtk::Window>().downgrade();
        move |_, key, code, modifiers| {
            use gdk::{Key, ModifierType as Mods};
            if modifiers.intersects(Mods::CONTROL_MASK | Mods::ALT_MASK | Mods::SUPER_MASK
                | Mods::META_MASK | Mods::HYPER_MASK)
            {
                return glib::Propagation::Proceed;
            }
            let focus = window.upgrade().and_then(|window| gtk::prelude::GtkWindowExt::focus(&window));
            if focus.is_some_and(|widget| {
                widget.is::<gtk::Editable>() || widget.ancestor(gtk::Popover::static_type()).is_some()
            }) {
                return glib::Propagation::Proceed;
            }
            let action = match key {
                Key::h | Key::H => Edit::Favorite,
                Key::_0 | Key::KP_0 => Edit::Rating(0),
                Key::_1 | Key::KP_1 => Edit::Rating(1),
                Key::_2 | Key::KP_2 => Edit::Rating(2),
                Key::_3 | Key::KP_3 => Edit::Rating(3),
                Key::_4 | Key::KP_4 => Edit::Rating(4),
                Key::_5 | Key::KP_5 => Edit::Rating(5),
                _ => return glib::Propagation::Proceed,
            };
            let repeated = held.borrow().contains(&code);
            if repeated || edit(action) {
                held.borrow_mut().insert(code);
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        }
    });
    keys.connect_key_released({
        let held = held.clone();
        move |_, _, code, _| { held.borrow_mut().remove(&code); }
    });
    window.connect_is_active_notify(move |window| {
        if !window.is_active() {
            held.borrow_mut().clear();
        }
    });
    window.upcast_ref::<gtk::Window>().add_controller(keys);
}
