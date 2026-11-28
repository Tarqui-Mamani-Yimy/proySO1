# Vault — saved commands completed from a user-chosen shortcut

Objective: users group saved commands into named vaults (Git, Docker, server administration) and pick a shortcut per vault; typing the shortcut and pressing Tab lists that vault's commands.
Branch: `feat/vault`. Delivery: single work unit (forecast ~400 authored lines). Test runner: `cargo test -p shellux` (unit + `--test repl`).

## Specs

- **S1** — Vaults and shortcuts (user, verbatim): "imagino que tenemos apartados de comandos guardados en donde hay un vault para git, docker y Administracion de Servidores, en donde el usuario pueda elegir su propio atajo de que tipos de comandos quiere poder elegir, por ejemplo digamos lo siguiente, el usuario crea el Vault de GIT en donde el eligio como atajo \"gt\" y luego presiona TAB, deberia de poder todos los comandos que guardo el mismo sobre el tema de git". A vault file holds named vaults, each with a user-chosen shortcut and its saved commands.
- **S2** — Tab on the shortcut: when the word at the cursor, in command position, is exactly an unquoted vault shortcut, Tab lists only that vault's commands (in file order, with their descriptions); choosing one replaces the shortcut with the command text, which is never run automatically.
- **S3** — Conflicts (agreed design): the vault activates only on an exact shortcut match; a shortcut that is also a command name is reported once when the file is loaded.
- **S4** — File (assumption: follows `.shelluxrc` / `.shellux_history`): `$SHELLUX_VAULT` when non-empty, else `$HOME/.shellux_vault`. Format: `[SHORTCUT] NAME` starts a vault, `# ...` is a comment, `## TEXT` describes the next command, any other non-blank line is a command. Reloaded before a prompt when the file changes. A missing default file is silent; a missing explicit file and bad lines print `shellux: vault FILE[:LINE]: MESSAGE` and the session continues. Interactive REPL only. Documented in AGENTS.md and README.

- **S5** — Manage vaults (user, verbatim): "entonces como creo nuevos vaults y como los elimino" / "haz esa imṕlementacion". A `vt` builtin (name chosen because `vault` is HashiCorp Vault's CLI; user did not pick one) lists, shows, creates, fills and removes vaults and commands, editing the file in place; removals keep a `.bak`.
- **S6** — Friendly mode (user, verbatim): "recuerda que en el modo amigable, tambien debe de salir esta opcion". Assumption: the `nulix up` F1 help gets a VAULT group with the Tab shortcut and `vt` commands.

## Tasks

- [x] T1 — S1-S4: `crates/shell/src/vault.rs` parser + reload, completion hook, PTY test, docs. Route: inline (one understood change, no writer reason). RED: completion tests failed to compile (no `vaults` field); GREEN: `cargo test -p shellux` 99 unit + 8 cli + 120 repl pass, clippy clean. Commit: `feat(shellux): complete saved vault commands from a shortcut`.

- [x] T2 — S5: `crates/shell/src/vault_cmd.rs`, line tracking in `vault.rs`, PTY test, docs. Route: inline. RED: PTY test exposed lost quoting when joining words (`printf vt-%s\n saved`); fixed by quoting each word. GREEN: shellux 106 unit + 8 cli + 121 repl, nulix suites pass, clippy clean. Commit: `feat(shellux): add vt builtin to manage saved vaults`.
- [x] T3 — S6: VAULT group in `crates/terminal/src/help.rs`. Route: inline. Help tests pass (panel size unchanged). Commit: `feat(nulix): list vault shortcuts in the F1 help`.

- [x] T4 — fixes for the 12 findings of AGY's independent review (dangling symlink writes, unsafe `.bak`, temp collisions, `[]`, duplicate headers, relative paths, empty vault, redirection target, `NAME=VALUE` quoting, stacked `##`, leading `-`, inode stamp). Route: delegated to AGY (user: use AGY to save tokens), parent verified. One unit test per fix; shellux 119 unit + 121 repl pass, clippy clean. Commit: `fix(shellux): harden vault file edits and completion edge cases`.
- [x] T5 — fixes for AGY's second review: one command-position state machine (`crates/shell/src/command_word.rs`) shared by alias expansion and completion (fd-number redirections, `=` targets, `( { !`, redirection targets complete files), 40-hop symlink limit. Route: delegated to AGY, parent verified; alias tests unchanged; differential of 8 pre-existing completions identical. shellux 123 unit + alias/vault/tab PTY pass, clippy clean. Commit: `refactor(shellux): share command-word position between aliases and completion`.

## Log

- **L1** (2026-11-28, user): "si, hagamos esa funcionalidad, habre una rama por si acaso" (after agreeing to record the design in `odd/tasks/vault.md`).
- **L2**: no TOML dependency (project parsers are hand-written); `vault` is a real command (HashiCorp Vault), so headers use `[SHORTCUT] NAME`.
- **L3** (2026-11-28, user): "haz esa imṕlementacion, recuerda que en el modo amigable, tambien debe de salir esta opcion, ademas no olvides que tienes a un colaborador AGY desde este mismo espacion en HerdrCLI, con el nombre del panel llamado AGY". No AGY pane exists in this herdr workspace (wN); the only `agy` pane (wT:p2) sits in another workspace (`~/proyectos2/soporte`) next to another Claude session, so it was not messaged without confirmation.
- **L4** (2026-11-28, user): "quiero que uses a Agy, para no consumir mucho el uso de tokens, ademas, haz la prueba de nuevo, no detectas a agy o no, ademas no quedo ningun bug, verdad". AGY found in pane wN:p6; its read-only review found 12 real bugs (2 high) that the green suites missed.
- **L5** (2026-11-28, user): "si" to delegating the unification to AGY. Second review found 5 issues (4 in the pre-existing completion command-position logic, including `> gt` completing commands instead of files).
