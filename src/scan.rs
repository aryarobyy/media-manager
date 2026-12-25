use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use gtk::{gio, glib};

use crate::db::FileStamp;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Image,
    Video,
}

#[derive(Clone, Debug)]
pub struct Media {
    pub path: PathBuf,
    pub kind: Kind,
    pub stamp: Option<FileStamp>,
    pub month: Option<Month>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Month(i32, i32);

impl Month {
    fn from_mtime(seconds: i64) -> Option<Self> {
        let date = glib::DateTime::from_unix_local(seconds).ok()?;
        Some(Self(date.year(), date.month()))
    }

    pub fn title(self) -> String {
        format!("{:04}-{:02}", self.0, self.1)
    }
}

#[derive(Default)]
pub struct Scan {
    pub media: Vec<Media>,
    pub directories: Vec<PathBuf>,
}

// Ponytail: cap directory watches at 256. A subtree beyond the cap is scanned
// on refresh, but changes there may not trigger a refresh by themselves.
pub const MAX_WATCHES: usize = 256;

/// By lowercase extension. Image: jpg jpeg png gif webp bmp tiff heic. Video: mp4 mkv webm mov avi m4v.
pub fn kind_of(path: &Path) -> Option<Kind> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "tiff" | "heic" => Some(Kind::Image),
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" => Some(Kind::Video),
        _ => None,
    }
}

/// Like `kind_of`, but also accepts less common suffixes the desktop maps to a media type.
pub fn opened_kind(path: &Path) -> Option<Kind> {
    kind_of(path).or_else(|| {
        let (content_type, _) = gio::content_type_guess(Some(path), &[]);
        let mime = gio::content_type_get_mime_type(&content_type)?;
        match mime.split_once('/')?.0 {
            "image" => Some(Kind::Image),
            "video" => Some(Kind::Video),
            _ => None,
        }
    })
}

/// Media files in dir (recursive if asked), hidden files skipped, sorted by path.
pub fn scan(dir: &Path, recursive: bool) -> Scan {
    let mut scan = Scan::default();
    if !dir.is_dir() {
        return scan;
    }

    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        if scan.directories.len() < MAX_WATCHES {
            scan.directories.push(dir);
        }
        for entry in entries.flatten() {
            if entry.file_name().as_encoded_bytes().starts_with(b".") {
                continue;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_dir() {
                if recursive {
                    pending.push(path);
                }
            } else if let Some(kind) = kind_of(&path) {
                if file_type.is_file() || file_type.is_symlink() {
                    let Ok(metadata) = fs::metadata(&path) else {
                        continue;
                    };
                    if metadata.is_file() {
                        scan.media.push(Media {
                            path,
                            kind,
                            stamp: FileStamp::from_metadata(&metadata),
                            // Ponytail: use mtime until EXIF/ffprobe creation dates are available.
                            month: Month::from_mtime(metadata.mtime()),
                        });
                    }
                }
            }
        }
    }

    scan.media.sort_unstable_by(|left, right| left.path.cmp(&right.path));
    scan
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            let root = std::env::temp_dir().join(format!(
                "media-manager-scan-{}-{}",
                std::process::id(),
                timestamp.as_nanos()
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn scans_media_in_path_order() {
        let temp = TempDir::new();
        let root = &temp.0;

        fs::create_dir(root.join("sub")).unwrap();
        for name in ["sub/d.webm", "c.txt", "b.MP4", ".hidden.png", "a.jpg"] {
            fs::File::create(root.join(name)).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("sub"), root.join("linked-sub")).unwrap();

        let collect = |recursive| {
            scan(root, recursive)
                .media
                .into_iter()
                .map(|item| {
                    let relative = item.path.strip_prefix(root).unwrap().to_path_buf();
                    (relative, item.kind)
                })
                .collect::<Vec<_>>()
        };
        let mut expected = vec![
            (PathBuf::from("a.jpg"), Kind::Image),
            (PathBuf::from("b.MP4"), Kind::Video),
        ];
        assert_eq!(collect(false), expected);
        expected.push((PathBuf::from("sub/d.webm"), Kind::Video));
        assert_eq!(collect(true), expected);
        assert_eq!(scan(root, false).directories, [root.clone()]);
        let recursive = scan(root, true);
        assert_eq!(recursive.directories, [root.clone(), root.join("sub")]);
        assert!(recursive.media.iter().all(|item| item.month.is_some()));
        assert!(recursive.media.iter().all(|item| item.stamp.is_some()));
    }

    #[test]
    fn watch_budget_does_not_limit_discovered_media() {
        let temp = TempDir::new();
        for index in 0..MAX_WATCHES {
            let folder = temp.0.join(index.to_string());
            fs::create_dir(&folder).unwrap();
            fs::File::create(folder.join("photo.jpg")).unwrap();
        }
        let result = scan(&temp.0, true);
        assert_eq!(result.directories.len(), MAX_WATCHES);
        assert_eq!(result.media.len(), MAX_WATCHES);
    }

    #[test]
    fn orders_months_across_years() {
        assert!(Month(2025, 12) < Month(2026, 1));
        assert_eq!(Month(2026, 1).title(), "2026-01");
    }
}
