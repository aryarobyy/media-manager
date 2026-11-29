use rusqlite::{ffi, params, Connection, Error, OptionalExtension, Result};
use std::collections::HashMap;
use std::os::unix::{
    ffi::{OsStrExt, OsStringExt},
    fs::MetadataExt,
};
use std::path::{Path, PathBuf};
use std::{env, fs};

pub struct Db(pub rusqlite::Connection);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub path: PathBuf,
    pub recursive: bool,
}

pub struct PathSnapshot {
    albums: Vec<String>,
    tags: Vec<String>,
    resume: Option<(i64, i64, FileStamp)>,
}

fn folder_key(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

fn folder_path(bytes: Vec<u8>) -> PathBuf {
    std::ffi::OsString::from_vec(bytes).into()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    size: i64,
    mtime_ns: i64,
}

impl FileStamp {
    pub fn read(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        Self::from_metadata(&metadata)
    }

    pub fn from_metadata(metadata: &fs::Metadata) -> Option<Self> {
        if !metadata.is_file() {
            return None;
        }
        Some(Self {
            size: metadata.len().try_into().ok()?,
            mtime_ns: metadata.mtime().checked_mul(1_000_000_000)?
                .checked_add(metadata.mtime_nsec())?,
        })
    }
}

impl Db {
    /// media-manager/db.sqlite under $XDG_DATA_HOME or $HOME/.local/share.
    pub fn open_default() -> Result<Db> {
        Self::open(&Self::default_path()?)
    }

    pub fn connect_default() -> Result<Db> {
        let connection = Connection::open_with_flags(
            Self::default_path()?,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?;
        Ok(Db(connection))
    }

    fn default_path() -> Result<PathBuf> {
        let data_dir = env::var_os("XDG_DATA_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                env::var_os("HOME")
                    .filter(|value| !value.is_empty())
                    .map(|home| PathBuf::from(home).join(".local").join("share"))
            })
            .ok_or_else(|| {
                Error::SqliteFailure(
                    ffi::Error::new(ffi::SQLITE_CANTOPEN),
                    Some("XDG_DATA_HOME and HOME are unset or empty".into()),
                )
            })?;
        Ok(data_dir.join("media-manager").join("db.sqlite"))
    }

    pub fn open(path: &Path) -> Result<Db> {
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|error| {
                Error::SqliteFailure(
                    ffi::Error::new(ffi::SQLITE_CANTOPEN),
                    Some(format!("Could not create {}: {error}", parent.display())),
                )
            })?;
        }
        let connection = Connection::open(path)?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS albums (name TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS album_items (
                 album TEXT, path TEXT, PRIMARY KEY (album, path)
             );
             CREATE INDEX IF NOT EXISTS album_items_path ON album_items (path);
             CREATE TABLE IF NOT EXISTS item_tags (
                 path TEXT, tag TEXT, PRIMARY KEY (path, tag)
             );
             CREATE TABLE IF NOT EXISTS playback_resume (
                 path TEXT PRIMARY KEY NOT NULL,
                 position_ms INTEGER NOT NULL,
                 duration_ms INTEGER NOT NULL,
                 file_size INTEGER NOT NULL,
                 mtime_ns INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS library_folders (
                 path BLOB PRIMARY KEY NOT NULL,
                 recursive INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS library_settings (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 default_path BLOB
             );",
        )?;
        Ok(Db(connection))
    }

    pub fn folders_initialized(&self) -> Result<bool> {
        self.0.query_row("SELECT EXISTS (SELECT 1 FROM library_settings)", [], |row| row.get(0))
    }

    pub fn seed_folders(&self, folders: &[Folder]) -> Result<()> {
        let transaction = self.0.unchecked_transaction()?;
        let first = folders.first().map(|folder| folder_key(&folder.path));
        let initialized = transaction.execute(
            "INSERT OR IGNORE INTO library_settings (id, default_path) VALUES (1, ?1)",
            [first],
        )?;
        if initialized != 0 {
            for folder in folders {
                transaction.execute(
                    "INSERT INTO library_folders (path, recursive) VALUES (?1, ?2)",
                    params![folder_key(&folder.path), folder.recursive],
                )?;
            }
        }
        transaction.commit()
    }

    pub fn folders(&self) -> Result<Vec<Folder>> {
        let mut statement = self.0.prepare(
            "SELECT path, recursive FROM library_folders ORDER BY rowid",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(Folder { path: folder_path(row.get(0)?), recursive: row.get(1)? })
        })?;
        rows.collect()
    }

    pub fn default_folder(&self) -> Result<Option<PathBuf>> {
        let path: Option<Vec<u8>> = self.0.query_row(
            "SELECT default_path FROM library_settings WHERE id = 1", [], |row| row.get::<_, Option<Vec<u8>>>(0),
        ).optional()?.flatten();
        Ok(path.map(folder_path))
    }

    pub fn add_folder(&self, path: &Path) -> Result<()> {
        let transaction = self.0.unchecked_transaction()?;
        let key = folder_key(path);
        transaction.execute(
            "INSERT OR IGNORE INTO library_folders (path, recursive) VALUES (?1, 1)", [key],
        )?;
        transaction.execute(
            "UPDATE library_settings SET default_path = ?1 WHERE id = 1 AND default_path IS NULL",
            [key],
        )?;
        transaction.commit()
    }

    pub fn remove_folder(&self, path: &Path) -> Result<()> {
        let transaction = self.0.unchecked_transaction()?;
        let key = folder_key(path);
        transaction.execute("DELETE FROM library_folders WHERE path = ?1", [key])?;
        transaction.execute(
            "UPDATE library_settings SET default_path =
                 (SELECT path FROM library_folders ORDER BY rowid LIMIT 1)
             WHERE id = 1 AND default_path = ?1",
            [key],
        )?;
        transaction.commit()
    }

    pub fn set_folder_recursive(&self, path: &Path, recursive: bool) -> Result<()> {
        self.0.execute(
            "UPDATE library_folders SET recursive = ?2 WHERE path = ?1",
            params![folder_key(path), recursive],
        )?;
        Ok(())
    }

    pub fn set_default_folder(&self, path: &Path) -> Result<()> {
        self.0.execute(
            "UPDATE library_settings SET default_path = ?1 WHERE id = 1
             AND EXISTS (SELECT 1 FROM library_folders WHERE path = ?1)",
            [folder_key(path)],
        )?;
        Ok(())
    }

    // Bulk equivalent of tags_of for cache population during a refresh.
    pub fn tags_by_path(&self) -> Result<HashMap<PathBuf, Vec<String>>> {
        let mut statement = self.0.prepare("SELECT path, tag FROM item_tags")?;
        let mut rows = statement.query([])?;
        let mut tags = HashMap::<PathBuf, Vec<String>>::new();
        while let Some(row) = rows.next()? {
            tags.entry(PathBuf::from(row.get::<_, String>(0)?))
                .or_default().push(row.get(1)?);
        }
        Ok(tags)
    }

    pub fn albums(&self) -> Result<Vec<String>> {
        let mut statement = self.0.prepare("SELECT name FROM albums ORDER BY name")?;
        let rows = statement.query_map([], |row| row.get(0))?;
        rows.collect()
    }

    pub fn create_album(&self, name: &str) -> Result<()> {
        self.0
            .execute("INSERT OR IGNORE INTO albums (name) VALUES (?1)", [name])?;
        Ok(())
    }

    #[cfg(test)]
    pub fn delete_album(&self, name: &str) -> Result<()> {
        let transaction = self.0.unchecked_transaction()?;
        transaction.execute("DELETE FROM album_items WHERE album = ?1", [name])?;
        transaction.execute("DELETE FROM albums WHERE name = ?1", [name])?;
        transaction.commit()
    }

    pub fn add_to_album(&self, album: &str, path: &Path) -> Result<()> {
        let transaction = self.0.unchecked_transaction()?;
        transaction.execute("INSERT OR IGNORE INTO albums (name) VALUES (?1)", [album])?;
        transaction.execute(
            "INSERT OR IGNORE INTO album_items (album, path) VALUES (?1, ?2)",
            [album, &*path.to_string_lossy()],
        )?;
        transaction.commit()
    }

    #[cfg(test)]
    pub fn remove_from_album(&self, album: &str, path: &Path) -> Result<()> {
        self.0.execute(
            "DELETE FROM album_items WHERE album = ?1 AND path = ?2",
            [album, &*path.to_string_lossy()],
        )?;
        Ok(())
    }

    pub fn album_items(&self, album: &str) -> Result<Vec<PathBuf>> {
        let mut statement = self
            .0
            .prepare("SELECT path FROM album_items WHERE album = ?1 ORDER BY path")?;
        let rows = statement.query_map([album], |row| row.get::<_, String>(0).map(PathBuf::from))?;
        rows.collect()
    }

    pub fn tags(&self) -> Result<Vec<String>> {
        let mut statement = self
            .0
            .prepare("SELECT DISTINCT tag FROM item_tags ORDER BY tag")?;
        let rows = statement.query_map([], |row| row.get(0))?;
        rows.collect()
    }

    pub fn add_tag(&self, path: &Path, tag: &str) -> Result<()> {
        self.0.execute(
            "INSERT OR IGNORE INTO item_tags (path, tag) VALUES (?1, ?2)",
            [&*path.to_string_lossy(), tag],
        )?;
        Ok(())
    }

    #[cfg(test)]
    pub fn remove_tag(&self, path: &Path, tag: &str) -> Result<()> {
        self.0.execute(
            "DELETE FROM item_tags WHERE path = ?1 AND tag = ?2",
            [&*path.to_string_lossy(), tag],
        )?;
        Ok(())
    }

    pub fn tag_items(&self, tag: &str) -> Result<Vec<PathBuf>> {
        let mut statement = self
            .0
            .prepare("SELECT path FROM item_tags WHERE tag = ?1 ORDER BY path")?;
        let rows = statement.query_map([tag], |row| row.get::<_, String>(0).map(PathBuf::from))?;
        rows.collect()
    }

    pub fn tags_of(&self, path: &Path) -> Result<Vec<String>> {
        let mut statement = self
            .0
            .prepare("SELECT tag FROM item_tags WHERE path = ?1 ORDER BY tag")?;
        let rows = statement.query_map([&*path.to_string_lossy()], |row| row.get(0))?;
        rows.collect()
    }

    pub fn resume_position(&self, path: &Path, stamp: FileStamp) -> Result<Option<i64>> {
        self.0.query_row(
            "SELECT position_ms FROM playback_resume
             WHERE path = ?1 AND file_size = ?2 AND mtime_ns = ?3
             AND position_ms >= 5000 AND duration_ms - position_ms > 5000",
            params![&*path.to_string_lossy(), stamp.size, stamp.mtime_ns],
            |row| row.get(0),
        ).optional()
    }

    pub fn save_resume(
        &self, path: &Path, stamp: FileStamp, position_ms: i64, duration_ms: i64,
    ) -> Result<()> {
        self.0.execute(
            "INSERT INTO playback_resume (path, position_ms, duration_ms, file_size, mtime_ns)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(path) DO UPDATE SET
                 position_ms = excluded.position_ms, duration_ms = excluded.duration_ms,
                 file_size = excluded.file_size, mtime_ns = excluded.mtime_ns",
            params![&*path.to_string_lossy(), position_ms, duration_ms, stamp.size, stamp.mtime_ns],
        )?;
        Ok(())
    }

    pub fn clear_resume(&self, path: &Path, stamp: FileStamp) -> Result<()> {
        self.0.execute(
            "DELETE FROM playback_resume WHERE path = ?1 AND file_size = ?2 AND mtime_ns = ?3",
            params![&*path.to_string_lossy(), stamp.size, stamp.mtime_ns],
        )?;
        Ok(())
    }

    /// Keeps album/tag membership and transfers a matching resume record after rename/move.
    pub fn rename_path(
        &self, old: &Path, new: &Path, stamps: Option<(FileStamp, FileStamp)>,
    ) -> Result<()> {
        let old = old.to_string_lossy();
        let new = new.to_string_lossy();
        if old == new {
            return Ok(());
        }
        let transaction = self.0.unchecked_transaction()?;
        transaction.execute(
            "UPDATE OR IGNORE album_items SET path = ?1 WHERE path = ?2",
            [&*new, &*old],
        )?;
        transaction.execute(
            "UPDATE OR IGNORE item_tags SET path = ?1 WHERE path = ?2",
            [&*new, &*old],
        )?;
        transaction.execute("DELETE FROM album_items WHERE path = ?1", [&*old])?;
        transaction.execute("DELETE FROM item_tags WHERE path = ?1", [&*old])?;
        if let Some((before, after)) = stamps {
            transaction.execute(
                "UPDATE OR REPLACE playback_resume SET path = ?1, file_size = ?2, mtime_ns = ?3
                 WHERE path = ?4 AND file_size = ?5 AND mtime_ns = ?6",
                params![&*new, after.size, after.mtime_ns, &*old, before.size, before.mtime_ns],
            )?;
        }
        transaction.execute("DELETE FROM playback_resume WHERE path = ?1", [&*old])?;
        transaction.commit()
    }

    /// A directory rename on the same filesystem leaves each child's stamp intact.
    pub fn rename_directory(&self, old: &Path, new: &Path) -> Result<Vec<(PathBuf, PathBuf)>> {
        if old == new {
            return Ok(Vec::new());
        }
        let old = format!("{}/", old.to_string_lossy().trim_end_matches('/'));
        let new = format!("{}/", new.to_string_lossy().trim_end_matches('/'));
        let end = format!("{}0", old.trim_end_matches('/'));
        let transaction = self.0.unchecked_transaction()?;
        let paths = {
            let mut statement = transaction.prepare(
                "SELECT path FROM album_items WHERE path >= ?1 AND path < ?2
                 UNION SELECT path FROM item_tags WHERE path >= ?1 AND path < ?2
                 UNION SELECT path FROM playback_resume WHERE path >= ?1 AND path < ?2",
            )?;
            let rows = statement.query_map([&old, &end], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>>>()?
        };
        for table in ["album_items", "item_tags"] {
            transaction.execute(
                &format!(
                    "INSERT OR IGNORE INTO {table} ({column}, path)
                     SELECT {column}, ?3 || substr(path, length(?1) + 1)
                     FROM {table} WHERE path >= ?1 AND path < ?2",
                    column = if table == "album_items" { "album" } else { "tag" },
                ),
                [&old, &end, &new],
            )?;
            transaction.execute(
                &format!("DELETE FROM {table} WHERE path >= ?1 AND path < ?2"),
                [&old, &end],
            )?;
        }
        transaction.execute(
            "UPDATE OR REPLACE playback_resume SET path = ?3 || substr(path, length(?1) + 1)
             WHERE path >= ?1 AND path < ?2",
            [&old, &end, &new],
        )?;
        transaction.commit()?;
        Ok(paths.into_iter().filter_map(|path| {
            let destination = format!("{new}{}", path.strip_prefix(old.as_str())?);
            Some((path.into(), destination.into()))
        }).collect())
    }

    pub fn snapshot_path(&self, path: &Path) -> Result<PathSnapshot> {
        let key = path.to_string_lossy();
        let mut statement = self.0.prepare("SELECT album FROM album_items WHERE path = ?1")?;
        let albums = statement.query_map([&*key], |row| row.get(0))?
            .collect::<Result<Vec<_>>>()?;
        let tags = self.tags_of(path)?;
        let resume = self.0.query_row(
            "SELECT position_ms, duration_ms, file_size, mtime_ns
             FROM playback_resume WHERE path = ?1",
            [&*key],
            |row| Ok((row.get(0)?, row.get(1)?, FileStamp {
                size: row.get(2)?,
                mtime_ns: row.get(3)?,
            })),
        ).optional()?;
        Ok(PathSnapshot { albums, tags, resume })
    }

    pub fn restore_path(
        &self, path: &Path, snapshot: &PathSnapshot, stamps: Option<(FileStamp, FileStamp)>,
    ) -> Result<()> {
        let path = path.to_string_lossy();
        let transaction = self.0.unchecked_transaction()?;
        for album in &snapshot.albums {
            transaction.execute(
                "INSERT OR IGNORE INTO album_items (album, path)
                 SELECT name, ?2 FROM albums WHERE name = ?1",
                [album.as_str(), &*path],
            )?;
        }
        for tag in &snapshot.tags {
            transaction.execute(
                "INSERT OR IGNORE INTO item_tags (path, tag) VALUES (?1, ?2)",
                [&*path, tag.as_str()],
            )?;
        }
        if let (Some((position, duration, saved)), Some((before, after))) = (snapshot.resume, stamps) {
            if saved == before {
                transaction.execute(
                    "INSERT INTO playback_resume (path, position_ms, duration_ms, file_size, mtime_ns)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(path) DO UPDATE SET
                         position_ms = excluded.position_ms, duration_ms = excluded.duration_ms,
                         file_size = excluded.file_size, mtime_ns = excluded.mtime_ns",
                    params![&*path, position, duration, after.size, after.mtime_ns],
                )?;
            }
        }
        transaction.commit()
    }

    /// After trash.
    pub fn forget_path(&self, path: &Path) -> Result<()> {
        let path = path.to_string_lossy();
        let transaction = self.0.unchecked_transaction()?;
        transaction.execute("DELETE FROM album_items WHERE path = ?1", [&*path])?;
        transaction.execute("DELETE FROM item_tags WHERE path = ?1", [&*path])?;
        transaction.execute("DELETE FROM playback_resume WHERE path = ?1", [&*path])?;
        transaction.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_folder_options_and_does_not_reseed_after_removal() -> Result<()> {
        let db = Db::open(Path::new(":memory:"))?;
        let first = Path::new("/pictures");
        let second = Path::new("/videos");
        let seeds = [Folder { path: first.into(), recursive: true }];
        assert!(!db.folders_initialized()?);
        db.seed_folders(&seeds)?;
        assert_eq!(db.default_folder()?.as_deref(), Some(first));

        db.add_folder(second)?;
        db.set_folder_recursive(second, false)?;
        db.add_folder(second)?;
        db.set_default_folder(second)?;
        assert_eq!(db.folders()?[1], Folder { path: second.into(), recursive: false });
        assert_eq!(db.default_folder()?.as_deref(), Some(second));

        db.remove_folder(second)?;
        assert_eq!(db.default_folder()?.as_deref(), Some(first));
        db.remove_folder(first)?;
        db.seed_folders(&seeds)?;
        assert!(db.folders()?.is_empty());
        assert_eq!(db.default_folder()?, None);
        Ok(())
    }

    #[test]
    fn directory_rename_preserves_nested_metadata_and_respects_path_boundaries() -> Result<()> {
        let db = Db::open(Path::new(":memory:"))?;
        let old = Path::new("/holidays");
        let clip = old.join("weekend/clip.mp4");
        let neighbor = Path::new("/holidays-archive/clip.mp4");
        let new = Path::new("/travel");
        let destination = new.join("weekend/clip.mp4");
        let stamp = FileStamp { size: 100, mtime_ns: 1 };
        db.add_to_album("Trips", &clip)?;
        db.add_to_album("Trips", &destination)?;
        db.add_tag(&clip, "Family")?;
        db.add_tag(neighbor, "Archive")?;
        db.save_resume(&clip, stamp, 10_000, 30_000)?;

        assert_eq!(db.rename_directory(old, new)?, [(clip.clone(), destination.clone())]);
        assert_eq!(db.album_items("Trips")?, [destination.clone()]);
        assert_eq!(db.tags_of(&destination)?, ["Family"]);
        assert_eq!(db.tags_of(neighbor)?, ["Archive"]);
        assert_eq!(db.resume_position(&destination, stamp)?, Some(10_000));
        assert!(db.tags_of(&clip)?.is_empty());
        Ok(())
    }

    #[test]
    fn restores_trashed_memberships_and_matching_resume() -> Result<()> {
        let db = Db::open(Path::new(":memory:"))?;
        let path = Path::new("/clip.mp4");
        let before = FileStamp { size: 100, mtime_ns: 42 };
        let after = FileStamp { mtime_ns: 43, ..before };
        db.add_to_album("Weekend", path)?;
        db.add_to_album("Removed", path)?;
        db.add_tag(path, "Family")?;
        db.save_resume(path, before, 10_000, 30_000)?;
        assert_eq!(db.tags_by_path()?.get(path).unwrap(), &["Family".to_owned()]);

        let snapshot = db.snapshot_path(path)?;
        db.forget_path(path)?;
        db.delete_album("Removed")?;
        db.restore_path(path, &snapshot, Some((before, after)))?;
        assert_eq!(db.album_items("Weekend")?, [path.to_owned()]);
        assert!(db.album_items("Removed")?.is_empty());
        assert_eq!(db.tags_of(path)?, ["Family"]);
        assert_eq!(db.resume_position(path, after)?, Some(10_000));
        Ok(())
    }

    #[test]
    fn manages_albums_tags_and_paths() -> Result<()> {
        let db = Db::open(Path::new(":memory:"))?;
        let old = Path::new("old.jpg");
        let new = Path::new("new.jpg");

        db.create_album("z")?;
        db.create_album("z")?;
        db.add_to_album("a", old)?;
        db.add_to_album("a", old)?;
        db.add_to_album("z", old)?;
        assert_eq!(db.albums()?, ["a", "z"]);
        assert_eq!(db.album_items("a")?, [old.to_path_buf()]);

        db.add_tag(old, "red")?;
        db.add_tag(old, "blue")?;
        db.add_tag(old, "blue")?;
        db.add_to_album("a", new)?;
        db.add_tag(new, "red")?;
        assert_eq!(db.tags()?, ["blue", "red"]);
        assert_eq!(db.tags_of(old)?, ["blue", "red"]);

        db.rename_path(old, old, None)?;
        assert_eq!(db.album_items("z")?, [old.to_path_buf()]);
        db.rename_path(old, new, None)?;
        assert_eq!(db.album_items("a")?, [new.to_path_buf()]);
        assert_eq!(db.album_items("z")?, [new.to_path_buf()]);
        assert_eq!(db.tag_items("red")?, [new.to_path_buf()]);
        assert_eq!(db.tags_of(new)?, ["blue", "red"]);
        assert!(db.tags_of(old)?.is_empty());

        db.delete_album("a")?;
        assert_eq!(db.albums()?, ["z"]);
        assert!(db.album_items("a")?.is_empty());
        db.remove_from_album("z", new)?;
        assert!(db.album_items("z")?.is_empty());
        db.remove_tag(new, "blue")?;
        assert_eq!(db.tags_of(new)?, ["red"]);

        db.add_to_album("z", new)?;
        db.forget_path(new)?;
        assert!(db.album_items("z")?.is_empty());
        assert!(db.tag_items("red")?.is_empty());
        assert!(db.tags()?.is_empty());
        assert_eq!(db.albums()?, ["z"]);
        Ok(())
    }

    #[test]
    fn resumes_only_matching_files_and_follows_library_operations() -> Result<()> {
        let db = Db::open(Path::new(":memory:"))?;
        let old = Path::new("/old.mp4");
        let new = Path::new("/new.mp4");
        let before = FileStamp { size: 100, mtime_ns: 1 };
        let after = FileStamp { mtime_ns: 2, ..before };

        db.save_resume(old, before, 10_000, 60_000)?;
        db.save_resume(old, before, 20_000, 60_000)?;
        assert_eq!(db.resume_position(old, before)?, Some(20_000));
        assert_eq!(db.resume_position(old, after)?, None);
        db.save_resume(new, after, 30_000, 60_000)?;
        db.rename_path(old, new, Some((before, after)))?;
        assert_eq!(db.resume_position(old, before)?, None);
        assert_eq!(db.resume_position(new, after)?, Some(20_000));
        db.rename_path(old, new, Some((before, after)))?;
        assert_eq!(db.resume_position(new, after)?, Some(20_000));
        db.clear_resume(new, before)?;
        assert_eq!(db.resume_position(new, after)?, Some(20_000));
        db.clear_resume(new, after)?;
        assert_eq!(db.resume_position(new, after)?, None);
        db.save_resume(new, after, 20_000, 60_000)?;
        db.forget_path(new)?;
        assert_eq!(db.resume_position(new, after)?, None);
        Ok(())
    }
}
