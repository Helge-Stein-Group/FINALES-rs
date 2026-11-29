# The interface as an app, and where the server runs

There is one interface: the web interface the server carries with it. It
installs as an application on desktops and phones, and it can carry your
name, mark and colour. There is no separate client to keep in step with
the server: an installed app updates itself the next time it reaches the
server.

## What the browser needs

Browsers install a site as an app, and let a page record from the
microphone, only when the site is served over **HTTPS** (or from
`localhost`). finales-rs speaks plain HTTP, so put it behind a reverse
proxy that holds the certificate. With Caddy that is three lines:

```
finales.example.org {
    header Strict-Transport-Security "max-age=31536000"
    reverse_proxy 127.0.0.1:13371
}
```

The same with nginx (inside a `server` block that listens on 443 with
your certificate):

```
add_header Strict-Transport-Security "max-age=31536000" always;
location / {
    proxy_pass http://127.0.0.1:13371;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $remote_addr;
    proxy_set_header X-Forwarded-Proto https;
}
```

The `Strict-Transport-Security` line tells browsers never to fall back to
plain HTTP for this name. Start the server with `--trusted-proxy` behind
such a proxy: failed sign-ins are then counted per client address, as the
proxy reports it, instead of all under the proxy's own. Use that option
only when every request really comes through the proxy (the default, with
the server listening on `127.0.0.1`).

Anything that forwards HTTP works (Apache, Traefik, an institute's
gateway). A request body is up to 32 MB (larger files are sent in parts of
8 MB, see [Fast and large data](transport.md)), and clients hold one request open for up to
55 seconds at a time to learn of changes, so allow both and turn off
request and response buffering for `/api/v1/uploads` and
`/api/v1/attachments`.

Without HTTPS everything except these three things works: installing,
recording a voice memo inside the page (the device's own recorder is
offered instead), and starting without the network.

## Installing

| Where | How |
|---|---|
| Windows, macOS, Linux with Chrome or Edge | Open the site and press *Install* in the top bar (or the install symbol in the address bar). The app gets its own window and an entry in the Start menu, Launchpad or the applications menu. |
| macOS with Safari | *File*, *Add to Dock*. |
| Android with Chrome | Open the site, then *Install* in the top bar or *Add to Home screen* in the browser's menu. |
| iPhone, iPad | In Safari: *Share*, *Add to Home Screen*. |
| Firefox on a desktop | Firefox does not install sites. Use the site in a tab, or one of the browsers above. |

In headless Chrome the interface passes Chrome's own check for
installability and reads its manifest without complaints; that is what
`scripts/ui_smoke_labs.py` asks at its end. The install itself, and the
other browsers and systems in the table, were not tried.

An installed app

* opens in its own window, under the name and colour set under *Branding*;
* starts without the network. What it keeps for that are the files of the
  interface, never data;
* offers *Stay signed in (one day)* at sign-in, ticked by default when
  installed;
* has *Capture* and *Tasks* as shortcuts on its icon.

### On a lab network without HTTPS

It works, and it is not private. Over plain HTTP every password, every
sign-in token and all data cross the network readable by anyone who can
listen on it or sit in between: another computer on the same switch or
wireless network, a misconfigured or compromised device. A token read
this way gives its reader the account until it expires or its owner
signs out. "Only our lab network" is a reason to accept that for a trial
with accounts and data nobody would miss, not for instruments, results
or passwords that are used anywhere else.

The server therefore listens on its own computer only unless told
otherwise, and says so when it is told otherwise:

```
finales server start --ip 0.0.0.0      # every interface, with a warning
```

The better answer on a lab network is the same proxy as above. Without a
public name, Caddy issues certificates from an authority of its own
(`tls internal` in the site block) which the lab's computers are told to
trust once; an institute's own certificate authority does the same.

A window of its own without installing: start Chrome or Edge with the
address as an app, and make that a shortcut.

```
chrome --app=https://labserver
```

## Capture: photos, voice memos, notes

*Capture* is the screen for a phone in one hand. *Take photo* opens the
camera, *Record voice memo* the microphone, *Add files* anything else; a
note can go with them. Choose what it is about (one of your tasks, a
request for one of your labs, a running process) or nothing, and file it
later.

Without reception a capture is kept on the device, in the browser's own
database, and sent when the server answers again. The screen says how many
are waiting.

The same controls are under every task, request and process instance
(*Notes and files*), and a form can have a file field.
Whatever is attached is in the run's record and in its NOMAD export.

Files are served back so that nothing in them can run in the browser:
images, audio and video are shown in place, everything else is handed out
as a download.

## An Android app from the Play Store, or as an APK

An installed site is an app on the phone's home screen. If it has to be an
APK, to hand out through a store or a device management system, wrap the
site as a Trusted Web Activity. Nothing in finales-rs has to be rebuilt:

1. Serve the site over HTTPS.
2. Generate the wrapper from the site's manifest, with
   [Bubblewrap](https://github.com/GoogleChromeLabs/bubblewrap)
   (`bubblewrap init --manifest https://finales.example.org/manifest.webmanifest`,
   then `bubblewrap build`) or with PWABuilder.
3. Under *Admin*, *Branding*, *Android app*, enter the package name you
   chose and the SHA-256 fingerprint of the signing certificate. The
   server then answers `/.well-known/assetlinks.json`, which is what lets
   the app show the site without the browser's address bar.

This was not done here: it needs the Android SDK and a published address.
The server's part, the manifest and the asset links statement, is tested.

## Branding

*Admin*, *Branding*: the name (top bar, browser tab, installed app), a line
and a note for the sign-in page, an accent colour (the page tells you if it
is too light to read as text), and a mark. `PUT /api/v1/branding` does the
same. The app icon files are `ui/icons/*.png`; replace them and rebuild to
change the icon of the installed app (`scripts/make_icons.py` draws the
default ones).

## Running the server

One binary, `finales`, holds the server, the interface and the command
line. It can run as a container or as a service.

### As a container

An image for linux/amd64 and linux/arm64 is published with every change:

```
docker run -d --name finales -p 127.0.0.1:13371:13371 -v finales-data:/data \
    -e FINALES_ADMIN_PASSWORD=<at least 10 characters> \
    ghcr.io/helge-stein-group/finales-rs:0.1
```

`podman` takes the same arguments. On the first start with an empty
volume the container creates the administrator (`FINALES_ADMIN_USER`,
default `admin`) with that password and registers the capabilities of
FINALES2_schemas; later starts leave the data alone. Everything is kept
in the volume at `/data`. The server runs as an unprivileged user.

`-p 127.0.0.1:13371:13371` makes the server reachable from the same
computer only, which is where the reverse proxy runs. `-p 13371:13371`
would offer plain HTTP to the whole network; see above for what that
means.

A password in `-e` stays visible in `docker inspect`. To avoid that, put
it into a file and name the file instead: mount it and set
`FINALES_ADMIN_PASSWORD_FILE=/path/in/the/container`, or use a Compose
secret as `packaging/compose.yaml` does. Either way the password is used
once and is not passed on to the server.

Name a version (`:0.1`, `:0.1.0`) rather than `:latest` for a server
that people depend on, and move to a newer one deliberately. Images are
signed; `.github/workflows/container.yml` says how to check one.

| Tag | What it is |
|---|---|
| `latest` | the newest commit on `main` |
| `0.1.0`, `0.1` | a tagged version, once one is tagged |
| `sha-<commit>` | one particular commit |

`packaging/compose.yaml` is the same as a Compose file, with a read-only
root file system, no capabilities, and a proxy for TLS to switch on.

The command line is in the image: whatever follows the image name is
passed to `finales`. Commands that open the store themselves (`db …`,
`export …`) need the server stopped, as everywhere:

```
docker stop finales
docker run --rm -it -v finales-data:/data ghcr.io/helge-stein-group/finales-rs:0.1 db add user lena --usergroup lab
docker start finales
```

Users can also be added while it runs, under *Admin* in the interface.

To build the image yourself: `docker build -t finales-rs .`

### As a service

`packaging/` has service definitions:

* `packaging/finales.service` for systemd,
* `packaging/org.finales.server.plist` for launchd on macOS,
* `packaging/windows-service.md` for Windows.

`.github/workflows/release.yml` builds the binary for Linux, macOS and
Windows when a version tag is pushed. Only the Linux build was made and
run here. Two things to know for the others:

* On Windows the secret that signs the sign-in tokens is seeded through
  the standard library's randomness rather than read from the system's
  generator. For anything beyond trying it out, write a long random line
  of your own into `secret.key` in the data directory before the first
  start.
* The data directory holds everything: `snapshot.json`, `journal.jsonl`,
  `secret.key` and `blobs/`. Back it up as a whole, with the server
  stopped or from a file system snapshot.
* `secret.key` signs the sign-in tokens, and the store holds the password
  hashes: whoever can read the data directory or a backup of it can sign
  in as anyone. Keep both readable by the server's account only (the
  server creates the key that way and tightens it when it finds it
  open). To replace the key, stop the server, delete `secret.key` and
  start again: a new one is made and everyone signs in anew. The server
  refuses to start with a key it cannot read or that is too short rather
  than replacing it.
