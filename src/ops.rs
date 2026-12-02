use std::{
    cell::RefCell,
    collections::HashSet,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc,
    time::Duration,
};

use adw::prelude::*;
use gtk::{gio, glib};

use crate::{activity::{Activity, Controls}, db::{Db, FileStamp, PathSnapshot}, fsops, scan};

pub type Feedback = Rc<dyn Fn(&str)>;
pub type ShowToast = Rc<dyn Fn(adw::Toast)>;
pub type PathChanged = Rc<dyn Fn(&Path, Option<&Path>, Option<(FileStamp, FileStamp)>)>;

#[derive(Default)]
pub struct ItemMenu {
    open: glib::WeakRef<gtk::Popover>,
    busy: Rc<RefCell<HashSet<PathBuf>>>,
}

impl ItemMenu {
    pub fn is_busy(&self, path: &Path) -> bool {
        self.busy.borrow().contains(path)
    }

    pub fn close(&self) {
        let open = self.open.upgrade();
        self.open.set(None);
        if let Some(open) = open {
            open.popdown();
        }
    }
}

/// Opens the same menu for tile, toolbar and keyboard activation.
pub fn show_menu(
    parent: &gtk::Widget,
    path: PathBuf,
    refresh: Rc<dyn Fn()>,
    feedback: Feedback,
    path_changed: PathChanged,
    toasts: ShowToast,
    state: &ItemMenu,
    activity: &Rc<Activity>,
) -> Option<gtk::Popover> {
    state.close();
    if state.is_busy(&path) {
        feedback("A file operation is already in progress");
        return None;
    }
    if !parent.is_mapped() {
        return None;
    }
    let popover = gtk::Popover::new();
    popover.set_parent(parent);
    popover.connect_closed(|popover| {
        if popover.parent().is_some() {
            popover.unparent();
        }
    });

    let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let controls = Controls::new(activity, false);
    controls.bind(Some(path.clone()));
    content.append(&controls.widget);
    content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    popover.connect_closed(move |_| controls.bind(None));
    let menu = Menu {
        path,
        refresh,
        feedback,
        path_changed,
        toasts,
        busy: state.busy.clone(),
    };
    if scan::kind_of(&menu.path) == Some(scan::Kind::Video) {
        let menu = menu.clone();
        let weak = popover.downgrade();
        append_button(&content, "Buka dengan aplikasi sistem", move || {
            if let Some(popover) = weak.upgrade() {
                popover.popdown();
            }
            open_with_system(&menu.path, &menu.feedback);
        });
    }
    let actions: [(&str, fn(&Menu, &gtk::Popover)); 5] = [
        ("Rename", Menu::rename),
        ("Move to…", Menu::move_to_folder),
        ("Move to Trash", Menu::trash),
        ("Add to album…", Menu::album),
        ("Add tag…", Menu::tag),
    ];
    for (label, action) in actions {
        let weak = popover.downgrade();
        let menu = menu.clone();
        append_button(&content, label, move || {
            if let Some(popover) = weak.upgrade() {
                action(&menu, &popover);
            }
        });
    }
    popover.set_child(Some(&content));
    state.open.set(Some(&popover));
    popover.popup();
    content.child_focus(gtk::DirectionType::TabForward);
    Some(popover)
}

#[derive(Clone)]
struct Menu {
    path: PathBuf,
    refresh: Rc<dyn Fn()>,
    feedback: Feedback,
    path_changed: PathChanged,
    toasts: ShowToast,
    busy: Rc<RefCell<HashSet<PathBuf>>>,
}

impl Menu {
    fn rename(&self, popover: &gtk::Popover) {
        let Some(name) = self.path.file_name() else {
            self.failure("Could not rename the item", "missing filename");
            return;
        };
        let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let weak = popover.downgrade();
        let menu = self.clone();
        let entry = append_entry(&content, &name.to_string_lossy(), "New filename", move |name| {
            let Some(popover) = weak.upgrade() else {
                return;
            };
            let name = name.to_owned();
            let old = menu.path.clone();
            let destination = old.with_file_name(&name);
            let Some(operation) = menu.begin(Some(&destination)) else { return };
            let menu = menu.clone();
            popover.popdown();
            let _task = glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(move || {
                    let before = FileStamp::read(&old);
                    let new = fsops::rename_in_place(&old, &name)?;
                    let stamps = before.zip(FileStamp::read(&new));
                    let links = Db::connect_default().and_then(|db| db.rename_path(&old, &new, stamps));
                    Ok::<_, std::io::Error>((new, stamps, links))
                }).await;
                match result {
                    Ok(Ok((new, stamps, links))) => {
                        menu.finish_move(&new, stamps, links);
                    }
                    Ok(Err(error)) => menu.failure("Could not rename the item", error),
                    Err(_) => menu.failure("Could not rename the item", "worker failed"),
                }
                drop(operation);
            });
        });
        popover.set_child(Some(&content));
        entry.grab_focus();
    }

    fn move_to_folder(&self, popover: &gtk::Popover) {
        let Some(name) = self.path.file_name().map(|name| name.to_os_string()) else {
            self.failure("Could not move the item", "missing filename");
            return;
        };
        let window = host_window(popover);
        let menu = self.clone();
        popover.popdown();
        // GTK's FileDialog returns a GIO file because std has no native folder picker.
        gtk::FileDialog::new().select_folder(window.as_ref(), gio::Cancellable::NONE, move |result| {
            let Some(folder) = local_folder(result, &menu.feedback) else {
                return;
            };
            let new = folder.join(&name);
            if menu.path == new {
                return;
            }
            let Some(operation) = menu.begin(Some(&new)) else { return };
            let progress = adw::Toast::new("Moving file…");
            progress.set_timeout(0);
            let title = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let spinner = gtk::Spinner::new();
            spinner.start();
            title.append(&spinner);
            let label = gtk::Label::new(Some("Moving file…"));
            title.append(&label);
            progress.set_custom_title(Some(&title));
            (menu.toasts)(progress.clone());
            let menu = menu.clone();
            let old = menu.path.clone();
            let _task = glib::spawn_future_local(async move {
                // Drain a bounded channel on the GLib main context at most ten times a second.
                let (progress_tx, progress_rx) = mpsc::sync_channel::<(u64, u64)>(1);
                let updates = glib::timeout_add_local(Duration::from_millis(100), move || {
                    if let Ok((copied, total)) = progress_rx.try_recv() {
                        let percent = if total == 0 {
                            100.0
                        } else {
                            100.0 * copied.min(total) as f64 / total as f64
                        };
                        label.set_text(&format!("Moving file… {percent:.0}%"));
                    }
                    glib::ControlFlow::Continue
                });
                let result = gio::spawn_blocking(move || {
                    let before = FileStamp::read(&old);
                    let destination = fsops::move_to_dir(&old, &folder, |copied, total| {
                        if copied != 0 || total == 0 {
                            let _ = progress_tx.try_send((copied, total));
                        }
                    })?;
                    let stamps = before.zip(FileStamp::read(&destination));
                    let links = Db::connect_default().and_then(|db| db.rename_path(&old, &destination, stamps));
                    Ok::<_, std::io::Error>((destination, stamps, links))
                }).await;
                updates.remove();
                progress.dismiss();
                match result {
                    Ok(Ok((destination, stamps, links))) => {
                        if menu.finish_move(&destination, stamps, links) {
                            (menu.feedback)("File moved");
                        }
                    }
                    Ok(Err(error)) => menu.failure("Could not move the item", error),
                    Err(_) => menu.failure("Could not move the item", "worker failed"),
                }
                drop(operation);
            });
        });
    }

    fn trash(&self, popover: &gtk::Popover) {
        let Some(window) = host_window(popover) else {
            self.failure("Could not confirm Move to Trash", "missing parent window");
            return;
        };
        let filename = self
            .path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy();
        let body = format!(
            "“{filename}” will be moved to Trash. Its library metadata and playback history will be removed."
        );
        let dialog = adw::AlertDialog::new(Some("Move to Trash?"), Some(&body));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("trash", "Move to Trash");
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("trash", adw::ResponseAppearance::Destructive);
        let menu = self.clone();
        dialog.connect_response(Some("trash"), move |_, _| menu.trash_confirmed());
        popover.popdown();
        dialog.present(Some(&window));
    }

    fn trash_confirmed(&self) {
        let Some(operation) = self.begin(None) else { return };
        let menu = self.clone();
        let old = menu.path.clone();
        let _task = glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                // Exclude older entries from repeated trashing of the same original path.
                let existing = trash_entries(&old);
                let stamp = FileStamp::read(&old);
                // GIO handles the freedesktop Trash spec, for which std has no API.
                gio::File::for_path(&old).trash(gio::Cancellable::NONE)?;
                let snapshot = Db::connect_default().and_then(|db| {
                    match db.forget_path(&old) {
                        Ok(snapshot) => Ok((snapshot, Ok(()))),
                        Err(error) => Ok((db.snapshot_path(&old)?, Err(error))),
                    }
                });
                let entry = existing.and_then(|existing| find_new_trash_entry(&old, &existing));
                Ok::<_, glib::Error>((stamp, entry, snapshot))
            }).await;
            match result {
                Ok(Ok((stamp, entry, snapshot))) => {
                    (menu.path_changed)(&menu.path, None, None);
                    let (status, snapshot) = match snapshot {
                        Ok((snapshot, Ok(()))) => ("Moved to Trash", Some(snapshot)),
                        Ok((snapshot, Err(error))) => {
                            eprintln!("Could not remove links for {}: {error}", menu.path.display());
                            ("Moved to Trash, but links could not be removed", Some(snapshot))
                        }
                        Err(error) => {
                            eprintln!("Could not save links for {}: {error}", menu.path.display());
                            ("Moved to Trash, but links could not be saved", None)
                        }
                    };
                    (menu.refresh)();
                    match entry {
                        Ok(entry) => menu.offer_undo(status, snapshot, stamp, entry),
                        Err(error) => {
                            eprintln!("Could not identify the item in Trash: {error}");
                            (menu.feedback)(status);
                            (menu.feedback)("Undo is unavailable because the Trash entry could not be found");
                        }
                    }
                }
                Ok(Err(error)) => menu.failure("Could not move the item to Trash", error),
                Err(_) => menu.failure("Could not move the item to Trash", "worker failed"),
            }
            drop(operation);
        });
    }

    fn offer_undo(
        &self, status: &str, snapshot: Option<PathSnapshot>, stamp: Option<FileStamp>,
        entry: TrashEntry,
    ) {
        let toast = adw::Toast::new(status);
        toast.set_use_markup(false);
        toast.set_button_label(Some("Undo"));
        toast.set_timeout(8);
        toast.set_priority(adw::ToastPriority::High);
        let undo = RefCell::new(Some((snapshot, entry)));
        let menu = self.clone();
        toast.connect_button_clicked(move |_| {
            let Some(operation) = menu.begin(None) else { return };
            let Some((snapshot, entry)) = undo.borrow_mut().take() else { return };
            let old = menu.path.clone();
            let menu = menu.clone();
            let _task = glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(move || {
                    if !trash_entries(&old)?.contains(&entry) {
                        return Err(glib::Error::new(gio::IOErrorEnum::NotFound, "Trash entry changed"));
                    }
                    // GIO restores from the desktop Trash backend because std cannot resolve trash:/// URIs.
                    gio::File::for_uri(&entry.uri).move_(
                        &gio::File::for_path(&old),
                        gio::FileCopyFlags::NONE,
                        gio::Cancellable::NONE,
                        None,
                    )?;
                    let stamps = stamp.zip(FileStamp::read(&old));
                    let links = snapshot.map_or(Ok(()), |snapshot| {
                        Db::connect_default().and_then(|db| db.restore_path(&old, &snapshot, stamps))
                    });
                    Ok::<_, glib::Error>(links)
                }).await;
                match result {
                    Ok(Ok(links)) => {
                        match links {
                            Ok(()) => (menu.feedback)("Restored from Trash"),
                            Err(error) => menu.failure("File restored, but links could not be restored", error),
                        }
                        (menu.refresh)();
                    }
                    Ok(Err(error)) if error.matches(gio::IOErrorEnum::Exists) => {
                        menu.failure("Could not restore: the original path is occupied", error);
                    }
                    Ok(Err(error)) => menu.failure("Could not restore the item from Trash", error),
                    Err(_) => menu.failure("Could not restore the item from Trash", "worker failed"),
                }
                drop(operation);
            });
        });
        (self.toasts)(toast);
    }

    fn album(&self, popover: &gtk::Popover) {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let existing = gtk::Box::new(gtk::Orientation::Vertical, 4);
        content.append(&existing);
        let add: Rc<dyn Fn(&str)> = {
            let weak = popover.downgrade();
            let menu = self.clone();
            Rc::new(move |name: &str| {
                if let Some(popover) = weak.upgrade() {
                    let name = name.trim().to_owned();
                    let path = menu.path.clone();
                    menu.save_links(&popover, "Could not add the item to the album", move |db| {
                        db.add_to_album(&name, &path)
                    });
                }
            })
        };
        let entry = {
            let add = add.clone();
            append_entry(&content, "", "New album name", move |name| add(name))
        };
        popover.set_child(Some(&content));
        entry.grab_focus();
        let existing = existing.downgrade();
        let menu = self.clone();
        let _task = glib::spawn_future_local(async move {
            match with_db(Db::albums).await {
                Ok(albums) => {
                    if let Some(existing) = existing.upgrade() {
                        for name in albums {
                            let add = add.clone();
                            let button = gtk::Button::with_label(&name);
                            button.add_css_class("flat");
                            button.connect_clicked(move |_| add(&name));
                            existing.append(&button);
                        }
                    }
                }
                Err(error) => menu.failure("Could not list albums", error),
            }
        });
    }

    fn tag(&self, popover: &gtk::Popover) {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let label = gtk::Label::new(None);
        label.set_wrap(true);
        content.append(&label);
        let weak = popover.downgrade();
        let menu = self.clone();
        let entry = append_entry(&content, "", "New tag", move |name| {
            if let Some(popover) = weak.upgrade() {
                let name = name.trim().to_owned();
                let path = menu.path.clone();
                menu.save_links(&popover, "Could not add the tag", move |db| db.add_tag(&path, &name));
            }
        });
        popover.set_child(Some(&content));
        entry.grab_focus();
        let (label, menu, path) = (label.downgrade(), self.clone(), self.path.clone());
        let _task = glib::spawn_future_local(async move {
            match with_db(move |db| db.tags_of(&path)).await {
                Ok(tags) => {
                    if let Some(label) = label.upgrade() {
                        let current = if tags.is_empty() {
                            "No tags".to_owned()
                        } else {
                            format!("Tags: {}", tags.join(", "))
                        };
                        label.set_text(&current);
                    }
                }
                Err(error) => menu.failure("Could not list tags for the item", error),
            }
        });
    }

    fn save_links(
        &self,
        popover: &gtk::Popover,
        failure: &'static str,
        write: impl FnOnce(&Db) -> rusqlite::Result<()> + Send + 'static,
    ) {
        let Some(operation) = self.begin(None) else { return };
        let menu = self.clone();
        popover.popdown();
        let _task = glib::spawn_future_local(async move {
            match with_db(write).await {
                Ok(()) => (menu.refresh)(),
                Err(error) => menu.failure(failure, error),
            }
            drop(operation);
        });
    }

    fn begin(&self, destination: Option<&Path>) -> Option<FileOperation> {
        let mut busy = self.busy.borrow_mut();
        if busy.contains(&self.path) || destination.is_some_and(|path| busy.contains(path)) {
            (self.feedback)("A file operation is already in progress");
            return None;
        }
        let mut paths = vec![self.path.clone()];
        paths.extend(destination.map(Path::to_path_buf));
        busy.extend(paths.iter().cloned());
        let hold = gio::Application::default().map(|app| app.hold());
        Some(FileOperation { busy: self.busy.clone(), paths, _hold: hold })
    }

    fn finish_move(
        &self, new_path: &Path, stamps: Option<(FileStamp, FileStamp)>, links: rusqlite::Result<()>,
    ) -> bool {
        let updated = match links {
            Ok(()) => true,
            Err(error) => {
                self.failure("File changed, but links could not be updated", error);
                false
            }
        };
        (self.path_changed)(&self.path, Some(new_path), stamps);
        (self.refresh)();
        updated
    }

    fn failure(&self, message: &str, detail: impl std::fmt::Display) {
        eprintln!("{message} ({}): {detail}", self.path.display());
        (self.feedback)(message);
    }
}

pub async fn with_db<T: Send + 'static>(
    operation: impl FnOnce(&Db) -> rusqlite::Result<T> + Send + 'static,
) -> Result<T, String> {
    match gio::spawn_blocking(move || operation(&Db::connect_default()?)).await {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(_) => Err("database worker failed".to_owned()),
    }
}

struct FileOperation {
    busy: Rc<RefCell<HashSet<PathBuf>>>,
    paths: Vec<PathBuf>,
    _hold: Option<gio::ApplicationHoldGuard>,
}

impl Drop for FileOperation {
    fn drop(&mut self) {
        let mut busy = self.busy.borrow_mut();
        for path in &self.paths {
            busy.remove(path);
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct TrashEntry {
    uri: String,
    deleted: Option<String>,
}

fn find_new_trash_entry(
    path: &Path, existing: &HashSet<TrashEntry>,
) -> Result<TrashEntry, glib::Error> {
    // The Trash backend can take a moment to publish a newly trashed file.
    for attempt in 0..5 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(100));
        }
        let current = trash_entries(path)?;
        let mut candidates = current.difference(existing);
        if let Some(entry) = candidates.next() {
            if candidates.next().is_none() {
                return Ok(entry.clone());
            }
            break;
        }
    }
    Err(glib::Error::new(gio::IOErrorEnum::NotFound, "No unique Trash entry"))
}

fn trash_entries(path: &Path) -> Result<HashSet<TrashEntry>, glib::Error> {
    // GIO exposes the freedesktop Trash entries and their original paths through trash:///.
    let entries = gio::File::for_uri("trash:///").enumerate_children(
        "standard::name,trash::orig-path,trash::deletion-date",
        gio::FileQueryInfoFlags::NONE,
        gio::Cancellable::NONE,
    )?;
    let mut matching = HashSet::new();
    while let Some(info) = entries.next_file(gio::Cancellable::NONE)? {
        if info.attribute_byte_string("trash::orig-path")
            .is_some_and(|original| original.as_bytes() == path.as_os_str().as_bytes())
        {
            matching.insert(TrashEntry {
                uri: entries.child(&info).uri().to_string(),
                deleted: info.attribute_string("trash::deletion-date").map(|date| date.to_string()),
            });
        }
    }
    Ok(matching)
}

pub fn open_with_system(path: &Path, feedback: &Feedback) {
    let (path, feedback) = (path.to_owned(), feedback.clone());
    let target = path.clone();
    let _task = glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(move || {
            // GIO resolves the desktop's default application because std has no equivalent.
            let uri = gio::File::for_path(target).uri();
            gio::AppInfo::launch_default_for_uri(&uri, gio::AppLaunchContext::NONE)
        }).await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                eprintln!("Could not open {}: {error}", path.display());
                feedback("Could not open this item");
            }
            Err(_) => feedback("Could not open this item"),
        }
    });
}

fn host_window(popover: &gtk::Popover) -> Option<gtk::Window> {
    popover.parent().and_then(|parent| parent.root()).and_downcast()
}

pub fn local_folder(result: Result<gio::File, glib::Error>, feedback: &Feedback) -> Option<PathBuf> {
    match result {
        Ok(folder) => {
            let path = folder.path();
            if path.is_none() {
                eprintln!("Could not use a non-local folder: {}", folder.uri());
                feedback("Choose a local folder");
            }
            path
        }
        Err(error) => {
            if !error.matches(gtk::DialogError::Dismissed)
                && !error.matches(gtk::DialogError::Cancelled)
            {
                eprintln!("Could not select a folder: {error}");
                feedback("Could not select a folder");
            }
            None
        }
    }
}

fn append_button(content: &gtk::Box, label: &str, action: impl Fn() + 'static) {
    let button = gtk::Button::with_label(label);
    button.add_css_class("flat");
    button.connect_clicked(move |_| action());
    content.append(&button);
}

fn append_entry(
    content: &gtk::Box,
    text: &str,
    placeholder: &str,
    submit: impl Fn(&str) + 'static,
) -> gtk::Entry {
    let entry = gtk::Entry::new();
    entry.set_text(text);
    entry.set_placeholder_text(Some(placeholder));
    entry.connect_activate(move |entry| {
        let text = entry.text();
        if !text.trim().is_empty() {
            submit(text.as_str());
        }
    });
    content.append(&entry);
    let submit_entry = entry.clone();
    append_button(content, "OK", move || submit_entry.emit_activate());
    entry
}
