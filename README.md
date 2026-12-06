# so1Shell

A Rust workspace with three pieces that build on each other:

| Piece | What it is | Binaries |
|-------|------------|----------|
| **epsh** | An embeddable, non-interactive POSIX shell engine (library first) | `epsh` |
| **Shellux** | An interactive shell built on epsh: prompt, history, completion, jobs, aliases, saved-command vaults | `shellux` |
| **Nulix** | A GPU terminal (wgpu) with panes, tabs, command blocks, a friendly UI mode and persistent sessions | `nulix`, `nulix-server`, `nulixctl` |

> **Platform support: Linux only for now** (x86_64). macOS and Windows are not
> supported yet: there are no builds for them and parts of Nulix (the local
> control socket, persistent sessions, agent detection) are Linux/Unix-only.

---

## Contents

- [Install](#install)
- [Shellux, the interactive shell](#shellux-the-interactive-shell)
- [Nulix, the terminal](#nulix-the-terminal)
- [epsh, the engine](#epsh-the-engine)
- [Configuration and environment variables](#configuration-and-environment-variables)
- [Development](#development)

---

## Install

### One-line installer

```sh
# Shellux (also installs epsh)
curl -fsSL https://raw.githubusercontent.com/Tarqui-Mamani-Yimy/proySO1/main/install.sh | sh

# Nulix (nulix, nulix-server, nulixctl); it starts shellux by default
curl -fsSL https://raw.githubusercontent.com/Tarqui-Mamani-Yimy/proySO1/main/install.sh | PACKAGE=nulix sh
```

The script downloads the release tarball for your platform, refuses it if the
SHA-256 checksum does not match, and installs into `~/.local/bin`. Make sure
that directory is on your `PATH`.

The nulix package also adds nulix to your desktop's applications menu, with
its lotus icon and a second action that opens it in friendly mode (`nulix up`):
`~/.local/share/applications/nulix.desktop` runs the installed binary by its
absolute path, so the menu entry works even when `~/.local/bin` is not on the
`PATH` of your graphical session.

| Variable | Meaning | Default |
|----------|---------|---------|
| `PACKAGE` | `shellux` or `nulix` | `shellux` |
| `VERSION` | Release to install (`1.2.3` or `v1.2.3`) | latest release |
| `PREFIX` | Install root; binaries go to `$PREFIX/bin` | `~/.local` |
| `REPO` | GitHub `owner/name` | `Tarqui-Mamani-Yimy/proySO1` |
| `BASE_URL` | Directory holding the release files | the GitHub release |

The installer needs a published GitHub release (`vX.Y.Z` tag). Until one
exists, build from source.

### From source

Requires a recent stable Rust toolchain. A source build does not add a menu
entry; to get one, copy `packaging/linux/nulix.desktop` to
`~/.local/share/applications/` and `packaging/linux/nulix.svg` to
`~/.local/share/icons/hicolor/scalable/apps/`, with `nulix` on your `PATH`.

```sh
git clone https://github.com/Tarqui-Mamani-Yimy/proySO1.git
cd proySO1
cargo build --release
# binaries: target/release/{shellux,epsh,nulix,nulix-server,nulixctl}
```

### Packages

`scripts/package.sh` builds the release tarballs, and
`scripts/render-packaging.sh` renders the AUR `shellux-bin` / `nulix-bin`
PKGBUILDs (and Homebrew formulas, once macOS builds exist) from `packaging/`.

---

## Shellux, the interactive shell

```sh
shellux                 # interactive on a terminal
shellux -c 'echo hi'    # run a command string (no rc, no aliases)
shellux script.sh       # run a script
echo 'echo hi' | shellux
```

### Features

- **Line editing** (reedline): multiline input, `PS1`/`PS2` prompts,
  persistent history (`$SHELLUX_HISTFILE`, else `~/.shellux_history`),
  **Ctrl-R** history search, **Ctrl-C** clears the line.
- **Default prompt**: `user@host ~/dir (git-branch) $`. The `$` turns red after
  a failing command. `PS1`/`PS2` are expanded before each prompt, so
  `PS1='$PWD $ '` follows `cd`. Command substitution is never run.
- **Syntax highlighting**, plus ghost-text **hints from history**.
- **Tab completion** of commands (after at least one letter), paths and
  `$VARIABLES`.
- **Job control**: `cmd &`, Ctrl-Z, `jobs`, `fg`, `bg`, with `%n`, `%+`, `%-`,
  `%string` and `%?string` job specs. Finished background jobs are reported
  before the next prompt.
- **Aliases** (interactive only): `alias`, `alias name=value`, `unalias name`,
  `unalias -a`.
- **Startup file**: `$SHELLUX_RC`, else `~/.shelluxrc`.
- **System banner** at startup: the shellux lotus in coloured braille dots, then OS, kernel, CPU, RAM, disk and
  uptime. Disable it with `SHELLUX_BANNER=0`, or show it again with `sysinfo`.
- **Terminal integration**: OSC 7 (cwd) and OSC 133 (command blocks), and the
  kitty keyboard protocol when the terminal supports it.
- **Optional command policy** (`SHELLUX_POLICY`): allow or deny commands and
  file writes (see below).

### Builtins added by Shellux

On top of epsh's POSIX builtins (`cd`, `echo`, `test`, `read`, `set`, `trap`,
`printf`, `kill`, …):

| Command | What it does |
|---------|--------------|
| `jobs [-l]` | List jobs (`-l` adds process groups) |
| `fg [%job]` / `bg [%job]` | Resume a job in the foreground / background |
| `alias [name[=value]]` | List, show or define aliases |
| `unalias name...` / `unalias -a` | Remove aliases |
| `sysinfo` | Print the system banner |
| `vt ...` | Manage saved-command vaults (below) |

### Vaults: saved commands behind a shortcut

A vault groups the commands you use often under a short name. **Type the
shortcut and press Tab** to pick one of its commands. The command is inserted
on the line, not run.

```sh
vt                                   # list vaults:  gt  Git (2 commands)
vt new gt Git                        # create vault "gt" named Git
vt add gt git status -sb             # save a command
vt add -d "undo last commit" gt 'git reset --soft HEAD~1'
vt add gt 'git log --oneline | head' # quote pipes and redirections
vt show gt                           # numbered list of its commands
vt rm gt 2                           # remove command 2 (a .bak copy is kept)
vt rm gt                             # remove the whole vault
vt -h                                # usage
```

Then type `gt` and press <kbd>Tab</kbd>.

Vaults live in a plain text file, `$SHELLUX_VAULT` or else `~/.shellux_vault`,
which you can also edit by hand:

```
[gt] Git
## undo the last commit
git reset --soft HEAD~1
git log --oneline -20
[srv] Server administration
systemctl --failed
```

`[SHORTCUT] NAME` starts a vault, and `## text` describes the next command.
Other `#` lines are comments. Changes are picked up at the next prompt.

### Command policy

Point `SHELLUX_POLICY` to a file to restrict the interactive shell:

```
default allow
deny command rm shutdown
deny write /etc/*
allow write /tmp/*
```

A denied command prints `NAME: denied by policy` and returns 126. This is a
guard rail, not a sandbox: interpreters, `env`, `xargs` and symlinks are not
policed.

---

## Nulix, the terminal

```sh
nulix                  # open a window running shellux (classic look)
nulix up               # friendly mode: in a new window, or switch this one
nulix down             # back to the classic look (inside a nulix window)
nulix --session work   # attach to the persistent session "work" (starts it)
nulix --help
```

### Features

- **GPU rendering** (wgpu + glyphon) with a content-keyed glyph cache. Memory
  stays flat under heavy output (scrollback is capped).
- **Panes and tabs**: split right or down, move focus by geometry, numbered
  tabs.
- **Command blocks**: from shellux's OSC 133 marks. Jump between prompts,
  select a block, copy its output or its command line.
- **Kitty keyboard protocol** and **kitty graphics** (inline images: PNG,
  RGB/RGBA, guarded file transfer).
- **Friendly UI mode** (`nulix up`):
  - a tab bar with `×` and `+` buttons, and a hint bar showing whether the
    pane is running (`● ejecutando` / `○ listo`);
  - rounded **cards** around each command, with duration and exit status
    (`12ms ✓`, `1.4s ✗ 101`);
  - **F1** opens a help overlay with every shortcut;
  - a **left sidebar**:
    - *Espacios*: every tab, with its git branch. Click one to select it, or
      `+ nuevo espacio` to open a new one.
    - *Agentes*: coding agents running in any pane (Claude, Antigravity/AGY,
      Codex, Gemini, opencode), each with its logo. Click one to focus its
      pane.
    - *Vaults*: your shellux vaults as foldable groups. Click a command to type
      it into the focused pane.
- **Persistent sessions**: `nulix-server` keeps the shells running after the
  window closes. Reattach with `nulix --session NAME`.
- **Local control API**: script the window with `nulixctl`.

### Keyboard shortcuts (Linux)

| Shortcut | Action |
|----------|--------|
| <kbd>Ctrl+Shift+D</kbd> | Split the pane to the right |
| <kbd>Ctrl+Shift+E</kbd> | Split the pane down |
| <kbd>Ctrl+Shift+W</kbd> | Close the focused pane |
| <kbd>Ctrl+Alt+Arrow</kbd> | Move focus between panes |
| <kbd>Ctrl+Shift+T</kbd> | New tab |
| <kbd>Ctrl+Shift+Q</kbd> | Close the tab |
| <kbd>Ctrl+Tab</kbd> / <kbd>Ctrl+Shift+Tab</kbd> | Next / previous tab |
| <kbd>Alt+1</kbd>…<kbd>Alt+9</kbd> | Go to tab N |
| <kbd>Ctrl+Shift+Up/Down</kbd> | Previous / next command block |
| <kbd>Ctrl+Shift+A</kbd> | Select a block's output |
| <kbd>Ctrl+Shift+O</kbd> | Copy the block's output |
| <kbd>Ctrl+Shift+L</kbd> | Copy the block's command line |
| <kbd>Ctrl+Shift+C</kbd> / <kbd>Ctrl+Shift+V</kbd> | Copy / paste |
| <kbd>Ctrl+Shift+B</kbd> | Show or hide the sidebar (up mode) |
| <kbd>F1</kbd> | Shortcut help (up mode; <kbd>Esc</kbd> closes it) |

### `nulixctl`, the control API

Every pane shell gets `NULIX_SOCKET`, so `nulixctl` run inside nulix talks to
its own window. Use `--socket PATH` to address another window or a
`nulix-server` session.

| Command | What it does |
|---------|--------------|
| `nulixctl list` | Tabs and panes, with state (`idle` / `running`) and last exit status |
| `nulixctl new-tab` | Open a tab |
| `nulixctl split --direction right\|down [--pane ID]` | Split a pane |
| `nulixctl focus --pane ID` | Focus a pane |
| `nulixctl close --pane ID` | Close a pane |
| `nulixctl send-text [--pane ID] TEXT` | Type text into a pane |
| `nulixctl get-text [--pane ID] [--scope screen\|last-block]` | Read the screen or the last command's output |
| `nulixctl block [--pane ID] [--id N]` | Describe a command block (command, cwd, exit, timing) |
| `nulixctl wait [--pane ID] [--after ID] [--timeout SECS]` | Wait for the running command to finish |
| `nulixctl ui [up\|classic]` | Query or switch the window's UI mode |
| `nulixctl shutdown` | Stop a `nulix-server` session |

Example: run a command in a new pane and wait for it.

```sh
nulixctl split --direction right
last=$(nulixctl block | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
nulixctl send-text 'cargo test
'
nulixctl wait --after "$last"
```

The socket is private (`0700` directory, `0600` socket, peer UID checked) and
never uses TCP. Set `NULIX_CONTROL=0` to disable it.

### Persistent sessions

```sh
nulix-server --session work &    # or let `nulix --session work` start it
nulix --session work             # attach; closing the window detaches
nulixctl --socket "$XDG_RUNTIME_DIR/nulix/nulix-server-work.sock" list
nulixctl --socket "$XDG_RUNTIME_DIR/nulix/nulix-server-work.sock" shutdown
```

The server outlives its clients and exits when its last shell exits or on
`shutdown`.

---

## epsh, the engine

epsh exists so that Rust programs (coding agents in particular) can run shell
commands in-process instead of spawning bash. It targets dash semantics and
leaves out everything interactive.

```sh
epsh -c 'echo hello'                # run a command string
epsh -o pipefail -c 'false | true'  # enable pipefail
epsh -f -c 'echo /*'                # disable glob expansion
epsh -n script.sh                   # parse only (syntax check)
epsh script.sh                      # run a script
echo 'echo hello' | epsh            # read from stdin
```

### As a library

```rust
use epsh::eval::Shell;
use epsh::parser::Parser;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, atomic::AtomicBool};
use std::time::Duration;

let stdout = Arc::new(Mutex::new(Vec::<u8>::new()));
let cancel = Arc::new(AtomicBool::new(false));
let mut shell = Shell::builder()
    .cwd(PathBuf::from("/some/project"))
    .errexit(true)
    .pipefail(true)
    .stdout_sink(stdout.clone())
    .cancel_flag(cancel.clone())
    .timeout(Duration::from_secs(120))
    .build();

let status = shell.run_script("cargo test 2>&1");

// Parse first, inspect the AST (for permission checks), then run.
let program = Parser::new("rm -rf /tmp/build").parse().unwrap();
let status = shell.run_program(&program);
```

| Builder method | Description |
|----------------|-------------|
| `.cwd(PathBuf)` | Working directory (per shell, no global state) |
| `.errexit` / `.nounset` / `.xtrace` / `.pipefail` / `.noglob` / `.noexec` | `set -e/-u/-x/-o pipefail/-f/-n` |
| `.interactive(bool)` | `tcsetpgrp` + `WUNTRACED` for job control |
| `.stdout_sink` / `.stderr_sink` | Capture output |
| `.cancel_flag` / `.timeout` | Cancel or time out; kills the child process groups |
| `.env_clear()` | Do not inherit the process environment |
| `.external_handler(...)` | Your own process spawner (sandboxing, job control) |
| `.command_policy(...)` | Allow or deny each command before it runs |

**Highlights:** dash conformance on the mksh test suite, fork-free `$(echo …)`
(3.6x faster than dash), pipelines and external commands at parity with dash,
and embedder builtins (`register_embedder_builtin`).

**Not implemented by design:** prompt, history and line editing (Shellux does
that), aliases inside the engine, here-strings (`<<<`), extended globs, arrays,
`typeset` and `select`.

---

## Configuration and environment variables

### Nulix config file

`$NULIX_CONFIG`, else `~/.config/nulix/nulix.conf`. It holds `key = value`
lines. A full example is in [`docs/nulix.conf.example`](docs/nulix.conf.example).

```
font = ~/.local/share/fonts/JetBrainsMono-Regular.ttf
font_size = 14
shell = /usr/bin/shellux
scrollback = 10000
background = #16181F
color1 = #EC7B86
```

Keys: `font`, `font_size` (6-72), `shell`, `scrollback` (0-100000),
`foreground`, `background`, `cursor`, `color0`..`color15`. Changes need a
restart.

### Environment variables

| Variable | Used by | Meaning |
|----------|---------|---------|
| `SHELLUX_RC` | shellux | Startup file (default `~/.shelluxrc`) |
| `SHELLUX_HISTFILE` | shellux | History file (default `~/.shellux_history`) |
| `SHELLUX_VAULT` | shellux, nulix | Vault file (default `~/.shellux_vault`) |
| `SHELLUX_POLICY` | shellux | Command/write policy file |
| `SHELLUX_BANNER=0` | shellux | Hide the startup banner |
| `SHELLUX_HIGHLIGHT=0` | shellux | Disable syntax highlighting |
| `SHELLUX_SHELL_INTEGRATION=0` | shellux | Do not emit OSC 7 / OSC 133 |
| `SHELLUX_KITTY_KEYBOARD=0` | shellux | Do not use the kitty keyboard protocol |
| `NO_COLOR` | shellux | Plain prompt and banner |
| `NULIX_CONFIG` | nulix | Config file path |
| `NULIX_FONT`, `NULIX_FONT_SIZE`, `NULIX_SHELL` | nulix | Override the config file |
| `NULIX_CONTROL=0` | nulix | Disable the control socket |
| `NULIX_GRAPHICS_ALLOWED_ROOTS` | nulix | Directories kitty graphics may read files from |
| `NULIX_SOCKET` | set by nulix | The window's control socket (read by `nulixctl` and shellux) |
| `NULIX_UI` | set by nulix | `up` in panes of a `nulix up` window |

---

## Development

```sh
make ci                                   # fmt check, clippy -D warnings, build, all tests, conformance
cargo test --workspace
cargo test -p shellux --test repl         # PTY end-to-end tests of the REPL
cargo test -p nulix --test tui            # TUI smoke matrix (less, top, fzf, man)
cargo test -p epsh --test integration     # shell behaviour
cargo build && perl check.pl -p ./target/debug/epsh -s check-epsh.t   # mksh conformance
sh crates/epsh/tests/stress/run.sh ./target/debug/epsh dash         # performance vs dash
sh scripts/test-install.sh                # package, install and render packaging
```

Layout:

```
crates/epsh        POSIX engine (library + epsh binary)
crates/shell       shellux interactive shell
crates/vault       shared vault file parser
crates/term-core   headless terminal model, layout, control protocol (nulix-core)
crates/terminal    nulix window, nulix-server, nulixctl
docs/              config example, demo script, TUI smoke checklist
packaging/         Homebrew and AUR templates
```

`AGENTS.md` holds the detailed behaviour reference for contributors and coding
agents. Manual TUI checks (nvim, tmux, htop, fzf, lazygit…) are listed in
`docs/tui-smoke-checklist.md`.
