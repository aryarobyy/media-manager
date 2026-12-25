//! Asks once whether Media Manager should become the desktop's default photo and video app.

use adw::prelude::*;
use gtk::{gdk_pixbuf, gio, glib};

use crate::ops::Feedback;

const DESKTOP_ID: &str = "id.local.MediaManager.desktop";
/// Keep in sync with `MimeType` in the desktop entry.
const VIDEOS: &[&str] = &[
    "video/mp4", "video/x-matroska", "video/webm", "video/quicktime", "video/vnd.avi", "video/x-msvideo",
];
const PHOTOS: &[&str] = &[
    "image/jpeg", "image/png", "image/gif", "image/webp", "image/bmp", "image/tiff", "image/heif", "image/heic",
];

/// Photo types depend on the installed image loaders; never claim one we cannot show.
fn types() -> Vec<&'static str> {
    let readable: Vec<_> = gdk_pixbuf::Pixbuf::formats().iter()
        .flat_map(|format| format.mime_types())
        .collect();
    let photos = PHOTOS.iter().filter(|photo| readable.iter().any(|mime| mime == *photo));
    VIDEOS.iter().chain(photos).copied().collect()
}

/// None when the app is not installed (for example under `cargo run`).
fn installed() -> Option<gio::AppInfo> {
    gio::AppInfo::all().into_iter().find(|app| app.id().as_deref() == Some(DESKTOP_ID))
}

/// Whether there is something to ask: installed, and not yet the default for every type.
pub async fn should_ask() -> bool {
    gio::spawn_blocking(|| {
        installed().is_some() && types().into_iter().any(|mime| {
            gio::AppInfo::default_for_type(mime, false).and_then(|app| app.id()).as_deref() != Some(DESKTOP_ID)
        })
    }).await.unwrap_or(false)
}

fn make_default() -> Result<(), String> {
    let app = installed().ok_or("the app is not installed")?;
    for mime in types() {
        app.set_as_default_for_type(mime).map_err(|error| format!("{mime}: {error}"))?;
    }
    Ok(())
}

pub fn ask(parent: &adw::ApplicationWindow, feedback: Feedback) {
    let dialog = adw::AlertDialog::new(
        Some("Jadikan Media Manager app utama?"),
        Some("Foto dan video yang kamu buka dari file manager akan langsung terbuka di Media Manager. \
              Kamu bisa menggantinya kapan saja di pengaturan sistem."),
    );
    dialog.add_response("no", "Tidak");
    dialog.add_response("yes", "Jadikan Utama");
    dialog.set_response_appearance("yes", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("yes"));
    dialog.set_close_response("no");
    dialog.connect_response(Some("yes"), move |_, _| {
        let feedback = feedback.clone();
        let _task = glib::spawn_future_local(async move {
            match gio::spawn_blocking(make_default).await {
                Ok(Ok(())) => feedback("Media Manager sekarang app utama untuk foto dan video"),
                result => {
                    if let Ok(Err(error)) = result {
                        eprintln!("Could not become the default app: {error}");
                    }
                    feedback("Gagal menjadikan app utama");
                }
            }
        });
    });
    dialog.present(Some(parent));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entry_lists_every_type_we_ask_for() {
        let entry = include_str!("../data/id.local.MediaManager.desktop");
        let line = entry.lines().find_map(|line| line.strip_prefix("MimeType=")).unwrap();
        let listed: Vec<_> = line.split_terminator(';').collect();
        assert_eq!(listed, [VIDEOS, PHOTOS].concat());
    }
}
