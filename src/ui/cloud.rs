//! Signing in to a Nextcloud server: for a new account, or for one whose sign-in is gone. It's done on the server's own
//! page in the browser; here one window tells how it's going, and asks before anything risky.

use super::*;
use crate::core::{APP_ID, Nextcloud, nextcloud_account};
use crate::webwindow;
use drivedeck_core::nextcloud::{self, NoServer, Server};
use drivedeck_core::tailnet::{self, Why};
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
        self.tell(text, ask.then(String::new), page);
    }

    /// `ask`: a question, with what the button for yes says ("" for "Connect anyway").
    fn tell(&self, text: String, ask: Option<String>, page: Option<String>) {
        let mine = self.cancelled.clone();
        // (a page that this browser can't open, a phone may)
        let code = page
            .as_deref()
            .filter(|p| webwindow::through(p))
            .and_then(squares);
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
                ui.set_si_ask(ask.is_some());
                ui.set_si_ask_label(ss(ask.unwrap_or_default()));
                ui.set_si_has_url(page.is_some());
                ui.set_si_has_code(code.is_some());
                if let Some((n, dots)) = code {
                    let mut b = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(n, n);
                    for (p, dark) in b.make_mut_slice().iter_mut().zip(dots) {
                        let v = if dark { 0 } else { 255 };
                        *p = slint::Rgb8Pixel::new(v, v, v);
                    }
                    ui.set_si_code(slint::Image::from_rgb8(b));
                }
                a.page = page;
            })
        });
    }

    /// Whether they want to, however long they think.
    fn ask(&self, text: String) -> bool {
        self.ask_to(text, String::new())
    }

    fn ask_to(&self, text: String, yes: String) -> bool {
        self.tell(text, Some(yes), None);
        while !self.over() {
            match self.go_on.recv_timeout(Duration::from_millis(200)) {
                Ok(()) => return true,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return false,
            }
        }
        false
    }

    /// The server that was typed: as this computer reaches it, or over a Tailscale connection of our own.
    fn find(&self, typed: &str) -> Result<Option<Server>, String> {
        let Some(host) = nextcloud::typed_host(typed) else {
            return self.server(nextcloud::look_for(typed));
        };
        let mut why = String::new();
        if !tailnet::surely(&host) {
            match nextcloud::look_for(typed) {
                Err(NoServer::Words(w)) => why = w + "\n\n",
                found => return self.server(found),
            }
        }
        if !self.over_tailscale(&host, &why)? {
            return Ok(None);
        }
        self.show(crate::tr!("Looking for the server…"), false, None);
        self.server(nextcloud::look_for(typed))
    }

    /// Goes to that server over Tailscale from now on, signed in there first if need be. False: they'd
    /// rather not. `why`: what went wrong without it.
    fn over_tailscale(&self, host: &str, why: &str) -> Result<bool, String> {
        let there = tailnet::known() && tailnet::status().is_ok_and(|s| s.why.is_none());
        let yes = (there && why.is_empty())
            || self.ask_to(
                format!(
                    "{why}{}",
                    crate::tr!(
                        "Is this server on your Tailscale? DriveDeck can reach it with a connection of its own. Your computer doesn't join, and nothing else on it changes."
                    )
                ),
                crate::tr!("Use Tailscale"),
            );
        if !yes || !(there || self.sign_in_to_tailscale()?) {
            return Ok(false);
        }
        tailnet::through(host, true);
        Ok(true)
    }

    /// Signs in to Tailscale, on its own page in the browser. False: it was cancelled.
    fn sign_in_to_tailscale(&self) -> Result<bool, String> {
        self.show(crate::tr!("Connecting to Tailscale…"), false, None);
        let mut s = tailnet::sign_in().map_err(Why::words)?;
        if let Some(page) = &s.page {
            core::run_detached("xdg-open", &[page]);
        }
        let since = Instant::now();
        let mut told = None;
        while let Some(why) = s.why {
            let now = (why, s.page.clone());
            if told.as_ref() != Some(&now) {
                let text = match why {
                    Why::SignIn => crate::tr!(
                        "Opening Tailscale's sign-in page in your browser…\n\nSign in as you always do and connect the device. This window goes on by itself when you're done."
                    ),
                    why => why.words(),
                };
                self.show(text, false, s.page.clone());
                told = Some(now);
            }
            for _ in 0..5 {
                std::thread::sleep(Duration::from_millis(200));
                if self.over() {
                    return Ok(false);
                }
            }
            if since.elapsed() > PATIENCE {
                return Err(crate::tr!(
                    "Nobody signed in to Tailscale for 20 minutes. Try again."
                ));
            }
            // (a moment without a network is no reason to give up)
            s = tailnet::status().unwrap_or(s);
        }
        Ok(true)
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
        let apart = webwindow::through(&on.page);
        let text = match (apart, apart && webwindow::possible()) {
            (true, false) => crate::tr!(
                "Your browser can't open this server's sign-in page here, as only DriveDeck is on your Tailscale. Open it on another device that is, log in there, and grant access."
            ),
            (true, true) => crate::tr!(
                "Opening your server's sign-in page in a browser window of its own…\n\nLog in and grant access. This window updates by itself when you're done."
            ),
            _ => crate::tr!(
                "Opening your server's sign-in page in your browser…\n\nLog in and grant access. This window updates by itself when you're done."
            ),
        };
        if !apart || webwindow::possible() {
            webwindow::open(&on.page);
        }
        self.show(text, false, Some(on.page.clone()));
        let r = self.wait_for(&on);
        if !matches!(r, Ok(Some(_))) {
            std::thread::spawn(move || on.give_up());
        }
        r
    }

    fn wait_for(&self, on: &nextcloud::SigningIn) -> Outcome {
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

/// An address as a code for a phone's camera: how many dots wide, and which are dark.
fn squares(url: &str) -> Option<(u32, Vec<bool>)> {
    let code = qrcodegen::QrCode::encode_text(url, qrcodegen::QrCodeEcc::Low).ok()?;
    let n = code.size();
    let dots = (0..n * n).map(|i| code.get_module(i % n, i / n)).collect();
    Some((n as u32, dots))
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
    ui.set_si_has_code(false);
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
                // (unless it's the sign-in that this account has had all along)
                if let Ok(Some(a)) = r
                    && nextcloud_account(&a.folder()).is_none_or(|was| !was.same_sign_in(&a))
                {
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

/// The accounts that this computer is signed in to and that don't sync here: DriveDeck Photos has them, or they were
/// removed without signing out.
fn known() -> Vec<Nextcloud> {
    let mut all = nextcloud::accounts();
    all.retain(|a| !a.folder().join("config").exists() || removed(a));
    all
}

fn removed(a: &Nextcloud) -> bool {
    let key = a.folder().to_string_lossy().into_owned();
    AppSettings::load().hidden.contains(&key)
}

thread_local! {
    /// What the list on the page shows after "Another account", by their folders.
    static OFFERED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

/// "Nextcloud" on the page for adding an account.
pub(super) fn choose(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    let name = unique_name(&ctx.borrow(), "Nextcloud");
    ui.set_add_name(ss(&name));
    ui.set_add_folder(ss(own_folder(&core::home(), &name).to_string_lossy()));
    ui.set_add_server(ss(""));
    let mut all = vec![ss(crate::tr!("Another account"))];
    let known = known();
    all.extend(
        known
            .iter()
            .map(|a| ss(format!("{} ({})", a.name, a.host()))),
    );
    OFFERED.set(known.iter().map(|a| a.folder()).collect());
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
    if let Ok(i) = usize::try_from(ui.get_add_known_index() - 1) {
        let at = OFFERED.with_borrow(|all| all.get(i).cloned());
        let Some(a) = known().into_iter().find(|a| Some(a.folder()) == at) else {
            // (it was signed out, or added, meanwhile)
            return choose(ctx);
        };
        match set_up(ctx, &a, &name, &folder) {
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
    // (one that was cancelled may end long after the next one began, and that one may need what this one asked for)
    static TRIES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let mine = TRIES.fetch_add(1, Ordering::Relaxed) + 1;
    start(
        ctx,
        move |w| {
            let r = match w.find(&typed) {
                Ok(Some(s)) => w.sign_in(&s),
                Ok(None) => Ok(None),
                Err(e) => Err(e),
            };
            if !matches!(r, Ok(Some(_))) {
                // (tried again, it's asked for as it was)
                // (not when an account that's there needs it so)
                let needs = |h: &str| {
                    nextcloud::accounts()
                        .iter()
                        .any(|a| a.tailscale && a.host().eq_ignore_ascii_case(h))
                };
                if let Some(h) = nextcloud::typed_host(&typed)
                    && !needs(&h)
                    && TRIES.load(Ordering::Relaxed) == mine
                {
                    tailnet::through(&h, false);
                }
            }
            r
        },
        move |ctx, a| {
            if a.folder().join("config").exists() && !removed(&a) {
                if a.is_used_by(APP_ID) {
                    // (it has one already)
                    std::thread::spawn(move || a.give_up());
                } else {
                    let _ = a.keep();
                    a.used_by(APP_ID, true);
                }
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
    // (it was removed once, and its settings stayed. What was taken out of the folder since then wasn't meant for the server,
    // and in another folder it would all seem to be deleted. So both sides are joined anew)
    for end in ["", "-wal", "-shm", "-journal"] {
        let _ = fs::remove_file(confdir.join(format!("sync.sqlite3{end}")));
    }
    cfg.set("sync_dir", Some(&folder.to_string_lossy()));
    cfg.set(SERVER, Some(&a.server));
    cfg.set(TAILSCALE, a.tailscale.then_some("true"));
    cfg.save().map_err(|e| e.to_string())?;
    a.used_by(APP_ID, true);
    add_show(ctx, &confdir, name, Some("nextcloud"))
}

/// Where its server is, in an account's own settings: the sign-in that says so goes when it's signed out.
const SERVER: &str = "server";
/// Whether it's reached over a Tailscale connection of our own.
const TAILSCALE: &str = "tailscale";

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
    let was = nextcloud_account(&confdir);
    let old = was.clone();
    let tailscale = ClientConfig::load(&confdir).get_bool(TAILSCALE);
    start(
        ctx,
        move |w| {
            if tailscale && let Some(h) = nextcloud::typed_host(&at) {
                tailnet::through(&h, true);
                let there = tailnet::status().is_ok_and(|s| s.why.is_none());
                if !(there || tailnet::by_itself(&at) || w.sign_in_to_tailscale()?) {
                    return Ok(None);
                }
            }
            let known = old.as_ref().and_then(|a| a.certificate.clone());
            let Some(s) = w.server(nextcloud::look_up(&at, known.as_deref()))? else {
                return Ok(None);
            };
            // (only the certificate is another one, and the person has just said yes to it: the sign-in is still good)
            if let Some(mut a) = old.filter(|a| a.server == s.at && a.certificate != s.certificate)
            {
                a.certificate = s.certificate.clone();
                if a.one("").is_ok() {
                    return Ok(Some(a));
                }
            }
            w.sign_in(&s)
        },
        move |_, a| {
            if a.folder() != confdir {
                let name = a.name.clone();
                let moved = was.is_some_and(|w| w.user == a.user && w.server != a.server);
                std::thread::spawn(move || a.give_up());
                if moved {
                    return Err(crate::tr!(
                        "Your server has another address now. Remove this account (your files stay) and add it again with the new address."
                    ));
                }
                return Err(crate::tr!(
                    "You signed in as {}, which is another account than this one. Sign out on the server's page first, and try again.",
                    name
                ));
            }
            a.keep()
                .map_err(|e| crate::tr!("Couldn't save the sign-in: {}", e))?;
            a.used_by(APP_ID, true);
            // (the one from before is of no use to anybody then. Photos may still hold it, if that's here, too)
            if let Some(old) = was.filter(|w| !w.same_sign_in(&a))
                && !a.used_by_others(APP_ID)
            {
                std::thread::spawn(move || old.give_up());
            }
            after_sign_in(acc, true, false);
            Ok(crate::tr!(
                "Signed in. Your files will start syncing in a moment."
            ))
        },
    );
}

// ---- our own way to a server that's only on Tailscale ----

/// What the settings say about it, for the account that's open: which of the states in app.slint, a line, and a
/// smaller one.
fn how(a: &Nextcloud) -> (i32, String, String) {
    if tailnet::by_itself(&a.server) {
        return (
            4,
            crate::tr!("Uses the Tailscale that's already on this computer."),
            String::new(),
        );
    }
    let s = match tailnet::status() {
        Ok(s) => s,
        Err(why) => return (3, why.words(), String::new()),
    };
    match s.why {
        None => {
            let device = s.device.split('.').next().unwrap_or_default();
            let mut detail = crate::tr!(
                "This is \"{}\" in the Tailscale of {}. Only DriveDeck uses it. The rest of your computer doesn't.",
                device,
                s.person
            );
            if let Ok(end) = chrono::DateTime::parse_from_rfc3339(&s.expires)
                && (end.with_timezone(&chrono::Local) - chrono::Local::now()).num_days() < 14
            {
                let day = end.with_timezone(&chrono::Local).format("%Y-%m-%d");
                detail = format!(
                    "{detail} {}",
                    crate::tr!("Tailscale asks you to sign in again on {}.", day)
                );
            }
            (1, crate::tr!("Connected to Tailscale."), detail)
        }
        Some(Why::SignIn) => (
            2,
            crate::tr!("Sign in to Tailscale again to reach your server."),
            crate::tr!("Your files are safe. Syncing goes on by itself once you're signed in."),
        ),
        Some(why) => (3, why.words(), String::new()),
    }
}

/// Shows how it is, for the account that's open. Asked every few seconds.
pub(super) fn tailscale(ctx: &Shared) {
    let current = ctx.borrow().current_account();
    let a = current
        .filter(|a| a.is_nextcloud())
        .and_then(|a| nextcloud_account(&a.confdir))
        .filter(|a| a.tailscale);
    let Some(a) = a else {
        return ctx.borrow().ui().set_t_state(0);
    };
    // (one question at a time)
    static ASKING: AtomicBool = AtomicBool::new(false);
    if ASKING.swap(true, Ordering::AcqRel) {
        return;
    }
    let folder = a.folder();
    bg(
        move || {
            let r = how(&a);
            ASKING.store(false, Ordering::Release);
            r
        },
        move |ctx, (state, text, detail)| {
            let c = ctx.borrow();
            if c.current_account().is_none_or(|a| a.confdir != folder) {
                return;
            }
            let ui = c.ui();
            ui.set_t_state(state);
            ui.set_t_text(ss(text));
            ui.set_t_detail(ss(detail));
        },
    );
}

pub(super) fn tailscale_sign_in(ctx: &Shared) {
    start(
        ctx,
        |w| w.sign_in_to_tailscale().map(|_| None),
        |_, _| Ok(String::new()),
    );
    ctx.borrow()
        .ui()
        .set_si_title(ss(crate::tr!("Sign in to Tailscale")));
}

pub(super) fn tailscale_sign_out(ctx: &Shared) {
    ctx.borrow().ui().set_t_busy(true);
    bg(tailnet::sign_out, |ctx, r| {
        ctx.borrow().ui().set_t_busy(false);
        if let Err(why) = r {
            ctx.borrow().ui().set_t_text(ss(why.words()));
        }
        tailscale(ctx);
    });
}
