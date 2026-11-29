use std::{path::{Path, PathBuf}, rc::Rc};

use adw::prelude::*;
use gtk::{gio, glib};

use crate::{db::{Db, FileStamp}, scan};

pub type Feedback = Rc<dyn Fn(&str)>;
pub type PathChanged = Rc<dyn Fn(&Path, Option<&Path>, Option<(FileStamp, FileStamp)>)>;

#[derive(Default)]
pub struct ItemMenu {
    open: glib::WeakRef<gtk::Popover>,
}

impl ItemMenu {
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
    db: Rc<Db>,
    refresh: Rc<dyn Fn()>,
    feedback: Feedback,
    path_changed: PathChanged,
    state: &ItemMenu,
) -> Option<gtk::Popover> {
    state.close();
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
    let menu = Menu {
        path,
        db,
        refresh,
        feedback,
        path_changed,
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
    db: Rc<Db>,
    refresh: Rc<dyn Fn()>,
    feedback: Feedback,
    path_changed: PathChanged,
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
            let file = gio::File::for_path(&menu.path);
            let before = FileStamp::read(&menu.path);
            match file.set_display_name(name, gio::Cancellable::NONE) {
                Ok(renamed) => {
                    menu.update_path(&renamed, before);
                    popover.popdown();
                    (menu.refresh)();
                }
                Err(error) => menu.failure("Could not rename the item", error),
            }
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
        gtk::FileDialog::new().select_folder(window.as_ref(), gio::Cancellable::NONE, move |result| {
            let Some(folder) = local_folder(result, &menu.feedback) else {
                return;
            };
            let destination = gio::File::for_path(folder.join(&name));
            let file = gio::File::for_path(&menu.path);
            let before = FileStamp::read(&menu.path);
            match file.move_(
                &destination,
                gio::FileCopyFlags::NONE,
                gio::Cancellable::NONE,
                None,
            ) {
                Ok(()) => {
                    menu.update_path(&destination, before);
                    (menu.refresh)();
                }
                Err(error) => menu.failure("Could not move the item", error),
            }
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
            "“{filename}” will be moved to Trash. Its album and tag links will be removed."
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
        let file = gio::File::for_path(&self.path);
        if let Err(error) = file.trash(gio::Cancellable::NONE) {
            self.failure("Could not move the item to Trash", error);
            return;
        }
        (self.path_changed)(&self.path, None, None);
        let links = self.db.forget_path(&self.path);
        (self.refresh)();
        match links {
            Ok(()) => (self.feedback)("Moved to Trash"),
            Err(error) => self.failure("Moved to Trash, but links could not be removed", error),
        }
    }

    fn album(&self, popover: &gtk::Popover) {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let weak = popover.downgrade();
        let menu = self.clone();
        let add = Rc::new(move |name: &str| {
            if let Some(popover) = weak.upgrade() {
                menu.finish(
                    &popover,
                    menu.db.add_to_album(name, &menu.path),
                    "Could not add the item to the album",
                );
            }
        });
        match self.db.albums() {
            Ok(albums) => {
                for name in albums {
                    let add = add.clone();
                    let button = gtk::Button::with_label(&name);
                    button.add_css_class("flat");
                    button.connect_clicked(move |_| add(&name));
                    content.append(&button);
                }
            }
            Err(error) => self.failure("Could not list albums", error),
        }
        let entry = append_entry(&content, "", "New album name", move |name| add(name.trim()));
        popover.set_child(Some(&content));
        entry.grab_focus();
    }

    fn tag(&self, popover: &gtk::Popover) {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
        match self.db.tags_of(&self.path) {
            Ok(tags) => {
                let current = if tags.is_empty() {
                    "No tags".to_owned()
                } else {
                    format!("Tags: {}", tags.join(", "))
                };
                let label = gtk::Label::new(Some(&current));
                label.set_wrap(true);
                content.append(&label);
            }
            Err(error) => self.failure("Could not list tags for the item", error),
        }
        let weak = popover.downgrade();
        let menu = self.clone();
        let entry = append_entry(&content, "", "New tag", move |name| {
            if let Some(popover) = weak.upgrade() {
                menu.finish(
                    &popover,
                    menu.db.add_tag(&menu.path, name.trim()),
                    "Could not add the tag",
                );
            }
        });
        popover.set_child(Some(&content));
        entry.grab_focus();
    }

    fn update_path(&self, destination: &gio::File, before: Option<FileStamp>) {
        if let Some(new_path) = destination.path() {
            let stamps = before.zip(FileStamp::read(&new_path));
            if let Err(error) = self.db.rename_path(&self.path, &new_path, stamps) {
                self.failure("File changed, but links could not be updated", error);
            }
            (self.path_changed)(&self.path, Some(&new_path), stamps);
        } else {
            self.failure("File changed, but links could not be updated", "missing new path");
        }
    }

    fn finish(&self, popover: &gtk::Popover, result: rusqlite::Result<()>, failure: &str) {
        match result {
            Ok(()) => {
                popover.popdown();
                (self.refresh)();
            }
            Err(error) => self.failure(failure, error),
        }
    }

    fn failure(&self, message: &str, detail: impl std::fmt::Display) {
        eprintln!("{message} ({}): {detail}", self.path.display());
        (self.feedback)(message);
    }
}

pub fn open_with_system(path: &Path, feedback: &Feedback) {
    let file = gio::File::for_path(path);
    if let Err(error) =
        gio::AppInfo::launch_default_for_uri(&file.uri(), gio::AppLaunchContext::NONE)
    {
        eprintln!("Could not open {}: {error}", path.display());
        feedback("Could not open this item");
    }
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
