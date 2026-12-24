# drivedeck-tailnet

DriveDeck's own way to a Nextcloud that's only on Tailscale. It joins the person's Tailscale as a device of its own,
without root and without a network device, so the rest of the computer doesn't join. DriveDeck and DriveDeck Photos
share one of it: whoever needs it first starts it, and it ends when nobody has needed it for 10 minutes.

`build.sh <program> [<licences>]` builds it, with Go. `../crates/drivedeck-core/src/tailnet.rs` is its other end.

## What it's asked

It answers at a socket file that only the person can open. One line for each connection:

| Line | Answer |
|---|---|
| `CONNECT host port` | `OK`, and from then on it's the connection to there. Or `NO word reason` |
| `STATUS` | one line of JSON: `protocol`, `state` ("connected" or a word), `page` (to sign in on), `device`, `person`, `expires` |
| `SIGNIN` | starts signing in, and answers like `STATUS` |
| `SIGNOUT` | takes the device off the person's list: `OK` or `NO` |
| `BROWSER` | `OK port`: a SOCKS5 entrance on this computer, for this person's programs, until the caller hangs up |

Words: `signin`, `approve`, `offline`, `unknown`, `refused`, `away`, `failed`. Both apps may be of another age than the
helper that's running, so nothing here may change its meaning.
