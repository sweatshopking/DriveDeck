use super::*;
use crate::local::{hash_of, noreplace, tests::folder};
use crate::plan::Can;
use crate::plan::tests::Dice;
use crate::server::{Far, Listing, Made, Upload};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Mutex;

// ---------------------------------------------------------------- a made-up server

#[derive(Clone, Debug)]
struct Thing {
    parent: i64,
    name: String,
    text: Option<Vec<u8>>,
    etag: String,
    mtime: i64,
    hashed: bool,
    mount: &'static str,
    /// What it was sent with, and when its text came
    made: i64,
    came: i64,
}

#[derive(Default)]
struct Shelf {
    things: BTreeMap<i64, Thing>,
    next: i64,
    trash: Vec<Vec<u8>>,
    /// A folder that's shared by itself as well as in the one around it: its name at the top, and its number. All in it is
    /// there twice, with the same numbers.
    also: Option<(String, i64)>,
    /// What was last sent to each path, arrived or not
    marks: HashMap<String, i64>,
}

const TOP_ID: i64 = 1;

impl Shelf {
    fn stamp(&mut self) -> i64 {
        self.next += 1;
        self.next
    }
    fn touch(&mut self, mut id: i64) {
        let e = format!("e{}", self.stamp());
        while let Some(t) = self.things.get_mut(&id) {
            if t.text.is_none() {
                t.etag.clone_from(&e);
            }
            id = t.parent;
        }
    }
    fn also(&self) -> Option<(&str, i64)> {
        let (name, id) = self.also.as_ref()?;
        self.things.contains_key(id).then_some((name, *id))
    }
    fn is_also(&self, path: &str) -> bool {
        self.also().is_some_and(|a| a.0 == path)
    }
    fn kid(&self, parent: i64, name: &str) -> Option<i64> {
        if let Some((also, id)) = self.also()
            && (parent, name) == (TOP_ID, also)
        {
            return Some(id);
        }
        self.things
            .iter()
            .find(|(_, t)| t.parent == parent && t.name == name)
            .map(|(i, _)| *i)
    }
    fn find(&self, path: &str) -> Option<i64> {
        path.split('/')
            .filter(|n| !n.is_empty())
            .try_fold(TOP_ID, |at, n| self.kid(at, n))
    }
    fn path(&self, id: i64) -> String {
        match id {
            TOP_ID => String::new(),
            _ => join(&self.path(self.things[&id].parent), &self.things[&id].name),
        }
    }
    fn split(&self, path: &str) -> Got<(i64, String)> {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let up = self
            .find(dir)
            .filter(|i| self.things[i].text.is_none())
            .ok_or(No::Changed)?;
        Ok((up, nfc(name)))
    }
    fn add(
        &mut self,
        parent: i64,
        name: &str,
        text: Option<Vec<u8>>,
        mtime: i64,
        hashed: bool,
    ) -> i64 {
        let id = self.stamp();
        let etag = format!("e{id}");
        self.things.insert(
            id,
            Thing {
                parent,
                name: name.into(),
                text,
                etag,
                mtime,
                hashed,
                mount: "",
                made: 0,
                came: crate::engine::now(),
            },
        );
        self.touch(id);
        id
    }
    /// What was sent to that path arrives only now.
    fn late(&mut self, path: &str, text: &[u8], mtime: i64) -> i64 {
        let (dir, name) = self.split(path).unwrap();
        let id = self.add(dir, &name, Some(text.to_vec()), mtime, true);
        self.things.get_mut(&id).unwrap().made = self.marks[path];
        id
    }
    fn write(&mut self, id: i64, text: Vec<u8>, mtime: i64, hashed: bool) {
        let etag = format!("e{}", self.stamp());
        let t = self.things.get_mut(&id).unwrap();
        (t.text, t.etag, t.mtime, t.hashed) = (Some(text), etag, mtime, hashed);
        t.came = crate::engine::now();
        self.touch(id);
    }
    fn below(&self, id: i64) -> Vec<i64> {
        let (mut out, mut at) = (vec![id], 0);
        while at < out.len() {
            let up = out[at];
            out.extend(
                self.things
                    .iter()
                    .filter(|(_, t)| t.parent == up)
                    .map(|(i, _)| *i),
            );
            at += 1;
        }
        out
    }
    fn delete(&mut self, id: i64) {
        self.touch(self.things[&id].parent);
        for i in self.below(id) {
            self.trash.extend(self.things.remove(&i).unwrap().text);
        }
    }
    fn mv(&mut self, id: i64, parent: i64, name: &str) {
        self.touch(self.things[&id].parent);
        let t = self.things.get_mut(&id).unwrap();
        (t.parent, t.name) = (parent, name.into());
        self.touch(parent);
    }
    fn item(&self, id: i64) -> Item {
        let t = &self.things[&id];
        Item {
            name: t.name.clone(),
            dir: t.text.is_none(),
            id,
            etag: t.etag.clone(),
            size: t.text.as_ref().map_or(0, |x| x.len() as u64),
            mtime: t.mtime,
            hash: t
                .text
                .as_ref()
                .filter(|_| t.hashed)
                .map(|x| hash_of(&mut &x[..], &|| false).unwrap()),
            can: Can::ALL,
            mount: t.mount.into(),
            away: false,
            sealed: false,
            made: t.made,
            came: t.came,
        }
    }
    fn files(&self) -> BTreeMap<String, Option<Vec<u8>>> {
        let own = self.things.iter().filter(|(i, _)| **i != TOP_ID);
        let mut all: BTreeMap<_, _> = own.map(|(i, t)| (self.path(*i), t.text.clone())).collect();
        if let Some((name, id)) = self.also() {
            let real = self.path(id);
            for i in self.below(id) {
                let path = self.path(i).replacen(&real, name, 1);
                all.insert(path, self.things[&i].text.clone());
            }
        }
        all
    }
    /// The server is set up anew, with the same files: they get each other's numbers, and their ETags come again, too.
    fn anew(&mut self) {
        self.also = None;
        let ids: Vec<i64> = self
            .things
            .keys()
            .copied()
            .filter(|i| *i != TOP_ID)
            .collect();
        let mut to = ids.clone();
        to.reverse();
        let new: HashMap<i64, i64> = ids.into_iter().zip(to).collect();
        let is = |i: i64| new.get(&i).copied().unwrap_or(i);
        for (i, mut t) in std::mem::take(&mut self.things) {
            t.parent = is(t.parent);
            if i != TOP_ID {
                t.etag = format!("e{}", is(i));
            }
            self.things.insert(is(i), t);
        }
    }
}

/// Whether something goes wrong before (true) or after a request of this kind
type Mood = Box<dyn Fn(bool, &str) -> Option<No> + Send + Sync>;

struct Made0 {
    shelf: Mutex<Shelf>,
    about: Mutex<About>,
    /// Called before and after each request; what it answers happens instead
    mood: Mood,
    asked: std::sync::atomic::AtomicUsize,
}

fn made_up(mood: impl Fn(bool, &str) -> Option<No> + Send + Sync + 'static) -> Made0 {
    let mut s = Shelf {
        next: TOP_ID,
        ..Shelf::default()
    };
    s.things.insert(
        TOP_ID,
        Thing {
            parent: 0,
            name: String::new(),
            text: None,
            etag: "e0".into(),
            mtime: 0,
            hashed: false,
            mount: "",
            made: 0,
            came: 0,
        },
    );
    let about = About {
        instance: "oc1".into(),
        trash: true,
        bad_letters: vec!['\\'],
        ..About::default()
    };
    Made0 {
        shelf: Mutex::new(s),
        about: Mutex::new(about),
        mood: Box::new(mood),
        asked: Default::default(),
    }
}

impl Made0 {
    fn on(&self) -> std::sync::MutexGuard<'_, Shelf> {
        self.shelf.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn ask<T>(&self, what: &str, f: impl FnOnce(&mut Shelf) -> Got<T>) -> Got<T> {
        self.asked.fetch_add(1, Ordering::Relaxed);
        if let Some(no) = (self.mood)(true, what) {
            return Err(no);
        }
        let r = f(&mut self.on());
        // (it was done, but the answer never comes)
        match (self.mood)(false, what) {
            Some(no) => Err(no),
            None => r,
        }
    }
}

impl Server for Made0 {
    fn about(&self) -> Got<About> {
        self.ask("about", |_| Ok(self.about.lock().unwrap().clone()))
    }
    fn look(&self, path: &str) -> Got<Item> {
        self.ask("look", |s| Ok(s.item(s.find(path).ok_or(No::NotFound)?)))
    }
    fn list(&self, path: &str) -> Got<Listing> {
        self.ask("list", |s| {
            let id = s.find(path).ok_or(No::NotFound)?;
            let kids = s.things.iter().filter(|(_, t)| t.parent == id);
            let mut items: Vec<Item> = kids.map(|(i, _)| s.item(*i)).collect();
            let mut me = s.item(id);
            if s.is_also(path.split('/').next().unwrap()) {
                items.iter_mut().for_each(|i| i.mount = "shared".into());
                me.mount = "shared".into();
            }
            if let (TOP_ID, Some((name, id))) = (id, s.also()) {
                items.push(Item {
                    name: name.into(),
                    mount: "shared".into(),
                    ..s.item(id)
                });
            }
            Ok(Listing { me, items })
        })
    }
    fn get(&self, path: &str, etag: &str, from: u64, to: &mut dyn Write, _: Far) -> Got<()> {
        let text = self.ask("get", |s| {
            let t = &s.things[&s.find(path).ok_or(No::NotFound)?];
            match t.etag == etag {
                true => Ok(t.text.clone().unwrap()[from as usize..].to_vec()),
                false => Err(No::Changed),
            }
        })?;
        // (sometimes it's cut off in the middle)
        if let Some(no) = (self.mood)(true, "body") {
            to.write_all(&text[..text.len() / 2])?;
            return Err(no);
        }
        Ok(to.write_all(&text)?)
    }
    fn put(&self, mut up: Upload) -> Got<Made> {
        let mut text = Vec::new();
        up.file.read_to_end(&mut text)?;
        if hash_of(&mut &text[..], &|| false)? != up.hash {
            return Err(crate::local::changing().into());
        }
        if let Some(m) = up.mark {
            self.on().marks.insert(up.path.into(), m);
        }
        self.ask("put", |s| {
            let id = match (s.find(up.path), up.over) {
                (Some(id), Some(e)) if s.things[&id].etag == e => {
                    s.write(id, text, up.mtime, true);
                    id
                }
                (None, None) => {
                    let (dir, name) = s.split(up.path)?;
                    let id = s.add(dir, &name, Some(text), up.mtime, true);
                    s.things.get_mut(&id).unwrap().made = up.mark.unwrap_or(0);
                    id
                }
                _ => return Err(No::Changed),
            };
            Ok(Made {
                id,
                etag: s.things[&id].etag.clone(),
            })
        })
    }
    fn make_dir(&self, path: &str) -> Got<Made> {
        self.ask("make_dir", |s| {
            if s.find(path).is_some() {
                return Err(No::Changed);
            }
            let (dir, name) = s.split(path)?;
            let id = s.add(dir, &name, None, 0, false);
            Ok(Made {
                id,
                etag: String::new(),
            })
        })
    }
    fn rename(&self, from: &str, to: &str, etag: Option<&str>) -> Got<()> {
        self.ask("rename", |s| {
            let id = s.find(from).ok_or(No::NotFound)?;
            if s.find(to).is_some() || etag.is_some_and(|e| e != s.things[&id].etag) {
                return Err(No::Changed);
            }
            let (dir, name) = s.split(to)?;
            if s.is_also(from) {
                if dir != TOP_ID {
                    return Err(No::Denied("a share stays at the top".into()));
                }
                s.also = Some((name, id));
                s.touch(TOP_ID);
                return Ok(());
            }
            if s.below(id).contains(&dir) {
                return Err(No::Denied("into itself".into()));
            }
            s.mv(id, dir, &name);
            Ok(())
        })
    }
    fn delete(&self, path: &str, etag: Option<&str>) -> Got<()> {
        self.ask("delete", |s| {
            let id = s.find(path).ok_or(No::NotFound)?;
            if s.is_also(path) {
                // (that only ends it here)
                s.also = None;
                s.touch(TOP_ID);
                return Ok(());
            }
            if etag.is_some_and(|e| e != s.things[&id].etag) {
                return Err(No::Changed);
            }
            s.delete(id);
            Ok(())
        })
    }
}

mod eighteenth;
mod eighth;
mod eleventh;
mod fifteenth;
mod fifth;
mod fourteenth;
mod fourth;
mod known;
mod nineteenth;
mod ninth;
mod running;
mod safety;
mod second;
mod seventeenth;
mod seventh;
mod sixteenth;
mod sixth;
mod tenth;
mod third;
mod thirteenth;
mod twelfth;
pub(crate) mod twentieth;
mod twentyeighth;
mod twentyfifth;
mod twentyfirst;
mod twentyfourth;
mod twentysecond;
mod twentyseventh;
mod twentysixth;
mod twentythird;
mod two;

// ---------------------------------------------------------------- people on both sides

/// What people did on both sides, and what of it nobody took back.
struct People {
    dice: Dice,
    root: PathBuf,
    /// Texts that someone wrote and nobody wrote over or deleted where they saw them
    dear: HashSet<Vec<u8>>,
    /// What someone moved since the last sync: where (true: on the server), and the texts in it, with how deep in it. That
    /// the other side deleted it as a whole doesn't take them away.
    /// (what's left of it, then all of it)
    moved: Vec<(bool, Texts, Texts)>,
    /// What was deleted since, in the same way
    cut: Vec<(bool, Texts)>,
    /// Where the deleted ones were (true: on the server): another one with that name is taken for an edit
    was: HashMap<(bool, String), Vec<u8>>,
    /// Who wrote each text: true: somebody online
    by: HashMap<Vec<u8>, bool>,
    /// Texts that were written over
    old: HashSet<Vec<u8>>,
    n: usize,
    /// Who's writing now
    online: bool,
    /// Somebody did something here in the middle of this pass
    between: bool,
    log: Log,
    names: Vec<String>,
}

mod fs {
    pub use std::fs::*;
    /// (some drives keep hidden files for a while, and that's no matter of these tests)
    pub fn remove_dir_all(p: impl AsRef<std::path::Path>) -> std::io::Result<()> {
        let r = std::fs::remove_dir_all(p);
        r.or_else(|e| std::env::var("DD_ON").map(drop).map_err(|_| e))
    }
}

type Texts = HashMap<Vec<u8>, usize>;
type Log = std::sync::Arc<Mutex<Vec<String>>>;

fn show(m: BTreeMap<String, Option<Vec<u8>>>) -> String {
    let one = |t: Option<Vec<u8>>| {
        t.map_or("(dir)".into(), |t| {
            String::from_utf8_lossy(&t).replace("text ", "")
        })
    };
    m.into_iter()
        .map(|(p, t)| format!("{}={}", p.replace('\u{301}', "_"), one(t)))
        .collect::<Vec<_>>()
        .join("  ")
}

/// (with DD_CASE: some that are one name on a drive which ignores capital letters)
fn names(n: usize) -> Vec<String> {
    let all: &[&str] = match std::env::var("DD_CASE") {
        Ok(_) => &["a", "A", "b.txt", "B.txt", "é", "É", "ΟΣ", "ος"],
        _ => &NAMES[..n],
    };
    all.iter().map(|n| n.to_string()).collect()
}

/// Names that are as long as they can be, or that a program could take apart in the wrong place.
fn long_names() -> Vec<String> {
    vec![
        format!("{}.txt", "あ".repeat(80)),
        format!("{}.txt", "い".repeat(80)),
        format!("1. {}", "word ".repeat(49).trim_end()),
        "x".repeat(250),
        "a".into(),
        ".b".into(),
    ]
}

const NAMES: [&str; 7] = ["a", "b", "c", "d.txt", "e.txt", "é.txt", "e\u{301}t\u{e9}"];

fn local(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    let (mut out, mut todo) = (BTreeMap::new(), vec![PathBuf::new()]);
    while let Some(d) = todo.pop() {
        // (it may be gone by now)
        for e in fs::read_dir(root.join(&d)).into_iter().flatten().flatten() {
            let rel = d.join(e.file_name());
            // (what marks a simple drive for this program)
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with(crate::scope::PART) && name.ends_with("mark") {
                continue;
            }
            let Ok(dir) = e.file_type().map(|t| t.is_dir()) else {
                continue;
            };
            let text = match fs::read(e.path()) {
                _ if dir => None,
                Ok(t) => Some(t),
                Err(_) => continue,
            };
            out.insert(rel.to_str().unwrap().to_string(), text);
            if dir {
                todo.push(rel);
            }
        }
    }
    out
}

impl People {
    fn text(&mut self) -> Vec<u8> {
        self.n += 1;
        let long = self.dice.roll(3);
        let t = format!("text {:04}{}", self.n, "+".repeat(long)).into_bytes();
        self.dear.insert(t.clone());
        self.by.insert(t.clone(), self.online);
        t
    }

    fn here(&mut self) {
        let all = local(&self.root);
        let of = |dir: bool| {
            all.iter()
                .filter(|(p, t)| t.is_none() == dir && !p.contains(".~dd-"))
                .map(|(p, _)| p.clone())
                .collect::<Vec<_>>()
        };
        let (mut dirs, files) = (of(true), of(false));
        dirs.push(String::new());
        let dir = dirs[self.dice.roll(dirs.len())].clone();
        let to = self
            .root
            .join(&dir)
            .join(&self.names[self.dice.roll(self.names.len())]);
        // (what's taken away goes here first: only then is it certain what it was)
        // (an odd drive may not let go of the last one yet)
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let away = self.root.with_file_name(format!("away{n}"));
        self.online = false;
        let pick = |me: &mut Self, of: &[String]| me.root.join(&of[me.dice.roll(of.len())]);
        match self.dice.roll(13) {
            0..=2 => {
                let t = self.text();
                fs::write(&away, &t).unwrap();
                self.date(&away);
                match noreplace(&away, &to) {
                    Ok(()) => self.again(&to),
                    Err(_) => _ = self.dear.remove(&t),
                }
            }
            3 => drop(fs::create_dir(to)),
            4..=6 if !files.is_empty() => {
                let (p, t) = (pick(self, &files), self.text());
                fs::write(&away, &t).unwrap();
                self.date(&away);
                let was = fs::read(&p);
                match crate::local::exchange(&away, &p) {
                    // (some drives only put it over the other)
                    Ok(()) if !away.exists() => {
                        let was = was.unwrap();
                        self.dear.remove(&was);
                        self.old.insert(was);
                    }
                    Ok(()) => {
                        self.old.insert(fs::read(&away).unwrap());
                        self.gone(&away)
                    }
                    Err(_) => drop(self.dear.remove(&t)),
                }
            }
            7 | 8 if !files.is_empty() => {
                let p = pick(self, &files);
                if fs::rename(&p, &away).is_ok() {
                    let p = self.rel(&p);
                    self.was.insert((false, p), fs::read(&away).unwrap());
                    self.gone(&away);
                }
            }
            9 if !dir.is_empty() => {
                if fs::rename(self.root.join(&dir), &away).is_ok() {
                    let at = |p: String| (false, nfc(&format!("{dir}/{p}")));
                    let all = local(&away).into_iter();
                    let all = all.filter_map(|(p, t)| Some((at(p), t?)));
                    self.was.extend(all);
                    self.gone(&away);
                }
            }
            // (another date, and nothing else)
            12 if !files.is_empty() => {
                let p = pick(self, &files);
                self.n += 1;
                let t = std::time::SystemTime::now() - Duration::from_secs(1000 + self.n as u64);
                let f = std::fs::File::options().write(true).open(&p);
                let _ = f.and_then(|f| f.set_modified(t));
            }
            _ => {
                let what: Vec<String> = all.into_keys().filter(|p| !p.contains(".~dd-")).collect();
                if !what.is_empty() {
                    let from = pick(self, &what);
                    if noreplace(&from, &to).is_ok() {
                        self.put_there(false, Self::texts(&to));
                        self.again(&to);
                    }
                }
            }
        }
    }

    /// (some drives have times that are only good to two seconds, and people aren't as quick as these)
    fn date(&self, at: &Path) {
        if std::env::var("DD_ON").is_ok() || std::env::var("DD_DATE").is_ok() {
            let t = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + 2 * self.n as u64);
            let f = std::fs::File::options().write(true).open(at).unwrap();
            f.set_modified(t).unwrap();
        }
    }

    fn log(&self, what: &str, m: BTreeMap<String, Option<Vec<u8>>>) {
        self.log
            .lock()
            .unwrap()
            .push(format!("  {what}: {}", show(m)));
    }

    fn gone(&mut self, away: &Path) {
        if away.is_dir() {
            let all = Self::texts(away);
            self.dear.retain(|t| !all.contains_key(t));
            self.unmoved(all, false);
            fs::remove_dir_all(away).unwrap();
        } else {
            let t = fs::read(away).unwrap();
            self.dear.remove(&t);
            self.unmoved(Texts::from([(t, 0)]), false);
            fs::remove_file(away).unwrap();
        }
    }

    /// Deleted on that side, by itself or in a folder.
    fn unmoved(&mut self, gone: Texts, there: bool) {
        let gone = (there, gone);
        self.moved.iter_mut().for_each(|m| Self::less(m, &gone));
        self.cut.push(gone);
    }

    fn put_there(&mut self, there: bool, texts: Texts) {
        let mut m = (there, texts.clone(), texts);
        self.cut.iter().for_each(|c| Self::less(&mut m, c));
        self.moved.push(m);
    }

    fn less((at, texts, all): &mut (bool, Texts, Texts), (there, gone): &(bool, Texts)) {
        // (the very thing that was moved on the other side, or something around it, but not the last of what was in it)
        let whole = |(t, deep): (&Vec<u8>, &usize)| gone.get(t).is_some_and(|d| d >= deep);
        if at == there || !all.iter().all(whole) {
            texts.retain(|t, _| !gone.contains_key(t));
        }
    }

    /// The texts in a folder, or of a file.
    fn texts(at: &Path) -> Texts {
        let all = local(at).into_iter();
        let mut all: Texts = all
            .filter_map(|(p, t)| Some((t?, 1 + p.matches('/').count())))
            .collect();
        all.extend(fs::read(at).ok().map(|t| (t, 0)));
        all
    }

    fn texts_there(s: &Shelf, id: i64) -> Texts {
        let up = |mut i: i64| {
            let mut n = 0;
            while i != id {
                (i, n) = (s.things[&i].parent, n + 1);
            }
            n
        };
        let all = s.below(id).into_iter();
        all.filter_map(|i| Some((s.things[&i].text.clone()?, up(i))))
            .collect()
    }

    fn rel(&self, p: &Path) -> String {
        nfc(p.strip_prefix(&self.root).unwrap().to_str().unwrap())
    }

    /// Something is at that place again.
    fn again(&mut self, at: &Path) {
        let at = (false, self.rel(at));
        self.old.extend(self.was.remove(&at));
    }

    fn there(&mut self, s: &mut Shelf) {
        let before = s.files();
        self.there_too(s);
        let after = s.files();
        for (p, t) in &before {
            if let (Some(t), false) = (t, after.contains_key(p)) {
                self.was.insert((true, p.clone()), t.clone());
            }
        }
        for p in after.keys().filter(|p| !before.contains_key(*p)) {
            self.old.extend(self.was.remove(&(true, p.clone())));
        }
    }

    fn there_too(&mut self, s: &mut Shelf) {
        self.online = true;
        let of = |dir: bool| {
            s.things
                .iter()
                .filter(|(_, t)| t.text.is_none() == dir)
                .map(|(i, _)| *i)
                .collect::<Vec<_>>()
        };
        let (dirs, files) = (of(true), of(false));
        let dir = dirs[self.dice.roll(dirs.len())];
        let name = nfc(&self.names[self.dice.roll(self.names.len())]);
        let free = s.kid(dir, &name).is_none();
        let (mtime, hashed) = (1_600_000_000 + self.n as i64, self.dice.roll(2) == 0);
        match self.dice.roll(13) {
            // (something about it changed, and nothing in it)
            12 if !files.is_empty() => {
                let f = files[self.dice.roll(files.len())];
                let t = s.things[&f].clone();
                s.write(f, t.text.unwrap(), t.mtime, t.hashed);
            }
            0..=2 if free => {
                let t = self.text();
                s.add(dir, &name, Some(t), mtime, hashed);
            }
            3 if free => drop(s.add(dir, &name, None, 0, false)),
            4..=6 if !files.is_empty() => {
                let (f, t) = (files[self.dice.roll(files.len())], self.text());
                let old = s.things[&f].text.clone().unwrap();
                self.dear.remove(&old);
                self.old.insert(old);
                s.write(f, t, mtime, hashed);
            }
            7 | 8 if !files.is_empty() => {
                let f = files[self.dice.roll(files.len())];
                let old = s.things[&f].text.clone().unwrap();
                self.dear.remove(&old);
                self.unmoved(Texts::from([(old, 0)]), true);
                s.delete(f);
            }
            9 if dir != TOP_ID => {
                let all = Self::texts_there(s, dir);
                self.dear.retain(|t| !all.contains_key(t));
                self.unmoved(all, true);
                s.delete(dir);
            }
            _ => {
                let what: Vec<i64> = s.things.keys().copied().filter(|i| *i != TOP_ID).collect();
                if free && !what.is_empty() {
                    let id = what[self.dice.roll(what.len())];
                    if !s.below(id).contains(&dir) {
                        s.mv(id, dir, &name);
                        self.put_there(true, Self::texts_there(s, id));
                    }
                }
            }
        }
    }
}

fn own_trash() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let d = folder("trash");
        // SAFETY: before any test's engine runs, and nothing else here reads the environment
        unsafe { std::env::set_var("XDG_DATA_HOME", d) };
    });
}

fn engine<'a>(
    dir: &Path,
    server: &'a dyn Server,
    stop: &'a AtomicBool,
    say: &'a (dyn Fn(Event) + Sync),
) -> Engine<'a> {
    own_trash();
    // (an odd drive's folder can't be cleared away with that still open in it)
    let at = match std::env::var("DD_ON") {
        Ok(_) => PathBuf::from("/dev/shm")
            .join(format!("dd-store-{}", dir.file_name().unwrap().display())),
        _ => dir.join("store"),
    };
    let store = Store::open(&at).unwrap();
    let mut e = Engine::new(
        Disk::new(&dir.join("files")),
        server,
        store,
        Scope::default(),
        stop,
        say,
    );
    e.history = Some(History::open(&dir.join("history")).unwrap());
    e.set.settle = Duration::ZERO;
    let root = dir.join("files");
    e.set.rules.one_case = std::env::var("DD_CASE").is_ok()
        && fs::write(root.join(".x"), "").is_ok()
        && root.join(".X").exists();
    let _ = fs::remove_file(root.join(".x"));
    e.set.threads = 2;
    e.set.reserve = 0;
    e
}

fn is_copy(p: &str) -> bool {
    crate::scope::is_copy(p.rsplit('/').next().unwrap())
}

/// Runs passes until nothing is left to do.
fn settle(e: &mut Engine) -> bool {
    for _ in 0..12 {
        match e.pass(true, false) {
            Ok(End::Done(false)) if e.pass(true, false) == Ok(End::Done(false)) => return true,
            Ok(End::Done(_)) => {
                std::thread::sleep(e.set.settle * 2);
                e.waits.all_now();
                e.said.clear();
            }
            r => panic!("{r:?}"),
        }
    }
    false
}

/// `other`: the person changes the settings all the time.
fn story(seed: u64, quiet: bool, other: bool) {
    let dir = folder("story");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let log = Log::default();
    let people = People {
        dice: Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
        root: root.clone(),
        dear: HashSet::new(),
        moved: Vec::new(),
        old: HashSet::new(),
        cut: Vec::new(),
        was: HashMap::new(),
        n: 0,
        online: false,
        between: false,
        by: HashMap::new(),
        log: log.clone(),
        names: names(7),
    };
    let people = std::sync::Arc::new(Mutex::new(people));
    // (0: all works; else one in so many requests goes wrong)
    let trouble = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (p2, t2) = (people.clone(), trouble.clone());
    let shelf: std::sync::Arc<Mutex<Option<std::sync::Arc<Made0>>>> = Default::default();
    let s2 = shelf.clone();
    let server = std::sync::Arc::new(made_up(move |before, what| {
        let often = t2.load(Ordering::Relaxed);
        if often == 0 {
            return None;
        }
        let mut p = p2.lock().unwrap_or_else(|e| e.into_inner());
        // somebody does something just now
        // (but not right before a delete: with a folder nobody can tell, and it would be in the trash)
        if before && what != "delete" && p.dice.roll(often) == 0 {
            if p.dice.roll(2) == 0 {
                p.here();
                p.between = true;
                p.log("somebody here", local(&p.root));
            } else if let Some(s) = s2.lock().unwrap().clone() {
                p.there(&mut s.on());
                let all = s.on().files();
                p.log("somebody there", all);
            }
        }
        if p.dice.roll(often) != 0 {
            return None;
        }
        let kind = p.dice.roll(7);
        p.log(
            &format!("trouble {kind} with {what}, before: {before}"),
            BTreeMap::new(),
        );
        match kind {
            0 | 1 => Some(No::Offline("gone".into())),
            2 => Some(No::Busy(None, "busy".into())),
            3 => Some(No::Refused(500, "oops".into())),
            4 if before && what != "body" => Some(No::Locked),
            5 => {
                drop(p);
                std::panic::resume_unwind(Box::new("power cut"));
            }
            _ => None,
        }
    }));
    *shelf.lock().unwrap() = Some(server.clone());
    let stop = AtomicBool::new(false);
    let said = Mutex::new(Vec::new());
    let needless = Mutex::new(Vec::new());
    let say = |e: Event| {
        log.lock().unwrap().push(format!("{e:?}"));
        if let Event::KeptBoth(at, copy) = &e
            && at != copy
            && let (Ok(is), Ok(kept)) = (fs::read(root.join(at)), fs::read(root.join(copy)))
        {
            // (a copy is for what was written here while somebody online wrote something else)
            // (or while somebody writes something else there right now. With other settings nobody knows any more)
            let p = people.lock().unwrap_or_else(|e| e.into_inner());
            let came = |t: &Vec<u8>, there: bool| {
                p.by.get(t).is_none_or(|by| *by == there)
                    || p.moved.iter().any(|m| m.0 == there && m.2.contains_key(t))
            };
            // (with a second service in the folder, what was moved to a name that's taken by then counts as new there)
            let one = seed.is_multiple_of(3) && (came(&is, true) || came(&kept, false));
            // (nor whose a name is while a move to a taken one waits: that was told)
            let waits = |e: &Event| matches!(e, Event::Blocked(_, Block::SameName));
            let waits = seed.is_multiple_of(3) && said.lock().unwrap().iter().any(waits);
            let odd = other || waits || seed % 11 == 5 || seed % 13 == 7;
            if !odd && !p.between && !one && (!came(&is, true) || !came(&kept, false)) {
                needless.lock().unwrap().push(copy.clone());
            }
        }
        said.lock().unwrap().push(e);
    };
    let tell = |why: &str| {
        let last = log.lock().unwrap();
        if let Ok(d) = std::env::var("DD_LOGS") {
            fs::write(format!("{d}/{seed}"), last.join("\n")).unwrap();
        }
        let few = std::env::var("DD_LOG")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(5);
        format!(
            "seed {seed}: {why}\nhere  {}\nthere {}\n{}",
            show(local(&root)),
            show(server.on().files()),
            last[last.len().saturating_sub(few)..].join("\n")
        )
    };
    let how = std::cell::Cell::new(0);
    let start = || {
        let mut e = engine(&dir, &*server, &stop, &say);
        e.set.settle = Duration::from_millis(3 * (seed % 2));
        // (what's careful about a second service in the folder does no harm without one)
        e.set.rules.guest = seed.is_multiple_of(3);
        e.set.patience = Duration::ZERO;
        let how = how.get();
        if how > 0 {
            // (nothing is as big as that, but it's another rule)
            e.scope.set_size((1 << 30) + how as u64 / 8);
            match how % 8 {
                1 => e.set.rules.up = false,
                2 => e.set.rules.down = false,
                3 => e.set.rules.delete_there = false,
                4 => e.scope.set_list(&["/*".into(), "!/a/*".into()]),
                5 => e
                    .scope
                    .set_list(&["/*".into(), format!("!/{}/*", names(7)[2])]),
                _ => {}
            }
        }
        e
    };
    let rounds = 2 + people
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .dice
        .roll(4);
    if seed.is_multiple_of(3) {
        // (who wrote é how is hard enough to follow without a guest)
        people.lock().unwrap_or_else(|e| e.into_inner()).names = names(6);
    } else if seed % 7 == 1 && std::env::var("DD_CASE").is_err() {
        people.lock().unwrap_or_else(|e| e.into_inner()).names = long_names();
    }
    // (a share can't be put just anywhere, and what's new in one that ended stays here: both are told of)
    let refused = |b: &Block| matches!(b, Block::ReadOnly | Block::Refused(_));
    let shares = |e: &Event| matches!(e, Event::Blocked(_, b) if refused(b)) && seed % 11 == 5;
    let shares = || said.lock().unwrap().iter().any(shares);
    // (when all is as it should be, it's quiet)
    let calm = |e: &mut Engine| {
        // (what one place of a folder that's there twice got shows in the other one at the next look, and so on)
        for _ in 0..if seed % 11 == 5 { 3 } else { 0 } {
            let _ = e.pass(false, false);
        }
        let before = said.lock().unwrap().len();
        server.asked.store(0, Ordering::Relaxed);
        for _ in 0..3 {
            e.pass(false, false).unwrap();
        }
        let n = server.asked.load(Ordering::Relaxed);
        // (whether one of the two that have one number is still there is asked each time that something of it waits)
        // (and a folder there whose name a file here has is looked into)
        let clash = |e: &Event| matches!(e, Event::Blocked(_, Block::SameName));
        let clash = said.lock().unwrap().iter().any(clash);
        let most = if seed % 11 == 5 {
            60
        } else if clash {
            15
        } else {
            9
        };
        assert!(n <= most, "{}", tell(&format!("{n} questions at rest")));
        let begins = said.lock().unwrap()[before..].contains(&Event::Starting);
        assert!(!begins, "{}", tell("it begins at rest"));
        let copies = needless.lock().unwrap().clone();
        assert!(
            copies.is_empty(),
            "{}",
            tell(&format!("needless copies {copies:?}"))
        );
    };
    let places = |root: &Path| {
        let of = |m: BTreeMap<String, Option<Vec<u8>>>| -> HashMap<Vec<u8>, String> {
            m.into_iter()
                .filter_map(|(p, t)| Some((t?, nfc(&p))))
                .collect()
        };
        [of(local(root)), of(server.on().files())]
    };
    // (a folder that's shared twice, or a server that's set up anew: then nobody can say whose a copy is, or what was meant
    // when one of the two was moved and the other one deleted)
    let twice = seed % 11 == 5;
    let anew = seed % 13 == 7;
    for round in 0..rounds {
        if twice {
            let mut s = server.on();
            if round == 0 {
                let p = s.add(TOP_ID, "P", None, 0, false);
                let sub = s.add(p, "sub", None, 0, false);
                s.also = Some(("sub".into(), sub));
            } else if seed.is_multiple_of(5) && round == 2 {
                s.also = None;
                s.touch(TOP_ID);
            }
        }
        if anew && round == rounds - 1 {
            let mut s = server.on();
            s.anew();
            server.about.lock().unwrap().instance = "oc2".into();
            log.lock()
                .unwrap()
                .push("  the server is set up anew".into());
        }
        if other {
            let mut p = people.lock().unwrap_or_else(|e| e.into_inner());
            how.set(1 + p.dice.roll(64));
            p.log(&format!("other settings: {}", how.get()), BTreeMap::new());
        }
        let first = places(&root);
        {
            let mut p = people.lock().unwrap_or_else(|e| e.into_inner());
            (0..p.dice.roll(8)).for_each(|_| p.here());
            (0..p.dice.roll(8)).for_each(|_| p.there(&mut server.on()));
            p.log("before, here", local(&root));
            p.log("before, there", server.on().files());
        }
        let before = [local(&root), server.on().files()];
        let sides: Vec<_> = first.into_iter().zip(places(&root)).collect();
        if quiet {
            let mut e = start();
            assert!(settle(&mut e) || shares(), "{}", tell("no rest"));
            calm(&mut e);
            let live = local(&root)
                .into_values()
                .chain(server.on().files().into_values());
            let live: HashSet<Vec<u8>> = live.flatten().collect();
            let mut p = people.lock().unwrap_or_else(|e| e.into_inner());
            (p.cut, p.was) = Default::default();
            let mut all = std::mem::take(&mut p.moved);
            if twice || anew {
                all.clear();
            }
            // (names of the folders on both sides)
            let last = |p: &String| p.rsplit('/').next().map(str::to_lowercase);
            let folders = |all: BTreeMap<String, Option<Vec<u8>>>| -> HashSet<String> {
                let all = all.into_iter().filter(|x| x.1.is_none());
                all.filter_map(|x| last(&nfc(&x.0))).collect()
            };
            let folders = [folders(before[0].clone()), folders(before[1].clone())];
            for (there, texts, _) in &all {
                let there = *there;
                // (there and back again is no move)
                let side = &sides[there as usize];
                // (and another file where it was is an edit of it, though its folder may have another name by then)
                let other = &sides[!there as usize].1;
                let went = |t: &&Vec<u8>| {
                    let from = side.0.get(*t);
                    from != side.1.get(*t)
                        && !other.values().any(|p| last(p) == from.and_then(last))
                };
                // (moved there, too: what was deleted there was in another place then)
                let too = |t: &&Vec<u8>| all.iter().any(|m| m.0 != there && m.2.contains_key(*t));
                // (and another folder where the one around it was is that folder, with this deleted in it)
                let anew = |t: &Vec<u8>, deep: usize| {
                    let up = side.0.get(t).and_then(|p| p.rsplit('/').nth(1));
                    deep > 0
                        && up.is_some_and(|n| folders[!there as usize].contains(&n.to_lowercase()))
                };
                let texts = texts.iter().filter(|(t, deep)| !anew(t, **deep));
                let texts = texts.map(|x| x.0);
                let texts = texts.filter(|t| !p.old.contains(*t) && !too(t));
                for t in texts.filter(went) {
                    let text = String::from_utf8_lossy(t);
                    let why = format!("moved (online: {there}), and deleted {text:?}");
                    assert!(live.contains(t), "{}", tell(&why));
                }
            }
            continue;
        }
        trouble.store(
            4 + people
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .dice
                .roll(30),
            Ordering::Relaxed,
        );
        let run = std::panic::AssertUnwindSafe(|| {
            let mut e = start();
            for _ in 0..3 {
                people.lock().unwrap_or_else(|e| e.into_inner()).between = false;
                let r = e.pass(true, false);
                log.lock().unwrap().push(format!("-- {r:?}"));
            }
        });
        let _ = std::panic::catch_unwind(run);
        // (a power cut is meant, and nothing else is)
        let real = PANIC.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert!(real.is_none(), "{}", tell(&real.unwrap_or_default()));
        trouble.store(0, Ordering::Relaxed);
        people.lock().unwrap_or_else(|e| e.into_inner()).between = false;
    }
    let before = said.lock().unwrap().len();
    how.set(0);
    let mut e = start();
    assert!(settle(&mut e) || shares(), "{}", tell("no rest"));
    calm(&mut e);
    drop(e);
    let mut here: BTreeMap<_, _> = local(&root);
    let there = server.on().files();
    let seen: HashSet<Vec<u8>> = here
        .values()
        .chain(there.values())
        .flatten()
        .cloned()
        .collect();
    // (after an accident, what one step had already deleted may be known by its other name: then it's in the trash)
    let binned: HashSet<Vec<u8>> = match quiet {
        true => HashSet::new(),
        false => server.on().trash.iter().cloned().collect(),
    };
    let seen: HashSet<Vec<u8>> = seen.union(&binned).cloned().collect();
    for t in &people.lock().unwrap_or_else(|e| e.into_inner()).dear {
        assert!(
            seen.contains(t),
            "{}",
            tell(&format!("lost {:?}", String::from_utf8_lossy(t)))
        );
    }
    here.retain(|p, t| t.is_none() || !is_copy(p));
    // (a folder that stays only for the copies in it)
    let dirs: Vec<String> = here
        .iter()
        .filter(|d| d.1.is_none())
        .map(|d| d.0.clone())
        .collect();
    for d in dirs.iter().rev().filter(|d| !there.contains_key(&nfc(d))) {
        let of = |p: &str| p.starts_with(&format!("{d}/"));
        if local(&root).keys().any(|p| of(p)) && !here.keys().any(|p| of(p)) {
            here.remove(d);
        }
    }
    // (é as one letter and as two: only one of them can be there, and it was said)
    let mut names: BTreeMap<String, usize> = BTreeMap::new();
    here.keys()
        .for_each(|h| *names.entry(nfc(h)).or_default() += 1);
    let twins: Vec<String> = names.into_iter().filter(|n| n.1 > 1).map(|n| n.0).collect();
    if !twins.is_empty() {
        let same = |e: &Event| matches!(e, Event::Blocked(_, Block::SameName));
        assert!(
            said.lock().unwrap().iter().any(same),
            "{}",
            tell("not said")
        );
    }
    let mut there = there;
    let twin = |p: &str| {
        twins
            .iter()
            .any(|t| p == t || p.starts_with(&format!("{t}/")))
    };
    here.retain(|p, _| !twin(&nfc(p)));
    there.retain(|p, _| !twin(p));
    let here: BTreeMap<String, _> = here.into_iter().map(|(p, t)| (nfc(&p), t)).collect();
    // (what doesn't sync here has the name of something that's there)
    let taken = |e: &Event| matches!(e, Event::Blocked(_, Block::SameName));
    // (and one that was renamed to such a name stays online as it was, or nothing goes into it)
    if shares() || !twins.is_empty() || said.lock().unwrap()[before..].iter().any(taken) {
        fs::remove_dir_all(dir).unwrap();
        return;
    }
    assert!(here == there, "{}", tell("not the same"));
    let is = server.about.lock().unwrap().instance.clone();
    assert_eq!(is, if anew { "oc2" } else { "oc1" });
    fs::remove_dir_all(dir).unwrap();
}

/// The first that wasn't meant, in any story
static PANIC: Mutex<Option<String>> = Mutex::new(None);

fn stories(from: u64, to: u64, quiet: bool, other: bool) {
    std::panic::set_hook(Box::new(|i| {
        let what = i
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .unwrap_or_default();
        if what != "power cut" && what != "a scoped thread panicked" {
            eprintln!("{i}");
            let mut last = PANIC.lock().unwrap_or_else(|e| e.into_inner());
            // (what a story says itself is only about that one)
            if !i.to_string().contains("\nseed ") {
                last.get_or_insert(i.to_string());
            }
        }
    }));
    let next = std::sync::atomic::AtomicU64::new(from);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= to {
                        return;
                    }
                    story(seed, quiet, other);
                }
            });
        }
    });
}

fn how_many(n: u64) -> (u64, u64) {
    let from = std::env::var("DD_SEED").ok().and_then(|s| s.parse().ok());
    let many = std::env::var("DD_MANY")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(n);
    from.map_or((1, 1 + many), |f| (f, f + many))
}

#[test]
fn both_sides_end_the_same_and_nothing_is_lost() {
    let (a, b) = how_many(300);
    stories(a, b, true, false);
}

#[test]
fn also_with_lost_answers_power_cuts_and_people_in_between() {
    let (a, b) = how_many(600);
    stories(a, b, false, false);
}

#[test]
fn also_with_other_settings_all_the_time() {
    let (a, b) = how_many(300);
    stories(a, b, false, true);
}

// ---------------------------------------------------------------- one thing at a time

/// Both sides with the same few files, and an engine for them.
fn with(files: &[&str], then: impl FnOnce(&Path, &Made0, &mut Engine, &Mutex<Vec<Event>>)) {
    let dir = folder("one");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    for f in files {
        fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
        fs::write(root.join(f), f).unwrap();
    }
    let (server, stop, said) = (
        made_up(|_, _| None),
        AtomicBool::new(false),
        Mutex::new(Vec::new()),
    );
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &server, &stop, &say);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    then(&root, &server, &mut e, &said);
    fs::remove_dir_all(dir).unwrap();
}

fn there(s: &Made0) -> Vec<String> {
    s.on()
        .files()
        .into_iter()
        .filter(|f| f.1.is_some())
        .map(|f| f.0)
        .collect()
}

/// From the troubles that the OneDrive client and Nextcloud's own had over the years: things that look deleted, and
/// aren't. Every one of these has cost somebody files there.
#[test]
fn what_only_looks_deleted_stays_online() {
    // renamed to something the server doesn't take, a file and a folder
    with(&["a/b.txt", "c.txt"], |root, s, e, said| {
        fs::rename(root.join("c.txt"), root.join("c\\d.txt")).unwrap();
        fs::rename(root.join("a"), root.join("a\\")).unwrap();
        for _ in 0..3 {
            e.dirty = None;
            assert!(settle(e));
            assert_eq!(there(s), ["a/b.txt", "c.txt"]);
        }
        assert!(
            said.lock()
                .unwrap()
                .contains(&Event::Blocked("c\\d.txt".into(), Block::BadName))
        );
        // and then to one that's fine
        fs::rename(root.join("c\\d.txt"), root.join("d.txt")).unwrap();
        fs::rename(root.join("a\\"), root.join("e")).unwrap();
        e.dirty = None;
        assert!(settle(e));
        assert_eq!(there(s), ["d.txt", "e/b.txt"]);
    });
    // moved to a bigger drive, with a link in its place
    with(&["a/b.txt", "c.txt"], |root, s, e, said| {
        let away = root.with_file_name("bigger");
        fs::rename(root.join("a"), &away).unwrap();
        std::os::unix::fs::symlink(&away, root.join("a")).unwrap();
        e.dirty = None;
        assert!(settle(e));
        assert_eq!(there(s), ["a/b.txt", "c.txt"]);
        assert!(
            said.lock()
                .unwrap()
                .contains(&Event::Blocked("a".into(), Block::Link))
        );
    });
    // the drive isn't mounted: nothing there at all, or an empty folder
    with(&["a/b.txt", "c.txt"], |root, s, e, _| {
        fs::rename(root, root.with_file_name("else")).unwrap();
        e.dirty = None;
        assert!(matches!(e.pass(false, false), Err(No::Local(..))));
        fs::create_dir(root).unwrap();
        assert!(matches!(e.pass(false, false), Ok(End::TooMany(..))));
        assert_eq!(there(s), ["a/b.txt", "c.txt"]);
    });
    // written to while it was renamed
    with(&["a/b.txt", "c.txt"], |root, s, e, _| {
        e.set.settle = Duration::from_secs(1000);
        fs::write(root.join("c.txt"), "more").unwrap();
        fs::rename(root.join("c.txt"), root.join("d.txt")).unwrap();
        e.dirty = None;
        assert_eq!(e.pass(true, false), Ok(End::Done(true)));
        assert_eq!(there(s), ["a/b.txt", "c.txt"]);
        e.set.settle = Duration::ZERO;
        assert!(settle(e));
        assert_eq!(there(s), ["a/b.txt", "d.txt"]);
    });
}

#[test]
fn a_server_that_lost_or_changed_things_takes_nothing_with_it() {
    // everything gone online at once: it's asked first
    with(&["a/b.txt", "c.txt"], |root, s, e, _| {
        let all: Vec<i64> = s
            .on()
            .things
            .keys()
            .copied()
            .filter(|i| *i != TOP_ID)
            .collect();
        for id in all {
            s.on().things.remove(&id);
        }
        s.on().touch(TOP_ID);
        assert!(matches!(e.pass(false, false), Ok(End::TooMany(..))));
        assert_eq!(local(root).len(), 3);
    });
    // another server at the same address, or a backup: both sides are joined
    with(&["a/b.txt", "c.txt"], |root, s, e, _| {
        let c = s.on().find("c.txt").unwrap();
        s.on().write(c, b"old".to_vec(), 5, true);
        let b = s.on().find("a/b.txt").unwrap();
        s.on().delete(b);
        s.about.lock().unwrap().fingerprint = "new".into();
        e.about = None;
        assert!(settle(e));
        assert_eq!(there(s), ["a/b.txt", "c.txt"]);
        let here = local(root);
        assert_eq!(here["c.txt"], Some(b"old".to_vec()));
        assert_eq!(
            here.iter().find(|f| is_copy(f.0)).unwrap().1,
            &Some(b"c.txt".to_vec())
        );
    });
    // no trash there: what's deleted here goes into a folder of its own
    with(&["a/b.txt", "c.txt"], |root, s, e, _| {
        s.about.lock().unwrap().trash = false;
        e.about = None;
        fs::remove_dir_all(root.join("a")).unwrap();
        e.dirty = None;
        assert!(settle(e));
        let all = there(s);
        assert_eq!(all.len(), 2);
        assert!(
            all[0].starts_with("Deleted (DriveDeck)/") && all[0].ends_with("/a/b.txt"),
            "{all:?}"
        );
        assert_eq!(local(root).len(), 1);
        assert!(s.on().trash.is_empty());
    });
}

#[test]
fn a_dry_run_changes_nothing() {
    with(&["a/b.txt", "c.txt", "d.txt"], |root, s, e, said| {
        fs::remove_file(root.join("c.txt")).unwrap();
        fs::write(root.join("e.txt"), "e").unwrap();
        fs::rename(root.join("d.txt"), root.join("a/d.txt")).unwrap();
        let id = s.on().find("a/b.txt").unwrap();
        s.on().write(id, b"new".to_vec(), 5, true);
        let (here, online, rows) = (local(root), s.on().files(), e.store.all().unwrap());
        e.dirty = None;
        for _ in 0..2 {
            assert_eq!(e.pass(false, true), Ok(End::Done(false)));
        }
        assert_eq!(
            (here, online, rows),
            (local(root), s.on().files(), e.store.all().unwrap())
        );
        let said = said.lock().unwrap();
        for what in ["Upload", "Download", "Delete(There", "Move(There"] {
            assert!(
                said.iter()
                    .any(|e| format!("{e:?}").starts_with(&format!("Would({what}"))),
                "{what}: {said:?}"
            );
        }
    });
}
