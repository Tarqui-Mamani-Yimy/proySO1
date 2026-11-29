# Fix the most serious adversarial findings

Objective: fix findings 1-7 of the adversarial report (`odd/adversarial-report-2026-11-29.md`); each fix un-ignores its pinned test.
Branch: fix/adversarial-findings (from refactor/nulix-split-main). Delivery: ask-on-risk; push only main (see memory). Runner: cargo test per crate, `--test adversarial`.

## Specs

- S1 (arith overflow, F-01..F-05) `echo $((1 << 64))` must print `1` like dash, not panic; `$((9223372036854775807 + 1))` prints `-9223372036854775808`; negating, dividing or taking the remainder of the minimum value never panics (wrapping, as dash on the first three; `MIN / -1` and `MIN % -1` give a wrapping result instead of a crash). Shift counts are taken modulo 64 like dash on x86_64.
- S2 (recursion, F-13, F-14) `f() { f; }; f` must not overflow the stack: like dash, it stops with a diagnostic and exit status 2 ("Maximum function recursion depth (1000) reached" in dash). 5000 nested `(` must not abort the process: a bounded nesting error (exit 2) is acceptable.
- S3 (vault `###`, F-27, F-28) Per AGENTS.md "`## TEXT` describes the next command, other `#` lines are comments": `###` lines are comments, never descriptions, so `vt rm` keeps them.
- S4 (vault brackets, F-29, F-32) `[[ -d .git ]] && git pull` is a command, not a broken header, and does not drop the rest of the vault; `[ab]cmd --flag` (no blank after `]`) is a command inside the current vault, not a new vault.
- S5 (graphics lock, F-33) A kitty `a=T` with invalid placement options returns `EINVAL` and leaves the pane able to decode the next image.
- S6 (policy paths, F-25) `deny command /bin/echo` also denies `//bin/echo` and `/bin/./echo` (argv[0] compared after lexical normalization, as write rules already are).
- S7 (PS1 trailing backslash, F-23, F-26) `PS1='PROMPT\'` renders `PROMPT\`; no internal `EPSH_PROMPT_EOF` text ever appears.

## Tasks

- [x] T1 S1,S2,S7 epsh arithmetic (f7da8d0), recursion and nesting (93438eb), prompt backslash (1fd4653) - inline
- [x] T2 S3,S4 vault parser (plus BOM F-30 and empty `##` F-31, same crate) - inline after all (about 20 lines; a writer costs more) - d890cf8
- [x] T3 S5 graphics decode lock - inline - a134ef4
- [x] T4 S6 policy path normalization - inline - 19812b5; independent verifier PASS (see L3)
- [x] T5 docs, verifier probes as tests, final suite - inline - see L3

## Log

- L1 (2026-11-29) After the report, assistant asked "¿Arranco a arreglarlas por las más graves, del 1 al 7?"; user: "si, arreglalas".
- L2 Each fix un-ignored its pinned adversarial test (RED under --ignored before, GREEN after). The tests were tightened to exact outputs where they only checked for no panic, and tests were added for compound assignments, recursion below the limit, 900-level nesting, prompt backslash pairs, policy relative paths, and the policy cwd in epsh embedding. Measured: function recursion overflowed at about 2900 levels in debug and 3700 in release; nested subshells ran at 2000 levels and aborted at 3000. Full workspace: 0 failures. Clippy -D warnings and fmt clean. mksh conformance: 167 pass, and the only failure is regression-37, environmental (/usr/bin/time missing). F-06 ($((0 && 1/0))) was fixed in the same function as the arithmetic.
- L3 Independent verifier: S6 PASS, no blockers. It ran 61 probes against the old (1fd4653) and new binaries; every difference is an intended deny or allow. Non-blocking points:
  - Symlinks are not followed. On usrmerge, /bin -> usr/bin, so /usr/bin/echo and `cd /bin; ./echo` are not caught by a /bin/echo rule (unchanged before and after the fix); documented in AGENTS.md to list both paths.
  - Allow rules also match normalized spellings now.
  - A panicking policy would leave external_command_cwd set (same pattern as the external handler).
  Its probes became tests in policy.rs (///bin/echo, /./bin/echo, /../bin/echo, relative from /, allow pairs) and in shellux adversarial (command, eval, $c expansion). The verifier's worktree and scratch under /tmp were removed. Remaining open findings are listed in the report's Status section.
