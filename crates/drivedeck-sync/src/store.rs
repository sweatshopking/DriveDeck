//! What was last the same on both sides, and the record of what changed when. Both are small databases next to the
//! account's settings. The first can always be thrown away: then the two sides are joined anew. The second is kept.

use crate::local::{Hash, Stat};
use crate::plan::{Can, Side};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

type Got<T> = rusqlite::Result<T>;

/// The number of the synced folder itself, which has no row
pub const TOP: i64 = 0;

/// One file or folder as it was on both sides.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub key: i64,
    pub parent: i64,
    pub name: String,
    /// Its name on this computer, when that's written differently (é as one letter or as two)
    pub disk: Option<OsString>,
    pub dir: bool,
    pub stat: Stat,
    pub hash: Option<Hash>,
    /// What the server says it is. (Some programs tell it a wrong one.)
    pub sum: Option<Hash>,
    /// Here it's on another drive than the folder it's in
    pub drive: bool,
    /// The server's number for it
    pub id: i64,
    /// A file's size there. (Here it may be another one by now: that's in `stat`.)
    pub size: u64,
    /// A folder's: "" as long as not all in it is the same on both sides
    pub etag: String,
    pub mtime: i64,
    pub can: Can,
    pub extra: bool,
    /// How the storage is connected that it's on. (Everything in a shared folder says so, not only the folder itself)
    pub mount: String,
    /// It's connected right here, not one of those in it
    pub top: bool,
}

/// What was sent, and maybe never got an answer: the server may have it by now, and then nobody else wrote it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sent {
    pub hash: Hash,
    /// The file here as it was sent
    pub stat: Stat,
    /// When, by the server's clock
    pub at: i64,
    /// Until when the server may have taken it, by its clock. (0: this program ended in the middle)
    pub till: i64,
    /// Not over something else: then the server knows it by `at`, too
    pub new: bool,
}

/// What was about to be done to one that both sides had. Should the answer never come, or this program end right then, it's
/// looked at first whether it was done: else it would look as if somebody else had.
#[derive(Clone, Debug, PartialEq)]
pub struct Doing {
    pub n: i64,
    pub there: bool,
    /// Where it was
    pub path: String,
    /// All that it was about
    pub keys: Vec<i64>,
    /// Its new folder and name; None: deleted
    pub to: Option<(i64, String)>,
}

/// Instead of a number, for what was sent and isn't known yet.
pub const NEW: i64 = -1;

pub struct Store {
    db: Connection,
}

/// (1 was never in anybody's hands: it's started anew)
const FORMAT: i64 = 4;

pub const NEWER: &str = "made by a newer DriveDeck";

fn open(path: &Path, format: i64, make: &str) -> Got<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(std::time::Duration::from_secs(10))?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    // (after a power cut the last steps may be missing, which only means finding them out again)
    db.pragma_update(None, "synchronous", "NORMAL")?;
    let is: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if is > format {
        let why = NEWER.to_string();
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
            Some(why),
        ));
    }
    if is < format {
        db.execute_batch(&format!(
            "BEGIN; {make} PRAGMA user_version = {format}; COMMIT;"
        ))?;
    }
    Ok(db)
}

fn bits(c: Can) -> i64 {
    c.delete as i64 | (c.rename as i64) << 1 | (c.write as i64) << 2 | (c.add as i64) << 3
}

fn can(b: i64) -> Can {
    Can {
        delete: b & 1 != 0,
        rename: b & 2 != 0,
        write: b & 4 != 0,
        add: b & 8 != 0,
    }
}

impl Store {
    pub fn open(path: &Path) -> Got<Self> {
        let db = open(
            path,
            FORMAT,
            "DROP TABLE IF EXISTS items; DROP TABLE IF EXISTS about; DROP TABLE IF EXISTS doubt; DROP TABLE IF EXISTS was;
             DROP TABLE IF EXISTS sent; DROP TABLE IF EXISTS doing;
             CREATE TABLE items(key INTEGER PRIMARY KEY AUTOINCREMENT, parent INTEGER NOT NULL, name TEXT NOT NULL, disk BLOB,
                dir INTEGER NOT NULL, ino INTEGER NOT NULL, size INTEGER NOT NULL, htime INTEGER NOT NULL, ctime INTEGER NOT NULL,
                hash BLOB, id INTEGER NOT NULL, etag TEXT NOT NULL, mtime INTEGER NOT NULL, can INTEGER NOT NULL,
                extra INTEGER NOT NULL, mount TEXT NOT NULL, sum BLOB, drive INTEGER NOT NULL, there INTEGER NOT NULL,
                top INTEGER NOT NULL);
             CREATE UNIQUE INDEX places ON items(parent, name);
             CREATE TABLE about(name TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
             CREATE TABLE doubt(key INTEGER PRIMARY KEY);
             CREATE TABLE was(path TEXT PRIMARY KEY, hash BLOB, etag TEXT NOT NULL) WITHOUT ROWID;
             CREATE TABLE sent(at INTEGER NOT NULL, key INTEGER NOT NULL, path TEXT NOT NULL, hash BLOB NOT NULL, ino INTEGER NOT NULL,
                size INTEGER NOT NULL, htime INTEGER NOT NULL, ctime INTEGER NOT NULL, clock INTEGER NOT NULL, till INTEGER NOT NULL,
                new INTEGER NOT NULL);
             CREATE TABLE doing(n INTEGER PRIMARY KEY AUTOINCREMENT, there INTEGER NOT NULL, path TEXT NOT NULL, keys TEXT NOT NULL,
                parent INTEGER, name TEXT);",
        )?;
        // (what never arrived in all that time won't)
        db.execute(
            "DELETE FROM sent WHERE at < ?1",
            [super::engine::now() - 30 * 86_400],
        )?;
        // (a damaged one would be worse than none)
        let fine: String = db.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        match fine == "ok" {
            true => Ok(Store { db }),
            false => Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                None,
            )),
        }
    }

    /// Opens it, and starts a new one if it's damaged: then both sides are joined anew. true: that was so.
    pub fn open_or_new(path: &Path) -> Got<(Self, bool)> {
        use rusqlite::ffi::ErrorCode::{DatabaseCorrupt, NotADatabase};
        match Self::open(path) {
            Err(rusqlite::Error::SqliteFailure(e, _))
                if matches!(e.code, DatabaseCorrupt | NotADatabase) =>
            {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                for end in ["-wal", "-shm"] {
                    let _ = std::fs::remove_file(path.with_file_name(format!("{name}{end}")));
                }
                let _ = std::fs::rename(path, path.with_file_name(format!("{name}.damaged")));
                Ok((Self::open(path)?, true))
            }
            r => Ok((r?, false)),
        }
    }

    /// All rows, those of folders before what's in them.
    pub fn all(&self) -> Got<Vec<Row>> {
        let mut q = self.db.prepare(
            "SELECT key, parent, name, disk, dir, ino, size, htime, ctime, hash, id, etag, mtime, can, extra, mount, sum, drive, there, top FROM items ORDER BY key",
        )?;
        let rows = q.query_map([], |r| {
            Ok(Row {
                key: r.get(0)?,
                parent: r.get(1)?,
                name: r.get(2)?,
                disk: r.get::<_, Option<Vec<u8>>>(3)?.map(OsString::from_vec),
                dir: r.get(4)?,
                stat: Stat {
                    ino: r.get::<_, i64>(5)? as u64,
                    size: r.get::<_, i64>(6)? as u64,
                    mtime: r.get(7)?,
                    ctime: r.get(8)?,
                },
                hash: r
                    .get::<_, Option<Vec<u8>>>(9)?
                    .and_then(|h| h.try_into().ok()),
                id: r.get(10)?,
                etag: r.get(11)?,
                mtime: r.get(12)?,
                can: can(r.get(13)?),
                extra: r.get(14)?,
                mount: r.get(15)?,
                sum: r
                    .get::<_, Option<Vec<u8>>>(16)?
                    .and_then(|h| h.try_into().ok()),
                drive: r.get(17)?,
                size: r.get::<_, i64>(18)? as u64,
                top: r.get(19)?,
            })
        })?;
        let mut of: std::collections::HashMap<i64, Vec<Row>> = Default::default();
        for r in rows {
            let r = r?;
            of.entry(r.parent).or_default().push(r);
        }
        // (whatever isn't reached from the top is forgotten: it will be found anew)
        let (mut out, mut todo) = (Vec::new(), vec![TOP]);
        while let Some(at) = todo.pop() {
            for r in of.remove(&at).unwrap_or_default() {
                if r.dir {
                    todo.push(r.key);
                }
                out.push(r);
            }
        }
        // (and so that it is, every folder on the server has to be looked into)
        if !of.is_empty() {
            self.db
                .execute("UPDATE items SET etag = '' WHERE dir", [])?;
            self.set_about("top", "")?;
            out.iter_mut()
                .filter(|r| r.dir)
                .for_each(|r: &mut Row| r.etag.clear());
        }
        for r in of.into_values().flatten() {
            self.forget(r.key)?;
        }
        Ok(out)
    }

    /// Writes one, with a new number if it has none (0), which is answered. Another one that was remembered at the same
    /// place can't be there any more: it's "/" and its number then, a name that nothing has, until it's found again.
    pub fn put(&self, r: &Row) -> Got<(i64, Option<i64>)> {
        let other = self
            .db
            .prepare_cached("UPDATE items SET name = '/' || key WHERE parent = ?1 AND name = ?2 AND key != ?3 RETURNING key")?
            .query_row(params![r.parent, r.name, r.key], |k| k.get(0))
            .optional()?;
        if other.is_some() {
            self.db
                .execute("UPDATE items SET etag = '' WHERE key = ?1", [r.parent])?;
            if r.parent == TOP {
                self.set_about("top", "")?;
            }
        }
        self.db
            .prepare_cached(
                "INSERT OR REPLACE INTO items VALUES(nullif(?1, 0), ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
            )?
            .execute(params![
                r.key,
                r.parent,
                r.name,
                r.disk.as_ref().map(|d| d.as_bytes()),
                r.dir,
                r.stat.ino as i64,
                r.stat.size as i64,
                r.stat.mtime,
                r.stat.ctime,
                r.hash.as_ref().map(|h| &h[..]),
                r.id,
                r.etag,
                r.mtime,
                bits(r.can),
                r.extra,
                r.mount,
                r.sum.as_ref().map(|h| &h[..]),
                r.drive,
                r.size as i64,
                r.top,
            ])?;
        Ok((self.db.last_insert_rowid(), other))
    }

    pub fn forget(&self, key: i64) -> Got<()> {
        self.db
            .prepare_cached("DELETE FROM items WHERE key = ?1")?
            .execute([key])?;
        for sql in [
            "DELETE FROM doubt WHERE key = ?1",
            "UPDATE sent SET key = 0 WHERE key = ?1",
        ] {
            self.db.prepare_cached(sql)?.execute([key])?;
        }
        Ok(())
    }

    /// What's in this folder online isn't known for sure any more: it's to be listed again, though nothing changed in it. As it's
    /// only found by way of those that it's in, so are they.
    pub fn list_again(&self, folder: i64) -> Got<()> {
        self.db
            .prepare_cached(
                "WITH RECURSIVE up(k) AS (VALUES(?1) UNION SELECT parent FROM items, up WHERE key = up.k)
                 UPDATE items SET etag = '' WHERE key IN (SELECT k FROM up)",
            )?
            .execute([folder])?;
        self.set_about("top", "")
    }

    /// Something is about to be sent: to be remembered before. `key`: `NEW` for a new one, which is known by its path there.
    /// Answers the moment that it's sent at: a new one gets one that no other one with the same text has.
    pub fn sending(&self, key: i64, path: &str, s: &Sent) -> Got<i64> {
        let last: Option<i64> = self
            .db
            .prepare_cached("SELECT max(clock) FROM sent WHERE new")?
            .query_row([], |r| r.get(0))?;
        let clock = match last {
            Some(l) if s.new && l >= s.at => l + 1,
            _ => s.at,
        };
        self.db
            .prepare_cached(
                "INSERT INTO sent VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?
            .execute(params![
                super::engine::now(),
                key,
                path,
                &s.hash[..],
                s.stat.ino as i64,
                s.stat.size as i64,
                s.stat.mtime,
                s.stat.ctime,
                clock,
                s.till,
                s.new,
            ])?;
        Ok(clock)
    }

    /// What was sent of this one since both sides were last the same, the newest first. (`key` 0: what went to that path
    /// before the two were joined anew.)
    pub fn sent(&self, key: i64, path: &str) -> Got<Vec<Sent>> {
        let mut q = self.db.prepare_cached(
            "SELECT hash, ino, size, htime, ctime, clock, till, new FROM sent WHERE key = ?1 AND (?1 > 0 OR path = ?2) ORDER BY rowid DESC",
        )?;
        let all = q.query_map(params![key, path], |r| {
            let hash: Vec<u8> = r.get(0)?;
            Ok(Sent {
                hash: hash.try_into().unwrap_or_default(),
                stat: Stat {
                    ino: r.get::<_, i64>(1)? as u64,
                    size: r.get::<_, i64>(2)? as u64,
                    mtime: r.get(3)?,
                    ctime: r.get(4)?,
                },
                at: r.get(5)?,
                till: r.get(6)?,
                new: r.get(7)?,
            })
        })?;
        all.collect()
    }

    /// The new ones that were sent and never got an answer: to where, and when last.
    pub fn sent_new(&self) -> Got<Vec<(String, i64, Vec<Sent>)>> {
        let mut q = self
            .db
            .prepare_cached("SELECT path, max(at) FROM sent WHERE key = ?1 GROUP BY path")?;
        let paths = q.query_map([NEW], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let paths: Vec<(String, i64)> = paths.collect::<Got<_>>()?;
        let all = paths.into_iter();
        all.map(|(path, at)| Ok((path.clone(), at, self.sent(NEW, &path)?)))
            .collect()
    }

    /// No answer to the last one that was sent. Up to `till` it may still arrive. (-1: it can't.)
    pub fn no_answer(&self, key: i64, path: &str, till: i64) -> Got<()> {
        self.db
            .prepare_cached(
                "UPDATE sent SET till = ?3 WHERE rowid = (SELECT max(rowid) FROM sent WHERE key = ?1 AND path = ?2)",
            )?
            .execute(params![key, path, till])?;
        Ok(())
    }

    /// See `Doing`. (On the drive before it's done: a power cut may come right after.)
    pub fn doing(
        &self,
        there: bool,
        path: &str,
        keys: &[i64],
        to: Option<(i64, &str)>,
    ) -> Got<i64> {
        let keys: Vec<String> = keys.iter().map(i64::to_string).collect();
        self.db.pragma_update(None, "synchronous", "FULL")?;
        let r = self
            .db
            .prepare_cached("INSERT INTO doing VALUES(NULL, ?1, ?2, ?3, ?4, ?5)")?
            .execute(params![
                there,
                path,
                keys.join(" "),
                to.map(|t| t.0),
                to.map(|t| t.1)
            ]);
        self.db.pragma_update(None, "synchronous", "NORMAL")?;
        r?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn did(&self, n: i64) -> Got<()> {
        self.db
            .prepare_cached("DELETE FROM doing WHERE n = ?1")?
            .execute([n])?;
        Ok(())
    }

    pub fn all_doing(&self) -> Got<Vec<Doing>> {
        let mut q = self
            .db
            .prepare_cached("SELECT n, there, path, keys, parent, name FROM doing ORDER BY n")?;
        let all = q.query_map([], |r| {
            let keys: String = r.get(3)?;
            let (up, name): (Option<i64>, Option<String>) = (r.get(4)?, r.get(5)?);
            Ok(Doing {
                n: r.get(0)?,
                there: r.get(1)?,
                path: r.get(2)?,
                keys: keys.split(' ').filter_map(|k| k.parse().ok()).collect(),
                to: up.zip(name),
            })
        })?;
        all.collect()
    }

    /// The last one that was sent can't have arrived.
    pub fn not_sent(&self, key: i64, path: &str) -> Got<()> {
        self.db
            .prepare_cached(
                "DELETE FROM sent WHERE rowid = (SELECT max(rowid) FROM sent WHERE key = ?1 AND path = ?2)",
            )?
            .execute(params![key, path])?;
        Ok(())
    }

    /// Both sides are the same again. (What another known one sent when it had that path is still that one's.)
    pub fn arrived(&self, key: i64, path: &str) -> Got<()> {
        self.db
            .prepare_cached(
                "DELETE FROM sent WHERE key = ?1 AND key > 0 OR path = ?2 AND key <= 0",
            )?
            .execute(params![key, path])?;
        Ok(())
    }

    /// Several changes at once, or none of them.
    pub fn together(&self, what: impl FnOnce() -> Got<()>) -> Got<()> {
        let t = self.db.unchecked_transaction()?;
        what()?;
        t.commit()
    }

    /// The number of the last one that was remembered
    pub fn newest(&self) -> Got<i64> {
        let sql = "SELECT ifnull(max(key), 0) FROM items";
        self.db.query_row(sql, [], |r| r.get(0))
    }

    /// The rules are others now: that one of these isn't there on one side doesn't mean any more that somebody deleted it.
    /// Until it's seen on both sides again, that is. And all has to be looked at for that.
    pub fn doubt_all(&self) -> Got<()> {
        self.db.execute_batch(
            "BEGIN; INSERT OR IGNORE INTO doubt SELECT key FROM items;
             INSERT OR REPLACE INTO about SELECT 'doubted', CAST(max(key) AS TEXT) FROM items HAVING count(*) > 0; UPDATE items SET etag = '' WHERE dir;
             UPDATE sent SET key = 0 WHERE key < 0; DELETE FROM about WHERE name IN ('top', 'listed', 'joined'); COMMIT;",
        )
    }

    pub fn doubt(&self) -> Got<HashSet<i64>> {
        let mut q = self.db.prepare_cached("SELECT key FROM doubt")?;
        q.query_map([], |r| r.get(0))?.collect()
    }

    pub fn sure(&self, keys: &[i64]) -> Got<()> {
        self.together(|| {
            let mut q = self.db.prepare_cached("DELETE FROM doubt WHERE key = ?1")?;
            keys.iter().try_for_each(|k| q.execute([k]).map(drop))
        })
    }

    /// What each file was when both sides were last the same, by path: kept until they're joined anew.
    pub fn was(&self) -> Got<HashMap<String, (Option<Hash>, String)>> {
        let mut q = self.db.prepare("SELECT path, hash, etag FROM was")?;
        let all = q.query_map([], |r| {
            let hash: Option<Vec<u8>> = r.get(1)?;
            Ok((r.get(0)?, (hash.and_then(|h| h.try_into().ok()), r.get(2)?)))
        })?;
        all.collect()
    }

    pub fn set_was(&self, all: &HashMap<String, (Option<Hash>, String)>) -> Got<()> {
        self.together(|| {
            self.db.execute("DELETE FROM was", [])?;
            let mut q = self.db.prepare("INSERT INTO was VALUES(?1, ?2, ?3)")?;
            all.iter().try_for_each(|(path, (hash, etag))| {
                let hash = hash.as_ref().map(|h| &h[..]);
                q.execute(params![path, hash, etag]).map(drop)
            })
        })
    }

    /// `same`: the two sides are the ones they were.
    pub fn clear(&self, same: bool) -> Got<()> {
        let sent = match same {
            true => "UPDATE sent SET key = 0;",
            false => "DELETE FROM sent;",
        };
        self.db
            .execute_batch(&format!("BEGIN; {sent} DELETE FROM doing; DELETE FROM items; DELETE FROM doubt; DELETE FROM about WHERE name < 'odd:' OR name >= 'odd;'; COMMIT;"))
    }

    /// Something gets a name for a moment: kept in case that this program is interrupted.
    /// `key`: whose name it is.
    pub fn set_odd(&self, odd: &str, name: &str, key: i64) -> Got<()> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_secs());
        // (the name itself may be on the drive, or online, before this is)
        self.set_about_for_good(&format!("odd:{odd}"), &format!("{now} {key} {name}"))
    }

    /// Those names, and the right ones. (After a month nobody wants to know any more.)
    pub fn odd(&self) -> Got<HashMap<String, (String, i64)>> {
        let mut q = self.db.prepare_cached(
            "SELECT name, value FROM about WHERE name >= 'odd:' AND name < 'odd;'",
        )?;
        let all = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let all: Vec<(String, String)> = all.collect::<Got<_>>()?;
        drop(q);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_secs());
        let mut out = HashMap::new();
        for (odd, v) in all {
            let mut v = v.splitn(3, ' ');
            let (when, key) = (v.next().unwrap_or("0"), v.next().unwrap_or("0"));
            let name = v.next().unwrap_or_default();
            if when.parse::<u64>().unwrap_or(0) + 30 * 86_400 < now {
                self.db
                    .execute("DELETE FROM about WHERE name = ?1", [&odd])?;
            } else {
                let key = key.parse().unwrap_or(0);
                out.insert(odd[4..].to_string(), (name.to_string(), key));
            }
        }
        Ok(out)
    }

    pub fn about(&self, name: &str) -> Got<String> {
        let v = self
            .db
            .query_row("SELECT value FROM about WHERE name = ?1", [name], |r| {
                r.get(0)
            });
        v.optional().map(Option::unwrap_or_default)
    }

    pub fn set_about(&self, name: &str, value: &str) -> Got<()> {
        self.db
            .execute("INSERT OR REPLACE INTO about VALUES(?1, ?2)", [name, value])
            .map(|_| ())
    }

    /// The same, and it and all that was written before is on the drive for good when this returns.
    pub fn set_about_for_good(&self, name: &str, value: &str) -> Got<()> {
        self.db.pragma_update(None, "synchronous", "FULL")?;
        let r = self.set_about(name, value);
        self.db.pragma_update(None, "synchronous", "NORMAL")?;
        r
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Add = 1,
    Edit = 2,
    Delete = 3,
    Move = 4,
}

/// One line of the record.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    /// When DriveDeck saw it, in seconds
    pub when: i64,
    pub kind: Kind,
    /// Where it was done: here, or on the server (by any other device)
    pub side: Side,
    pub dir: bool,
    pub id: i64,
    pub path: String,
    /// Where a moved one was before
    pub from: Option<String>,
    pub size: u64,
    pub mtime: i64,
    pub etag: String,
    pub hash: Option<Hash>,
}

/// What changed when, for going back in time.
pub struct History {
    db: Connection,
}

impl History {
    pub fn open(path: &Path) -> Got<Self> {
        let db = open(
            path,
            1,
            "CREATE TABLE changes(at INTEGER NOT NULL, kind INTEGER NOT NULL, there INTEGER NOT NULL, dir INTEGER NOT NULL,
                id INTEGER NOT NULL, path TEXT NOT NULL, was TEXT, size INTEGER NOT NULL, mtime INTEGER NOT NULL,
                etag TEXT NOT NULL, hash BLOB);
             CREATE INDEX changes_at ON changes(at);",
        )?;
        Ok(History { db })
    }

    pub fn add(&self, c: &Change) -> Got<()> {
        self.db
            .prepare_cached(
                "INSERT INTO changes VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?
            .execute(params![
                c.when,
                c.kind as i64,
                c.side == Side::There,
                c.dir,
                c.id,
                c.path,
                c.from,
                c.size as i64,
                c.mtime,
                c.etag,
                c.hash.as_ref().map(|h| &h[..]),
            ])?;
        Ok(())
    }

    /// From then on, oldest first.
    pub fn since(&self, when: i64) -> Got<Vec<Change>> {
        let mut q = self
            .db
            .prepare("SELECT * FROM changes WHERE at >= ?1 ORDER BY rowid")?;
        q.query_map([when], |r| {
            Ok(Change {
                when: r.get(0)?,
                kind: match r.get(1)? {
                    1 => Kind::Add,
                    2 => Kind::Edit,
                    3 => Kind::Delete,
                    _ => Kind::Move,
                },
                side: if r.get(2)? { Side::There } else { Side::Here },
                dir: r.get(3)?,
                id: r.get(4)?,
                path: r.get(5)?,
                from: r.get(6)?,
                size: r.get::<_, i64>(7)? as u64,
                mtime: r.get(8)?,
                etag: r.get(9)?,
                hash: r
                    .get::<_, Option<Vec<u8>>>(10)?
                    .and_then(|h| h.try_into().ok()),
            })
        })?
        .collect()
    }

    /// The date that a file had then, by its id on the server, and when that was noted.
    pub fn date_at(&self, id: i64, when: i64) -> Option<(i64, i64)> {
        self.db
            .query_row(
                "SELECT mtime, at FROM changes WHERE id = ?1 AND at <= ?2 AND dir = 0 AND kind <> 3 ORDER BY rowid DESC LIMIT 1",
                [id, when],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()
    }

    /// All the dates that it was ever seen with, and when each first was.
    pub fn dates_of(&self, id: i64) -> Got<Vec<(i64, i64)>> {
        self.db
            .prepare("SELECT mtime, min(at) FROM changes WHERE id = ?1 AND dir = 0 GROUP BY mtime")?
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    }

    /// Nobody can go back further than the server keeps things.
    pub fn trim(&self, before: i64) -> Got<()> {
        self.db
            .execute("DELETE FROM changes WHERE at < ?1", [before])
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::tests::folder;

    #[test]
    fn rows_and_changes_come_back_as_they_were() {
        let d = folder("store");
        let s = Store::open(&d.join("s")).unwrap();
        let mut r = Row {
            key: 0,
            parent: TOP,
            name: "é".into(),
            disk: Some("e\u{301}".into()),
            dir: true,
            stat: Stat {
                ino: u64::MAX,
                size: 3,
                mtime: -5,
                ctime: 7,
            },
            hash: Some([9; 20]),
            sum: Some([8; 20]),
            drive: true,
            id: 12,
            size: 5,
            etag: "x".into(),
            mtime: 1,
            can: Can {
                delete: false,
                ..Can::ALL
            },
            extra: true,
            mount: "shared".into(),
            top: true,
        };
        r.key = s.put(&r).unwrap().0;
        let mut inner = Row {
            key: 0,
            parent: r.key,
            dir: false,
            hash: None,
            disk: None,
            ..r.clone()
        };
        inner.key = s.put(&inner).unwrap().0;
        let lost = s
            .put(&Row {
                key: 0,
                parent: 999,
                ..inner.clone()
            })
            .unwrap()
            .0;
        assert_ne!(lost, inner.key);
        // (one that hangs in the air is forgotten, and all folders have to be looked into)
        r.etag.clear();
        assert_eq!(s.all().unwrap(), [r.clone(), inner]);
        assert!(
            s.together(|| {
                s.clear(false).ok();
                s.forget(r.key)?;
                Err(rusqlite::Error::InvalidQuery)
            })
            .is_err()
        );
        assert_eq!(s.all().unwrap().len(), 2);
        s.set_about("a", "b").unwrap();
        assert_eq!(
            (s.about("a").unwrap(), s.about("c").unwrap()),
            ("b".into(), String::new())
        );
        let h = History::open(&d.join("h")).unwrap();
        let c = Change {
            when: 5,
            kind: Kind::Move,
            side: Side::There,
            dir: false,
            id: 1,
            path: "b".into(),
            from: Some("a".into()),
            size: 1,
            mtime: 2,
            etag: "e".into(),
            hash: None,
        };
        h.add(&c).unwrap();
        assert_eq!(
            (h.since(5).unwrap(), h.since(6).unwrap()),
            (vec![c], vec![])
        );
        // one from the future isn't touched
        s.db.pragma_update(None, "user_version", 99).unwrap();
        drop(s);
        assert!(Store::open(&d.join("s")).is_err());
        std::fs::remove_dir_all(d).unwrap();
    }
}
