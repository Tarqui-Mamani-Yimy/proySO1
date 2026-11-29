use crate::error::ExitStatus;
use crate::shell_bytes::ShellBytes;
use crate::sys;

/// Full POSIX test/[ implementation with compound expressions.
///
/// Up to four arguments follow the POSIX argument-count rules (so
/// `[ '(' = '(' ]` compares two strings and `[ ! = ! ]` is true); longer
/// expressions use the precedence parser below. An error, such as a
/// non-integer operand of `-eq`, returns status 2.
pub(crate) fn test_eval(args: &[&str]) -> ExitStatus {
    match test_args(args) {
        Ok(true) => ExitStatus::SUCCESS,
        Ok(false) => ExitStatus::FAILURE,
        Err(msg) => {
            // Straight to fd 2: `test` also runs in forked children, where
            // Rust's stderr lock may belong to a thread that no longer exists.
            let line = format!("test: {msg}\n");
            sys::write(2, line.as_ptr().cast(), line.len());
            ExitStatus::MISUSE
        }
    }
}

/// Evaluate `args` with the POSIX rules for 0 to 4 arguments, falling back
/// to the precedence parser for cases those rules leave unspecified.
fn test_args(args: &[&str]) -> Result<bool, String> {
    match args {
        [] => Ok(false),
        [arg] => Ok(!arg.is_empty()),
        ["!", arg] => Ok(arg.is_empty()),
        [left, op, right] if is_binary_operator(op) => binary_test(left, op, right),
        ["!", rest @ ..] if args.len() <= 4 => test_args(rest).map(|result| !result),
        ["(", inner @ .., ")"] if args.len() <= 4 => test_args(inner),
        _ => test_parse(args),
    }
}

fn test_parse(args: &[&str]) -> Result<bool, String> {
    let mut pos = 0;
    let result = test_or(args, &mut pos)?;
    // If there are unconsumed arguments, it's a syntax error
    if pos < args.len() {
        return Err("too many arguments".into());
    }
    Ok(result)
}

fn is_binary_operator(op: &str) -> bool {
    matches!(
        op,
        "=" | "=="
            | "!="
            | "<"
            | ">"
            | "-eq"
            | "-ne"
            | "-lt"
            | "-le"
            | "-gt"
            | "-ge"
            | "-nt"
            | "-ot"
            | "-ef"
            | "-a"
            | "-o"
    )
}

/// An integer operand of `-eq` and friends: decimal, with optional sign and
/// surrounding blanks, like dash. Anything else, including a value that
/// overflows, is an error.
fn test_integer(s: &str) -> Result<i64, String> {
    s.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r'))
        .parse::<i64>()
        .map_err(|_| format!("Illegal number: {s}"))
}

fn binary_test(left: &str, op: &str, right: &str) -> Result<bool, String> {
    Ok(match op {
        "=" | "==" => left == right,
        "!=" => left != right,
        "<" => left < right,
        ">" => left > right,
        "-a" => !left.is_empty() && !right.is_empty(),
        "-o" => !left.is_empty() || !right.is_empty(),
        "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
            let (left, right) = (test_integer(left)?, test_integer(right)?);
            match op {
                "-eq" => left == right,
                "-ne" => left != right,
                "-lt" => left < right,
                "-le" => left <= right,
                "-gt" => left > right,
                _ => left >= right,
            }
        }
        _ => {
            // File comparison operators
            let lm = std::fs::metadata(ShellBytes::from_str_lossless(left).to_path_buf()).ok();
            let rm = std::fs::metadata(ShellBytes::from_str_lossless(right).to_path_buf()).ok();
            match op {
                "-nt" => match (lm, rm) {
                    (Some(l), Some(r)) => l.modified().ok() > r.modified().ok(),
                    (Some(_), None) => true,
                    _ => false,
                },
                "-ot" => match (lm, rm) {
                    (Some(l), Some(r)) => l.modified().ok() < r.modified().ok(),
                    (None, Some(_)) => true,
                    _ => false,
                },
                _ => {
                    use std::os::unix::fs::MetadataExt;
                    match (lm, rm) {
                        (Some(l), Some(r)) => l.dev() == r.dev() && l.ino() == r.ino(),
                        _ => false,
                    }
                }
            }
        }
    })
}

fn test_or(args: &[&str], pos: &mut usize) -> Result<bool, String> {
    let mut result = test_and(args, pos)?;
    while *pos < args.len() && args[*pos] == "-o" {
        *pos += 1;
        let right = test_and(args, pos)?;
        result = result || right;
    }
    Ok(result)
}

fn test_and(args: &[&str], pos: &mut usize) -> Result<bool, String> {
    let mut result = test_not(args, pos)?;
    while *pos < args.len() && args[*pos] == "-a" {
        *pos += 1;
        let right = test_not(args, pos)?;
        result = result && right;
    }
    Ok(result)
}

fn test_not(args: &[&str], pos: &mut usize) -> Result<bool, String> {
    if *pos < args.len() && args[*pos] == "!" {
        *pos += 1;
        Ok(!test_primary(args, pos)?)
    } else {
        test_primary(args, pos)
    }
}

fn test_primary(args: &[&str], pos: &mut usize) -> Result<bool, String> {
    if *pos >= args.len() {
        return Ok(false);
    }

    // Parenthesized expression
    if args[*pos] == "(" {
        *pos += 1;
        let result = test_or(args, pos)?;
        if *pos < args.len() && args[*pos] == ")" {
            *pos += 1;
        }
        return Ok(result);
    }

    // Binary operators (check if next token is binary op); a missing right
    // operand compares against the empty string.
    if *pos + 1 < args.len() {
        let op = args[*pos + 1];
        if is_binary_operator(op) && !matches!(op, "-a" | "-o") {
            let left = args[*pos];
            let right = args.get(*pos + 2).copied().unwrap_or("");
            *pos += 3;
            return binary_test(left, op, right);
        }
    }
    Ok(test_unary_or_string(args, pos))
}

fn test_unary_or_string(args: &[&str], pos: &mut usize) -> bool {
    // Unary operators — only match if there's a following operand
    // (and the operand isn't a closing paren or binary op)
    let op = args[*pos];
    let has_operand = *pos + 1 < args.len()
        && !matches!(
            args[*pos + 1],
            ")" | "-a" | "-o" | "=" | "!=" | "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge"
        );
    match op {
        "-n" if has_operand => {
            *pos += 1;
            let s = args[*pos];
            *pos += 1;
            !s.is_empty()
        }
        "-z" if has_operand => {
            *pos += 1;
            let s = if *pos < args.len() {
                let r = args[*pos];
                *pos += 1;
                r
            } else {
                ""
            };
            s.is_empty()
        }
        "-e" if has_operand => {
            *pos += 1;
            let p = if *pos < args.len() {
                let r = args[*pos];
                *pos += 1;
                r
            } else {
                ""
            };
            ShellBytes::from_str_lossless(p).to_path_buf().exists()
        }
        "-f" if has_operand => {
            *pos += 1;
            let p = if *pos < args.len() {
                let r = args[*pos];
                *pos += 1;
                r
            } else {
                ""
            };
            ShellBytes::from_str_lossless(p).to_path_buf().is_file()
        }
        "-d" if has_operand => {
            *pos += 1;
            let p = if *pos < args.len() {
                let r = args[*pos];
                *pos += 1;
                r
            } else {
                ""
            };
            ShellBytes::from_str_lossless(p).to_path_buf().is_dir()
        }
        "-L" | "-h" if has_operand => {
            *pos += 1;
            let p = if *pos < args.len() {
                let r = args[*pos];
                *pos += 1;
                r
            } else {
                ""
            };
            ShellBytes::from_str_lossless(p)
                .to_path_buf()
                .symlink_metadata()
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
        }
        "-r" | "-w" | "-x" if has_operand => {
            *pos += 1;
            let p = if *pos < args.len() {
                let r = args[*pos];
                *pos += 1;
                r
            } else {
                ""
            };
            use std::os::unix::fs::MetadataExt;
            let uid = sys::getuid();
            match std::fs::metadata(ShellBytes::from_str_lossless(p).to_path_buf()) {
                Ok(m) => {
                    let mode = m.mode();
                    let is_owner = m.uid() == uid;
                    match op {
                        "-r" => {
                            if is_owner {
                                mode & 0o400 != 0
                            } else {
                                mode & 0o004 != 0
                            }
                        }
                        "-w" => {
                            if is_owner {
                                mode & 0o200 != 0
                            } else {
                                mode & 0o002 != 0
                            }
                        }
                        "-x" => {
                            if is_owner {
                                mode & 0o100 != 0
                            } else {
                                mode & 0o001 != 0
                            }
                        }
                        _ => false,
                    }
                }
                Err(_) => false,
            }
        }
        "-s" if has_operand => {
            *pos += 1;
            let p = if *pos < args.len() {
                let r = args[*pos];
                *pos += 1;
                r
            } else {
                ""
            };
            std::fs::metadata(p).map(|m| m.len() > 0).unwrap_or(false)
        }
        "-t" if has_operand => {
            *pos += 1;
            let fd = if *pos < args.len() {
                let r = args[*pos];
                *pos += 1;
                r
            } else {
                "1"
            };
            let fd = fd.parse::<i32>().unwrap_or(1);
            unsafe { rustix::termios::isatty(std::os::fd::BorrowedFd::borrow_raw(fd)) }
        }
        "-p" if has_operand => {
            *pos += 1;
            let p = if *pos < args.len() {
                let r = args[*pos];
                *pos += 1;
                r
            } else {
                ""
            };
            use std::os::unix::fs::FileTypeExt;
            std::fs::metadata(p)
                .map(|m| m.file_type().is_fifo())
                .unwrap_or(false)
        }
        "-b" if has_operand => {
            *pos += 1;
            let p = if *pos < args.len() {
                let r = args[*pos];
                *pos += 1;
                r
            } else {
                ""
            };
            use std::os::unix::fs::FileTypeExt;
            std::fs::metadata(p)
                .map(|m| m.file_type().is_block_device())
                .unwrap_or(false)
        }
        "-c" if has_operand => {
            *pos += 1;
            let p = if *pos < args.len() {
                let r = args[*pos];
                *pos += 1;
                r
            } else {
                ""
            };
            use std::os::unix::fs::FileTypeExt;
            std::fs::metadata(p)
                .map(|m| m.file_type().is_char_device())
                .unwrap_or(false)
        }
        "-S" if has_operand => {
            *pos += 1;
            let p = if *pos < args.len() {
                let r = args[*pos];
                *pos += 1;
                r
            } else {
                ""
            };
            use std::os::unix::fs::FileTypeExt;
            std::fs::metadata(p)
                .map(|m| m.file_type().is_socket())
                .unwrap_or(false)
        }
        "-u" if has_operand => {
            *pos += 1;
            let p = if *pos < args.len() {
                let r = args[*pos];
                *pos += 1;
                r
            } else {
                ""
            };
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(p)
                .map(|m| m.mode() & 0o4000 != 0)
                .unwrap_or(false)
        }
        "-g" if has_operand => {
            *pos += 1;
            let p = if *pos < args.len() {
                let r = args[*pos];
                *pos += 1;
                r
            } else {
                ""
            };
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(p)
                .map(|m| m.mode() & 0o2000 != 0)
                .unwrap_or(false)
        }
        "-k" if has_operand => {
            *pos += 1;
            let p = if *pos < args.len() {
                let r = args[*pos];
                *pos += 1;
                r
            } else {
                ""
            };
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(p)
                .map(|m| m.mode() & 0o1000 != 0)
                .unwrap_or(false)
        }
        _ => {
            // Bare string: true if non-empty
            *pos += 1;
            !op.is_empty()
        }
    }
}
