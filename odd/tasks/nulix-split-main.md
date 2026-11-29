# Split nulix's main.rs into modules

Objective: break `crates/terminal/src/main.rs` (5495 lines) into modules by concern, moving code without changing behaviour.
Branch: refactor/nulix-split-main. Delivery: ask-on-risk; push only main (see memory). Runner: cargo test -p nulix, clippy -D warnings, screenshot of `nulix up`.

## Specs

- S1 (scope) User asked how hard it would be to fix "lo de Nulix y que es un monolito", then: "entonces prosigue con esos pasos" for the proposed steps 1 and 2. Step 1: move keyboard handling, command line/startup, GPU helpers and the remote client out of main.rs. Step 2: split `impl TerminalWindow` by concern (panes and tabs, input, control requests, sidebar). Not in scope: splitting `draw()` (step 3, left for later).
- S2 (no behaviour change) Pure moves: no logic edits; every existing test passes unchanged; clippy and fmt stay clean; `nulix` and `nulix up` still draw the same.

## Tasks

- [x] T1 S1,S2 step 1: keys, cli, gpu, remote_client, pane, tab_bar, sidebar_state modules, each with its tests - inline - see L2
- [ ] T2 S1,S2 step 2: split `impl TerminalWindow` by concern - inline

## Log

- L1 (2026-11-29) User: "si quisieramos solucionar lo de Nulix y que es un monolito, que tan complicado seria", then after the estimate "entonces prosigue con esos pasos" (steps 1 and 2; draw() left for later).
- L2 T1: items moved by script (exact item blocks, `pub(super)` added, `use super::*;` in each module); 32 tests moved next to their code. main.rs 5495 -> 3216 lines. nulix bin 87 passed (unchanged count), clippy -D warnings and fmt clean; live window: up/classic switch, split and list answer.
