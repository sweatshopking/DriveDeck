#!/usr/bin/env python3
"""Tries the sync program against a throwaway Nextcloud that has Client Push (notify_push).

    cargo build -p drivedeck-sync --example engine
    python3 scripts/nextcloud-push.py http://127.0.0.1:8036 [engine] [container]

The container is one of scripts/nextcloud-server.sh with redis, the app notify_push, its program (started as www-data from
custom_apps/notify_push/bin), and Apache passing /push/ on to it. Everything in its "Push" folder is thrown away.
"""
import hashlib, json, os, pathlib, socket, ssl, subprocess, sys, tempfile, threading, time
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


def front(listening, wrap=lambda c: c):
    """Passes everything that comes in on to the server."""

    def copy(a, b):
        try:
            while d := a.recv(65536):
                b.sendall(d)
        except OSError:
            pass
        for s in (a, b):
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def one(c):
        try:
            c = wrap(c)
        except (OSError, AssertionError):
            return
        to = socket.create_connection(("127.0.0.1", int(server.base.rsplit(":", 1)[1])))
        threading.Thread(target=copy, args=(c, to), daemon=True).start()
        copy(to, c)

    def all():
        while True:
            threading.Thread(target=one, args=(listening.accept()[0],), daemon=True).start()

    threading.Thread(target=all, daemon=True).start()


def other_way(name, **account):
    """The same account by another way: whether it's heard of at once there, too."""
    at = pathlib.Path(tempfile.mkdtemp(prefix=f"dd-push-{name}-"))
    other = Computer(ENGINE, Server(account["server"]), at, ["/Push/*"])
    f = other.conf / "account.json"
    f.write_text(json.dumps(json.loads(f.read_text()) | account))
    run = other.start("--monitor")
    try:
        said = other.conf / "client-push"
        until(lambda: said.exists() and said.read_text() == "here", other.tail, 90)
        time.sleep(8)
        took = []
        for n in range(6):
            begin = time.time()
            put(f"Push/{name}.txt", f"{n}")
            until(lambda: other.here().get(f"Push/{name}.txt") == str(n).encode(), other.tail, 15)
            took.append(time.time() - begin)
        step(f"{name}: {min(took):.1f} to {max(took):.1f} s")
    finally:
        run.terminate()
        run.wait(30)


def certificate():
    at = pathlib.Path(tempfile.mkdtemp(prefix="dd-push-"))
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", "3",
        "-keyout", at / "key", "-out", at / "crt", "-subj", "/CN=home", "-addext", "subjectAltName=IP:127.0.0.1"],
        check=True, capture_output=True)
    c = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    c.load_cert_chain(at / "crt", at / "key")
    l = socket.create_server(("127.0.0.1", 0))
    front(l, lambda s: c.wrap_socket(s, server_side=True))
    der = ssl.PEM_cert_to_DER_cert((at / "crt").read_text())
    print_ = ":".join(f"{b:02X}" for b in hashlib.sha256(der).digest())
    other_way("certificate", server=f"https://127.0.0.1:{l.getsockname()[1]}", certificate=print_)


def tailscale():
    """DriveDeck's own Tailscale connection, made up: what it says and how it passes things on."""
    run = pathlib.Path(tempfile.mkdtemp(prefix="dd-push-"))
    os.environ["XDG_RUNTIME_DIR"] = str(run)
    (run / "drivedeck").mkdir(mode=0o700)
    l = socket.socket(socket.AF_UNIX)
    l.bind(str(run / "drivedeck/tailnet.sock"))
    l.listen(50)

    def hello(c):
        said = b""
        while not said.endswith(b"\n"):
            said += c.recv(1)
        assert said.startswith(b"CONNECT "), said
        assert said == b"CONNECT cloud.made-up.ts.net 80\n", said
        c.sendall(b"OK\n")
        return c

    occ("config:system:set", "trusted_domains", "9", "--value=cloud.made-up.ts.net")
    front(l, hello)
    other_way("tailscale", server="http://cloud.made-up.ts.net", tailscale=True)


server.ask("DELETE", "Push")
occ("app:enable", "notify_push")
program(True)
assert server.ask("MKCOL", "Push")[0] == 201
certificate()
tailscale()
if os.environ.get("ONLY_WAYS"):
    sys.exit()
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
    until(lambda: len(pc.here()) == 161, lambda: f"{len(pc.here())} files", 60)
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
# (the server itself knows of it only after a while)
time.sleep(30)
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
