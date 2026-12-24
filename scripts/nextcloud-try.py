#!/usr/bin/env python3
"""Runs the sync program against a throwaway Nextcloud (scripts/nextcloud-server.sh), as a person would use it:
two computers with one account, changes on all sides, a program that's killed in the middle.

    cargo build -p drivedeck-sync --example engine
    scripts/nextcloud-try.py http://127.0.0.1:8034 [path of the program]
"""
import json, os, random, shutil, signal, sys, tempfile, time
from pathlib import Path

from nextcloud_help import Computer, Server, step, until

SERVER = Server(sys.argv[1])
ask, online = SERVER.ask, SERVER.online
ENGINE = sys.argv[2] if len(sys.argv) > 2 else "target/debug/examples/engine"
DIR = Path(tempfile.mkdtemp(prefix="nextcloud-try-"))
TOP = "Try"
RULES = [f"/{TOP}/"]
try:
    ask("DELETE", TOP)
    assert ask("MKCOL", TOP)[0] == 201
    a, b = (Computer(ENGINE, SERVER, DIR / x, RULES) for x in "ab")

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
    for n in range(40):
        rnd.choice([a, b]).edit(TOP, rnd)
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
    c = Computer(ENGINE, SERVER, DIR / "c", [f"/{TOP}/x/"], download_only="true")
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
