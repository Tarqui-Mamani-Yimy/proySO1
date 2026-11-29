# Fix the remaining adversarial findings

Objective: fix the 30 findings still open in `odd/adversarial-report-2026-11-29.md` (Status section); each fix un-ignores its pinned test.
Branch: fix/adversarial-findings (continues). Delivery: ask-on-risk; push only main (see memory). Runner: cargo test per crate, `--test adversarial`.

## Specs

Each finding's exact input, expected and actual output are in the report under its ID; that text is the acceptance test. Where the report gives dash's output, matching dash (status and stdout) is the requirement.

- S1 (user) After "Quedan 30 hallazgos menores ... ¿Sigo con los 30 menores?", user: "si".
- S2 (epsh, match dash) F-07 `$((08))` is an error; F-08 arithmetic on variables trims blanks, reads `0x`/`0` bases and rejects non-numbers like dash; F-09/F-10 `$(...)` holding `case x in x)` or a here-document with `)` parses; F-11 IFS leading empty field; F-12 the EXIT trap sees the exit status and `exit N` inside it sets the status; F-15/F-16 `read` honours a prefix `IFS=` and trims one trailing non-blank delimiter; F-17 prefix assignments before a special builtin (`X=1 eval ...`) are visible and persist (POSIX); F-18 3-argument `test` with a binary operator in the middle; F-19 integers that overflow in `test` are an error (status 2); F-20/F-21 a failing special builtin (`shift` past `$#`, assigning or unsetting a readonly) aborts a non-interactive shell with status 2; F-22 `printf` reads hex/octal and `'c` operands, stops at `\c` in `%b`, and supports `*` width/precision.
- S3 (epsh, decision) F-24: a command made only of redirections opens (creates or truncates) its targets and closes them, as dash does, so the policy's write rules apply to it too. Interactive shells (shellux REPL) keep recovering after the errors of F-20/F-21 instead of exiting.
- S4 (nulix-core, decisions) F-34 `q=2` suppresses OK replies too (kitty spec). F-35 `x=0`/`y=0` both clamp to the first cell. F-36 `next_vertex_buffer_capacity_bytes` returns the required size when the next power of two would overflow. F-37 a non-finite or overflowing wheel delta never leaves the accumulator non-finite. F-38 a `direction` that is present but not a string is `INVALID_ARGUMENTS`. F-39 a pane laid out narrower than its minimum is never the visible focused pane while `fits` said the tree fits, and no divider borders a hidden pane. F-40 placement row counts convert to `i64` saturating.
- S5 (nulix sidebar, decisions) F-41 an empty branch name is `None`; F-42 only the first line of `HEAD` counts; F-43 only the first line of a `.git` file counts, and `.git`/`HEAD` reads are bounded to 4 KiB like `crates/shell/src/prompt.rs`.

## Tasks

- [x] T1 S2,S3 epsh findings (15) - delegated (Claude writer; parallel with T2, disjoint crate) - 9515962
- [x] T2 S4,S5 nulix-core and sidebar findings (10) - delegated (AGY; parallel with T1) - 999f914, 6814733
- [x] T3 review both diffs, docs, full suite and conformance - inline - see L5

## Log

- L1 (2026-11-29) User: "si" to "¿Sigo con los 30 menores?".
- L2 Route: two parallel writers with disjoint edit surfaces (epsh vs term-core + terminal sidebar); the parent owns git, AGENTS.md and the report.
- L3 T2 (AGY): it fixed all 10, with RED then GREEN for each. The parent reviewed the diff: it stayed within its 7 files. The layout fix rounds child minimums to whole cells, so a split can be refused slightly earlier, which is intended by S4. The parent re-ran nulix-core (203 + 13) and the nulix binary (90).
- L4 T1 (Claude writer): it fixed all 15 and differential-checked them against the base on 40 scripts; only 3 outputs changed, all toward dash. The parent re-ran the whole workspace: 1331 passed, 0 failed, 1 ignored that predates this. Conformance: 167 pass, with only regression-37 failing (environmental). Clippy -D warnings and fmt are clean. The writer's scratch was removed.
  - Contract change (item 3): the public Variables::get_int now uses shell number rules (doc comment updated), and embedder builtins now see prefix assignments.
  - Left as before, and documented in AGENTS.md: a backslash-escaped IFS character in read input, and `[ ( ( ) ) ]`.
- L5 The independent verifier ran 674 differential scripts. S3 passed. S2 failed on B1: the `)` closing `$(` was ignored after a here-document operator (`x=$(echo <<EOF)`), which the old binary handled. It also found two new divergences from dash: N1, `< missing` with no command ended the script (dash continues with status 2), and N2, `shift ' 2'` was rejected. One correction batch went back to the writer:
  - B1: a new `Parser::parses_as_prefix`; once `case` or `<<` appears, the parser decides every `)`, which also fixes bodies such as `a ) b ( c`.
  - N1: a command with only redirections reports the error, sets status 2 and continues.
  - N2: blanks around shift's count are trimmed.
  The parent re-checked only those blockers: 8 scripts against dash, the new epsh and the old epsh, and the new one matches dash on all 8. Final run: 1333 passed, 0 failed, 1 ignored (pre-existing); conformance 167 with only regression-37 failing; clippy and fmt clean. The verifier's and writer's scratch, including the worktree, was removed.
  Still differing from dash, and recorded by the verifier as pre-existing:
  - printf %e/%f and others, some test edge cases, readonly with prefix assignments, exit with non-decimal numbers, set -C;
  - `echo $((echo x) )` panics in the lexer;
  - `$(echo x#y)`;
  - `true < missing` ends a script, while dash continues.
