#!/usr/bin/env python3
"""A Nextcloud that's only on a made-up Tailscale (scripts/tailnet-net.sh), and the sync program on a computer that
isn't in it: everything that can go wrong on the way, while both sides change. Nothing may be lost, and nothing
may be deleted that nobody deleted.

    scripts/tailnet-net.sh start
    scripts/tailnet-try.py <folder with the programs engine and drivedeck-tailnet> [step ...]
"""
import json, os, random, shutil, subprocess, sys, tempfile, time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import nextcloud_help as help
from nextcloud_help import Server, step, until

BIN, PC, WAN, ADDRESS = Path(sys.argv[1]).resolve(), "ddt-computer", "ddt-wan", "172.30.0.4"
WORK = Path("/tmp/ddt-work")
TOP = "Tail"


def run(*a, check=True, **k):
    r = subprocess.run([str(x) for x in a], capture_output=True, text=True, **k)
    assert not check or r.returncode == 0, (a, r.stdout, r.stderr)
    return r.stdout.strip()


def pc(*a, **k):
    return run("docker", "exec", PC, *a, **k)


def headscale(*a):
    return run("docker", "exec", "ddt-control", "headscale", *a)


def root(*a):
    """As root in the computer's network: what a person there can't do."""
    return run("docker", "run", "--rm", "--network", f"container:{PC}", "--cap-add", "NET_ADMIN",
               "tailscale/tailscale:latest", *a)


class Straight(Server):
    """The server asked from beside, whatever Tailscale does. (Only this machine may.)"""

    def ask(self, how, path, body=None, **head):
        self.base = "http://172.30.0.3"
        try:
            return super().ask(how, path, body, Host="cloud", **head)
        finally:
            self.base = "http://cloud"


SERVER = Straight("http://cloud")
ENV = {"XDG_CONFIG_HOME": "/work/a/config", "XDG_DATA_HOME": "/work/a/data", "HOME": "/work/a", "XDG_RUNTIME_DIR": "/run/ddt",
       "DRIVEDECK_TAILNET": "/bin-dd/drivedeck-tailnet", "DRIVEDECK_TAILNET_CONTROL": "https://hs.test", "SSL_CERT_FILE": "/ca.crt"}
SOCKET = "/run/ddt/drivedeck/tailnet.sock"


def say(line):
    """What the helper says to one line."""
    code = f"import socket;c=socket.socket(socket.AF_UNIX);c.settimeout(40);c.connect({SOCKET!r});c.sendall(b'{line}\\n');print(c.makefile().readline())"
    return pc("python3", "-c", code, check=False)


def state():
    try:
        return json.loads(say("STATUS"))
    except ValueError:
        return {"state": "not there"}


def sign_in():
    """What the person does on Tailscale's page."""
    s = json.loads(say("SIGNIN"))
    if s["state"] != "connected":
        assert s.get("page"), s
        headscale("auth", "register", "--user", "josie", "--auth-id", s["page"].rsplit("/", 1)[1])
    until(lambda: state()["state"] == "connected", lambda: str(state()), 20)


class Computer(help.Computer):
    def start(self, *args):
        env = [x for k, v in ENV.items() for x in ("-e", f"{k}={v}")]
        conf = str(self.conf).replace(str(WORK), "/work")
        return subprocess.Popen(["docker", "exec", *env, PC, "/bin-dd/engine", *args, "--confdir", conf], stdout=self.log, stderr=self.log)


def helper(sig):
    pc("pkill", f"-{sig}", "-x", "drivedeck-tailn", check=False)


def an_hour_later():
    """The server keeps a file locked for up to an hour when its upload was cut off (with or without Tailscale), and
    the sync program leaves it alone until then. That's not what's tried here."""
    time.sleep(5)
    run("docker", "exec", "-u", "www-data", "ddt-server", "php", "-r",
        "$d=new PDO('sqlite:/var/www/html/data/nc.db');$d->exec('delete from oc_file_locks');")


run("docker", "exec", PC, "sh", "-c", "pkill -x engine; pkill -9 -x drivedeck-tailn; rm -rf /work/a", check=False)
help.TAILNET = None
an_hour_later()
SERVER.ask("DELETE", TOP)
assert SERVER.ask("MKCOL", TOP)[0] == 201
a = Computer.__new__(Computer)
Computer.__init__(a, "", SERVER, WORK / "a", [f"/{TOP}/"], sync_dir="/work/a/files", monitor_interval="10")
f = a.conf / "account.json"
f.write_text(json.dumps(json.loads(f.read_text()) | {"tailscale": True}))
rnd = random.Random(int(os.environ.get("SEED", "3")))
want, count = {}, 0


def both(n=6, size=2000):
    """New files and edits on both sides. What must be there at the end is kept in `want`."""
    global count
    for _ in range(n):
        count += 1
        name, data = f"{TOP}/{rnd.choice('abc')}/{count}.bin", rnd.randbytes(rnd.randrange(1, size))
        if rnd.random() < 0.5:
            a.write(name, data)
        else:
            SERVER.ask("MKCOL", os.path.dirname(name))
            assert SERVER.ask("PUT", name, data)[0] in (201, 204)
        want[name] = data


def settled(why, limit=120):
    # (after trouble the sync program waits longer each time, up to 5 minutes, or until something changes here)
    since = nudged = time.time()

    def same():
        nonlocal nudged
        global count
        if a.here() == want and SERVER.online(TOP) == want:
            return True
        if time.time() - nudged > 12:
            nudged, count = time.time(), count + 1
            want[f"{TOP}/a/{count}.txt"] = b"someone goes on working"
            a.write(f"{TOP}/a/{count}.txt", b"someone goes on working")
        time.sleep(1)

    until(same, lambda: f"{why}: here {len(a.here())}, there {len(SERVER.online(TOP))}, wanted {len(want)}\n{a.tail()}", limit)
    print(f"          {why}: all {len(want)} files on both sides {time.time() - since:.0f} s later", flush=True)


only = sys.argv[2:]


def wanted(name, what):
    if not only or name in only:
        step(f"{name}: {what}")
        return True


both(10)
step("before anyone signed in to Tailscale: it says that it can't get there, and touches nothing")
here = a.here()
r = a.start("--sync").wait(60)
assert r != 0 and a.here() == here, (r, a.tail())
print("          it ended with", r, "and said:", a.tail(2).replace("\n", " | "))
assert state()["state"] == "signin", state()
sign_in()
helper("KILL")
t = time.time()
engine = a.start("--monitor")
settled("the engine started the helper by itself")

if wanted("kill", "the helper is killed again and again, in the middle of transfers"):
    for n in range(8):
        both(4, 6 << 20)
        time.sleep(0.3 + rnd.random() * 2)
        helper("KILL")
    an_hour_later()
    settled("after 8 kills")

if wanted("sleep", "the helper stands still for 25 s, then the whole computer for 90 s"):
    both(4, 6 << 20)
    time.sleep(0.5)
    helper("STOP"); time.sleep(25); both(3); helper("CONT")
    an_hour_later()
    settled("after 25 s")
    both(3, 6 << 20)
    run("docker", "pause", PC); time.sleep(90); run("docker", "unpause", PC)
    an_hour_later()
    settled("after 90 s")

if wanted("network", "no network for 45 s, then another address"):
    both(4, 6 << 20)
    time.sleep(0.5)
    run("docker", "network", "disconnect", WAN, PC)
    both(5)
    time.sleep(45)
    assert all(a.here().get(k) == v for k, v in want.items() if (a.files / k).exists())
    run("docker", "network", "connect", "--ip", "172.30.0.44", WAN, PC)
    an_hour_later()
    settled("after 45 s, with another address", 180)

if wanted("relay", "only relays: nothing goes straight to the server"):
    root("iptables", "-I", "OUTPUT", "-p", "udp", "-d", "172.30.0.3", "-j", "DROP")
    root("iptables", "-I", "INPUT", "-p", "udp", "-s", "172.30.0.3", "-j", "DROP")
    helper("KILL")
    both(12, 12 << 20)
    settled("over the relay")
    name = state()["device"].split(".")[0]
    print("         ", run("docker", "exec", "ddt-server-way", "tailscale", "ping", "--c", "2", "--timeout", "3s", name, check=False).splitlines()[0])
    root("iptables", "-F", "OUTPUT"); root("iptables", "-F", "INPUT")


def device():
    name = state()["device"].split(".")[0]
    all = json.loads(headscale("nodes", "list", "-o", "json"))
    return str(next(n["id"] for n in all if n["given_name"] == name))


if wanted("expired", "the sign-in to Tailscale ran out"):
    headscale("nodes", "expire", "-i", device())
    both(8)
    until(lambda: state()["state"] == "signin", lambda: str(state()), 60)
    time.sleep(25)
    assert engine.poll() is None, a.tail()
    print("          the engine says:", a.tail(2).replace("\n", " | "))
    sign_in()
    settled("signed in again")

if wanted("removed", "the device was taken off Tailscale's list"):
    headscale("nodes", "delete", "-i", device(), "--force")
    both(8)
    time.sleep(5)
    print("          state:", state()["state"], flush=True)
    until(lambda: state()["state"] == "signin", lambda: str(state()), 90)
    sign_in()
    settled("signed in again")

if wanted("serveraway", "the server itself goes away and comes back"):
    run("docker", "pause", "ddt-server-way"); time.sleep(30)
    for n in range(3):
        count += 1; k = f"{TOP}/a/{count}.bin"; want[k] = b"x" * n; a.write(k, want[k])
    run("docker", "unpause", "ddt-server-way")
    settled("it's back")

engine.terminate()
pc("pkill", "-TERM", "-x", "engine", check=False)
bad = [l for l in a.out.read_text().splitlines() if "elet" in l]
assert not bad, bad[:5]
copies = [p for p in a.files.rglob("*") if "safeBackup" in p.name]
step(f"all as it should be: {len(want)} files, nothing was deleted, {len(copies)} needless copies")
