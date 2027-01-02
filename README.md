# ![trans LEON express](docs/express.svg)

**Who’s working, on what, and how far did they get?**

Leon is a native Linux and macOS app for following coding agents. Each open
[Toimija](https://github.com/false-systems/toimija) session gets a railway line.
The task is on the left. The latest thing Leon saw is on the right.
Pick a stop to see the evidence.

[First run](#first-run) · [Linux setup](#linux-setup) · [Field guide](docs/guide.md) · [Offline reports](linux/README.md)

## Two trains at the platform

You’re looking out of a train window. The train next to you starts to move.
For a second you can’t tell which of you is leaving. Then you see the platform.

We had that feeling watching two terminals, both labelled **Codex**.
A test went red. A minute later it went green. Same test? Same agent?
Was it even the same piece of work?

Leon was an old friend by then. He’d always been there to take in events.
What he needed was a way to show us which ones belonged together.

The name is a nod to the **Trans Europ Express**, the trains that crossed
Europe from 1957, and to Kraftwerk’s *Trans-Europe Express* twenty years
later. We borrowed one idea from the railway map: **give each journey
its own line**.

## One stop back

![Leon showing Codex repairing profile loading. The selected Linux check failed, a retry passed, and review is still blocked.](docs/route.png)

*Fig. 01 / The native window, with a simulated session.*

Codex is fixing profile loading on two laptops. Click **Checks failed**:
`profile-import-on-linux` failed. The next check passed on the same commit.
But the last stop is **Review blocked**. That’s where to look next.

Click the agent to follow it again. The line can move while you’re reading
an earlier stop. **Ctrl+C** (**⌘C** on Mac) copies what you’re looking at.

## First run

Use Git and Rust 1.98 with Xcode on macOS or the [Linux packages below](#linux-setup).
Point Leon at a local Git checkout. Here it watches its own:

```sh
git clone https://github.com/false-systems/leon.git
cd leon
cargo run --locked -- .
```

**Empty board?** Leon sees sessions started through Toimija. With
[Toimija](https://github.com/false-systems/toimija) and Codex installed,
open a second terminal in the same checkout and start a session:

```sh
toimija run --intent "Trace how Leon draws a failed check" -- codex
```

The intent labels the journey. Give Codex the task in its terminal.
Leon watches session and event files for changes and samples running tools
every 200 ms, with fallback rescans for missed notifications. To watch more than
one repo, pass their paths together: `cargo run --locked -- . ../my-app`.

### Linux setup

Run Leon in a **Wayland or X11 desktop** with a working Vulkan driver.
On Ubuntu 24.04, install the build dependencies before the first run:

```sh
sudo apt install build-essential pkg-config libsqlite3-dev libssl-dev \
  libfontconfig1-dev libfreetype-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libwayland-dev libxcb1-dev libx11-dev libx11-xcb-dev libxi-dev libxrandr-dev libvulkan1
```

On Fedora, install the corresponding packages:

```sh
sudo dnf install gcc gcc-c++ make pkgconf-pkg-config sqlite-devel \
  openssl-devel fontconfig-devel freetype-devel libxkbcommon-devel \
  libxkbcommon-x11-devel wayland-devel libxcb-devel libX11-devel \
  libXi-devel libXrandr-devel vulkan-loader mesa-vulkan-drivers
```

On Ubuntu, also install `mesa-vulkan-drivers` for Mesa graphics. From the Leon
checkout, `cargo install --locked --path .` installs the native `leon` command.

To add the application-menu entry and desktop/dock icon on Linux, run
`./packaging/install-desktop.sh` or `leon install`: the logic lives in the
`leon install` subcommand, and the script is a thin wrapper that finds the
executable (from `LEON_BIN`, `PATH`, `~/.cargo/bin/leon` or
`~/.local/bin/leon`; `leon install` alone uses the running executable).

The installer uses no sudo and writes Leon's desktop entry, hicolor icons and
a `share/leon/leon` launcher symlink under `~/.local/share` (or `$PREFIX/share`
when `PREFIX` is set), not the binary itself. It resolves the executable from
`LEON_BIN`, `PATH`, `~/.cargo/bin/leon` or `~/.local/bin/leon`, and writes
absolute `Exec` and `TryExec` paths for the launcher so the desktop session
does not need Cargo's bin directory in `PATH`. Keeping the real executable's
path in the symlink target also supports spaces, quotes, dollar signs,
backticks, backslashes, `%` and `=` in that path. Set
`LEON_BIN=/custom/path/to/leon` when using another installation. The
installation prefix itself must not contain control characters or `%`: current
GLib cannot parse the latter in an `Exec` path, so the installer refuses it
rather than writing an entry that cannot launch. The complete executable path,
including its final symlink target, is checked for control characters too.
Launcher replacement requires `ln` and `mv` with no-target-directory (`-T`)
support; other implementations are refused before any installation writes.

A desktop launch also needs at least one checkout. Create
`~/.config/leon/checkouts.json` (or `$XDG_CONFIG_HOME/leon/checkouts.json`
when `XDG_CONFIG_HOME` is absolute) containing a JSON array, for example:

```json
["/home/you/src/project", "/home/you/src/another-project"]
```

The installer warns when this file is absent; it deliberately does not choose
a repository for you. Restart Leon afterwards so the desktop shell can
associate its `leon` app ID with the new entry. The installed entry names the
absolute PNG path so GNOME's native title bars, app grid and running-app
switcher can resolve the same icon. Leon also draws the embedded PNG in its
own client-side title bar. Use `leon --check .` for local event counts without
a display.
The [report tool](linux/README.md) is only for taking a snapshot to another machine.

## Where the signals come from

| Source | What you can see |
| :--- | :--- |
| [Toimija](https://github.com/false-systems/toimija) | The agent, its declared task and the repos in scope. |
| [Sykli](https://github.com/false-systems/sykli) | Checks, retries, failed tasks and review results. |
| [Vessa](https://github.com/false-systems/vessa) | Links between commits and agent sessions. |
| [Ohjaa](https://github.com/false-systems/ohjaa) | Decisions waiting for you and the knowledge already accepted. |
| Git | The current branch, commit and local changes in each checkout. |

Two agents can share a checkout. Leon puts a check on an agent’s line
only when the record names that session. A nearby commit can be useful
context without being that agent’s work.

**Local by design.** Leon reads local records, never conversations. It
runs while the window is open, with no server or automatic sync. The Express
PR-status refresh is the bounded, read-only GitHub exception described in the
[field guide](docs/guide.md); the Linux report and `--check` make no network read.

[Follow workspace repos](docs/guide.md#workspace-repos) ·
[Read the map](docs/guide.md#history) ·
[Local data](docs/guide.md#local-data) ·
[Build and verify](docs/guide.md#build-and-verify)
