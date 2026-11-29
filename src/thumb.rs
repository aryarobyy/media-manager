use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use gtk::{gdk_pixbuf, gio, glib, prelude::*};

use crate::scan::Kind;

pub const SIZE: i32 = 256;

/// ~/.cache/media-manager/thumbs/<hash of path+mtime>.jpg
pub fn cache_path(src: &Path) -> PathBuf {
    let cache_dir = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".cache"))
        })
        .unwrap_or_else(|| PathBuf::from(".cache"));
    let dir = cache_dir.join("media-manager").join("thumbs");

    let mtime_secs = std::fs::metadata(src)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let mut hasher = DefaultHasher::new();
    src.to_string_lossy().hash(&mut hasher);
    mtime_secs.hash(&mut hasher);
    let hash = hasher.finish();

    dir.join(format!("{:x}.jpg", hash))
}

fn generate(src: &Path, kind: Kind) -> Option<PathBuf> {
    let out = cache_path(src);
    let parent = out.parent()?;
    std::fs::create_dir_all(parent).ok()?;

    match kind {
        Kind::Image => {
            let pixbuf = gdk_pixbuf::Pixbuf::from_file_at_scale(src, SIZE, SIZE, true).ok()?;
            pixbuf.savev(&out, "jpeg", &[("quality", "85")]).ok()?;
        }
        Kind::Video => {
            let run_ffmpeg = |ss: &str| -> bool {
                let _ = std::fs::remove_file(&out);
                let status = std::process::Command::new("ffmpeg")
                    .args(["-loglevel", "error", "-y", "-ss", ss, "-i"])
                    .arg(src)
                    .args(["-frames:v", "1", "-vf", &format!("scale={SIZE}:-2")])
                    .arg(&out)
                    .status();
                status.map(|s| s.success()).unwrap_or(false) && out.exists()
            };

            if !run_ffmpeg("1") {
                if !run_ffmpeg("0") {
                    return None;
                }
            }
        }
    }

    if out.exists() {
        Some(out)
    } else {
        None
    }
}

/// Ensure thumbnail exists (worker thread), then call `done` on the GTK main loop with the jpg path (None on failure).
pub fn request(src: PathBuf, kind: Kind, done: impl FnOnce(Option<PathBuf>) + 'static) {
    let out = cache_path(&src);
    if out.exists() {
        done(Some(out));
        return;
    }

    glib::spawn_future_local(async move {
        let r = gio::spawn_blocking(move || generate(&src, kind))
            .await
            .ok()
            .flatten();
        done(r);
    });
}
