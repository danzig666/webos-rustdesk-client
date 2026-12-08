# RustCouch

**A community RustDesk-compatible remote desktop client for LG webOS TVs (webOS 5.x and newer).**
Control your Windows, Linux or macOS computer, running the normal unmodified RustDesk app, from the
sofa with the Magic Remote, a regular remote, or a USB/Bluetooth mouse and keyboard.

<img src="packaging/webos/icon_512.png" width="96" alt="RustCouch icon">

> **Status:** tested on an **LG C3** with a Windows RustDesk host: connecting, Magic Remote, remote
> buttons, hardware video, keyboard shrink and zoom work. Other models, webOS versions and Developer
> Mode installs still need reports: see [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md) and
> [docs/NONROOT_CHECKLIST.md](docs/NONROOT_CHECKLIST.md).

Not affiliated with or endorsed by RustDesk or LG. Formerly called "RemoteDesk TV" (same app,
same app ID: updates and saved settings carry over).

## Install and update with the Homebrew Channel

RustCouch has its own [webOS Homebrew Channel](https://github.com/webosbrew/webos-homebrew-channel)
catalog, updated automatically with every release. Other installers that read Homebrew Channel
repositories, such as [Glasshouse](https://github.com/rorygallagher2024/glasshouse), can use it too:

```
https://raw.githubusercontent.com/danzig666/webos-rustdesk-client/homebrew-repo/apps.json
```

1. In the Homebrew Channel: **Settings → Add repository**, enter the URL above.
2. **RustCouch** appears in the app list: open it and choose **Install**.
3. Updates install from inside the app: when a new version is out, RustCouch asks once
   (**Update to …**, with the changelog of every version since yours) and keeps an **Update … available** button on Home; **Install now** hands the
   package to the Homebrew Channel, which downloads it, checks its SHA-256 and installs it
   (RustCouch closes meanwhile; open it again). Settings → **Check for updates now** checks on
   demand. Without the Homebrew Channel, the catalog's **Update** button there still works.

Already installed from an `.ipk`? **Settings → Add the RustCouch catalog to the Homebrew Channel**
opens the Homebrew Channel with the URL filled in. Other ways to install (Dev Manager, SSH,
Developer Mode with `ares-install`) are in [Install](#install) below.

## Screenshots

| | |
|---|---|
| ![Home screen with a recent computer](docs/screenshots/home.png) | ![Session with the toolbar open](docs/screenshots/session-toolbar.png) |
| Home: connect by ID or address, favourites, recent computers | Session toolbar (Back): keyboard, monitor, mouse/arrows, view, keys, quality |
| ![On-screen keyboard during a session](docs/screenshots/session-keyboard.png) | ![View menu](docs/screenshots/view-menu.png) |
| On-screen keyboard (Blue) with the picture shrunk above it | View menu: fit, 1:1, zoom (also with hardware decoding) |

Captured from the desktop build of the app connected to a stock RustDesk 1.5.0 host; on the TV
the screens look the same.

## Features

* Connect by RustDesk **ID** through the public server or your **self-hosted** server, or by
  **direct IP**. Each server is a profile with its own sign-in, favourites and history; the
  **Server** button on Home switches between them without signing in again.
* `ID@public` reaches a computer through the public server from any profile, and an ID your own
  server does not know is tried on the public server automatically (`ID@host?key=…` works too).
* Account sign-in on the public server (Google/GitHub/Microsoft via a QR code) and on RustDesk Pro
  servers (user name and password, or your server's OIDC sign-ins); the API server is found
  automatically, including servers behind an HTTPS reverse proxy.
* Computer password login (remembered by default, with a "Show password" option), 2FA with
  **Trust this TV** (the computer skips the code next time), remote approval. **Type on phone**: long passwords can be typed or pasted on your phone via a QR code
  (one-time page on your home network).
* **Hardware video decoding** (H.264, H.265, VP9, AV1) through the TV's Starfish media pipeline, so
  the picture can still be shrunk and zoomed; NDL DirectMedia and software VP9/VP8 as fallbacks.
  Remote **audio** with mute.
* TV-first controls: Magic Remote pointing; **Red** right click, **Green** next monitor,
  **Yellow** mouse/arrow mode, **Blue** keyboard, **Back** toolbar; number buttons **1, 2, 3…**
  jump straight to that monitor on multi-monitor computers. Everything is also reachable without
  colour buttons.
* Full **on-screen keyboard**: US English and **Hungarian** layouts, Ctrl/Alt/AltGr/Shift/Win
  (once or locked), F1–F12, navigation keys, numpad, per-computer shortcut row, Ctrl+Alt+Del.
* **USB/Bluetooth keyboards, captured from the TV**: during a session every key reaches the
  computer, including F2, F11, F12 and Esc that webOS normally keeps for itself; shortcuts with held
  modifiers (Alt+Tab, Win+E, Ctrl+C, Shift+arrows) and key repeat work. **Ctrl+Alt+Shift+Space**
  opens the toolbar from the keyboard; the Magic Remote (Back opens the toolbar) is unaffected.
* **USB/Bluetooth mice, captured from the TV**: the mouse moves only the computer's cursor, the
  TV's large pointer is hidden while you use it (it returns when you move the Magic Remote), with
  adjustable speed and Windows-style acceleration (Settings → Mouse speed / Mouse acceleration).
* **Picture quality** per computer: Low, Balanced, Best, and **Very high** 250% / 500% / 1000%
  (about 10 / 20 / 40 Mbit/s at 1080p, like the official client's custom quality; on your own
  server or a direct connection, capped at 100% through the public relay); 30, **60 (default)** or
  120 fps (experimental), and **Smooth motion**, an adaptive buffer that evens out Wi-Fi frame
  timing for steadier motion (about one frame of delay; on by default).
  Verified: 500% at 4K over Wi-Fi on an LG C3, no dropped frames.
* Fit / 1:1 / zoom views with smooth animation, keyboard shrink or overlay that keeps the clicked
  text field in view, monitor picker, lock-on-disconnect.
* Leaving the app disconnects by default (one-press Reconnect on return); optional
  keep-connected; 30-second automatic reconnect after unexpected drops.
* **Online status** (green/grey dot) in Favorites, Recent, Address book and Nearby, from the ID
  server like in the official client.
* **Nearby**: finds the RustDesk computers on your home network, and **Wake-on-LAN** wakes them.
* **Public server sign-in** with Google, GitHub or Microsoft via a QR code on your phone (the public
  RustDesk server requires it); accounts and address book when your server provides them.
* Out of scope by design: file transfer, clipboard sync, chat, recording, terminal, tunnels,
  multiple sessions, incoming control of the TV.

## Known limitations

* **Keyboard and mouse capture** use the evdev grab that chiaki-lg uses for controllers. Verified
  on an LG C3 with a Logitech MX Keys Mini and a Bluetooth mouse; other TVs may refuse it.
  Settings → "Send all keyboard keys to the computer" / "Mouse moves only the computer's cursor"
  switch them off, and Settings → Diagnostics shows what is captured. Without capture, webOS keeps
  **F2, F11 and F12** for TV functions (use the on-screen keyboard's **More** page), Esc arrives as
  the remote's Back (sent as Esc for 10 s after you last typed), and the TV pointer follows the
  mouse.
* Tested on one TV model so far (LG C3); reports from other models are welcome.

## Self-hosted server

Settings → Server profiles → **+ Add self-hosted server** (or the **Server** button on Home →
Manage servers…):

| Field | Enter |
|---|---|
| ID server | your server's host name, e.g. `rustdesk.example.com` (port 21116 is the default) |
| Relay server | empty, unless the relay runs on another host or port |
| API server | empty to detect it, or e.g. `https://rustdesk.example.com` (Pro behind a reverse proxy) or `http://rustdesk.example.com:21114` |
| Key | the server's public key (`id_ed25519.pub`, or Settings → Network in the RustDesk desktop app) |

With the API server left empty, RustCouch tries both `https://host` and `http://host:21114` when
you open Account & address book, and remembers the one that answers.

## Install

Download the `.ipk` from [Releases](https://github.com/danzig666/webos-rustdesk-client/releases), then:

* Rooted TV / Homebrew Channel: [docs/INSTALL_ROOTED.md](docs/INSTALL_ROOTED.md)
* Developer Mode (non-rooted): [docs/INSTALL_DEVMODE.md](docs/INSTALL_DEVMODE.md)
* Windows helpers: [tools/](tools/) (`Install-RustCouch.ps1`, `Get-RustCouchLogs.ps1`, `Test-RustCouch.ps1`)

Then read the [user guide](docs/USER_GUIDE.md).

## How it works

Rust, three crates on top of RustDesk 1.5.5's own `hbb_common` and `base` libraries (pinned
submodule, unmodified):

* `rdtv-core`: rendezvous, hole punch/relay, key exchange, login and session loop, ported from
  upstream's client; profiles, storage, input messages, reconnect policy, account API.
* `rdtv-media`: NDL hardware decoding (`dlopen`), libvpx, libopus, decode pipeline.
* `rdtv-app`: native SDL2 TV interface (webosbrew SDL-webOS), on-screen keyboard, session view.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [docs/DECISIONS.md](docs/DECISIONS.md).

## Build

GitHub Actions builds, audits, smoke-tests and packages every push. Local builds:
[docs/BUILDING.md](docs/BUILDING.md).

## Documentation

| | |
|---|---|
| [USER_GUIDE](docs/USER_GUIDE.md) | buttons, keyboard, views, profiles, reconnect |
| [FEATURE_MATRIX](docs/FEATURE_MATRIX.md) | owner-approved scope and status of every feature |
| [COMPATIBILITY](docs/COMPATIBILITY.md) | what was tested where, known limitations, release gates |
| [TESTING](docs/TESTING.md) | automated and manual test report |
| [NONROOT_CHECKLIST](docs/NONROOT_CHECKLIST.md) | hardware verification checklist for testers |
| [DECISIONS](docs/DECISIONS.md) / [ARCHITECTURE](docs/ARCHITECTURE.md) | owner decisions, implementation defaults, design |
| [SOURCES](docs/SOURCES.md) | every reference used, with evidence status |
| [SECURITY](docs/SECURITY.md) | storage, trust and privacy behaviour |
| [LICENSING](docs/LICENSING.md) | licence and naming review |
| [UPSTREAM_UPDATE](docs/UPSTREAM_UPDATE.md) | moving to a newer RustDesk release |

## License

GNU AGPL-3.0 (see [LICENSE](LICENSE)). It includes code ported from RustDesk (AGPL-3.0).
Third-party notices: [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).
