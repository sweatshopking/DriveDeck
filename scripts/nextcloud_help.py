"""What the scripts that try the sync program against throwaway Nextclouds share."""
import base64, http.client, json, os, random, socket, subprocess, time, unicodedata
import xml.etree.ElementTree as E
from urllib.parse import quote, unquote, urlparse


# A server that's only on a made-up Tailscale: the socket file of a tailnet/ program that's signed in there.
TAILNET = os.environ.get("NEXTCLOUD_TAILNET")


class Through(http.client.HTTPConnection):
    """A connection made by that program, when there is one."""

    def connect(self):
        if not TAILNET:
            return super().connect()
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(self.timeout)
        self.sock.connect(TAILNET)
        self.sock.sendall(f"CONNECT {self.host} {self.port}\n".encode())
        said = b""
        while not said.endswith(b"\n") and (c := self.sock.recv(1)):
            said += c
        assert said == b"OK\n", said


class Server:
    def __init__(self, base, user="anna"):
        self.base, self.user, self.word = base.rstrip("/"), user, f"made-up-{user}"
        self.key = "Basic " + base64.b64encode(f"{user}:{self.word}".encode()).decode()

    def ask(self, how, path, body=None, **head):
        u = urlparse(self.base)
        c = Through(u.netloc, timeout=60)
        head = {k.replace("_", "-"): v for k, v in head.items()} | {"Authorization": self.key}
        c.request(how, f"{u.path}/remote.php/dav/files/{self.user}/{quote(path)}", body, head)
        r = c.getresponse()
        return r.status, r.read()

    def online(self, top):
        """All files below, with their content."""
        out, todo = {}, [top]
        while todo:
            at = todo.pop()
            s, b = self.ask("PROPFIND", at, Depth="1")
            assert s == 207, (s, b[:300])
            for r in E.fromstring(b).findall("{DAV:}response"):
                p = unquote(r.find("{DAV:}href").text).split(f"/files/{self.user}/", 1)[1]
                if p.strip("/") == at.strip("/"):
                    continue
                if p.endswith("/"):
                    todo.append(p.strip("/"))
                else:
                    out[p] = self.ask("GET", p)[1]
        return out


class Computer:
    """One account on one computer. `beside`: another one, for another account in the same folder."""

    def __init__(self, engine, server, home, scope=None, beside=None, **config):
        self.engine, self.home = engine, beside.home if beside else home
        self.files = self.home / "files"
        id = f"nextcloud:{server.user}@{server.base.split('://')[1]}"
        h = 0xCBF29CE484222325
        for b in id.encode():
            h = (h ^ b) * 0x100000001B3 % 2**64
        self.conf = self.home / "config/drivedeck/nextcloud" / f"{quote(id, safe='-_.~')[:80]}-{h:016x}"
        self.conf.mkdir(parents=True)
        self.files.mkdir(exist_ok=True)
        (self.conf / "account.json").write_text(json.dumps({"server": server.base, "login": server.user, "user": server.user,
            "name": "Anna", "certificate": None, "tailscale": bool(TAILNET), "password": server.word}))
        self.set(scope, **config)
        self.out = self.conf / "log"
        self.log = open(self.out, "ab")

    def set(self, scope=None, **config):
        (self.conf / "config").write_text("".join(f'{k} = "{v}"\n' for k, v in ({"sync_dir": self.files} | config).items()))
        if scope:
            (self.conf / "sync_list").write_text("\n".join(scope) + "\n")

    def start(self, *args):
        env = os.environ | {"XDG_CONFIG_HOME": str(self.home / "config"), "XDG_DATA_HOME": str(self.home / "data"), "HOME": str(self.home)}
        return subprocess.Popen([self.engine, *args, "--confdir", str(self.conf)], stdout=self.log, stderr=self.log, env=env)

    def sync(self, *args, code=0):
        r = self.start("--sync", *args).wait(300)
        assert code is None or r == code, f"it ended with {r}:\n" + self.tail()

    def tail(self, n=40):
        return "\n".join(self.out.read_text().splitlines()[-n:])

    def here(self):
        return {unicodedata.normalize("NFC", str(p.relative_to(self.files))): p.read_bytes() for p in self.files.rglob("*")
            if p.is_file() and "-safeBackup-" not in p.name}

    def write(self, path, text):
        p = self.files / path
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(text if isinstance(text, bytes) else text.encode())
        os.utime(p, (time.time() - 60,) * 2)

    def edit(self, top, rnd):
        """Something that a person might do."""
        all = [p for p in (self.files / top).rglob("*") if p.is_file() and p.name[0] != "."] + [None]
        p, name = rnd.choice(all), f"{top}/{rnd.choice('xyz')}/{rnd.choice('uvw')}{rnd.randrange(9)}.txt"
        k = rnd.randrange(5)
        try:
            if k == 0 and p:
                p.unlink()
            elif k == 1 and p and not (self.files / name).exists():
                (self.files / name).parent.mkdir(exist_ok=True)
                p.rename(self.files / name)
            elif k == 2 and p:
                p.write_text(f"edited {rnd.random()}")
            else:
                self.write(name, f"{rnd.random()}")
        except FileNotFoundError:
            pass  # (synced away meanwhile)


def until(what, why, limit=90):
    end = time.time() + limit
    while not what():
        assert time.time() < end, why()
        time.sleep(0.3)


T0 = time.time()


def step(what):
    print(f"{time.time() - T0:6.1f}  {what}", flush=True)
