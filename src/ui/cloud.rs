//! Signing in to a Nextcloud server: for a new account, or for one whose sign-in is gone. It's done on the server's own
//! page in the browser; here one window tells how it's going, and asks before anything risky.

use super::*;
use crate::core::{APP_ID, Nextcloud, nextcloud_account};
use drivedeck_core::nextcloud::{self, NoServer, Server};
use std::sync::mpsc::{Receiver, Sender, channel};

/// Someone is signing in.
pub(super) struct Asking {
    pub page: Option<String>,
    cancelled: Arc<AtomicBool>,
    go_on: Sender<()>,
}

impl Asking {
    pub fn cancel(self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

/// How long the server's page can be signed in on.
const PATIENCE: Duration = Duration::from_secs(20 * 60);

/// What the thread that does it has in hand.
struct Work {
    cancelled: Arc<AtomicBool>,
    go_on: Receiver<()>,
}

/// None: it was cancelled.
type Outcome = Result<Option<Nextcloud>, String>;

impl Work {
    fn over(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn show(&self, text: String, ask: bool, page: Option<String>) {
        let mine = self.cancelled.clone();
        let _ = slint::invoke_from_event_loop(move || {
            with_ctx(|ctx| {
                let mut c = ctx.borrow_mut();
                let ui = c.ui();
                // (closed meanwhile, or another one by now)
                let Some(a) = c
                    .cloud
                    .as_mut()
                    .filter(|a| Arc::ptr_eq(&a.cancelled, &mine))
                else {
                    return;
                };
                ui.set_si_text(ss(text));
                ui.set_si_ask(ask);
                ui.set_si_has_url(page.is_some());
                a.page = page;
            })
        });
    }

    /// Whether they want to, however long they think.
    fn ask(&self, text: String) -> bool {
        self.show(text, true, None);
        while !self.over() {
            match self.go_on.recv_timeout(Duration::from_millis(200)) {
                Ok(()) => return true,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return false,
            }
        }
        false
    }

    /// The server at that address, with what has to be said about it said.
    fn server(&self, first: Result<Server, NoServer>) -> Result<Option<Server>, String> {
        self.show(crate::tr!("Looking for the server…"), false, None);
        let found = match first {
            Err(NoServer::Certificate(at, shown)) => {
                let why = match shown.wrong {
                    nextcloud::Wrong::Unknown => crate::tr!(
                        "Nobody vouches for this server's certificate. That's usual for a server at home that made its own."
                    ),
                    _ => crate::tr!(
                        "This server's certificate isn't right: it's too old, or made for another address."
                    ),
                };
                let whole = format!(
                    "{why}\n\n{}\n\n{}",
                    crate::tr!(
                        "If it's yours, compare this fingerprint with the server's. If it isn't, or you're on a network you don't know, don't connect: someone could be posing as the server."
                    ),
                    shown.fingerprint
                );
                if !self.ask(whole) {
                    return Ok(None);
                }
                self.show(crate::tr!("Looking for the server…"), false, None);
                nextcloud::look_up(&at, Some(&shown.fingerprint))
            }
            r => r,
        };
        let server = found.map_err(|e| match e {
            NoServer::Words(w) => w,
            NoServer::Certificate(..) => crate::tr!(
                "The server's certificate changed just now. Try again, and compare the fingerprint."
            ),
        })?;
        if server.open_to_all()
            && !self.ask(crate::tr!(
                "This server's address isn't private (http, not https): whoever is on the same network can read your password and your files. That's fine at home or over a private connection such as Tailscale, and nowhere else."
            ))
        {
            return Ok(None);
        }
        Ok(Some(server))
    }

    /// Signs in on the server's page.
    fn sign_in(&self, server: &Server) -> Outcome {
        let on = nextcloud::sign_in(server, "DriveDeck").map_err(|e| e.words)?;
        if self.over() {
            return Ok(None);
        }
        core::run_detached("xdg-open", &[&on.page]);
        self.show(
            crate::tr!("Opening your server's sign-in page in your browser…\n\nLog in and grant access. This window updates by itself when you're done."),
            false,
            Some(on.page.clone()),
        );
        let since = Instant::now();
        let mut trouble = None;
        while since.elapsed() < PATIENCE {
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(200));
                if self.over() {
                    return Ok(None);
                }
            }
            match on.done() {
                Ok(Some(a)) => return Ok(Some(a)),
                Ok(None) => trouble = None,
                // (it's told only once: after a "no" there's nothing to wait for)
                Err(e) if matches!(e.status, 401 | 403) => return Err(e.words),
                Err(e) => {
                    let first = trouble.get_or_insert_with(Instant::now);
                    if first.elapsed() > Duration::from_secs(120) {
                        return Err(e.words);
                    }
                }
            }
        }
        Err(crate::tr!(
            "Nobody signed in on the server's page for 20 minutes. Try again."
        ))
    }
}

/// Opens the window and does `work` beside it. `done` gets the account, on the window's thread.
fn start(
    ctx: &Shared,
    work: impl FnOnce(&Work) -> Outcome + Send + 'static,
    done: impl FnOnce(&Shared, Nextcloud) -> Result<String, String> + Send + 'static,
) {
    if signing_in(ctx) {
        return;
    }
    let cancelled = Arc::new(AtomicBool::new(false));
    let (send, go_on) = channel();
    let ui = {
        let mut c = ctx.borrow_mut();
        c.cloud = Some(Asking {
            page: None,
            cancelled: cancelled.clone(),
            go_on: send,
        });
        c.ui()
    };
    ui.set_si_title(ss(crate::tr!("Sign in to Nextcloud")));
    ui.set_si_text(ss(crate::tr!("Looking for the server…")));
    ui.set_si_ask(false);
    ui.set_si_need_paste(false);
    ui.set_si_has_url(false);
    ui.set_si_done(false);
    ui.set_si_visible(true);
    let mine = cancelled.clone();
    bg(
        move || work(&Work { cancelled, go_on }),
        move |ctx, r| {
            let current = {
                let mut c = ctx.borrow_mut();
                let is = c
                    .cloud
                    .as_ref()
                    .is_some_and(|a| Arc::ptr_eq(&a.cancelled, &mine));
                if is {
                    c.cloud = None;
                }
                is
            };
            if !current {
                // (signed in just as it was cancelled: the server needn't keep that)
                if let Ok(Some(a)) = r {
                    std::thread::spawn(move || a.give_up());
                }
                return;
            }
            let ui = ctx.borrow().ui();
            ui.set_si_ask(false);
            ui.set_si_has_url(false);
            let said = match r {
                Ok(None) => {
                    ui.set_si_visible(false);
                    return;
                }
                Ok(Some(a)) => done(ctx, a),
                Err(e) => Err(e),
            };
            ui.set_si_text(ss(
                said.unwrap_or_else(|e| crate::tr!("Sign-in didn't complete.\n\n{}", e))
            ));
            ui.set_si_done(true);
        },
    );
}

pub(super) fn go_on(ctx: &Shared) {
    let c = ctx.borrow();
    if let Some(a) = &c.cloud {
        c.ui().set_si_ask(false);
        let _ = a.go_on.send(());
    }
}

/// The accounts that DriveDeck Photos is signed in to and that don't sync here.
fn known() -> Vec<Nextcloud> {
    let mut all = nextcloud::accounts();
    all.retain(|a| !a.folder().join("config").exists());
    all
}

/// "Nextcloud" on the page for adding an account.
pub(super) fn choose(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    let name = unique_name(&ctx.borrow(), "Nextcloud");
    ui.set_add_name(ss(&name));
    ui.set_add_folder(ss(own_folder(&core::home(), &name).to_string_lossy()));
    ui.set_add_server(ss(""));
    let mut all = vec![ss(crate::tr!("Another account"))];
    all.extend(
        known()
            .iter()
            .map(|a| ss(format!("{} ({})", a.name, a.host()))),
    );
    ui.set_add_known_index(i32::from(all.len() > 1));
    ui.set_add_known(ModelRc::new(VecModel::from(all)));
}

/// A folder in the home folder that isn't there yet, so that nothing in it is uploaded by accident.
fn own_folder(home: &Path, name: &str) -> PathBuf {
    std::iter::once(name.to_string())
        .chain((2..).map(|n| format!("{name} ({n})")))
        .map(|f| home.join(f))
        .find(|p| !p.exists())
        .unwrap()
}

pub(super) fn add(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    let (name, folder) = match add_checked(ctx) {
        Ok(v) => v,
        Err(why) => return ui.set_add_msg(ss(why)),
    };
    ui.set_add_msg(ss(""));
    if let Some(i) = usize::try_from(ui.get_add_known_index() - 1).ok()
        && let Some(a) = known().get(i)
    {
        match set_up(ctx, a, &name, &folder) {
            Ok(acc) => after_sign_in(acc, true, false),
            Err(why) => ui.set_add_msg(ss(why)),
        }
        return;
    }
    let typed = ui.get_add_server().trim().to_string();
    if typed.is_empty() {
        ui.set_add_msg(ss(crate::tr!("Type your server's address.")));
        return;
    }
    start(
        ctx,
        move |w| match w.server(nextcloud::look_for(&typed))? {
            Some(s) => w.sign_in(&s),
            None => Ok(None),
        },
        move |ctx, a| {
            if a.folder().join("config").exists() {
                // (its sign-in is newer now, which does no harm)
                let _ = a.keep();
                return Err(crate::tr!(
                    "This account is already on this computer. Pick it in the list on the left."
                ));
            }
            a.keep()
                .map_err(|e| crate::tr!("Couldn't save the sign-in: {}", e))?;
            let acc = set_up(ctx, &a, &name, &folder)?;
            after_sign_in(acc, true, false);
            Ok(crate::tr!(
                "Signed in. Your files will start syncing in a moment."
            ))
        },
    );
}

/// Makes DriveDeck's own settings of an account that's signed in.
fn set_up(ctx: &Shared, a: &Nextcloud, name: &str, folder: &Path) -> Result<AccountInfo, String> {
    fs::create_dir_all(folder)
        .map_err(|e| crate::tr!("Couldn't create {}: {}", folder.display(), e))?;
    let confdir = a.folder();
    let mut cfg = ClientConfig::load(&confdir);
    cfg.set("sync_dir", Some(&folder.to_string_lossy()));
    cfg.set(SERVER, Some(&a.server));
    cfg.save().map_err(|e| e.to_string())?;
    a.used_by(APP_ID, true);
    add_show(ctx, &confdir, name, Some("nextcloud"))
}

/// Where its server is, in an account's own settings: the sign-in that says so goes when it's signed out.
const SERVER: &str = "server";

/// Signs in once more to an account whose sign-in is gone or isn't accepted any more.
pub(super) fn again(ctx: &Shared, acc: &AccountInfo) {
    let (acc, confdir) = (acc.clone(), acc.confdir.clone());
    let Some(at) = ClientConfig::load(&confdir).get(SERVER) else {
        let ui = ctx.borrow().ui();
        ui.set_s_msg(ss(crate::tr!(
            "This account's server isn't known any more. Remove the account (your files stay) and add it again."
        )));
        return;
    };
    let was = nextcloud_account(&confdir).and_then(|a| a.certificate);
    start(
        ctx,
        move |w| match w.server(nextcloud::look_up(&at, was.as_deref()))? {
            Some(s) => w.sign_in(&s),
            None => Ok(None),
        },
        move |_, a| {
            if a.folder() != confdir {
                let name = a.name.clone();
                std::thread::spawn(move || a.give_up());
                return Err(crate::tr!(
                    "You signed in as {}, which is another account than this one. Sign out on the server's page first, and try again.",
                    name
                ));
            }
            a.keep()
                .map_err(|e| crate::tr!("Couldn't save the sign-in: {}", e))?;
            a.used_by(APP_ID, true);
            after_sign_in(acc, true, false);
            Ok(crate::tr!(
                "Signed in. Your files will start syncing in a moment."
            ))
        },
    );
}
