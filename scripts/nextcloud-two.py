#!/usr/bin/env python3
"""Two services in one folder: two computers, and on each of them two programs that sync the same folder with two servers.
(The second Nextcloud stands for any other service. Its sync program is the same one, so this doesn't try the OneDrive
client itself.)

    cargo build -p drivedeck-sync --example engine
    scripts/nextcloud-two.py http://127.0.0.1:8033 http://127.0.0.1:8034 [path of the program]
"""
import os, random, shutil, signal, sys, tempfile, time
from pathlib import Path

from nextcloud_help import Computer, Server, step, until

ONE, TWO = Server(sys.argv[1], "ben"), Server(sys.argv[2], "ben")
ENGINE = sys.argv[3] if len(sys.argv) > 3 else "target/debug/examples/engine"
DIR = Path(tempfile.mkdtemp(prefix="nextcloud-two-"))
TOP = "Two"
rnd = random.Random(int(os.environ.get("SEED", "7")))
running = []
try:
    for s in (ONE, TWO):
        s.ask("DELETE", TOP)
        assert s.ask("MKCOL", TOP)[0] == 201
    a, b = (Computer(ENGINE, ONE, DIR / x, [f"/{TOP}/"]) for x in "ab")
    a2, b2 = (Computer(ENGINE, TWO, None, [f"/{TOP}/"], beside=x) for x in (a, b))
    everyone = (a, a2, b, b2)
    logs = lambda: "\n".join(f"-- {n}\n{c.tail(25)}" for n, c in zip(("a one", "a two", "b one", "b two"), everyone))
    for n in range(12):
        a.write(f"{TOP}/{rnd.choice('xyz')}/{n}.txt", f"first {n}")

    step("four programs start")
    running = [c.start("--monitor") for c in everyone]
    same = lambda: a.here() == b.here() == ONE.online(TOP) == TWO.online(TOP)
    until(lambda: same() and len(a.here()) == 12, logs, 120)
    assert all("Another service syncs this folder" in c.tail(1000) for c in everyone), logs()

    step("changes on both computers")
    for n in range(40):
        rnd.choice([a, b]).edit(TOP, rnd)
        time.sleep(rnd.random() * 1.5)

    step("they come to rest")
    until(same, logs, 420)
    was = a.here()
    time.sleep(65)
    assert same() and a.here() == was, logs()
    twice = [p for p in was if "(2)" in p]
    copies = [p.name for c in (a, b) for p in c.files.rglob("*-safeBackup-*")]
    step(f"all the same: {len(was)} files, {len(twice)} under a second name, {len(copies)} kept copies")
    assert all(p.poll() is None for p in running), logs()
finally:
    for p in running:
        p.kill()
    if "--keep" not in sys.argv:
        shutil.rmtree(DIR, ignore_errors=True)
