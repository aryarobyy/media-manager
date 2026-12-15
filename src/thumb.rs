use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gtk::{gdk, gdk_pixbuf, gio, glib};
use gio::prelude::CancellableExt;

use crate::{db::FileStamp, scan::Kind};

pub const SIZE: i32 = 256;
const WORKERS: usize = 2;
const TOOL_TIMEOUT: Duration = Duration::from_secs(15);

struct PendingWork {
    is_current: Rc<dyn Fn() -> bool>,
    start: Box<dyn FnOnce()>,
}

#[derive(Default)]
pub struct WorkQueue {
    pending: RefCell<VecDeque<PendingWork>>,
    active: Cell<usize>,
}

impl WorkQueue {
    pub fn request(
        self: &Rc<Self>,
        src: PathBuf,
        kind: Kind,
        is_current: Rc<dyn Fn() -> bool>,
        done: impl FnOnce(Option<gdk::Texture>) + 'static,
    ) {
        self.submit(is_current, thumbnail(src, kind), done);
    }

    pub fn request_meta(
        self: &Rc<Self>,
        src: PathBuf,
        is_current: Rc<dyn Fn() -> bool>,
        done: impl FnOnce(Option<VideoMeta>) + 'static,
    ) {
        self.submit(is_current, probe_meta(src), done);
    }

    fn submit<T: 'static>(
        self: &Rc<Self>,
        is_current: Rc<dyn Fn() -> bool>,
        work: impl Future<Output = Option<T>> + 'static,
        done: impl FnOnce(Option<T>) + 'static,
    ) {
        let queue = Rc::downgrade(self);
        let start = Box::new(move || {
            glib::spawn_future_local(async move {
                let result = work.await;
                if let Some(queue) = queue.upgrade() {
                    queue.active.set(queue.active.get() - 1);
                    done(result);
                    queue.start_pending();
                }
            });
        });
        self.pending.borrow_mut().push_back(PendingWork { is_current, start });
        self.start_pending();
    }

    pub fn discard_stale(&self) {
        self.pending.borrow_mut().retain(|work| (work.is_current)());
    }

    pub fn clear_pending(&self) {
        drop(self.pending.take());
    }

    fn start_pending(&self) {
        self.discard_stale();
        while self.active.get() < WORKERS {
            let Some(work) = self.pending.borrow_mut().pop_front() else { break };
            self.active.set(self.active.get() + 1);
            (work.start)();
        }
    }
}

#[derive(Clone, Debug)]
pub struct VideoMeta {
    pub duration_secs: f64,
    pub width: u32,
    pub height: u32,
    pub codec: String,
}

fn cache_path(src: &Path, stamp: FileStamp) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    src.hash(&mut hasher);
    stamp.hash(&mut hasher);
    let hash = hasher.finish();
    glib::user_cache_dir().join("media-manager").join("thumbs").join(format!("{hash:x}.jpg"))
}

async fn thumbnail(src: PathBuf, kind: Kind) -> Option<gdk::Texture> {
    let source = src.clone();
    let (out, stamp, cached) = gio::spawn_blocking(move || {
        let stamp = FileStamp::read(&source)?;
        let out = cache_path(&source, stamp);
        let cached = gdk::Texture::from_filename(&out).ok();
        (FileStamp::read(&source) == Some(stamp)).then_some((out, stamp, cached))
    }).await.ok().flatten()?;
    if cached.is_some() {
        return cached;
    }

    let clip = if kind == Kind::Video {
        let mut frame = video_thumbnail(&src, "1").await;
        if frame.is_none() {
            frame = video_thumbnail(&src, "0").await;
        }
        Some(frame?)
    } else {
        None
    };
    gio::spawn_blocking(move || {
        let (texture, bytes) = match clip {
            Some(bytes) => (gdk::Texture::from_bytes(&bytes).ok()?, bytes),
            None => {
                let pixbuf = gdk_pixbuf::Pixbuf::from_file_at_scale(&src, SIZE, SIZE, true).ok()?;
                let bytes = glib::Bytes::from_owned(pixbuf.save_to_bufferv("jpeg", &[("quality", "85")]).ok()?);
                (gdk::Texture::from_bytes(&bytes).ok()?, bytes)
            }
        };
        if FileStamp::read(&src) != Some(stamp) {
            return None;
        }
        write_cache(&out, &bytes);
        Some(texture)
    }).await.ok().flatten()
}

async fn video_thumbnail(src: &Path, seconds: &str) -> Option<glib::Bytes> {
    let scale = format!("scale={SIZE}:{SIZE}:force_original_aspect_ratio=decrease:force_divisible_by=2");
    let mut args = vec![
        "ffmpeg", "-nostdin", "-loglevel", "error", "-filter_threads", "1",
        "-threads", "2", "-ss", seconds, "-i",
    ].into_iter().map(OsStr::new).collect::<Vec<_>>();
    args.push(src.as_os_str());
    args.extend([
        "-frames:v", "1", "-vf", &scale, "-c:v", "mjpeg", "-threads", "1", "-f", "image2pipe", "pipe:1",
    ].into_iter().map(OsStr::new));
    run_tool(&args).await.filter(|bytes| !bytes.is_empty())
}

async fn run_tool(args: &[&OsStr]) -> Option<glib::Bytes> {
    let process = gio::Subprocess::newv(
        args,
        gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE,
    ).ok()?;
    tool_output(&process, TOOL_TIMEOUT).await
}

pub(crate) async fn tool_output(process: &gio::Subprocess, timeout: Duration) -> Option<glib::Bytes> {
    gio::GioFuture::new(process, move |process, cancellable, result| {
        let process = process.clone();
        let expired = Rc::new(Cell::new(false));
        let deadline = glib::timeout_add_local_once(timeout, {
            let process = process.clone();
            let cancellable = cancellable.clone();
            let expired = expired.clone();
            move || {
                expired.set(true);
                process.force_exit();
                cancellable.cancel();
            }
        });
        process.clone().communicate_async(None, Some(cancellable), move |output| {
            if !expired.get() {
                deadline.remove();
            }
            let bytes = output.ok().filter(|_| !expired.get() && process.is_successful())
                .and_then(|(bytes, _)| bytes);
            result.resolve(bytes);
        });
    }).await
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

fn write_cache(path: &Path, bytes: &[u8]) {
    let Some(parent) = path.parent() else { return };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}.{}.tmp", std::process::id(), seq));
    if std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path)).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

async fn probe_meta(src: PathBuf) -> Option<VideoMeta> {
    let source = src.clone();
    let (path, stamp, cached) = gio::spawn_blocking(move || {
        let stamp = FileStamp::read(&source)?;
        let path = cache_path(&source, stamp).with_extension("meta");
        let cached = std::fs::read_to_string(&path).ok().and_then(|text| parse_meta(&text));
        (FileStamp::read(&source) == Some(stamp)).then_some((path, stamp, cached))
    }).await.ok().flatten()?;
    if cached.is_some() {
        return cached;
    }
    let mut args = vec![
        "ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
        "stream=width,height,codec_name:format=duration", "-of", "default=noprint_wrappers=1", "-i",
    ].into_iter().map(OsStr::new).collect::<Vec<_>>();
    args.push(src.as_os_str());
    let output = run_tool(&args).await?;
    let meta = parse_meta(&String::from_utf8_lossy(&output))?;
    gio::spawn_blocking(move || {
        if FileStamp::read(&src) != Some(stamp) {
            return None;
        }
        let codec = meta.codec.replace(['\r', '\n'], "");
        let content = format!(
            "duration_secs={}\nwidth={}\nheight={}\ncodec={}\n",
            meta.duration_secs, meta.width, meta.height, codec
        );
        write_cache(&path, content.as_bytes());
        Some(meta)
    }).await.ok().flatten()
}
