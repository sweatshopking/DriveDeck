#!/usr/bin/env python3
"""The sync program against a Nextcloud that's set up in less usual ways: behind a proxy in a folder that takes small
uploads only, shared folders that may only be read, storages elsewhere that go away, a full account, no recycle bin. It
changes the throwaway server's settings, and puts them back.

    cargo build -p drivedeck-sync --example engine
    scripts/nextcloud-odd.py 34 [path of the program]          (started with scripts/nextcloud-server.sh)
"""
import http.client, http.server, os, shutil, subprocess, sys, tempfile, threading, time
from pathlib import Path

from nextcloud_help import Computer, Server, step

VERSION = sys.argv[1]
ENGINE = sys.argv[2] if len(sys.argv) > 2 else "target/debug/examples/engine"
NAME, PORT = f"drivedeck-test-nextcloud-{VERSION}", 8000 + int(VERSION)
DIR = Path(tempfile.mkdtemp(prefix="nextcloud-odd-"))
MOST = 6 << 20  # what the proxy lets through at once


def occ(*args, ok=True):
    r = subprocess.run(["docker", "exec", "-u", "www-data", NAME, "php", "occ", *args], capture_output=True, text=True)
    assert r.returncode == 0 or not ok, (args, r.stdout, r.stderr)
    return r.stdout


def inside(script):
    subprocess.run(["docker", "exec", NAME, "sh", "-c", script], check=True)


class Proxy(http.server.BaseHTTPRequestHandler):
    """http://127.0.0.1:18080/cloud/... is the server's own /..."""

    protocol_version = "HTTP/1.1"

    def pass_on(self):
        size = int(self.headers.get("Content-Length") or 0)
        # (some want to know how much comes)
        blind = self.headers.get("Transfer-Encoding")
        if size > MOST or blind:
            self.send_response(411 if blind else 413)
            self.send_header("Content-Length", "0")
            self.send_header("Connection", "close")
            self.end_headers()
            self.close_connection = True
            return
        body = self.rfile.read(size)
        c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=120)
        head = {k: v for k, v in self.headers.items() if k.lower() not in ("connection", "accept-encoding")}
        c.request(self.command, self.path.removeprefix("/cloud"), body, head)
        r = c.getresponse()
        data = r.read()
        if os.environ.get("SHOW"):
            print("       ", self.command, self.path[:150], size, r.status, len(data), flush=True)
        self.send_response(r.status)
        for k, v in r.getheaders():
            if k.lower() not in ("transfer-encoding", "content-length", "connection"):
                self.send_header(k, v)
        self.send_header("Content-Length", str(len(data)) if self.command != "HEAD" else r.getheader("Content-Length") or "0")
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(data)

    do_GET = do_PUT = do_HEAD = do_DELETE = do_POST = do_PROPFIND = do_MKCOL = do_MOVE = do_SEARCH = do_REPORT = pass_on

    def log_message(self, *_):
        pass


def computer(name, server, *top, **config):
    return Computer(ENGINE, server, DIR / name, [f"/{t}/" for t in top] or None, **config)


ANNA, BEN = (Server(f"http://127.0.0.1:{PORT}", who) for who in ("anna", "ben"))
try:
    step("in a folder of its host, behind a proxy that takes 6 MB at most, and nothing without its length")
    proxy = http.server.ThreadingHTTPServer(("127.0.0.1", 18080), Proxy)
    threading.Thread(target=proxy.serve_forever, daemon=True).start()
    occ("config:system:set", "overwritewebroot", "--value=/cloud")
    try:
        ANNA.ask("DELETE", "Odd")
        behind = Server("http://127.0.0.1:18080/cloud", "anna")
        assert behind.ask("MKCOL", "Odd")[0] == 201
        a = computer("proxy", behind, "Odd")
        big = os.urandom(23 << 20)
        a.write("Odd/big.bin", big)
        a.write("Odd/é ü.txt", "x")
        a.sync()
        assert behind.online("Odd") == {"Odd/big.bin": big, "Odd/é ü.txt": b"x"}, a.tail()
        (a.files / "Odd/big.bin").rename(a.files / "Odd/bigger.bin")
        behind.ask("PUT", "Odd/there.txt", b"there")
        a.sync()
        assert sorted(behind.online("Odd")) == ["Odd/bigger.bin", "Odd/there.txt", "Odd/é ü.txt"] and len(a.here()) == 3, a.tail()
    finally:
        occ("config:system:delete", "overwritewebroot")

    step("a shared folder that may only be read")
    BEN.ask("DELETE", "Only read")
    assert BEN.ask("MKCOL", "Only read")[0] == 201 and BEN.ask("PUT", "Only read/a.txt", b"ben's")[0] == 201
    c = http.client.HTTPConnection("127.0.0.1", PORT)
    c.request("POST", "/ocs/v2.php/apps/files_sharing/api/v1/shares", "path=/Only read&shareType=0&shareWith=anna&permissions=1",
        {"Authorization": BEN.key, "OCS-APIRequest": "true", "Content-Type": "application/x-www-form-urlencoded"})
    r = c.getresponse()
    assert r.status == 200
    # (the server may remember an earlier one, and call it "Only read (2)")
    name = r.read().decode().split("<file_target>/")[1].split("<")[0]
    if name != "Only read":
        host = f"http://127.0.0.1:{PORT}/remote.php/dav/files/anna"
        assert ANNA.ask("MOVE", name, Destination=f"{host}/Only%20read")[0] == 201
    # (a share made right after one was given back isn't always listed at once)
    for _ in range(20):
        if ANNA.online("Only read"):
            break
        time.sleep(0.5)
    b = computer("read", ANNA, "Only read")
    b.sync()
    assert b.here() == {"Only read/a.txt": b"ben's"}, b.tail()
    b.write("Only read/mine.txt", "mine")
    b.write("Only read/a.txt", "changed")
    b.sync()
    assert BEN.online("Only read") == {"Only read/a.txt": b"ben's"}, b.tail()
    kept = {p.read_bytes() for p in (b.files / "Only read").iterdir()}
    assert {b"mine", b"changed"} <= kept, (kept, b.tail())
    print("        " + "\n        ".join(l for l in b.tail(12).splitlines() if "Only read" in l))
    (b.files / "Only read/mine.txt").unlink()
    shutil.rmtree(b.files / "Only read")
    b.sync("--force")
    assert BEN.online("Only read") == {"Only read/a.txt": b"ben's"}, b.tail()

    step("a storage elsewhere: only when it's ticked, and never emptied here because it's away")
    ANNA.ask("DELETE", "Outside/Odd")
    assert ANNA.ask("MKCOL", "Outside/Odd")[0] == 201 and ANNA.ask("PUT", "Outside/Odd/o.txt", b"o")[0] == 201
    c = computer("all", ANNA, skip_dir="Try|Back*|Newer*|Two|Tm|Tq*|Team")
    c.sync()
    assert not any(p.startswith("Outside") for p in c.here()), c.tail()
    d = computer("outside", ANNA, "Outside")
    d.sync()
    assert d.here().get("Outside/Odd/o.txt") == b"o", d.tail()
    inside("mv /srv/outside /srv/away")
    d.sync(code=None)
    assert d.here().get("Outside/Odd/o.txt") == b"o", d.tail()
    inside("rm -rf /srv/outside; mkdir /srv/outside; chown www-data /srv/outside")
    occ("files:scan", "--path=/anna/files/Outside", ok=False)
    d.sync(code=None)
    assert d.here().get("Outside/Odd/o.txt") == b"o", "an empty one in its place: " + d.tail()
    inside("rm -rf /srv/outside; mv /srv/away /srv/outside")
    occ("files:scan", "--path=/anna/files/Outside", ok=False)
    d.write("Outside/Odd/p.txt", "p")
    d.sync()
    assert ANNA.online("Outside/Odd") == {"Outside/Odd/o.txt": b"o", "Outside/Odd/p.txt": b"p"}, d.tail()

    step("a full account: what fits goes, what comes comes")
    BEN.ask("DELETE", "Full")
    assert BEN.ask("MKCOL", "Full")[0] == 201 and BEN.ask("PUT", "Full/there.txt", b"there")[0] == 201
    occ("user:setting", "ben", "files", "quota", "20 MB")
    try:
        f = computer("full", BEN, "Full")
        f.write("Full/big.bin", os.urandom(30 << 20))
        f.write("Full/small.txt", "small")
        f.sync(code=None)
        assert BEN.online("Full") == {"Full/there.txt": b"there", "Full/small.txt": b"small"}, f.tail()
        assert "Full/there.txt" in f.here() and "Full/big.bin" in f.here(), f.tail()
        print("        " + "\n        ".join(l for l in f.tail(12).splitlines() if "big.bin" in l))
    finally:
        occ("user:setting", "ben", "files", "quota", "none")
    f.sync()
    assert "Full/big.bin" in BEN.online("Full"), f.tail()

    step("no recycle bin and no versions: what's deleted goes into a folder there")
    occ("app:disable", "files_trashbin")
    occ("app:disable", "files_versions")
    try:
        g = computer("nobin", BEN, "Full")
        g.sync()
        g.write("Full/small.txt", "smaller")
        (g.files / "Full/there.txt").unlink()
        g.sync()
        assert sorted(BEN.online("Full")) == ["Full/big.bin", "Full/small.txt"], g.tail()
        old = BEN.online("Deleted (DriveDeck)")
        assert b"there" in old.values(), old
        g.sync()
        assert not (g.files / "Deleted (DriveDeck)").exists()
    finally:
        occ("app:enable", "files_versions")
        occ("app:enable", "files_trashbin")

    step("maintenance: it waits")
    occ("maintenance:mode", "--on")
    try:
        g.write("Full/new.txt", "new")
        p = g.start("--monitor")
        time.sleep(15)
        assert p.poll() is None, g.tail()
    finally:
        occ("maintenance:mode", "--off")
    end = time.time() + 90
    while "Full/new.txt" not in BEN.online("Full"):
        assert time.time() < end and p.poll() is None, g.tail()
        time.sleep(1)
    p.terminate()
    assert p.wait(30) == 0
    step("all as it should be")
finally:
    if "--keep" not in sys.argv:
        shutil.rmtree(DIR, ignore_errors=True)
