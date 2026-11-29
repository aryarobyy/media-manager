use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gtk::{gdk_pixbuf, gio, glib};

use crate::scan::Kind;

pub const SIZE: i32 = 256;

#[derive(Clone, Debug)]
pub struct VideoMeta {
    pub duration_secs: f64,
    pub width: u32,
    pub height: u32,
    pub codec: String,
}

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

            if !run_ffmpeg("1") && !run_ffmpeg("0") {
                return None;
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

fn parse_meta(text: &str) -> Option<VideoMeta> {
    let mut duration_secs = 0.0_f64;
    let mut width = 0_u32;
    let mut height = 0_u32;
    let mut codec = String::new();

    for line in text.lines() {
        let Some((key, val)) = line.trim().split_once('=') else {
            continue;
        };
        let val = val.trim();
        match key.trim() {
            "duration_secs" | "duration" => {
                if let Ok(d) = val.parse::<f64>() {
                    if d.is_finite() && d >= 0.0 {
                        duration_secs = d;
                    }
                }
            }
            "width" => {
                if let Ok(w) = val.parse::<u32>() {
                    width = w;
                }
            }
            "height" => {
                if let Ok(h) = val.parse::<u32>() {
                    height = h;
                }
            }
            "codec" | "codec_name" => {
                if !val.is_empty() && val != "N/A" {
                    codec = val.to_owned();
                }
            }
            _ => {}
        }
    }

    if duration_secs == 0.0 && (width == 0 || height == 0) && codec.is_empty() {
        return None;
    }

    Some(VideoMeta {
        duration_secs,
        width,
        height,
        codec,
    })
}

fn write_meta(path: &Path, meta: &VideoMeta) {
    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let codec = meta.codec.replace(['\r', '\n'], "");
    let content = format!(
        "duration_secs={}\nwidth={}\nheight={}\ncodec={}\n",
        meta.duration_secs, meta.width, meta.height, codec
    );
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("meta.{}.{}.tmp", std::process::id(), seq));
    if std::fs::write(&tmp, content).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn probe_meta(src: &Path, meta_file: &Path) -> Option<VideoMeta> {
    if let Ok(text) = std::fs::read_to_string(meta_file) {
        if let Some(meta) = parse_meta(&text) {
            return Some(meta);
        }
    }

    let output = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,codec_name:format=duration",
            "-of",
            "default=noprint_wrappers=1",
            "-i",
        ])
        .arg(src)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let meta = parse_meta(&stdout)?;
    write_meta(meta_file, &meta);
    Some(meta)
}

/// Probe and cache video metadata (worker thread), then call `done` on the GTK main loop.
pub fn request_meta(src: PathBuf, done: impl FnOnce(Option<VideoMeta>) + 'static) {
    let meta_file = cache_path(&src).with_extension("meta");
    if let Ok(text) = std::fs::read_to_string(&meta_file) {
        if let Some(meta) = parse_meta(&text) {
            done(Some(meta));
            return;
        }
    }

    glib::spawn_future_local(async move {
        let r = gio::spawn_blocking(move || probe_meta(&src, &meta_file))
            .await
            .ok()
            .flatten();
        done(r);
    });
}
