# Pulse Remote

Self-hosted monitoring and remote control for your own laptops.

```
browser ── HTTP/WS ──> pulse-hub (your main machine) <── WS ── pulse-agent (each laptop)
```

Agents only connect outward, so the laptops need no open ports.

| Folder | What it is |
| --- | --- |
| `hub/` | `pulse-hub`: Axum, WebSocket relay, SQLite. Serves the dashboard. |
| `agent/` | `pulse-agent`: telemetry, screen capture, input, terminal. |
| `dashboard/` | Vite, React, Tailwind and xterm.js. Built into the hub binary. |

## Install

macOS and Linux:

```bash
curl -fsSL https://raw.githubusercontent.com/DEMON-dev911/pulse-remote/main/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/DEMON-dev911/pulse-remote/main/install.ps1 | iex
```

This installs `pulse-agent` and `pulse-hub` from the latest [release](https://github.com/DEMON-dev911/pulse-remote/releases), after checking the SHA-256 checksum. The same command upgrades (run `pulse-agent stop` first, then `start`). Linux builds need glibc 2.39 or newer (Ubuntu 24.04 or similar).

From source, with [Rust](https://rustup.rs) 1.89+ and Node.js 22+:

```bash
git clone https://github.com/DEMON-dev911/pulse-remote && cd pulse-remote
npm ci && npm run build -w dashboard
cargo install --path hub --locked && cargo install --path agent --locked
```

## Run it in the background

After pairing, quit the foreground agent with `q`, then:

```bash
pulse-agent start
```

It now runs as a launchd agent (macOS), a `systemd --user` service (Linux) or a logon task (Windows), and starts again at login. `pulse-agent stop` stops it until the next login or `start`. `pulse-agent uninstall` removes the service and this laptop's credentials.

While anyone views the screen, controls it or has a terminal open, the laptop shows an indicator with a **Disconnect** button: a menu bar item (macOS), a tray icon (Windows) or a small window (Linux, needs `zenity`). Disconnect is the kill switch: run `pulse-agent resume` to allow sessions again.

Every connection, view, control change and kill is also written to `~/.pulse-remote/agent/audit.log`.

## Test on one machine first (loopback)

1. Start the hub. It prints the dashboard URL, and the password the first time only.
   ```bash
   pulse-hub start
   ```
2. In a second terminal, create a one-time pairing code (valid 10 minutes).
   ```bash
   pulse-hub token new
   ```
3. In the same terminal, pair and run the agent.
   ```bash
   pulse-agent pair --hub ws://127.0.0.1:8080 --token <CODE>
   ```
4. Open http://127.0.0.1:8080 and sign in. You should see one online card.
5. **Open terminal**, run `whoami`, and check that the agent logs `OPENED A TERMINAL`.
6. **Connect screen**. You will see your own screen, including the dashboard itself.
7. Click **Allow control**, click on an empty part of the remote desktop, and check that the pointer follows and the agent logs `sending input`. Without the Accessibility permission the dashboard says so instead.
8. Press `k` in the agent terminal. The dashboard must report that the session was revoked. Press `r` to allow sessions again.

Be careful with **Allow control** on loopback: it drives the mouse and keyboard you are using.

## Then add a second laptop (Tailscale or LAN)

On the hub machine, listen on its private address instead of loopback:

```bash
pulse-hub start --bind "$(tailscale ip -4)"
```

On the other laptop:

```bash
pulse-agent pair --hub ws://<HOST_IP>:8080 --token <CODE>
```

Open the dashboard at `http://<HOST_IP>:8080`.

## Commands

| Command | What it does |
| --- | --- |
| `pulse-hub start [--bind IP] [--port 8080]` | Start the hub, print the dashboard URL and a pairing command |
| `pulse-hub token new` | Pairing code for a new laptop |
| `pulse-hub password` | New dashboard password (restart the hub to end existing logins) |
| `pulse-agent pair --hub URL --token CODE` | Pair, then run in this terminal |
| `pulse-agent run` | Run a paired agent in this terminal |
| `pulse-agent start` / `stop` | Start the background service / stop it |
| `pulse-agent uninstall` | Remove the service and credentials, keep the audit log |
| `pulse-agent status` | Running state and active sessions |
| `pulse-agent disconnect` / `resume` | Kill switch / allow sessions again |
| `pulse-agent permissions` | Check OS permissions |

In a foreground agent: `k` kills all sessions, `r` allows them again, `q` quits.

## Permissions

- **macOS:** enable **Screen Recording** and **Accessibility** in System Settings > Privacy & Security for the app that launches `pulse-agent`, then restart it. In the foreground that app is your terminal; the background service is `pulse-agent` itself, so allow that too (and again after an upgrade, because the builds are not signed by Apple). Without them the terminal view still works.
- **Linux:** X11 is supported. On Wayland, capture may prompt or fail and input only reaches XWayland apps; use an Xorg session.
- **Windows:** no prompt. Input cannot reach administrator windows, UAC prompts or the lock screen unless the agent is elevated.

## Security

- Anyone who can sign in to the dashboard gets a **full shell** on every online laptop. Treat the password like an SSH key.
- `ws://` and `http://` are **not encrypted**. Tailscale encrypts the link. On a plain LAN, others could read the password and screen. To use TLS, put the hub behind a TLS proxy (for example `tailscale serve`) and pair with `wss://`.
- The hub binds to `127.0.0.1` by default and refuses public or wildcard addresses without `--allow-public`.
- Pairing codes are single use and expire. Device tokens and the password are stored hashed. The agent's token sits in an owner-only file.
- View only is the default. The agent, not the browser, drops input until Control Mode is on.
- Control Mode does not limit the terminal: an open terminal can always run commands.
- Removing a laptop in the dashboard revokes its token.
- The agent refuses `ws://` to a public host unless you pair with `--insecure`.
- The kill switch stays on across restarts. It also kills what was started from the remote terminal, but a program that deliberately detaches itself can survive.
- Signing out, or a login expiring after 12 hours, closes its open sessions.

Data lives in `~/.pulse-remote/` (`PULSE_HUB_DIR` and `PULSE_AGENT_DIR` override it).

## Limits

- Primary display only, sent as full JPEG frames. The frame rate you pick is an upper limit; large resolutions may not reach it.
- No audio, clipboard sync or file transfer.
- On Linux with several monitors, pointer positions assume the primary one starts at the top left of the desktop.
- Some shortcuts (such as closing a tab) are taken by your browser before the remote machine sees them.

## Development

```bash
npm install
npm test          # Rust unit tests, a release build and the loopback end-to-end check
npm run dev -w dashboard   # hot reload, proxied to a hub on 127.0.0.1:8080
```
