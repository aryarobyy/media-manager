use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind { Image, Video }

#[derive(Clone, Debug)]
pub struct Media { pub path: PathBuf, pub kind: Kind }

/// By lowercase extension. Image: jpg jpeg png gif webp bmp tiff heic. Video: mp4 mkv webm mov avi m4v.
pub fn kind_of(path: &Path) -> Option<Kind> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "tiff" | "heic" => Some(Kind::Image),
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" => Some(Kind::Video),
        _ => None,
    }
}

/// Media files in dir (recursive if asked), hidden files skipped, sorted by path.
pub fn scan(dir: &Path, recursive: bool) -> Vec<Media> {
    let mut media = Vec::new();
    if !fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.is_dir()) {
        return media;
    }

    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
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
                if file_type.is_file() || (file_type.is_symlink() && path.is_file()) {
                    media.push(Media { path, kind });
                }
            }
        }
    }

    media.sort_unstable_by(|left, right| left.path.cmp(&right.path));
    media
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn scans_media_in_path_order() {
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let root = std::env::temp_dir().join(format!(
            "media-manager-scan-{}-{}",
            std::process::id(),
            timestamp.as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let temp = TempDir(root);
        let root = &temp.0;

        fs::create_dir(root.join("sub")).unwrap();
        for name in ["sub/d.webm", "c.txt", "b.MP4", ".hidden.png", "a.jpg"] {
            fs::File::create(root.join(name)).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("sub"), root.join("linked-sub")).unwrap();

        let collect = |recursive| {
            scan(root, recursive)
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
    }
}
