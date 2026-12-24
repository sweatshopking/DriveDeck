#!/usr/bin/env python3
"""Runs the sync program against a throwaway Nextcloud (scripts/nextcloud-server.sh), as a person would use it:
two computers with one account, changes on all sides, a program that's killed in the middle.

    cargo build -p drivedeck-sync --example engine
    scripts/nextcloud-try.py http://127.0.0.1:8034 [path of the program]
"""
import base64, http.client, json, os, random, shutil, signal, subprocess, sys, tempfile, time, unicodedata
from pathlib import Path
from urllib.parse import quote, urlparse

BASE = sys.argv[1].rstrip("/")
ENGINE = sys.argv[2] if len(sys.argv) > 2 else "target/debug/examples/engine"
DIR = Path(tempfile.mkdtemp(prefix="nextcloud-try-"))
USER, WORD = "anna", "made-up-anna"
KEY = "Basic " + base64.b64encode(f"{USER}:{WORD}".encode()).decode()


def ask(how, path, body=None, **head):
    u = urlparse(BASE)
    c = http.client.HTTPConnection(u.netloc, timeout=60)
    head = {k.replace("_", "-"): v for k, v in head.items()} | {"Authorization": KEY}
    c.request(how, f"{u.path}/remote.php/dav/files/{USER}/{quote(path)}", body, head)
    r = c.getresponse()
    return r.status, r.read()


def online(top):
    """All files below, with their content."""
    import xml.etree.ElementTree as E
    from urllib.parse import unquote
    out, todo = {}, [top]
    while todo:
        at = todo.pop()
        s, b = ask("PROPFIND", at, Depth="1")
        assert s == 207, (s, b[:300])
        for r in E.fromstring(b).findall("{DAV:}response"):
            p = unquote(r.find("{DAV:}href").text).split(f"/files/{USER}/", 1)[1]
            if p.strip("/") == at.strip("/"):
                continue
            if p.endswith("/"):
                todo.append(p.strip("/"))
            else:
                out[p] = ask("GET", p)[1]
    return out


class Computer:
    def __init__(self, name, scope=None, **config):
        self.home = DIR / name
        self.files = self.home / "files"
        id = f"nextcloud:{USER}@{BASE.split('://')[1]}"
        h = 0xCBF29CE484222325
        for b in id.encode():
            h = (h ^ b) * 0x100000001B3 % 2**64
        self.conf = self.home / "config/drivedeck/nextcloud" / f"{quote(id, safe='-_.~')[:80]}-{h:016x}"
        self.conf.mkdir(parents=True)
        self.files.mkdir()
        (self.conf / "account.json").write_text(json.dumps({"server": BASE, "login": USER, "user": USER, "name": "Anna",
            "certificate": None, "password": WORD}))
        self.set(scope, **config)
        self.log = open(self.home / "log", "ab")

    def set(self, scope=None, **config):
        (self.conf / "config").write_text("".join(f'{k} = "{v}"\n' for k, v in ({"sync_dir": self.files} | config).items()))
        if scope:
            (self.conf / "sync_list").write_text("\n".join(scope) + "\n")

    def start(self, *args):
        env = os.environ | {"XDG_CONFIG_HOME": str(self.home / "config"), "XDG_DATA_HOME": str(self.home / "data"), "HOME": str(self.home)}
        return subprocess.Popen([ENGINE, *args, "--confdir", str(self.conf)], stdout=self.log, stderr=self.log, env=env)

    def sync(self, *args, code=0):
        r = self.start("--sync", *args).wait(300)
        assert r == code, f"it ended with {r}:\n" + self.tail()

    def tail(self, n=40):
        return "\n".join((self.home / "log").read_text().splitlines()[-n:])

    def here(self):
        return {unicodedata.normalize("NFC", str(p.relative_to(self.files))): p.read_bytes() for p in self.files.rglob("*")
            if p.is_file() and "-safeBackup-" not in p.name}

    def write(self, path, text):
        p = self.files / path
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(text if isinstance(text, bytes) else text.encode())
        os.utime(p, (time.time() - 60,) * 2)


def until(what, why, limit=90):
    end = time.time() + limit
    while not what():
        assert time.time() < end, why()
        time.sleep(0.3)


def step(what):
    print(f"{time.time() - T0:6.1f}  {what}", flush=True)


T0 = time.time()
TOP = "Try"
RULES = [f"/{TOP}/"]
try:
    ask("DELETE", TOP)
    assert ask("MKCOL", TOP)[0] == 201
    a, b = Computer("a", RULES), Computer("b", RULES)

    step("the first sync, both ways, with odd names, an empty file, and one in pieces")
    big = random.Random(1).randbytes(23 << 20)
    for p, t in {"one.txt": "1", "Ä ö/50% #1 & more?.txt": "x", "deep/er/est/f.txt": "f", "empty": "", "e\u0301.txt": "nfd", "big.bin": big}.items():
        a.write(f"{TOP}/{p}", t)
    assert ask("PUT", f"{TOP}/there.txt", b"there", X_OC_MTime="1000000000")[0] == 201
    a.sync()
    want = a.here()
    assert online(TOP) == want and len(want) == 7, (sorted(online(TOP)), sorted(want), a.tail())
    assert (a.files / TOP / "there.txt").stat().st_mtime == 1000000000
    b.sync()
    assert b.here() == want, b.tail()

    step("a second one does nothing")
    n = a.tail(1000).count("Uploading") + a.tail(1000).count("Downloading")
    a.sync()
    assert n == a.tail(1000).count("Uploading") + a.tail(1000).count("Downloading"), a.tail()

    step("renames, deletes, changes, and one changed on both sides")
    (a.files / TOP / "deep").rename(a.files / TOP / "deeper")
    (a.files / TOP / "one.txt").unlink()
    a.write(f"{TOP}/there.txt", "from a")
    b.write(f"{TOP}/there.txt", "from b!")
    b.write(f"{TOP}/deep/er/new.txt", "new")
    a.sync(); b.sync(); a.sync()
    assert a.here() == b.here() == online(TOP), (sorted(a.here()), sorted(b.here()), b.tail())
    assert a.here()[f"{TOP}/deeper/er/new.txt"] == b"new" and f"{TOP}/one.txt" not in a.here()
    copies = [p.read_bytes() for c in (a, b) for p in c.files.rglob("*-safeBackup-*")]
    assert sorted(copies + [a.here()[f"{TOP}/there.txt"]]) == [b"from a", b"from b!"], copies
    assert "one.txt" in str(list((b.home / "data/Trash/files").iterdir()))

    step("a dry run says it and does nothing")
    a.write(f"{TOP}/dry.txt", "dry")
    (a.files / TOP / "empty").unlink()
    before = online(TOP)
    a.sync("--dry-run")
    assert online(TOP) == before and "New items to upload to Nextcloud: 1" in a.tail(5) and "Deleting item from Nextcloud: Try/empty" in a.tail(5), a.tail()
    a.sync()

    step("many deletes at once stop it, and --force lets them through")
    for n in range(60):
        a.write(f"{TOP}/many/{n}", str(n))
    a.sync(); b.sync()
    shutil.rmtree(a.files / TOP / "many")
    a.sync(code=77)
    assert len(online(f"{TOP}/many")) == 60 and "ERROR: The total number of items being deleted is: 61" in a.tail(), a.tail()
    a.sync("--force"); b.sync("--force")
    assert a.here() == b.here() == online(TOP)

    step("both running all the time, with changes on all sides")
    pa, pb = a.start("--monitor"), b.start("--monitor")
    rnd = random.Random(int(os.environ.get("SEED", "7")))
    until(lambda: "is complete" in a.tail(3) and "is complete" in b.tail(3), a.tail)
    def edit(c):
        all = [p for p in (c.files / TOP).rglob("*") if p.is_file() and p.name[0] != "."] + [None]
        p, name = rnd.choice(all), f"{TOP}/{rnd.choice('xyz')}/{rnd.choice('uvw')}{rnd.randrange(9)}.txt"
        k = rnd.randrange(5)
        if k == 0 and p:
            p.unlink()
        elif k == 1 and p and not (c.files / name).exists():
            (c.files / name).parent.mkdir(exist_ok=True)
            p.rename(c.files / name)
        elif k == 2 and p:
            p.write_text(f"edited {rnd.random()}")
        else:
            c.write(name, f"{rnd.random()}")
    for n in range(40):
        try:
            edit(rnd.choice([a, b]))
        except FileNotFoundError:
            pass
        time.sleep(rnd.random() * 0.4)
    same = lambda: a.here() == b.here() == online(TOP)
    until(same, lambda: f"{sorted(a.here().items() ^ b.here().items())}\n-- a\n{a.tail()}\n-- b\n{b.tail()}", 120)

    step("killed in the middle of transfers, again and again")
    pb.send_signal(signal.SIGTERM); assert pb.wait(30) == 0
    for n in range(4):
        a.write(f"{TOP}/kill/big{n}.bin", rnd.randbytes(12 << 20))
        for m in range(15):
            a.write(f"{TOP}/kill/{n}-{m}", f"{n} {m}")
        time.sleep(1.2 + rnd.random() * 2.5)
        pa.kill(); pa.wait()
        pa = a.start("--monitor")
    until(lambda: a.here() == online(TOP), a.tail, 120)
    b.sync(); b.sync()
    assert a.here() == b.here(), b.tail()
    assert not list(DIR.rglob(".~dd-*")), list(DIR.rglob(".~dd-*"))
    pa.send_signal(signal.SIGTERM); assert pa.wait(30) == 0

    step("only what's ticked, and only one way")
    c = Computer("c", [f"/{TOP}/x/"], download_only="true")
    c.sync()
    assert c.here() == {k: v for k, v in a.here().items() if k.startswith(f"{TOP}/x/")}, c.tail()
    c.write(f"{TOP}/x/mine.txt", "stays")
    c.sync()
    assert f"{TOP}/x/mine.txt" not in online(TOP)

    step("a wrong password: it says so and touches nothing")
    x = json.loads((c.conf / "account.json").read_text())
    (c.conf / "account.json").write_text(json.dumps(x | {"password": "wrong"}))
    before = c.here()
    c.sync(code=77)
    assert "requires authentication" in c.tail(3) and c.here() == before, c.tail()
    step("all as it should be")
finally:
    for p in ("pa", "pb"):
        if p in globals() and globals()[p].poll() is None:
            globals()[p].kill()
    if "--keep" not in sys.argv:
        shutil.rmtree(DIR, ignore_errors=True)
