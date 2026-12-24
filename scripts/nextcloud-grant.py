#!/usr/bin/env python3
"""Signs in on a test server's page as a person would in the browser (for the tests: a stand-in for xdg-open).

nextcloud-grant.py <the page to sign in on>, with NEXTCLOUD_USER and NEXTCLOUD_PASSWORD; made-up accounts only.
"""
import base64, http.cookiejar, json, os, re, sys, urllib.parse, urllib.request

page = sys.argv[1]
assert re.match(r"http://(127\.0\.0\.1|localhost)[:/]", page), "only a test server"
top = page[: page.index("/index.php")] if "/index.php" in page else page[: page.index("/login")]
user, password = os.environ["NEXTCLOUD_USER"], os.environ["NEXTCLOUD_PASSWORD"]
opener = urllib.request.build_opener(
    urllib.request.ProxyHandler({}), urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar())
)


def get(url, form=None):
    ask = urllib.request.Request(url, headers={"OCS-APIRequest": "true", "Origin": re.match(r"https?://[^/]+", top)[0]})
    data = urllib.parse.urlencode(form).encode() if form is not None else None
    with opener.open(ask, data) as r:
        return r.read().decode()


def token(html):
    return re.search(r'data-requesttoken="([^"]+)"', html)[1]


def state(html, name):
    v = re.search(rf'id="initial-state-core-{name}" value="([^"]+)"', html)
    return json.loads(base64.b64decode(v[1]))


first = get(page)
login = get(f"{top}/index.php/login")
get(f"{top}/index.php/login", {"user": user, "password": password, "requesttoken": token(login)})
flow = get(page)
auth = state(flow, "loginFlowAuth")
ask = get(auth["loginRedirectUrl"])
key = state(ask, "loginFlowGrant")["stateToken"]
get(f"{top}/index.php/login/v2/grant", {"stateToken": key, "requesttoken": token(ask)})
print("granted")
