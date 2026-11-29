//! Adversarial tests targeting edge cases in `epsh` and comparing behavior against `/usr/bin/dash`.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use epsh::eval::Shell;
use epsh::shell_bytes::ShellBytes;

const TEST_TIMEOUT: Duration = Duration::from_secs(5);
const DASH: &str = "/usr/bin/dash";

#[derive(Debug, PartialEq, Eq)]
struct RunResult {
    status: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    timed_out: bool,
}

fn run_shell_stdin(bin: &str, script: &[u8]) -> RunResult {
    let mut child = Command::new(bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|err| panic!("failed to spawn {bin}: {err}"));

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(script);
    }

    let deadline = Instant::now() + TEST_TIMEOUT;
    loop {
        match child.try_wait().expect("try_wait failed") {
            Some(_) => {
                let output = child.wait_with_output().expect("wait_with_output failed");
                return RunResult {
                    status: output.status.code(),
                    stdout: output.stdout,
                    stderr: output.stderr,
                    timed_out: false,
                };
            }
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let output = child.wait_with_output().expect("wait after kill failed");
                return RunResult {
                    status: output.status.code(),
                    stdout: output.stdout,
                    stderr: output.stderr,
                    timed_out: true,
                };
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

fn epsh_bin() -> &'static str {
    env!("CARGO_BIN_EXE_epsh")
}

fn assert_matches_dash(script: &[u8]) {
    let dash = run_shell_stdin(DASH, script);
    let epsh = run_shell_stdin(epsh_bin(), script);
    assert!(
        !dash.timed_out,
        "dash timed out on {:?}",
        String::from_utf8_lossy(script)
    );
    assert!(
        !epsh.timed_out,
        "epsh timed out on {:?}",
        String::from_utf8_lossy(script)
    );
    assert_eq!(
        (epsh.status, &epsh.stdout),
        (dash.status, &dash.stdout),
        "epsh diverged from dash for {:?}\ndash stderr: {}\nepsh stderr: {}",
        String::from_utf8_lossy(script),
        String::from_utf8_lossy(&dash.stderr),
        String::from_utf8_lossy(&epsh.stderr),
    );
}

// ============================================================================
// Findings (known failures — ignored so default `cargo test` stays green)
// ============================================================================

#[test]
fn arith_shift_left_64_panics() {
    assert_matches_dash(b"echo $((1 << 64))\n");
}

#[test]
fn arith_shift_negative_panics() {
    assert_matches_dash(b"echo $((1 << -1))\n");
}

#[test]
fn arith_signed_add_overflow_panics() {
    assert_matches_dash(b"echo $((9223372036854775807 + 1))\n");
}

#[test]
fn arith_i64_min_negation_panics() {
    assert_matches_dash(b"a=-9223372036854775807; a=$((a - 1)); echo $((-a))\n");
}

#[test]
fn arith_i64_min_div_and_mod_neg1_panics() {
    let div = run_shell_stdin(
        epsh_bin(),
        b"a=-9223372036854775807; a=$((a - 1)); echo $((a / -1))\n",
    );
    assert!(
        !String::from_utf8_lossy(&div.stderr).contains("panicked at"),
        "epsh panicked on i64::MIN / -1: {}",
        String::from_utf8_lossy(&div.stderr)
    );
    let rem = run_shell_stdin(
        epsh_bin(),
        b"a=-9223372036854775807; a=$((a - 1)); echo $((a % -1))\n",
    );
    assert!(
        !String::from_utf8_lossy(&rem.stderr).contains("panicked at"),
        "epsh panicked on i64::MIN % -1: {}",
        String::from_utf8_lossy(&rem.stderr)
    );
    // Wrapping results: MIN / -1 stays MIN, MIN % -1 is 0.
    assert_eq!(div.stdout, b"-9223372036854775808\n");
    assert_eq!(rem.stdout, b"0\n");
}

#[test]
fn arith_compound_assignments_wrap_like_dash() {
    let out = run_shell_stdin(
        epsh_bin(),
        b"a=9223372036854775807; : $((a += 1)); echo $a\n\
          b=1; : $((b <<= 64)); echo $b\n\
          c=-9223372036854775807; : $((c -= 2)); echo $c\n\
          d=4; : $((d *= 3)); : $((d /= 2)); : $((d %= 4)); echo $d\n",
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "-9223372036854775808\n1\n9223372036854775807\n2\n",
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn arith_short_circuit_div_by_zero() {
    assert_matches_dash(b"echo $((0 && 1/0))\n");
    assert_matches_dash(b"echo $((1 || 1/0))\n");
    assert_matches_dash(b"echo $((1 ? 42 : 1/0))\n");
}

#[test]
fn arith_invalid_octal_08_accepted() {
    assert_matches_dash(b"echo $((08))\n");
    assert_matches_dash(b"echo $((099))\n");
    assert_matches_dash(b"echo $((0x))\n");
    // Valid literals keep working.
    assert_matches_dash(b"echo $((010 + 0x1f + 0X1F + 7 + 0))\n");
}

#[test]
fn arith_variable_whitespace_hex_octal_and_non_numeric() {
    assert_matches_dash(b"x=' 42 '; echo $((x + 1))\n");
    assert_matches_dash(b"x=0x10; echo $((x + 1))\n");
    assert_matches_dash(b"x=010; echo $((x + 1))\n");
    assert_matches_dash(b"x=abc; echo $((x))\n");
    assert_matches_dash(b"x=08; echo $((x))\n");
    assert_matches_dash(b"x='1 2'; echo $((x))\n");
    assert_matches_dash(b"x=abc; echo $((x += 1))\n");
    // Previous behaviour: decimal, negative, empty and unset variables, an
    // unevaluated branch, and assignment over a non-number.
    assert_matches_dash(b"x=-5; y=; unset z; echo $((x + y + z + 12))\n");
    assert_matches_dash(b"x=abc; echo $((0 && x)) $((1 || x)) $((1 ? 2 : x))\n");
    assert_matches_dash(b"x=abc; echo $((x = 3)); echo $x\n");
}

#[test]
fn cmdsubst_case_pattern_paren() {
    assert_matches_dash(b"echo $(case x in x) echo ok;; esac)\n");
    assert_matches_dash(b"x=$(case a in b) echo no;; *) echo star;; esac); echo \"$x\"\n");
    assert_matches_dash(b"echo $( (case x in x) echo sub;; esac) )\n");
    assert_matches_dash(b"echo $(echo $(case y in y) echo in;; esac) out)\n");
    // Previous behaviour: plain, parenthesised-pattern and function bodies.
    assert_matches_dash(b"echo $(case x in (x) echo p;; esac)\n");
    assert_matches_dash(b"echo $(echo plain) $(f() { echo fn; }; f) $( (echo sub) )\n");
}

#[test]
fn cmdsubst_heredoc_containing_rparen() {
    assert_matches_dash(b"echo $(cat <<EOF\n)\nEOF\n)\n");
    assert_matches_dash(b"echo $(cat <<EOF\na)b\nEOF\n) done\n");
}

#[test]
fn cmdsubst_heredoc_body_after_the_closing_paren() {
    // The here-document starts after the line holding `)`, so that `)`
    // closes the substitution.
    assert_matches_dash(b"x=$(echo <<EOF)\nhi\nEOF\necho \"[$x]\"\n");
    assert_matches_dash(b"echo $(cat <<EOF)\nbody\nEOF\necho next\n");
    assert_matches_dash(b"echo $(cat <<EOF; echo two)\nbody\nEOF\n");
    // Parentheses inside a body that is inside the substitution.
    assert_matches_dash(b"echo $(cat <<EOF\na ) b ( c\nEOF\n)\n");
    assert_matches_dash(b"echo $(cat <<EOF\n(\nEOF\n)\n");
}

#[test]
fn ifs_mixed_whitespace_and_nonws_leading_delim() {
    assert_matches_dash(
        b"IFS=' :'; x=' : a : : b : '; set -- $x; printf '<%s>' \"$@\"; echo \" ($#)\"\n",
    );
    assert_matches_dash(
        b"IFS=' :'; x='a:'; y=' :b'; set -- $x$y; printf '<%s>' \"$@\"; echo \" ($#)\"\n",
    );
    // Previous behaviour: whitespace around one delimiter, and a literal prefix.
    assert_matches_dash(
        b"IFS=' :'; x='a : b  c'; set -- $x z$x; printf '<%s>' \"$@\"; echo \" ($#)\"\n",
    );
}

#[test]
fn trap_exit_sees_exit_status_and_override() {
    assert_matches_dash(b"trap 'echo S=$?' EXIT; (exit 42); exit 7\n");
    assert_matches_dash(b"trap 'exit 9' EXIT; exit 3\n");
    assert_matches_dash(b"trap 'false; exit' EXIT; exit 3\n");
    assert_matches_dash(b"trap 'exit 5' EXIT; false\n");
    assert_matches_dash(b"trap 'exit 9' EXIT; set -e; false\n");
    assert_matches_dash(b"trap 'echo S=$?; exit 4' EXIT; echo ${x?no}\n");
    assert_matches_dash(b"(trap 'exit 6' EXIT; exit 1); echo sub=$?\n");
    assert_matches_dash(b"x=$(trap 'echo T$?' EXIT; exit 3); echo \"$x $?\"\n");
    // Previous behaviour: a trap that does not exit keeps the exit status.
    assert_matches_dash(b"trap 'echo bye; false' EXIT; echo hi; exit 3\n");
    assert_matches_dash(b"trap 'echo $?' EXIT; false\n");
}

#[test]
fn deep_function_recursion_stack_overflow() {
    assert_matches_dash(b"f() { f; }; f\n");
    let out = run_shell_stdin(epsh_bin(), b"f() { f; }; f\n");
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("maximum function recursion depth (1000) reached"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn bounded_function_recursion_below_the_limit_still_runs() {
    assert_matches_dash(b"n=0; f() { n=$((n+1)); [ $n -lt 900 ] && f; }; f; echo $n\n");
}

#[test]
fn deep_nested_subshell_parens_stack_overflow() {
    let nested = |depth: usize| {
        let mut script = Vec::with_capacity(2 * depth + 10);
        script.extend(std::iter::repeat_n(b'(', depth));
        script.extend_from_slice(b"echo ok");
        script.extend(std::iter::repeat_n(b')', depth));
        script.push(b'\n');
        script
    };
    // Past the nesting limit: a syntax error, never a stack overflow abort.
    let deep = run_shell_stdin(epsh_bin(), &nested(5000));
    assert!(!deep.timed_out);
    assert_eq!(
        deep.status,
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&deep.stderr)
    );
    assert!(deep.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&deep.stderr).contains("nested more than 1000 levels"),
        "stderr: {}",
        String::from_utf8_lossy(&deep.stderr)
    );
    // Below it, deep nesting still runs.
    let fine = run_shell_stdin(epsh_bin(), &nested(900));
    assert_eq!((fine.status, fine.stdout), (Some(0), b"ok\n".to_vec()));
}

#[test]
fn read_ignores_prefix_ifs_assignment() {
    assert_matches_dash(
        b"printf 'a:b\\n' | (IFS=: read x y; printf '<%s><%s>\\n' \"$x\" \"$y\")\n",
    );
    // The prefix IFS lasts only for `read`; a plain `read` keeps splitting
    // on the default IFS.
    assert_matches_dash(
        b"printf 'a:b\\nc d\\n' | (IFS=: read x y; read p q; printf '<%s><%s><%s><%s>\\n' \"$x\" \"$y\" \"$p\" \"$q\")\n",
    );
}

#[test]
fn read_keeps_trailing_nonws_ifs_delim() {
    assert_matches_dash(
        b"printf 'a:b:\\n' | (IFS=:; read x y; printf '<%s><%s>\\n' \"$x\" \"$y\")\n",
    );
    // More than one field left keeps the rest as typed; a single variable
    // and whitespace delimiters follow the same rule.
    for line in [
        "a:b::",
        "a:b:c:",
        "a:b: ",
        "a::",
        "a:",
        ":",
        "a::b",
        " a : b : ",
    ] {
        for ifs in [":", " :"] {
            assert_matches_dash(
                format!(
                    "printf '%s\\n' '{line}' | (IFS='{ifs}'; read x y; read_status=$?; printf '<%s><%s>%s\\n' \"$x\" \"$y\" $read_status)\n\
                     printf '%s\\n' '{line}' | (IFS='{ifs}'; read x; printf '<%s>\\n' \"$x\")\n"
                )
                .as_bytes(),
            );
        }
    }
    // Previous behaviour: default IFS with more fields than variables.
    assert_matches_dash(
        b"printf '  p q  r s  \\n' | (read x y; printf '<%s><%s>\\n' \"$x\" \"$y\")\n",
    );
}

#[test]
fn special_builtin_prefix_assignment_not_persisted() {
    assert_matches_dash(b"X=1 eval 'echo $X'; echo \"after:$X\"\n");
    assert_matches_dash(b"X=1 :; Y=2 set -- a; echo \"<$X><$Y>\"\n");
    // Regular builtins see the assignment only while they run.
    assert_matches_dash(b"X=0; X=1 true; Y=1 printf '%s\\n' x; echo \"<$X><$Y>\"\n");
    assert_matches_dash(b"X=1 command eval 'echo $X'; echo \"<$X>\"\n");
    // Assignments apply in order, before regular and special builtins alike.
    assert_matches_dash(b"FOO=abc; FOO=123 BAR=$FOO eval 'echo $BAR'; echo $FOO $BAR\n");
    assert_matches_dash(
        b"FOO=abc; FOO=123 BAR=$FOO command eval 'echo $BAR'; echo $FOO \"<$BAR>\"\n",
    );
    // A readonly prefix assignment aborts a non-interactive shell.
    assert_matches_dash(b"readonly R=1; R=2 true; echo after\n");
    assert_matches_dash(b"readonly R=1; R=2 eval :; echo after\n");
}

#[test]
fn test_three_arg_lparen_equals_lparen() {
    assert_matches_dash(b"[ '(' = '(' ]; echo $?\n");
    for expr in [
        "'(' = ')'",
        "'(' -a ')'",
        "! = !",
        "! ! x",
        "x -a ''",
        "'' -o x",
        "! x = y",
        "'('",
        "! '('",
        // Previous behaviour with 1, 2 and 4 arguments and longer lists.
        "x",
        "''",
        "-n x",
        "! -z ''",
        "'(' x ')'",
        "'(' -z x ')'",
        "! '(' x ')'",
        "-n x -a -z ''",
        "3 -gt 2 -a '(' 1 -lt 2 ')'",
    ] {
        assert_matches_dash(format!("[ {expr} ]; echo $?\n").as_bytes());
    }
}

#[test]
fn test_integer_overflow_silent_match() {
    assert_matches_dash(b"[ 99999999999999999999 -eq 99999999999999999999 ]; echo $?\n");
    for expr in [
        "abc -eq 0",
        "'' -eq 0",
        "0x10 -eq 16",
        "1 -eq 1 -a 2x -eq 2",
        // Previous behaviour: decimal operands with sign, zeros and blanks.
        "' 5 ' -eq 5",
        "010 -eq 10",
        "+5 -eq 5",
        "-9223372036854775808 -lt 0",
        "3 -ne 4",
    ] {
        assert_matches_dash(format!("[ {expr} ]; echo $?\n").as_bytes());
    }
}

#[test]
fn shift_too_many_does_not_abort_noninteractive() {
    assert_matches_dash(b"set -- a b; shift 5; echo $?:$#\n");
    assert_matches_dash(b"set -- a b; shift abc; echo $?:$#\n");
    assert_matches_dash(b"set -- 1 2 3; shift ' 2'; echo $#; shift '1 '; echo $#\n");
    assert_matches_dash(b"set -- a b; shift 5 || echo caught; echo after\n");
    // A subshell or `command` contains the abort; shifting within range works.
    assert_matches_dash(b"set -- a b; (shift 5); echo sub:$?; command shift 5; echo cmd:$?\n");
    assert_matches_dash(
        b"set -- a b c; shift; echo $#:$1; shift 2; echo $#; shift 0; echo $?:$#\n",
    );
}

#[test]
fn readonly_for_loop_and_unset_do_not_abort() {
    assert_matches_dash(b"readonly R=1; for R in a b; do echo $R; done; echo AFTER\n");
    assert_matches_dash(b"readonly R=1; unset R; echo $?\n");
    assert_matches_dash(b"readonly R=1; readonly R=2; echo AFTER\n");
    assert_matches_dash(b"readonly R=1; export R=2; echo AFTER\n");
    // Previous behaviour: ordinary loops, unset and export still work.
    assert_matches_dash(
        b"for R in a b; do echo $R; done; X=1; unset X Y; echo \"<$X>$?\"; export E=2; echo $E\n",
    );
}

#[test]
fn printf_posix_edge_cases() {
    assert_matches_dash(b"printf '%d %x %o\\n' 0x10 255 64\n");
    assert_matches_dash(b"printf '%d\\n' \"'A\"\n");
    assert_matches_dash(b"printf '%b' 'ab\\ccd' 'ef'\n");
    assert_matches_dash(b"printf '%*s\\n' 5 hi\n");
    assert_matches_dash(b"printf '%s %b\\n' x 'q\\cz' y w; echo \" rc=$?\"\n");
    assert_matches_dash(
        b"printf '%*s|%-*s|%*s|%.*s|%*.*s|%*d|\\n' 5 hi 5 hi -5 hi 2 hello 6 2 hello 4 2\n",
    );
    assert_matches_dash(
        b"printf '%d|' abc 12abc '' ' 7' 010 -0x10 \"'\" '\"B' 99999999999999999999; echo \" rc=$?\"\n",
    );
    assert_matches_dash(b"printf '%b|' 'a\\nb' '\\0101' '\\101' 'x\\\\cy' 'tail\\'; echo\n");
    assert_matches_dash(b"printf '%u %u %#x %#o %X\\n' 5 -1 255 8 255\n");
    // Previous behaviour: decimal operands, flags, widths and reuse.
    assert_matches_dash(
        b"printf '%5d|%-5d|%05d|%+d|% d|%.3d|%5.3d|%.2s|%5b|%5c|\\n' 42 42 42 42 42 5 5 abcdef x a\n",
    );
    assert_matches_dash(b"printf '%s-%s\\n' a b c; printf '%d %d|\\n' 1; echo \"rc=$?\"\n");
}

#[test]
fn expand_prompt_trailing_backslash_leaks_delimiter() {
    let mut shell = Shell::builder().env_clear().build();
    let expand = |shell: &mut Shell, text: &str| {
        shell
            .expand_prompt(&ShellBytes::from(text))
            .map(|expanded| expanded.to_string_lossy().into_owned())
            .map_err(|error| error.to_string())
    };
    // A lone trailing backslash stays literal, as do the other prompts.
    assert_eq!(expand(&mut shell, "hello\\"), Ok("hello\\".to_owned()));
    assert_eq!(expand(&mut shell, "a\\\\"), Ok("a\\".to_owned()));
    assert_eq!(expand(&mut shell, "a\\\\\\"), Ok("a\\\\".to_owned()));
    assert_eq!(expand(&mut shell, "x\\$y"), Ok("x$y".to_owned()));
}

#[test]
fn bare_redirection_failure_continues_with_status_2() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    let m = missing.display();
    assert_matches_dash(format!("< {m}; echo st:$?\n").as_bytes());
    assert_matches_dash(format!("< {m} || echo alt; echo st:$?\n").as_bytes());
    assert_matches_dash(format!("A=1 < {m}; echo \"st:$? A:$A\"\n").as_bytes());
    assert_matches_dash(format!("set -e; < {m}; echo unreachable\n").as_bytes());
}

#[test]
fn bare_redirection_without_command_never_opens_file() {
    let dir = tempfile::tempdir().unwrap();
    let dash_file = dir.path().join("dash_created");
    let epsh_file = dir.path().join("epsh_created");

    let dash = run_shell_stdin(DASH, format!("> {}\n", dash_file.display()).as_bytes());
    let epsh = run_shell_stdin(
        epsh_bin(),
        format!("> {}\n", epsh_file.display()).as_bytes(),
    );
    assert_eq!(dash.status, Some(0));
    assert_eq!(epsh.status, Some(0));
    assert!(dash_file.exists(), "dash should create file on '> file'");
    assert!(
        epsh_file.exists(),
        "epsh failed to create file on bare redirection '> file'"
    );
    // Truncation, assignments, appends and descriptor restoration match dash.
    let target = dir.path().join("target");
    let script = format!(
        "echo data > {t}; > {t}; wc -c < {t}; A=$(echo x) >> {t}; echo \"$A\"; \
         echo more >> {t}; 3> {t}; cat {t}; echo hi > {t}; B=$(cat) < {t}; echo \"$B\"; \
         X=a Y=b; X=$Y Y=$X > {t}; echo $X $Y\n",
        t = target.display()
    );
    assert_matches_dash(script.as_bytes());
}

// ============================================================================
// Adversarial tests that currently pass (areas attacked that held up)
// ============================================================================

#[test]
fn quoting_nested_backticks_and_dquote_param() {
    assert_matches_dash(br#"echo `echo \`echo hi\``"#);
    assert_matches_dash(br#"unset x; echo "${x:-"a b"}""#);
    assert_matches_dash(br#"echo "${x:-\}}""#);
    assert_matches_dash(b"echo $(echo ')') $(echo \")\") $(echo \\))\n");
    assert_matches_dash(b"echo $(# )\necho ok)\n");
}

#[test]
fn param_trim_brackets_and_quoted_globs() {
    assert_matches_dash(b"x='abc'; echo \"${x#[!a]}\" \"${x#[!b]}\"\n");
    assert_matches_dash(b"x=']abc'; echo \"${x#[]]}\"\n");
    assert_matches_dash(b"x='*a*'; echo \"${x#\"*\"}\"\n");
    assert_matches_dash(b"x='a*b'; p='*'; echo \"${x#$p}\" \"${x#\"$p\"}\"\n");
    assert_matches_dash(b"x=''; echo \"<${x#*}>\"\n");
}

#[test]
fn ifs_unset_null_and_star_expansion() {
    assert_matches_dash(b"IFS=:; x=':a::b:'; set -- $x; printf '<%s>' \"$@\"; echo \" ($#)\"\n");
    assert_matches_dash(
        b"unset IFS; x='  a\tb\nc  '; set -- $x; printf '<%s>' \"$@\"; echo \" ($#)\"\n",
    );
    assert_matches_dash(b"IFS=''; x='a b c'; set -- $x; printf '<%s>' \"$@\"; echo \" ($#)\"\n");
    assert_matches_dash(b"IFS=:; set -- a b c; echo \"$*\"\n");
    assert_matches_dash(b"IFS=''; set -- a b c; echo \"$*\"\n");
}

#[test]
fn errexit_functions_subshells_pipelines_and_cmdsubst() {
    assert_matches_dash(
        b"set -e; f() { false; echo REACHED; }; if f; then echo T; else echo F; fi\n",
    );
    assert_matches_dash(b"set -e; f() { false; echo REACHED; }; f && echo OK; echo AFTER\n");
    assert_matches_dash(b"set -e; (false; echo REACHED) || echo CAUGHT\n");
    assert_matches_dash(b"set -e; ! false; echo OK\n");
    assert_matches_dash(b"set -e; x=$(false); echo REACHED\n");
    assert_matches_dash(b"set -e; false | true; echo OK\n");
    assert_matches_dash(
        b"set -e; if eval 'false; echo AFTER_FALSE'; then echo T; else echo F; fi\n",
    );
}

#[test]
fn case_brackets_and_unclosed_bracket_literal() {
    // POSIX leaves `[^...]` unspecified and dash versions disagree (0.5.11
    // negates, 0.5.12 reads `^` literally), so epsh's choice is pinned
    // instead: `^` is literal, as in current dash; `[!...]` negates.
    let caret = run_shell_stdin(
        epsh_bin(),
        b"case a in [^a]) echo MATCH;; *) echo NO;; esac\n",
    );
    assert_eq!(caret.stdout, b"MATCH\n");
    assert_matches_dash(b"case a in [!a]) echo MATCH;; *) echo NO;; esac\n");
    assert_matches_dash(b"case - in [a-]) echo MATCH;; *) echo NO;; esac\n");
    assert_matches_dash(b"case ] in []]) echo MATCH;; *) echo NO;; esac\n");
    assert_matches_dash(b"case '[a' in [a) echo MATCH;; *) echo NO;; esac\n");
}

#[test]
fn non_utf8_bytes_roundtrip_and_ifs_split() {
    assert_matches_dash(b"x=\"\xff\xfe\"; printf '%s' \"$x\" | od -An -tx1\n");
    assert_matches_dash(b"x=\"\xffabc\xfe\"; printf '%s' \"${x#?}\" | od -An -tx1\n");
    assert_matches_dash(b"x=\"\xff\"; case \"$x\" in \"\xff\") echo MATCH;; *) echo NO;; esac\n");
    assert_matches_dash(
        b"IFS=\"\xff\"; x=\"a\xffb\xffc\"; set -- $x; printf '<%s>' \"$@\"; echo \" ($#)\"\n",
    );
}

#[test]
fn huge_500k_line_does_not_crash_or_hang() {
    let mut script = b"x=".to_vec();
    script.extend(std::iter::repeat_n(b'a', 500_000));
    script.extend_from_slice(b"; echo ${#x}\n");
    assert_matches_dash(&script);
}

#[test]
fn heredoc_quoted_delimiters_and_pipelines() {
    assert_matches_dash(b"cat <<-EOF\n\t\thello\n  spaces\n\tEOF\n");
    assert_matches_dash(b"x=1; cat <<E\"O\"F\n$x\nEOF\n");
    assert_matches_dash(b"x=1; cat <<\\EOF\n$x\nEOF\n");
    assert_matches_dash(b"cat <<EOF | tr a-z A-Z\nhello\nEOF\n");
    assert_matches_dash(b"echo $(cat <<EOF\nhello\nEOF\n)\n");
}

#[test]
fn expand_prompt_blocks_nested_cmdsubst_backtick_and_arith() {
    let dir = tempfile::tempdir().unwrap();
    let sentinel = dir.path().join("pwned");
    let mut shell = Shell::builder().env_clear().build();
    let payloads = [
        format!("$(touch {})", sentinel.display()),
        format!("`touch {}`", sentinel.display()),
        format!("${{x:-$(touch {})}}", sentinel.display()),
        format!("${{x#$(touch {})}}", sentinel.display()),
        format!("${{x+`touch {}`}}", sentinel.display()),
        "$((1 + 1))".to_owned(),
        "${x:-$((1 + 1))}".to_owned(),
    ];
    for payload in payloads {
        assert!(
            shell
                .expand_prompt(&ShellBytes::from(payload.as_str()))
                .is_err(),
            "expand_prompt unexpectedly accepted {payload:?}"
        );
    }
    assert!(
        !sentinel.exists(),
        "prompt expansion executed a command and created sentinel file"
    );
}

#[test]
fn arith_expansion_closed_by_a_lone_paren_is_a_syntax_error_not_a_panic() {
    // dash: "Syntax error: Missing '))'" (or end of file unexpected), status 2.
    for script in [
        &b"echo $((echo x) )\n"[..],
        b"echo \"$((echo x) )\"\n",
        b"echo $((1+2) )\n",
        b"x=$(echo $((echo y) )); echo \"[$x]\"\n",
        b"cat <<E\n$((echo x) )\nE\n",
    ] {
        let dash = run_shell_stdin(DASH, script);
        let epsh = run_shell_stdin(epsh_bin(), script);
        let stderr = String::from_utf8_lossy(&epsh.stderr);
        assert!(
            !stderr.contains("panicked"),
            "epsh panicked on {:?}: {stderr}",
            String::from_utf8_lossy(script)
        );
        assert_eq!(
            (epsh.status, epsh.stdout.is_empty()),
            (dash.status, dash.stdout.is_empty()),
            "status/stdout diverged from dash on {:?}: dash {:?}, epsh {:?} {stderr}",
            String::from_utf8_lossy(script),
            String::from_utf8_lossy(&dash.stdout),
            String::from_utf8_lossy(&epsh.stdout),
        );
    }
    // Well-formed arithmetic and nested parentheses still work.
    assert_matches_dash(b"echo $((1+2)) $(( (1+2)*3 )) $(( ((4)) ))\n");
    assert_matches_dash(b"echo $( (echo x) ) $( (echo y))\n");
}
