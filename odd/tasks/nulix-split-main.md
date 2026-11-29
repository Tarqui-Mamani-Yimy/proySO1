# Split nulix's main.rs into modules

Objective: break `crates/terminal/src/main.rs` (5495 lines) into modules by concern, moving code without changing behaviour.
Branch: refactor/nulix-split-main. Delivery: ask-on-risk; push only main (see memory). Runner: cargo test -p nulix, clippy -D warnings, screenshot of `nulix up`.

## Specs

- S1 (scope) User asked how hard it would be to fix "lo de Nulix y que es un monolito", then: "entonces prosigue con esos pasos" for the proposed steps 1 and 2. Step 1: move keyboard handling, command line/startup, GPU helpers and the remote client out of main.rs. Step 2: split `impl TerminalWindow` by concern (panes and tabs, input, control requests, sidebar). Not in scope: splitting `draw()` (step 3, left for later).
- S2 (no behaviour change) Pure moves: no logic edits; every existing test passes unchanged; clippy and fmt stay clean; `nulix` and `nulix up` still draw the same.
- S3 (step 3) User (2026-11-29): "ok, vamos con el paso 3". Split `draw()` into named steps; the frame must look the same.
- S4 (adversarial) User: "despues quiero que le delegues la tarea a Agy que trate de romper el proyecto, que pille fallas, no solo con los tests que ya hay en el proyecto sino que cree sus propios test destinados a romper el proeycto".

## Tasks

- [x] T1 S1,S2 step 1: keys, cli, gpu, remote_client, pane, tab_bar, sidebar_state modules, each with its tests - inline - see L2
- [x] T2 S1,S2 step 2: split `impl TerminalWindow` by concern (startup, tabs, input, output, control_requests, sidebar_state, remote_client) and the event loop (events.rs) - inline - see L3
- [x] T3 S3 step 3: split `draw()` into named steps in draw.rs - inline - see L5
- [x] T4 S4 AGY adversarial testing: find failures with its own tests - delegated (AGY) - see L6

## Log

- L1 (2026-11-29) User: "si quisieramos solucionar lo de Nulix y que es un monolito, que tan complicado seria", then after the estimate "entonces prosigue con esos pasos" (steps 1 and 2; draw() left for later).
- L2 T1: items moved by script (exact item blocks, `pub(super)` added, `use super::*;` in each module); 32 tests moved next to their code. main.rs 5495 -> 3216 lines. nulix bin 87 passed (unchanged count), clippy -D warnings and fmt clean; live window: up/classic switch, split and list answer.
- L3 T2: 47 methods and the ApplicationHandler impl moved by script; main.rs 3216 -> 1039 lines (mostly draw(), step 3). nulix bin 87 passed, clippy -D warnings and fmt clean. Screenshots split-up.png, split-classic.png, split-sidebar-crop.png: tabs, cards, hint bar, classic tab bar, sidebar with branch, Claude logo and folded vaults all draw as before. Not exercised: real mouse clicks and key presses (no input injector); hit mapping and shortcut tests pass.
- L4 (2026-11-29) User: "ok, vamos con el paso 3, despues quiero que le delegues la tarea a Agy que trate de romper el proyecto, que pille fallas, no solo con los tests que ya hay en el proyecto sino que cree sus propios test destinados a romper el proeycto".
- L5 T3: draw() (724 lines) became draw.rs: draw() is about 120 lines of named steps (acquire_frame, pane_frame, push_cards, push_cell_backgrounds, push_block_decorations, push_focus_frame, prepare_pane_text, prepare_image_draws, upload_*_vertices, render_pane, clear_surface, draw_dividers, draw_chrome). The three rect-buffer growth variants were unified: they are equal while the capacity is non-zero, which it always is. main.rs is now 315 lines. Differential check: the old binary (95a85a3) and the new one were run on the same scene (split, kitty image, failing command, Claude agent, vaults), and screenshots compared with `magick compare -metric AE` gave 0 differing pixels for up, classic after up, classic with two tabs, and classic from the start. nulix bin 87 passed, clippy -D warnings and fmt clean.
- L6 T4: AGY added crates/*/tests/adversarial.rs (1537 lines) and odd/adversarial-report-2026-11-29.md. It reported 43 findings: 40 are executable tests marked #[ignore = "finding: ..."], and 3 come from code inspection of private sidebar.rs functions. The parent re-ran everything. Normal runs are green: epsh 9, shellux 4, vault 5, nulix-core 5, nulix 4. Run with --ignored, all 40 finding tests fail. Ten epsh cases reproduced by hand against dash gave the reported output. fmt --check is clean, clippy -D warnings is clean, and no absolute paths leak. No src/ edits. None of the findings are fixed yet.
