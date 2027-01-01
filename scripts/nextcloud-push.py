#!/usr/bin/env python3
"""Tries the sync program against a throwaway Nextcloud that has Client Push (notify_push).

    cargo build -p drivedeck-sync --example engine
    python3 scripts/nextcloud-push.py http://127.0.0.1:8036 [engine] [container]

The container is one of scripts/nextcloud-server.sh with redis, the app notify_push, its program (started as www-data from
custom_apps/notify_push/bin), and Apache passing /push/ on to it. Everything in its "Push" folder is thrown away.
"""
import pathlib, subprocess, sys, tempfile, time
from nextcloud_help import Computer, Server, step, until

server, ENGINE = Server(sys.argv[1]), sys.argv[2] if len(sys.argv) > 2 else "target/debug/examples/engine"
BOX = sys.argv[3] if len(sys.argv) > 3 else "drivedeck-test-push"
START = ("BIND=0.0.0.0 NEXTCLOUD_URL=http://127.0.0.1 PORT=7867 /var/www/html/custom_apps/notify_push/bin/x86_64/notify_push "
    "/var/www/html/config/config.php")


def box(*args):
    return subprocess.run(["docker", "exec", *args], capture_output=True, text=True)


def occ(*args):
    r = box("-u", "www-data", BOX, "php", "occ", *args)
    assert r.returncode == 0, r


def program(on):
    box(BOX, "sh", "-c", 'for p in /proc/[0-9]*; do grep -qa "^/var/www.*bin/x86_64/notify_push" $p/cmdline && kill ${p#/proc/}; done; true')
    if on:
        box("-d", "-u", "www-data", BOX, "sh", "-c", START)


pc = Computer(ENGINE, server, pathlib.Path(tempfile.mkdtemp(prefix="dd-push-")), ["/Push/*"])
state = lambda: (pc.conf / "client-push").read_text() if (pc.conf / "client-push").exists() else ""
is_ = lambda w, limit=90: until(lambda: state() == w, lambda: f"{state()!r} and not {w!r}\n{pc.tail()}", limit)


def put(path, text):
    s, b = server.ask("PUT", path, text.encode())
    assert s in (201, 204), (s, b)


def arrives(path, text, limit):
    begin = time.time()
    until(lambda: pc.here().get(path) == text.encode(), lambda: f"{path} isn't here after {limit} s\n{pc.tail()}", limit)
    return time.time() - begin


server.ask("DELETE", "Push")
occ("app:enable", "notify_push")
program(True)
assert server.ask("MKCOL", "Push")[0] == 201
run = pc.start("--monitor")
try:
    is_("here")
    step("it listens")
    time.sleep(8)
    took = []
    for n in range(8):
        put(f"Push/{n}.txt", f"{n}")
        took.append(arrives(f"Push/{n}.txt", f"{n}", 15))
        time.sleep(n % 3)
    step(f"what's made online is here after {min(took):.1f} to {max(took):.1f} s")
    pc.write("Push/mine.txt", "mine")
    until(lambda: server.ask("GET", "Push/mine.txt")[1] == b"mine", pc.tail, 20)
    for n in range(150):
        put(f"Push/many {n}.txt", f"{n}")
    arrives("Push/many 149.txt", "149", 40)
    until(lambda: len(pc.here()) == 159, lambda: f"{len(pc.here())} files", 60)
    step("150 files one after another")
    program(False)
    put("Push/0.txt", "without")
    step(f"the program is gone: here after {arrives('Push/0.txt', 'without', 45):.1f} s all the same")
    is_("silent")
    step("the app is told that it doesn't answer")
    program(True)
    is_("here", 400)
    time.sleep(3)
    put("Push/1.txt", "again")
    step(f"it's back: {arrives('Push/1.txt', 'again', 15):.1f} s")
    subprocess.run(["docker", "pause", BOX])
    time.sleep(130)
    subprocess.run(["docker", "unpause", BOX])
    put("Push/2.txt", "after the break")
    step(f"the whole server was gone for two minutes: {arrives('Push/2.txt', 'after the break', 100):.1f} s")
    time.sleep(60)
    put("Push/3.txt", "heard")
    step(f"and a minute later: {arrives('Push/3.txt', 'heard', 15):.1f} s")
    text = pc.out.read_text()
    assert server.word not in text and "panicked" not in text, pc.tail()
finally:
    run.terminate()
    assert run.wait(30) == 0
occ("app:disable", "notify_push")
run = pc.start("--monitor")
try:
    is_("missing")
    put("Push/4.txt", "slowly")
    step(f"a server without it: {arrives('Push/4.txt', 'slowly', 45):.1f} s, and the app is told")
finally:
    run.terminate()
    run.wait(30)
    occ("app:enable", "notify_push")
step("all as it should be")
