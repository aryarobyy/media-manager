use rusqlite::{ffi, params, Connection, Error, OptionalExtension, Result};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::{env, fs};

pub struct Db(pub rusqlite::Connection);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    size: i64,
    mtime_ns: i64,
}

impl FileStamp {
    pub fn read(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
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
        Self::open(&data_dir.join("media-manager").join("db.sqlite"))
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
             CREATE TABLE IF NOT EXISTS item_tags (
                 path TEXT, tag TEXT, PRIMARY KEY (path, tag)
             );
             CREATE TABLE IF NOT EXISTS playback_resume (
                 path TEXT PRIMARY KEY NOT NULL,
                 position_ms INTEGER NOT NULL,
                 duration_ms INTEGER NOT NULL,
                 file_size INTEGER NOT NULL,
                 mtime_ns INTEGER NOT NULL
             );",
        )?;
        Ok(Db(connection))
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
        transaction.execute("DELETE FROM playback_resume WHERE path = ?1", [&*new])?;
        if let Some((before, after)) = stamps {
            transaction.execute(
                "UPDATE playback_resume SET path = ?1, file_size = ?2, mtime_ns = ?3
                 WHERE path = ?4 AND file_size = ?5 AND mtime_ns = ?6",
                params![&*new, after.size, after.mtime_ns, &*old, before.size, before.mtime_ns],
            )?;
        }
        transaction.execute("DELETE FROM playback_resume WHERE path = ?1", [&*old])?;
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
