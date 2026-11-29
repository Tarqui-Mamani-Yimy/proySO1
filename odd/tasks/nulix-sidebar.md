# nulix up sidebar: spaces, agents and vaults

Objective: a left sidebar in `nulix up` listing spaces (tabs), running coding agents with their badges, and saved vaults.
Branch: feat/nulix-sidebar. Delivery: ask-on-risk; push only main (see memory). Runner: cargo test (-p nulix, -p shellux).

## Specs

- S1 (vault visibility) User: "en el modo amigable no hay un apartado en donde pueda ver mis Vaults que tengo guardados". The up-mode sidebar has a VAULTS section listing each vault (`[SHORTCUT] NAME`) and its saved commands, read from the same file shellux uses (`$SHELLUX_VAULT`, else `$HOME/.shellux_vault`); clicking a command types it into the focused pane without running it. The vault parser is shared, not duplicated.
- S2 (spaces) User: "quisiera que a la izquierda salga una barra en donde se puede abrir nuevos espacios de trabajo ... asi como en esa imagen, pero no con ese estilo, sino como algo mas mejorado". Decision (user, 2026-11-28): "Espacio = tab". The SPACES section lists every tab (cwd basename and git branch, active one highlighted); clicking selects it; a `+ nuevo` entry opens a new tab.
- S3 (agents) User: "que me salgan los logos de claude, agy, codex, etc (si es que se abren)". The AGENTS section lists agents running in any pane (processes named `claude`, `agy`, `codex`, `gemini`, `opencode` in the pane's session), each with a badge and its space; nothing is listed when none runs; clicking one focuses its tab and pane. Each agent shows its tool's logo (amended by L7; see `crates/terminal/assets/agents/NOTICE.md`).
- S4 (modes) Sidebar only in up mode of the standalone window; classic mode and `--session` unchanged. It can be hidden and shown (`«`/`»` button and a key); pane grids shrink by its width.

## Tasks

- [x] T0 up-mode padding, bars and palette (prior request) - inline - fe4629a
- [x] T1 S1 shared vault crate `crates/vault` used by shellux (refactor, behaviour unchanged) - delegated (AGY, parallel to T2) - b6a5ffb
- [x] T2 S2,S4 sidebar geometry, spaces section, toggle and clicks - inline - see L5
- [x] T3 S3 agent detection per pane and badges - inline - see L5
- [x] T4 S1 vaults section in the sidebar, click types the command - inline (after T1) - see L5
- [x] T5 docs (AGENTS.md, F1 help) and screenshots check - inline - see L5
- [x] T6 S3 real agent logos as textures - inline - see L7

## Log

- L1 (2026-11-28) User: "en el modo amigable no hay un apartado en donde pueda ver mis Vaults que tengo guardados o si, ademas quisiera que a la izquierda salga una barra en donde se puede abrir nuevos espacios de trabajo[Image #1], asi como en esa imagen, pero no con ese estilo, sino como algo mas mejorado, que me salgan los logos de claude, agy, codex, etc (si es que se abren) todo esto para añadirle un plus al proyecto". Image: herdr sidebar with "spaces" (name + branch) and "agents" (space · agent).
- L2 User chose "Espacio = tab (Recommended)".
- L3 Found: shellux has no dependency on nulix-core; vault parser lives in crates/shell/src/vault.rs, so T1 extracts it. Agents show as comm `claude`, `agy` (ps).
- L4 T1 (AGY): shellux-vault crate; shellux 119 unit (1 pre-existing ignored), repl vault 3, alias 5, clippy clean. Reviewed and committed b6a5ffb.
- L5 T2-T5 committed together (sidebar.rs, main.rs wiring, help, docs): one coherent unit, ~900 lines because sidebar.rs carries its own tests. nulix bin 84 passed (12 sidebar), clippy and fmt clean. Screenshots (scratchpad nulix4-6.png) show spaces with branches, Claude/Codex badges from fake `claude`/`codex` processes, and the demo vaults. Not exercised by a real click: sidebar clicks and Ctrl+Shift+B (hit mapping is unit tested).
- L6 (2026-11-28) User: "que se pueda abrir y cerrar, la parte de los vaults, ya que salen todos los comandos que hay dentro de los vaults, y pienso que cuando guardemos varios comandos mas, se llegara a ver una ilera completa que no se entienda bien". S1 amended: vaults start closed as `▸ SHORTCUT NAME  N`; a click opens/closes one; the `▾ VAULTS` header folds the section. Fixed a rounding bug that hid the right-aligned count at fractional cell widths (RED at cw 6.2, GREEN after); long names are cut with `…` so the count fits. nulix bin 86 passed, clippy/fmt clean, screenshot nulix9.png.
- L7 (2026-11-28) User: "mas bien los agentes salen como medio raros, quisiera que selgan bien los logos que suelen poner para sus agentes". Logos taken from the ACP agent registry icons (Zed), recoloured, 128 px PNGs in crates/terminal/assets/agents; `logo_rgba` box-filters them to the row size and main.rs draws them with the image pipeline. RED (no icons/logo_rgba) then GREEN; screenshot nulix10.png shows all five.
