# Adversarial Testing Report — so1Shell

- Repository: `/home/yimy/proyectos/so1Shell` (branch `refactor/nulix-split-main`)
- Reference shell: `/usr/bin/dash`
- Baseline workspace test suite: all existing workspace tests passed (`0 failed`).

## Status (2026-11-29)

All 43 findings are fixed on `fix/adversarial-findings`: F-01..F-06, F-13, F-14,
F-23, F-25..F-33 (`odd/tasks/adversarial-fixes.md`) and the rest
(`odd/tasks/adversarial-fixes-2.md`). No adversarial test is ignored any more.

## Findings

### `epsh` (`crates/epsh/tests/adversarial.rs`)

#### F-01
- **Crate**: `epsh`
- **Test name**: `arith_shift_left_64_panics`
- **Exact input**: `echo $((1 << 64))`
- **Expected**: Exit `0`, stdout `1\n` (matches `/usr/bin/dash`, which does not crash on shift count >= 64).
- **Actual**: Process panics at `crates/epsh/src/arith.rs:555:32` (`attempt to shift left with overflow`), exit `101`.
- **Severity**: crash

#### F-02
- **Crate**: `epsh`
- **Test name**: `arith_shift_negative_panics`
- **Exact input**: `echo $((1 << -1))`
- **Expected**: Exit `0`, stdout `-9223372036854775808\n` (matches `/usr/bin/dash`; must not panic).
- **Actual**: Process panics at `crates/epsh/src/arith.rs:555:32` (`attempt to shift left with overflow`), exit `101`.
- **Severity**: crash

#### F-03
- **Crate**: `epsh`
- **Test name**: `arith_signed_add_overflow_panics`
- **Exact input**: `echo $((9223372036854775807 + 1))`
- **Expected**: Exit `0`, stdout `-9223372036854775808\n` (wrapping two's-complement arithmetic, matching `/usr/bin/dash`).
- **Actual**: Process panics at `crates/epsh/src/arith.rs:557:33` (`attempt to add with overflow`), exit `101`. (The same unchecked `+`/`-`/`*` operators appear across `arith.rs` compound assignments as well.)
- **Severity**: crash

#### F-04
- **Crate**: `epsh`
- **Test name**: `arith_i64_min_negation_panics`
- **Exact input**: `a=-9223372036854775807; a=$((a - 1)); echo $((-a))`
- **Expected**: Exit `0`, stdout `-9223372036854775808\n` (matches `/usr/bin/dash`).
- **Actual**: Process panics at `crates/epsh/src/arith.rs:613:20` (`attempt to negate with overflow`), exit `101`.
- **Severity**: crash

#### F-05
- **Crate**: `epsh`
- **Test name**: `arith_i64_min_div_and_mod_neg1_panics`
- **Exact input**: `a=-9223372036854775807; a=$((a - 1)); echo $((a / -1))` and `echo $((a % -1))`
- **Expected**: Controlled arithmetic error or wrapping result without panicking the host Rust process (important for an embeddable library per `AGENTS.md`). Note: `/usr/bin/dash` dies with `SIGFPE` (`-8`) on x86_64.
- **Actual**: Panics at `crates/epsh/src/arith.rs:564:17` (`attempt to divide with overflow`) and `crates/epsh/src/arith.rs:570:17` (`attempt to calculate the remainder with overflow`), even in release builds (`panic = "abort"` aborts the embedder).
- **Severity**: crash

#### F-06
- **Crate**: `epsh`
- **Test name**: `arith_short_circuit_div_by_zero`
- **Exact input**: `echo $((0 && 1/0))`, `echo $((1 || 1/0))`, `echo $((1 ? 42 : 1/0))`
- **Expected**: Exit `0` with stdout `0\n`, `1\n`, `42\n` (`/usr/bin/dash`; `AGENTS.md` states `arith.rs` suppresses evaluation on non-taken branches via `noeval`).
- **Actual**: Exit `2`, stderr `epsh: arithmetic error: division by zero` (`apply_binop` does not check `noeval`).
- **Severity**: wrong result

#### F-07
- **Crate**: `epsh`
- **Test name**: `arith_invalid_octal_08_accepted`
- **Exact input**: `echo $((08))`
- **Expected**: Exit `2` (`/usr/bin/dash`: `arithmetic expression: expecting EOF: "08"`).
- **Actual**: Exit `0`, stdout `8\n` (`arith.rs` falls through to decimal parsing whenever the digit after `0` is `8` or `9`).
- **Severity**: wrong result

#### F-08
- **Crate**: `epsh`
- **Test name**: `arith_variable_whitespace_hex_octal_and_non_numeric`
- **Exact input**:
  - `x=' 42 '; echo $((x + 1))`
  - `x=0x10; echo $((x + 1))`
  - `x=010; echo $((x + 1))`
  - `x=abc; echo $((x))`
- **Expected** (`/usr/bin/dash`): `43\n` (rc `0`), `17\n` (rc `0`), `9\n` (rc `0`), and rc `2` (`Illegal number: abc`).
- **Actual**: `1\n` (rc `0`), `1\n` (rc `0`), `11\n` (rc `0`), and `0\n` (rc `0`). `get_var` uses plain `str::parse::<i64>().unwrap_or(0)` without trimming, base parsing, or error propagation.
- **Severity**: wrong result

#### F-09
- **Crate**: `epsh`
- **Test name**: `cmdsubst_case_pattern_paren`
- **Exact input**: `echo $(case x in x) echo ok;; esac)`
- **Expected**: Exit `0`, stdout `ok\n` (`/usr/bin/dash`).
- **Actual**: Exit `2`, stderr `epsh: 1:28: syntax error: unexpected token: SemiSemi` (the `)` of pattern `x)` prematurely terminates `$(...)`).
- **Severity**: wrong result

#### F-10
- **Crate**: `epsh`
- **Test name**: `cmdsubst_heredoc_containing_rparen`
- **Exact input**:
  ```sh
  echo $(cat <<EOF
  )
  EOF
  )
  ```
- **Expected**: Exit `0`, stdout `)\n` (`/usr/bin/dash`).
- **Actual**: Exit `2`, stderr `epsh: 4:1: syntax error: unexpected token: RParen` (`)` inside the heredoc body prematurely closes `$(...)`).
- **Severity**: wrong result

#### F-11
- **Crate**: `epsh`
- **Test name**: `ifs_mixed_whitespace_and_nonws_leading_delim`
- **Exact input**: `IFS=' :'; x=' : a : : b : '; set -- $x; printf '<%s>' "$@"; echo " ($#)"`
- **Expected**: Exit `0`, stdout `<><a><><b> (4)\n` (`/usr/bin/dash`).
- **Actual**: Exit `0`, stdout `<a><><b> (3)\n` (leading empty field before `:` after leading IFS whitespace is dropped).
- **Severity**: wrong result

#### F-12
- **Crate**: `epsh`
- **Test name**: `trap_exit_sees_exit_status_and_override`
- **Exact input**:
  - `trap 'echo S=$?' EXIT; (exit 42); exit 7`
  - `trap 'exit 9' EXIT; exit 3`
- **Expected** (`/usr/bin/dash`): first prints `S=7\n` with exit `7`; second exits `9`.
- **Actual**: first prints `S=42\n` with exit `7` (`$?` is not updated to `7` before running the EXIT trap); second exits `3` (`exit 9` inside EXIT trap does not override exit status).
- **Severity**: wrong result

#### F-13
- **Crate**: `epsh`
- **Test name**: `deep_function_recursion_stack_overflow`
- **Exact input**: `f() { f; }; f`
- **Expected**: Exit `2` with diagnostic (`/usr/bin/dash`: `Maximum function recursion depth (1000) reached`).
- **Actual**: Process aborts with stack overflow (`fatal runtime error: stack overflow, aborting`, signal `SIGABRT`).
- **Severity**: crash

#### F-14
- **Crate**: `epsh`
- **Test name**: `deep_nested_subshell_parens_stack_overflow`
- **Exact input**: 5000 nested `(` around `true` and 5000 matching `)`.
- **Expected**: Exit `0` (`/usr/bin/dash` handles it without crashing; at minimum a bounded syntax/nesting error rather than process abort).
- **Actual**: Recursive-descent parser aborts with stack overflow (`fatal runtime error: stack overflow, aborting`, signal `SIGABRT`).
- **Severity**: crash

#### F-15
- **Crate**: `epsh`
- **Test name**: `read_ignores_prefix_ifs_assignment`
- **Exact input**: `printf 'a:b\n' | (IFS=: read x y; printf '<%s><%s>\n' "$x" "$y")`
- **Expected**: Exit `0`, stdout `<a><b>\n` (`/usr/bin/dash`).
- **Actual**: Exit `0`, stdout `<a:b><>\n` (`IFS=:` prefix assignment is ignored by `read`).
- **Severity**: wrong result

#### F-16
- **Crate**: `epsh`
- **Test name**: `read_keeps_trailing_nonws_ifs_delim`
- **Exact input**: `printf 'a:b:\n' | (IFS=:; read x y; printf '<%s><%s>\n' "$x" "$y")`
- **Expected**: Exit `0`, stdout `<a><b>\n` (`/usr/bin/dash`).
- **Actual**: Exit `0`, stdout `<a><b:>\n` (trailing single non-whitespace IFS delimiter is not trimmed from the final variable).
- **Severity**: wrong result

#### F-17
- **Crate**: `epsh`
- **Test name**: `special_builtin_prefix_assignment_not_persisted`
- **Exact input**: `X=1 eval 'echo $X'; echo "after:$X"`
- **Expected**: Exit `0`, stdout `1\nafter:1\n` (`/usr/bin/dash` and POSIX special-builtin assignment persistence).
- **Actual**: Exit `0`, stdout `\nafter:\n` (`X=1` is neither visible inside `eval` nor persisted after it).
- **Severity**: wrong result

#### F-18
- **Crate**: `epsh`
- **Test name**: `test_three_arg_lparen_equals_lparen`
- **Exact input**: `[ '(' = '(' ]; echo $?`
- **Expected**: Exit `0`, stdout `0\n` (`/usr/bin/dash` and POSIX 3-argument `test` rule when `$2` is a binary operator).
- **Actual**: Exit `0`, stdout `2\n`, stderr `test: too many arguments`.
- **Severity**: wrong result

#### F-19
- **Crate**: `epsh`
- **Test name**: `test_integer_overflow_silent_match`
- **Exact input**: `[ 99999999999999999999 -eq 99999999999999999999 ]; echo $?`
- **Expected**: Exit `0`, stdout `2\n` (`/usr/bin/dash`: `[: Illegal number: 99999999999999999999`).
- **Actual**: Exit `0`, stdout `0\n` (overflowing integers silently evaluate as equal).
- **Severity**: wrong result

#### F-20
- **Crate**: `epsh`
- **Test name**: `shift_too_many_does_not_abort_noninteractive`
- **Exact input**: `set -- a b; shift 5; echo $?:$#`
- **Expected**: Exit `2`, empty stdout (`/usr/bin/dash`: `shift` is a POSIX special builtin, so failure aborts a non-interactive shell).
- **Actual**: Exit `0`, stdout `1:2\n` (execution continues after `shift` failure).
- **Severity**: wrong result

#### F-21
- **Crate**: `epsh`
- **Test name**: `readonly_for_loop_and_unset_do_not_abort`
- **Exact input**:
  - `readonly R=1; for R in a b; do echo $R; done; echo AFTER`
  - `readonly R=1; unset R; echo $?`
- **Expected**: Both exit `2` with empty stdout (`/usr/bin/dash`).
- **Actual**: First exits `0` and prints `AFTER\n`; second exits `0` and prints `1\n`.
- **Severity**: wrong result

#### F-22
- **Crate**: `epsh`
- **Test name**: `printf_posix_edge_cases`
- **Exact input**:
  - `printf '%d %x %o\n' 0x10 255 64`
  - `printf '%d\n' "'A"`
  - `printf '%b' 'ab\ccd' 'ef'`
  - `printf '%*s\n' 5 hi`
- **Expected** (`/usr/bin/dash`): `16 ff 100\n`, `65\n`, `ab`, `   hi\n`.
- **Actual**: `0 ff 100\n`, `0\n`, `ab\ccdef`, `%*s\n`.
- **Severity**: wrong result

#### F-23
- **Crate**: `epsh`
- **Test name**: `expand_prompt_trailing_backslash_leaks_delimiter`
- **Exact input**: `Shell::expand_prompt(&ShellBytes::from("hello\\"))`
- **Expected**: Prompt expands without leaking synthetic internal heredoc delimiters (`AGENTS.md`: `PS1` undergoes POSIX parameter expansion with heredoc-body quoting and falls back to literal on error).
- **Actual**: Returns `Ok("helloEPSH_PROMPT_EOF")` because the trailing `\` continues the line across the synthetic newline right into the `EPSH_PROMPT_EOF` delimiter (`crates/epsh/src/eval.rs:2147-2154`).
- **Severity**: wrong result

#### F-24
- **Crate**: `epsh`
- **Test name**: `bare_redirection_without_command_never_opens_file`
- **Exact input**: `> /tmp/.../epsh_created` (also `A=1 > /tmp/.../file`)
- **Expected**: File is created/truncated and exit status is `0` (`/usr/bin/dash`). Also affects `SHELLUX_POLICY`: `> /denied/path` silently succeeds with status `0` instead of reporting `PATH: denied by policy`.
- **Actual**: Exit `0`, file is never opened or created.
- **Severity**: wrong result

---

### `shellux` (`crates/shell/tests/adversarial.rs`)

#### F-25
- **Crate**: `shellux`
- **Test name**: `policy_path_command_deny_bypassed_by_non_normalized_paths`
- **Exact input**: `SHELLUX_POLICY` containing `default allow\ndeny command /bin/echo\n`; interactive commands `//bin/echo BYPASS_SLASH` and `/bin/./echo BYPASS_DOT`.
- **Expected**: Denied with `denied by policy` and exit `126` (`AGENTS.md` documents `env`/`xargs`/`sh -c`/symlinks/reads as non-goals, not lexical path normalization on `argv[0]`).
- **Actual**: Both `//bin/echo` and `/bin/./echo` execute and print their arguments because `Policy::command_action` (`crates/shell/src/policy.rs:129-139`) compares raw `argv0` and basename without lexical path normalization (unlike `write` rules).
- **Severity**: wrong result (policy bypass)

#### F-26
- **Crate**: `shellux`
- **Test name**: `ps1_trailing_backslash_leaks_synthetic_heredoc_delimiter`
- **Exact input**: Interactive `shellux` session with `PS1='PROMPT\'`.
- **Expected**: Prompt renders `PROMPT\` without internal artifacts (`AGENTS.md`).
- **Actual**: Prompt renders `PROMPTEPSH_PROMPT_EOF` (end-to-end manifestation of F-23).
- **Severity**: wrong result

#### F-27
- **Crate**: `shellux`
- **Test name**: `vt_rm_deletes_triple_hash_comment_line`
- **Exact input**: Vault file `[gt] Git\n### keep this section comment\ngit status\ngit log\n`, interactive command `vt rm gt 1`.
- **Expected**: Removes `git status` while preserving the `### keep this section comment` line (`AGENTS.md`: `vt` edits line by line keeping comments and order; `## TEXT` describes the next command, other `#` lines are comments).
- **Actual**: `### keep this section comment` is deleted from the vault file (end-to-end data loss caused by F-28).
- **Severity**: wrong result (data loss in user vault file)

---

### `shellux-vault` (`crates/vault/tests/adversarial.rs`)

#### F-28
- **Crate**: `shellux-vault`
- **Test name**: `triple_hash_comment_misparsed_as_description`
- **Exact input**: `[gt] Git\n### section divider\ngit status\n`
- **Expected**: `### section divider` is treated as a comment (`description == None`, `description_lines.is_empty()`), per `AGENTS.md`: "`## TEXT` describes the next command, other `#` lines are comments".
- **Actual**: `strip_prefix("##")` (`crates/vault/src/lib.rs:91`) matches `###`, setting `description = Some("# section divider")` and adding line 2 to `description_lines`.
- **Severity**: wrong result

#### F-29
- **Crate**: `shellux-vault`
- **Test name**: `double_bracket_command_aborts_rest_of_vault`
- **Exact input**: `[gt] Git\ngit status\n[[ -d .git ]] && git pull\ngit push\n`
- **Expected**: `[[ -d .git ]] && git pull` is either kept as a command or diagnosed on that line without discarding subsequent valid commands (`git push`).
- **Actual**: `vault_header` (`crates/vault/src/lib.rs:149-166`) classifies `[[ -d .git ]] && git pull` as `Err("invalid shortcut: [ -d .git ")` and switches the parser to `ParseState::Skipping`, silently dropping `git push` and all remaining commands in `[gt]`.
- **Severity**: wrong result

#### F-30
- **Crate**: `shellux-vault`
- **Test name**: `utf8_bom_breaks_first_vault_header`
- **Exact input**: `"\u{feff}[gt] Git\ngit status\n"`
- **Expected**: Leading UTF-8 BOM is stripped (as `crates/terminal/src/config.rs:85` already does) and `[gt]` parses cleanly.
- **Actual**: `raw.trim()` does not strip `\u{feff}`, producing diagnostics `"command outside a vault"` on lines 1 and 2 and yielding 0 vaults.
- **Severity**: wrong result

#### F-31
- **Crate**: `shellux-vault`
- **Test name**: `empty_double_hash_wipes_previous_description_while_keeping_line`
- **Exact input**: `[gt] Git\n## real description\n##\ngit status\n`
- **Expected**: Either keep the description or do not retain orphaned lines in `description_lines` when `description` is `None`.
- **Actual**: `description` becomes `None` while `description_lines` still records `[2, 3]` (`crates/vault/src/lib.rs:91-94`).
- **Severity**: wrong result

#### F-32
- **Crate**: `shellux-vault`
- **Test name**: `glob_command_starting_with_bracket_hijacks_as_vault_header`
- **Exact input**: `[gt] Git\n[ab]cmd --flag\n`
- **Expected**: `[ab]cmd --flag` (no whitespace after `]`) is treated as a shell command inside `[gt]`, not a new vault header `[SHORTCUT] NAME`.
- **Actual**: `vault_header` (`crates/vault/src/lib.rs:161`) does not require whitespace or end-of-line after `]`, creating a new vault `shortcut="ab"`, `name="cmd --flag"` and leaving `[gt]` empty.
- **Severity**: wrong result

---

### `nulix-core` (`crates/term-core/tests/adversarial.rs`)

#### F-33
- **Crate**: `nulix-core`
- **Test name**: `graphics_invalid_placement_on_transmit_display_permanently_locks_decoding`
- **Exact input**: `proto.ingest(b"Ga=T,f=32,s=1,v=1,i=1,C=2;AAAAAA==")` followed by `proto.ingest(b"Ga=t,f=32,s=1,v=1,i=2;AAAAAA==")`.
- **Expected**: First command returns `EINVAL`, second command returns `Ingest::Decode(_)`.
- **Actual**: `crates/term-core/src/graphics.rs:511-516` sets `self.decoding = true` *before* validating `placement_options(&metadata)`. Returning `Err` skips emitting `Ingest::Decode`, so `finish_decode()` is never called and every subsequent graphics command on the pane permanently fails with `EBUSY:image decode already in progress`.
- **Severity**: wrong result (permanent per-pane graphics DoS)

#### F-34
- **Crate**: `nulix-core`
- **Test name**: `graphics_quiet_mode_2_still_emits_ok_replies`
- **Exact input**: `reply(&ResponseContext { image_id: Some(7), image_number: None, placement_id: None, quiet: 2 }, Ok(()))`
- **Expected**: `None` (Kitty graphics protocol defines `q=1` as suppress OKs and `q=2` as suppress both OKs and errors).
- **Actual**: Returns `Some(b"\x1b_Gi=7;OK\x1b\\")` because `crates/term-core/src/graphics.rs:231` checks `(success && context.quiet == 1) || (!success && context.quiet == 2)` instead of `context.quiet >= 1` for success.
- **Severity**: wrong result

#### F-35
- **Crate**: `nulix-core`
- **Test name**: `graphics_delete_y_zero_underflows_to_negative_row`
- **Exact input**: `proto.ingest(b"Ga=d,d=p,x=0,y=0")` (and similarly `d=y,y=0`).
- **Expected**: Consistent handling of 0 for 1-based coordinates (either clamp both `x` and `y` to `0`, or reject `0` as `EINVAL`).
- **Actual**: `x=0` saturates to `column: 0` via `.saturating_sub(1)`, whereas `y=0` computes `0 as i64 - 1 = -1` (`crates/term-core/src/graphics.rs:909-913, 923-927`), producing `DeleteSelector::Cell { column: 0, row: -1 }`.
- **Severity**: wrong result

#### F-36
- **Crate**: `nulix-core`
- **Test name**: `renderer_next_vertex_buffer_capacity_overflows_and_panics`
- **Exact input**: `next_vertex_buffer_capacity_bytes(0, (usize::MAX / 2) + 2)`
- **Expected**: Returns a capacity `>= required_bytes` (or saturates) without panicking.
- **Actual**: Panics in `usize::next_power_of_two()` (`attempt to add with overflow`) at `crates/term-core/src/renderer.rs:430`.
- **Severity**: crash

#### F-37
- **Crate**: `nulix-core`
- **Test name**: `renderer_wheel_accumulator_poisoned_to_infinity`
- **Exact input**: `wheel.push_lines(1e308); wheel.push_lines(1e308); wheel.push_lines(-1.0)`
- **Expected**: Accumulator stays finite and does not remain permanently stuck returning `i32::MAX` for negative scrolls.
- **Actual**: `self.remainder + lines` overflows to `+inf` (`crates/term-core/src/renderer.rs:377-384`), setting `self.remainder = +inf`. Every subsequent `push_lines` call (including `-1.0`) returns `i32::MAX` forever.
- **Severity**: wrong result

#### F-38
- **Crate**: `nulix-core`
- **Test name**: `control_split_non_string_direction_reports_missing_instead_of_invalid`
- **Exact input**: `{"v":1,"id":1,"cmd":"split","direction":123}` and `{"v":1,"id":1,"cmd":"split","direction":null}`
- **Expected**: `ControlErrorCode::InvalidArguments` (consistent with `send-text` and `get-text` when a required/typed field is present with a non-string JSON type).
- **Actual**: Returns `ControlErrorCode::MissingArguments` because `crates/term-core/src/control.rs:234-239` uses `object.get("direction").and_then(Value::as_str)` and maps `None` directly to `MissingArguments` without checking `object.contains_key("direction")`.
- **Severity**: wrong result

#### F-39
- **Crate**: `nulix-core`
- **Test name**: `layout_nested_split_exact_min_width_hides_pane_and_draws_orphan_divider`
- **Exact input**: `LayoutTree::new(Rect::new(0, 0, 200, 100), CellSize::new(10, 10), 5, 4, 2)`; split `p1` horizontally -> `p2`; split `p1` horizontally -> `p3`; `resize_window(Rect::new(0, 0, 130, 100))`; query `layout(p2)` and `divider_rects(p2)`.
- **Expected** (`AGENTS.md`): On a shrink, the focused branch is kept visible if it meets minimum size, and dividers exist only between visible panes.
- **Actual**: `minimum_pixels(root).width` is `(40+5+40)+5+40 = 130`, so `fits(root, 130)` is `true`. However, `child_rects` (`crates/term-core/src/layout.rs:449-456`) rounds `min_first = ceil(85/10) = 9` cells (`90px`), leaving only `3` cells (`30px < 40px`) for `p2`. Thus focused pane `p2` is marked `hidden: true` while `divider_rects(p2)` still emits a divider at `x = 90` bordering a hidden pane.
- **Severity**: wrong result

#### F-40
- **Crate**: `nulix-core`
- **Test name**: `placements_huge_rows_wraps_i64_negative`
- **Exact input**: `Placement::new(1, Some(1), GridAnchor { screen: Primary, line: 0, column: 0 }, ..., CellSize { columns: 1, rows: usize::MAX }, (0, 0), 0)` queried with `store.visible(Viewport { screen: Primary, top_row: 0, rows: 10, columns: 10 })`.
- **Expected**: 1 visible placement covering rows `0..10`.
- **Actual**: `0` visible placements because `placement.cells.rows as i64` (`crates/term-core/src/placements.rs:263, 303, 332, 347`) wraps `usize::MAX` to `-1`, making `row_end = -1 < row_start = 0`.
- **Severity**: wrong result

---

### `nulix` Private Binary Module (`crates/terminal/src/sidebar.rs` — code inspection)

`sidebar.rs` is compiled only inside the `nulix` binary (`src/main.rs`) and is not exported from `crates/terminal/src/lib.rs`, so it cannot be called from `crates/terminal/tests/adversarial.rs` without editing `src/`. Below are the confirmed edge-case defects found by auditing `crates/terminal/src/sidebar.rs`:

#### F-41
- **Crate**: `nulix` (`crates/terminal/src/sidebar.rs:571-583`)
- **Function**: `branch_from_head` (private)
- **Exact input**: `"ref:"`, `"ref:   "`, or `"ref: refs/heads/"`
- **Expected**: `None` (no branch name; compare with `crates/shell/src/prompt.rs:142`, which checks `(!branch.is_empty()).then(...)`).
- **Actual**: Returns `Some(String::new())`, causing `Painter::spaces` (`sidebar.rs:323`) to treat `space.branch.is_some()` as true and allocate an empty 2-row space entry.
- **Severity**: cosmetic / wrong result

#### F-42
- **Crate**: `nulix` (`crates/terminal/src/sidebar.rs:571-583`)
- **Function**: `branch_from_head` (private)
- **Exact input**: `"ref: refs/heads/main\ngarbage"`
- **Expected**: Either `Some("main")` (first line) or `None` (malformed multi-line `HEAD`), never an embedded newline in a sidebar label.
- **Actual**: `head.trim()` only strips leading/trailing whitespace, returning `Some("main\ngarbage")`.
- **Severity**: wrong result

#### F-43
- **Crate**: `nulix` (`crates/terminal/src/sidebar.rs:554-565`)
- **Function**: `git_branch` (private)
- **Exact input**: A `.git` file containing `"gitdir: ../real_git\nextra: line\n"`, or a multi-megabyte `.git`/`HEAD` file.
- **Expected**: Parse only the first line for `gitdir:` and bound metadata file reads (as `crates/shell/src/prompt.rs:148` does with a 4 KiB cap).
- **Actual**: `text.strip_prefix("gitdir:")?.trim()` includes `\nextra: line` in the path (failing to locate `HEAD`), and both `.git` and `HEAD` are read with unbounded `std::fs::read_to_string`.
- **Severity**: wrong result

---

## Areas Attacked That Held Up

- **`epsh` quoting, nested backticks, and `${var#pattern}`**: Nested escaped backticks `` `echo \`echo hi\`` ``, `${x:-"a b"}`, `${x:-\}}`, `$(echo ')')`, `$(# )\necho ok)`, `${x#[!a]}`, `${x#[]]}`, quoted glob patterns (`${x#"*"}`), `case` brackets (`[^a]`, `[!a]`, `[a-]`, `[]]`, unclosed `[a`), non-UTF-8 byte round-trips (variables, `${x#?}`, `case`, `IFS`), 500 KiB single-line inputs, heredocs with quoted delimiters and pipelines, and `set -e` across functions/subshells/pipelines/command substitutions all matched `/usr/bin/dash`.
- **`epsh::Shell::expand_prompt` & `shellux` `PS1` code-execution guard**: Direct `$(...)`, backticks `` `...` ``, `$((...))`, and nested variants (`${x:-$(...)}`, `${x#$(...)}`, `${x+`...`}`, `${x:-$((1+1))}`) are all rejected and never execute commands.
- **`shellux` `SHELLUX_POLICY` enforcement**: Command denials via direct calls, `command`, `command -p`, `command --`, `eval`, `$(...)`, pipelines, and subshells all block without opening redirections; write denials via `>`, `>>`, `>|`, `<>`, compound redirections `{ ...; } >`, `(...) >`, `exec 3>`, and lexically unnormalized paths (`/dir/./sub/../denied.txt`) all block and leave no files behind.
- **`shellux` aliases**: Mutual recursion with trailing blanks (`alias a='b '; alias b='a '`), trailing blank next-word expansion, whole-line expansion before execution (`unalias u; u`), and UTF-8 multi-byte text before aliases (`echo 🚀; ll`) all held up.
- **`shellux` `vt` builtin**: Symlinked vault targets, symlink at `FILE.bak` (replaced safely without clobbering the symlink target), `0400` vault permission preservation with `0600` `.bak`, duplicate header refusal for `vt add`/`vt rm`, and rejection of `#` / `[header]` single-arg commands all held up.
- **`shellux-vault`**: `[ -f ... ]` commands, bare `[`, CRLF endings, Unicode names/descriptions, shortcut character validation, `default_path` env resolution, and 10,000-command files all held up.
- **`nulix-core`**:
  - `next_vertex_buffer_capacity_bytes(0, 0)` returns `1` cleanly; `scaled_font_size` handles `NaN`, negative, and `0.0`.
  - `control::parse_request` rejects >1 MiB lines, malformed JSON, non-object JSON, unknown versions (`0`, `999`), negative IDs, extra fields, and invalid `ui` modes.
  - `osc::Observer` handles byte-by-byte splits across OSC 7 and OSC 133 `A`/`B`/`C`/`D`, discards >4 KiB payloads and resynchronizes, and recovers from CAN/SUB aborts, bad `%ZZ`, and overflowing `D` exit codes.
  - `graphics::GraphicsProtocol` rejects duplicate/unknown keys, zero/oversized dimensions (`s=0`, `v=0`, `10001x1`, `10000x10000`), bad base64, shared memory (`t=s`), invalid `m=2`, and illegal keys on continuation chunks.
  - `layout::LayoutTree` splits cleanly until `SplitError::MinimumSize`, returns `CloseResult::LastPane` on closing the final pane, hides all panes on a `0x0` window, and clamps `CellSize::new(0, 0)` to `1x1`.
- **`nulix`**:
  - `config::parse_config` strips UTF-8 BOM and diagnoses `NaN`/`inf`/out-of-range `font_size`, out-of-range `scrollback`, malformed `color*` keys (`color00`, `color+1`, `color16`, bad hex), empty values, missing `=`, and unknown keys.
  - `control::validate_session_name` rejects empty, 65-byte, traversal (`../`), slash, space, NUL, and non-ASCII names.
  - `control::ControlServer` rejects group/world-accessible directories (`0777`), returns `LINE_TOO_LARGE` for >1 MiB lines and `MALFORMED_JSON` for broken JSON, and remains healthy for subsequent valid requests.
  - `sidebar::parse_stat` (code inspection) safely handles `comm` containing spaces and `)` via `find('(')` + `rfind(')')` and `stat.get(open + 1..close)?`, returning `None` without panicking on reversed `")("` or truncated lines.

## Commands Run and Results

1. `cargo test --workspace --no-fail-fast 2>&1 | grep -E "^test .* FAILED|test result:"`
   - Result: exit `0`; every workspace test suite passed (`0 failed`).
2. `cargo test -p epsh --test adversarial`
   - Result: `ok. 9 passed; 0 failed; 24 ignored` (0.14s)
3. `cargo test -p epsh --test adversarial -- --ignored`
   - Result: `FAILED. 0 passed; 24 failed; 0 ignored` (0.17s)
4. `cargo test -p shellux --test adversarial`
   - Result: `ok. 4 passed; 0 failed; 3 ignored` (6.14s)
5. `cargo test -p shellux --test adversarial -- --ignored`
   - Result: `FAILED. 0 passed; 3 failed; 0 ignored` (1.42s)
6. `cargo test -p shellux-vault --test adversarial`
   - Result: `ok. 5 passed; 0 failed; 5 ignored` (0.00s)
7. `cargo test -p shellux-vault --test adversarial -- --ignored`
   - Result: `FAILED. 0 passed; 5 failed; 0 ignored` (0.00s)
8. `cargo test -p nulix-core --test adversarial`
   - Result: `ok. 5 passed; 0 failed; 8 ignored` (0.00s)
9. `cargo test -p nulix-core --test adversarial -- --ignored`
   - Result: `FAILED. 0 passed; 8 failed; 0 ignored` (0.00s)
10. `cargo test -p nulix --test adversarial`
    - Result: `ok. 4 passed; 0 failed; 0 ignored` (0.06s)
11. `cargo clippy --workspace --all-targets -- -D warnings`
    - Result: exit `0` (clean)
12. `cargo fmt --all -- --check`
    - Result: exit `0` (clean)

Total findings: **43** (40 executable `#[ignore = "finding: ..."]` tests + 3 private-function findings in `crates/terminal/src/sidebar.rs`).
