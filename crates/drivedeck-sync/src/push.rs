//! Nextcloud's "Client Push", an app that a server may have: a connection that stays open, on which the server says at once
//! that something changed. It only ever says "look now". What changed, and what to do about it, is found out as always, and the
//! look every half a minute stays as it is: nothing is missed without it.

use crate::dav::Dav;
use crate::server::No;
use drivedeck_core::live::{self, Live};
use sha1::{Digest, Sha1};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tungstenite::protocol::{Role, WebSocketConfig};
use tungstenite::{Message, WebSocket};

/// The file beside the account's others that says for the app how it is.
pub const FILE: &str = "client-push";

/// What the app is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Is {
    /// Changes are heard of at once
    Here,
    /// This server doesn't have it
    Missing,
    /// It has it, but there's no answer
    Silent,
}

impl Is {
    pub fn word(self) -> &'static str {
        match self {
            Is::Here => "here",
            Is::Missing => "missing",
            Is::Silent => "silent",
        }
    }

    /// For an account whose files are in `confdir`. None when nobody knows yet.
    pub fn of(confdir: &Path) -> Option<Is> {
        let word = std::fs::read_to_string(confdir.join(FILE)).ok()?;
        [Is::Here, Is::Missing, Is::Silent]
            .into_iter()
            .find(|i| i.word() == word.trim())
    }
}

const fn time(secs: u64, test_millis: u64) -> Duration {
    match cfg!(test) {
        true => Duration::from_millis(test_millis),
        false => Duration::from_secs(secs),
    }
}

/// The server says something twice a minute, if only "are you there?". Without that the line is dead, however it looks.
const QUIET: Duration = time(95, 900);
/// How long it's waited before the next try, at first and at most
const FIRST: Duration = time(5, 20);
const MOST: Duration = time(300, 80);
/// A server without it is asked again some time: somebody may have set it up
const MISSING: Duration = time(3600, 400);
/// A server that wants to be left alone for longer than that is asked again all the same
const MOST_ASKED: Duration = Duration::from_secs(3600);
/// So often it has to fail in a row before the app is told (a server that's just starting again isn't worth a word)
const TRIES: u32 = 3;

/// Stops listening when it's dropped.
#[derive(Default)]
pub struct Push {
    /// Until it begins
    waits: Mutex<Option<Listener>>,
    news: Arc<AtomicBool>,
    over: Arc<AtomicBool>,
}

impl Drop for Push {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Relaxed);
    }
}

enum Ended {
    /// The server doesn't have it
    Missing,
    /// Nothing is known of it: the server itself didn't answer, or wants to be left alone for so long
    Away(Option<Duration>),
    /// It's there, and it didn't work. The server wants to be left alone for so long
    No(Option<Duration>),
    /// It worked, for so long
    After(Duration),
    Over,
}

impl Push {
    /// `server`: how the account's own one is asked, with what's true of it by then.
    pub fn new(server: impl Fn() -> Dav + Send + 'static, confdir: &Path) -> Push {
        let push = Push::default();
        let l = Listener {
            server: Box::new(server),
            file: confdir.join(FILE),
            told: Is::of(confdir),
            news: push.news.clone(),
            over: push.over.clone(),
        };
        *push.waits.lock().unwrap_or_else(|e| e.into_inner()) = Some(l);
        push
    }

    /// Listens from now on, if it doesn't yet. (Once the server took the sign-in: a wrong one isn't shown to it twice as often,
    /// which could lock the person out.)
    pub fn begin(&self) {
        let l = self.waits.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(l) = l {
            // (without it everything works as it does on a server that hasn't got it)
            let _ = std::thread::Builder::new()
                .name("push".into())
                .spawn(move || l.run());
        }
    }

    /// Whether something was said since this was asked last.
    pub fn take(&self) -> bool {
        self.news.swap(false, Ordering::Relaxed)
    }

    pub fn is_there_news(&self) -> bool {
        self.news.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn tell(&self) {
        self.news.store(true, Ordering::Relaxed);
    }
}

struct Listener {
    server: Box<dyn Fn() -> Dav + Send>,
    file: PathBuf,
    told: Option<Is>,
    news: Arc<AtomicBool>,
    over: Arc<AtomicBool>,
}

impl Listener {
    fn over(&self) -> bool {
        self.over.load(Ordering::Relaxed)
    }

    fn tell(&mut self, is: Is) {
        if self.told == Some(is) || self.over() {
            return;
        }
        let done = drivedeck_core::core::atomic_write(&self.file, is.word().as_bytes());
        if done.is_ok() {
            self.told = Some(is);
        }
    }

    fn run(mut self) {
        // (how often in a row nothing came of it, and how often of these it was Client Push that didn't answer)
        let (mut failed, mut silent) = (0u32, 0);
        while !self.over() {
            let more = (FIRST * (1 << failed.min(7))).min(MOST);
            let wait = match self.listen() {
                Ended::Over => return,
                Ended::Missing => {
                    (failed, silent) = (0, 0);
                    self.tell(Is::Missing);
                    MISSING
                }
                Ended::Away(wait) => {
                    failed += 1;
                    more.max(wait.unwrap_or_default().min(MOST_ASKED))
                }
                Ended::No(wait) => {
                    failed += 1;
                    silent += 1;
                    if silent >= TRIES {
                        self.tell(Is::Silent);
                    }
                    more.max(wait.unwrap_or_default().min(MOST_ASKED))
                }
                // (one that ends again and again is tried less and less often, too)
                Ended::After(t) if t < QUIET => {
                    silent = 0;
                    failed += 1;
                    more
                }
                Ended::After(_) => {
                    (failed, silent) = (0, 0);
                    FIRST
                }
            };
            self.rest(wait);
        }
    }

    /// Waits, but not when it's over, and not when the computer slept meanwhile.
    fn rest(&self, wait: Duration) {
        let begin = Clocks::now();
        while begin.at.elapsed() < wait && !self.over() && !begin.slept() {
            let left = wait.saturating_sub(begin.at.elapsed());
            std::thread::sleep(left.min(Duration::from_millis(500)));
        }
    }

    fn listen(&mut self) -> Ended {
        let dav = (self.server)();
        let path = match dav.push() {
            Ok(Some(p)) => p,
            Ok(None) => return Ended::Missing,
            Err(No::Busy(wait, _)) => return Ended::Away(wait),
            Err(_) => return Ended::Away(None),
        };
        // (a word that's good for one connection, and for a few seconds: the sign-in itself never goes that way)
        let pass = match dav.push_pass() {
            Ok(p) => p,
            Err(No::Busy(wait, _)) => return Ended::No(wait),
            // (that's said elsewhere)
            Err(No::SignIn) => return Ended::Away(None),
            Err(_) => return Ended::No(None),
        };
        // the address that the server gives may be another one than the account's (behind Tailscale, say, or in front of a
        // proxy), and nothing goes anywhere else: only what comes after the server's name is taken from it
        let Some(url) = on(&dav.base, &path) else {
            return Ended::No(None);
        };
        let mut line = match upgrade(&url, &self.over) {
            Ok(l) => l,
            Err(wait) => return Ended::No(wait),
        };
        let begin = Clocks::now();
        let mut heard = Instant::now();
        let mut inside = false;
        if line.send(Message::text("")).is_err() || line.send(Message::text(pass)).is_err() {
            return Ended::No(None);
        }
        loop {
            if self.over() {
                let _ = line.close(None);
                return Ended::Over;
            }
            let m = line.read();
            // (the answer to "are you there?" is written by the next write or flush)
            let sent = line.flush();
            let gone = match m {
                Ok(m) => {
                    heard = Instant::now();
                    let text = m.to_text().unwrap_or_default();
                    match text {
                        "authenticated" if m.is_text() => {
                            inside = true;
                            self.tell(Is::Here);
                            // (something may have changed while nobody listened)
                            self.news.store(true, Ordering::Relaxed);
                        }
                        t if inside && m.is_text() && t.starts_with("notify_file") => {
                            self.news.store(true, Ordering::Relaxed);
                        }
                        _ => {}
                    }
                    (!inside && m.is_text()) || m.is_close()
                }
                Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    heard.elapsed() > QUIET
                }
                Err(_) => true,
            };
            let gone = gone || !inside && begin.at.elapsed() > QUIET / 3;
            if gone || sent.is_err() || begin.slept() {
                return match inside {
                    true => Ended::After(begin.at.elapsed()),
                    false => Ended::No(None),
                };
            }
        }
    }
}

/// The path of `there` at the server that's asked for everything else.
fn on(server: &str, there: &str) -> Option<String> {
    let after = |s: &str| {
        let at = s.find("://")? + 3;
        Some(at + s[at..].find(['/', '?', '#']).unwrap_or(s.len() - at))
    };
    let path = &there[after(there)?..];
    let fine = path.starts_with('/') && path.bytes().all(|b| b.is_ascii_graphic());
    fine.then(|| format!("{}{path}", &server[..after(server).unwrap_or(server.len())]))
}

fn upgrade(url: &str, over: &Arc<AtomicBool>) -> Result<WebSocket<Live>, Option<Duration>> {
    let mut key = [0; 16];
    live::dice(&mut key);
    let key = crate::dav::base64(&key);
    let a = live::open(url, &key).map_err(|_| None)?;
    let (Some(mut line), true) = (a.line, a.accept == accept(&key)) else {
        return Err(a.after);
    };
    line.over = over.clone();
    let small = WebSocketConfig::default()
        .max_message_size(Some(1 << 20))
        .max_frame_size(Some(1 << 20));
    Ok(WebSocket::from_raw_socket(line, Role::Client, Some(small)))
}

/// What a server answers that really understood (RFC 6455).
fn accept(key: &str) -> String {
    let all = format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    crate::dav::base64(&Sha1::digest(all.as_bytes()))
}

/// A computer that sleeps stops one of the two clocks.
struct Clocks {
    at: Instant,
    day: SystemTime,
}

impl Clocks {
    fn now() -> Clocks {
        Clocks {
            at: Instant::now(),
            day: SystemTime::now(),
        }
    }

    fn slept(&self) -> bool {
        self.day.elapsed().unwrap_or_default() > self.at.elapsed() + Duration::from_secs(10)
    }
}

#[cfg(test)]
mod tests;
