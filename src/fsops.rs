use std::{
    ffi::{CString, OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

const COPY_BUFFER_SIZE: usize = 1024 * 1024;

pub(crate) fn rename_in_place(path: &Path, new_name: &str) -> io::Result<PathBuf> {
    if new_name.is_empty() || matches!(new_name, "." | "..") || new_name.contains(['/', '\0']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid filename"));
    }
    file_name(path)?;
    let destination = path.with_file_name(new_name);
    rename_to_vacant(path, &destination)?;
    Ok(destination)
}

pub(crate) fn move_to_dir(
    src: &Path,
    dir: &Path,
    mut progress: impl FnMut(u64, u64),
) -> io::Result<PathBuf> {
    let destination = dir.join(file_name(src)?);
    let metadata = fs::symlink_metadata(src)?;
    if metadata.is_dir() {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "cannot move directories"));
    }
    match rename_to_vacant(src, &destination) {
        Ok(()) => {
            progress(metadata.len(), metadata.len());
            Ok(destination)
        }
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            copy_then_remove(src, dir, progress)
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn copy_then_remove(
    src: &Path,
    dir: &Path,
    mut progress: impl FnMut(u64, u64),
) -> io::Result<PathBuf> {
    let name = file_name(src)?;
    let destination = dir.join(name);
    require_vacant(&destination)?;
    let metadata = fs::symlink_metadata(src)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "moving across filesystems requires a regular file",
        ));
    }
    let mut source = File::open(src)?;
    let opened = source.metadata()?;
    if !same_file(&opened, &metadata) {
        return Err(io::Error::other("source changed before copy"));
    }
    let modified = metadata.modified()?;
    let total = metadata.len();

    let mut partial_name = OsString::from(".");
    partial_name.push(name);
    partial_name.push(".mm-partial");
    let partial = dir.join(partial_name);
    let output = OpenOptions::new().write(true).create_new(true).open(&partial)?;
    let mut pending = PendingCopy { path: Some(&partial), file: output };

    let mut buffer = vec![0; COPY_BUFFER_SIZE];
    let mut copied = 0;
    progress(0, total);
    loop {
        let count = match source.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if count == 0 {
            break;
        }
        pending.file.write_all(&buffer[..count])?;
        copied += count as u64;
        progress(copied, total);
    }

    let written = pending.file.metadata()?;
    if !same_file(&fs::symlink_metadata(&partial)?, &written) {
        return Err(io::Error::other("partial file changed during copy"));
    }
    fs::set_permissions(&partial, metadata.permissions())?;
    pending.file.set_modified(modified)?;
    pending.file.sync_all()?;
    let target_dir = File::open(dir)?;
    target_dir.sync_all()?;
    if copied != total {
        return Err(io::Error::other(format!("copied {copied} of {total} bytes")));
    }
    rename_to_vacant(&partial, &destination)?;
    pending.path = Some(&destination);
    target_dir.sync_all()?;

    if !same_file(&fs::symlink_metadata(&destination)?, &written) {
        return Err(io::Error::other("destination changed during copy"));
    }
    let current = fs::symlink_metadata(src)?;
    if !same_file(&current, &metadata) || current.len() != total || current.modified()? != modified {
        return Err(io::Error::other("source changed during copy"));
    }
    fs::remove_file(src)?;
    pending.path = None;
    drop(pending);
    Ok(destination)
}

fn file_name(path: &Path) -> io::Result<&OsStr> {
    path.file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing filename"))
}

fn require_vacant(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(io::Error::new(io::ErrorKind::AlreadyExists, "destination already exists")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn rename_to_vacant(src: &Path, destination: &Path) -> io::Result<()> {
    let src = CString::new(src.as_os_str().as_bytes())?;
    let destination = CString::new(destination.as_os_str().as_bytes())?;
    // Both paths stay valid for the syscall. The kernel rejects an occupied destination.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            src.as_ptr(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

fn same_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    left.dev() == right.dev() && left.ino() == right.ino()
}

struct PendingCopy<'a> {
    path: Option<&'a Path>,
    file: File,
}

impl Drop for PendingCopy<'_> {
    fn drop(&mut self) {
        let Some(path) = self.path else { return };
        // Clean up only the entry this operation created, including after publication.
        let (Ok(entry), Ok(file)) = (fs::symlink_metadata(path), self.file.metadata()) else {
            return;
        };
        if same_file(&entry, &file) {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::{symlink, PermissionsExt},
        sync::atomic::{AtomicUsize, Ordering},
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            let root = std::env::temp_dir().join(format!(
                "media-manager-fsops-{}-{}-{id}",
                std::process::id(),
                timestamp.as_nanos(),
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
    fn renames_in_the_same_directory() {
        let temp = TempDir::new();
        let source = temp.0.join("old.mp4");
        fs::write(&source, b"media").unwrap();

        let destination = rename_in_place(&source, "new name.mp4").unwrap();

        assert_eq!(destination, temp.0.join("new name.mp4"));
        assert_eq!(fs::read(destination).unwrap().as_slice(), b"media");
        assert!(!source.exists());
    }

    #[test]
    fn rename_refuses_invalid_names_and_existing_entries() {
        let temp = TempDir::new();
        let source = temp.0.join("old.mp4");
        let existing = temp.0.join("existing.mp4");
        let dangling = temp.0.join("dangling.mp4");
        fs::write(&source, b"media").unwrap();
        fs::write(&existing, b"existing").unwrap();
        symlink("missing.mp4", &dangling).unwrap();

        for name in ["", ".", "..", "dir/file.mp4", "/file.mp4", "bad\0name"] {
            assert_eq!(
                rename_in_place(&source, name).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
            );
        }
        for name in ["existing.mp4", "dangling.mp4"] {
            assert_eq!(
                rename_in_place(&source, name).unwrap_err().kind(),
                io::ErrorKind::AlreadyExists,
            );
        }
        assert_eq!(fs::read(source).unwrap().as_slice(), b"media");
        assert_eq!(fs::read(existing).unwrap().as_slice(), b"existing");
        assert_eq!(fs::read_link(dangling).unwrap(), Path::new("missing.mp4"));
    }

    #[test]
    fn moves_on_the_same_filesystem() {
        let temp = TempDir::new();
        let source = temp.0.join("clip.mp4");
        let target = temp.0.join("target");
        fs::create_dir(&target).unwrap();
        fs::write(&source, b"media").unwrap();
        let inode = fs::metadata(&source).unwrap().ino();

        let destination = move_to_dir(&source, &target, |_, _| {}).unwrap();

        assert_eq!(destination, target.join("clip.mp4"));
        assert_eq!(fs::read(&destination).unwrap().as_slice(), b"media");
        assert_eq!(fs::metadata(destination).unwrap().ino(), inode);
        assert!(!source.exists());
    }

    #[test]
    fn move_refuses_directories_and_overwrites() {
        let temp = TempDir::new();
        let source = temp.0.join("clip.mp4");
        let target = temp.0.join("target");
        fs::create_dir(&target).unwrap();
        fs::write(&source, b"media").unwrap();
        let existing = target.join("clip.mp4");
        fs::write(&existing, b"existing").unwrap();

        let error = move_to_dir(&source, &target, |_, _| {}).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        let error = move_to_dir(&target, &temp.0, |_, _| {}).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert_eq!(fs::read(source).unwrap().as_slice(), b"media");
        assert_eq!(fs::read(existing).unwrap().as_slice(), b"existing");
    }

    #[test]
    fn copy_preserves_content_permissions_and_mtime_and_reports_progress() {
        let temp = TempDir::new();
        let source = temp.0.join("clip.mp4");
        let target = temp.0.join("target");
        fs::create_dir(&target).unwrap();
        let content = vec![42; COPY_BUFFER_SIZE + 17];
        fs::write(&source, &content).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o640)).unwrap();
        File::open(&source)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
            .unwrap();
        let original = fs::metadata(&source).unwrap();
        let total = content.len() as u64;
        let mut updates = Vec::new();

        let destination = copy_then_remove(&source, &target, |copied, total| {
            updates.push((copied, total));
        })
        .unwrap();

        assert_eq!(destination, target.join("clip.mp4"));
        assert_eq!(fs::read(&destination).unwrap(), content);
        let copied = fs::metadata(destination).unwrap();
        assert_eq!(copied.permissions().mode(), original.permissions().mode());
        assert_eq!(copied.modified().unwrap(), original.modified().unwrap());
        assert_eq!(updates.first(), Some(&(0, total)));
        assert_eq!(updates.last(), Some(&(total, total)));
        assert!(updates.iter().all(|&(_, size)| size == total));
        assert!(updates.windows(2).all(|pair| {
            let delta = pair[1].0 - pair[0].0;
            (1..=COPY_BUFFER_SIZE as u64).contains(&delta)
        }));
        assert!(!source.exists());
        assert_eq!(fs::read_dir(target).unwrap().count(), 1);
    }

    #[test]
    fn copy_leaves_source_when_target_directory_disappears() {
        let temp = TempDir::new();
        let source = temp.0.join("clip.mp4");
        let target = temp.0.join("target");
        let partial = target.join(".clip.mp4.mm-partial");
        fs::create_dir(&target).unwrap();
        fs::write(&source, b"media").unwrap();

        let error = copy_then_remove(&source, &target, |copied, _| {
            if copied == 0 {
                fs::remove_file(&partial).unwrap();
                fs::remove_dir(&target).unwrap();
            }
        })
        .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(fs::read(source).unwrap().as_slice(), b"media");
        assert!(!target.exists());
        assert!(!partial.exists());
    }

    #[test]
    fn copy_cleans_up_partial_if_destination_appears_mid_copy() {
        let temp = TempDir::new();
        let source = temp.0.join("clip.mp4");
        let target = temp.0.join("target");
        let destination = target.join("clip.mp4");
        fs::create_dir(&target).unwrap();
        fs::write(&source, b"media").unwrap();

        let error = copy_then_remove(&source, &target, |copied, _| {
            if copied == 0 {
                fs::write(&destination, b"existing").unwrap();
            }
        })
        .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(source).unwrap().as_slice(), b"media");
        assert_eq!(fs::read(destination).unwrap().as_slice(), b"existing");
        assert!(!target.join(".clip.mp4.mm-partial").exists());
    }

    #[test]
    fn copy_rolls_back_the_destination_if_source_was_replaced() {
        let temp = TempDir::new();
        let source = temp.0.join("clip.mp4");
        let replacement = temp.0.join("replacement.mp4");
        let target = temp.0.join("target");
        fs::create_dir(&target).unwrap();
        fs::write(&source, b"media").unwrap();
        fs::write(&replacement, b"newer").unwrap();

        let error = copy_then_remove(&source, &target, |copied, _| {
            if copied == 0 {
                fs::rename(&replacement, &source).unwrap();
            }
        })
        .unwrap_err();

        assert_eq!(error.to_string(), "source changed during copy");
        assert_eq!(fs::read(source).unwrap().as_slice(), b"newer");
        assert_eq!(fs::read_dir(target).unwrap().count(), 0);
    }
}
