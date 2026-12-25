use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
};

use adw::prelude::*;
use gtk::{gdk, gdk_pixbuf, gio, glib};

struct Viewer {
    window: glib::WeakRef<adw::Window>,
    picture: gtk::Picture,
    status: gtk::Label,
    header: adw::HeaderBar,
    paths: Vec<PathBuf>,
    index: Cell<usize>,
}

/// Show `path` in its own window; the arrow keys walk through `paths`.
pub fn open(parent: &adw::ApplicationWindow, mut paths: Vec<PathBuf>, path: PathBuf) {
    let index = paths.iter().position(|item| *item == path).unwrap_or_else(|| {
        paths.push(path);
        paths.len() - 1
    });
    let window = adw::Window::builder()
        .default_width(900)
        .default_height(640)
        .width_request(360)
        .height_request(240)
        .build();
    window.set_application(parent.application().as_ref());
    if parent.is_visible() {
        window.set_transient_for(Some(parent));
        window.set_destroy_with_parent(true);
    }

    let header = adw::HeaderBar::new();
    let previous = gtk::Button::from_icon_name("go-previous-symbolic");
    previous.set_tooltip_text(Some("Previous (←)"));
    let next = gtk::Button::from_icon_name("go-next-symbolic");
    next.set_tooltip_text(Some("Next (→)"));
    for button in [&previous, &next] {
        button.set_sensitive(paths.len() > 1);
        header.pack_start(button);
    }
    let picture = gtk::Picture::new();
    let scrolled = gtk::ScrolledWindow::builder().child(&picture).build();
    let status = gtk::Label::builder().visible(false).wrap(true).build();
    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&scrolled));
    overlay.add_overlay(&status);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&overlay));
    window.set_content(Some(&toolbar));

    let viewer = Rc::new(Viewer {
        window: window.downgrade(), picture, status, header, paths, index: Cell::new(index),
    });
    for (button, step) in [(previous, -1), (next, 1)] {
        let viewer = Rc::downgrade(&viewer);
        button.connect_clicked(move |_| {
            if let Some(viewer) = viewer.upgrade() {
                viewer.step(step);
            }
        });
    }
    let click = gtk::GestureClick::new();
    click.connect_pressed({
        let viewer = Rc::downgrade(&viewer);
        move |_, count, _, _| {
            if let Some(viewer) = viewer.upgrade().filter(|_| count == 2) {
                viewer.toggle_actual_size();
            }
        }
    });
    scrolled.add_controller(click);
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    // The key controller owns the viewer for as long as its window exists.
    keys.connect_key_pressed({
        let viewer = viewer.clone();
        move |_, key, _, modifiers| viewer.key(key, modifiers)
    });
    window.add_controller(keys);

    viewer.load();
    window.present();
}

impl Viewer {
    fn step(self: &Rc<Self>, step: isize) {
        let count = self.paths.len() as isize;
        self.index.set((self.index.get() as isize + step).rem_euclid(count) as usize);
        self.load();
    }

    fn load(self: &Rc<Self>) {
        let index = self.index.get();
        let path = self.paths[index].clone();
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        if let Some(window) = self.window.upgrade() {
            window.set_title(Some(&name));
        }
        let viewer = Rc::downgrade(self);
        let _task = glib::spawn_future_local(async move {
            let texture = gio::spawn_blocking(move || read(&path)).await;
            let Some(viewer) = viewer.upgrade().filter(|viewer| viewer.index.get() == index) else { return };
            let error = match texture {
                Ok(Ok(texture)) => {
                    viewer.picture.set_can_shrink(true);
                    viewer.picture.set_paintable(Some(&texture));
                    None
                }
                Ok(Err(error)) => Some(error.to_string()),
                Err(_) => Some("Could not read this photo".to_owned()),
            };
            if error.is_some() {
                viewer.picture.set_paintable(gdk::Paintable::NONE);
            }
            viewer.status.set_visible(error.is_some());
            viewer.status.set_label(&error.unwrap_or_default());
        });
    }

    /// Fit to the window, or show the photo's own pixels and scroll around.
    fn toggle_actual_size(&self) {
        self.picture.set_can_shrink(!self.picture.can_shrink());
    }

    fn key(self: &Rc<Self>, key: gdk::Key, modifiers: gdk::ModifierType) -> glib::Propagation {
        use gdk::{Key, ModifierType as Mods};
        let Some(window) = self.window.upgrade() else { return glib::Propagation::Proceed };
        if modifiers.intersects(Mods::CONTROL_MASK | Mods::ALT_MASK | Mods::SUPER_MASK) {
            return glib::Propagation::Proceed;
        }
        match key {
            Key::Left | Key::Page_Up => self.step(-1),
            Key::Right | Key::Page_Down => self.step(1),
            Key::z | Key::Z => self.toggle_actual_size(),
            Key::f | Key::F | Key::F11 => {
                let full = !window.is_fullscreen();
                window.set_fullscreened(full);
                self.header.set_visible(!full);
            }
            Key::Escape if window.is_fullscreen() => {
                window.unfullscreen();
                self.header.set_visible(true);
            }
            // Closing at once would destroy the window that is still handling this key.
            Key::Escape => { glib::idle_add_local_once(move || window.close()); }
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }
}

fn read(path: &Path) -> Result<gdk::Texture, glib::Error> {
    let pixbuf = gdk_pixbuf::Pixbuf::from_file(path)?;
    // Phones store the rotation in EXIF instead of rotating the pixels.
    let pixbuf = pixbuf.apply_embedded_orientation().unwrap_or(pixbuf);
    Ok(gdk::Texture::for_pixbuf(&pixbuf))
}
