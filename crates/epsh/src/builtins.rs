use crate::ast::*;
use crate::error::{ExitStatus, ShellError, Span};
use crate::eval::{Shell, WaitJobSpecResolution};
use crate::parser::Parser;
use crate::shell_bytes::ShellBytes;
use crate::sys;
use crate::test_cmd::test_eval;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

fn kill_with_rustix(pid: i32, signum: i32) -> Result<(), rustix::io::Errno> {
    if signum == 0 {
        return match pid {
            0 => rustix::process::test_kill_current_process_group(),
            pid if pid > 0 => {
                let pid = rustix::process::Pid::from_raw(pid).unwrap();
                rustix::process::test_kill_process(pid)
            }
            pid => match pid.checked_neg().and_then(rustix::process::Pid::from_raw) {
                Some(group) => rustix::process::test_kill_process_group(group),
                None => Err(rustix::io::Errno::INVAL),
            },
        };
    }

    let Some(signal) = rustix::process::Signal::from_named_raw(signum) else {
        return Err(rustix::io::Errno::INVAL);
    };
    match pid {
        0 => rustix::process::kill_current_process_group(signal),
        pid if pid > 0 => {
            let pid = rustix::process::Pid::from_raw(pid).unwrap();
            rustix::process::kill_process(pid, signal)
        }
        pid => match pid.checked_neg().and_then(rustix::process::Pid::from_raw) {
            Some(group) => rustix::process::kill_process_group(group, signal),
            None => Err(rustix::io::Errno::INVAL),
        },
    }
}

impl Shell {
    fn special_builtin_error(&mut self, status: ExitStatus) -> crate::eval::EvalError {
        crate::eval::EvalError::RecoverableSpecialBuiltin(status)
    }

    /// Try to run a builtin command. Returns None if not a builtin.
    pub(crate) fn try_builtin(
        &mut self,
        name: &str,
        args: &[String],
        _assigns: &[Assignment],
        redirs: &[Redir],
        span: Span,
    ) -> crate::eval::EvalResult<Option<ExitStatus>> {
        let status = match name {
            ":" | "true" => Some(ExitStatus::SUCCESS),
            "false" => Some(ExitStatus::FAILURE),
            "echo" => Some(self.builtin_echo(args)),
            "cd" => Some(self.builtin_cd(args)),
            "pwd" => {
                let cwd = ShellBytes::from_os_str(self.cwd.as_os_str()).to_shell_string();
                self.write_out(&format!("{cwd}\n"));
                Some(ExitStatus::SUCCESS)
            }
            "times" => Some(self.builtin_times()),
            "exit" => {
                let code = args
                    .get(1)
                    .and_then(|s| s.parse::<i32>().ok())
                    .map(ExitStatus::from)
                    .unwrap_or(self.exiting_status.unwrap_or(self.exit_status));
                return Err(crate::eval::EvalError::Shell(ShellError::Exit(code)));
            }
            "return" => {
                let code = args
                    .get(1)
                    .and_then(|s| s.parse::<i32>().ok())
                    .map(ExitStatus::from)
                    .unwrap_or(self.exit_status);
                return Err(crate::eval::EvalError::Shell(ShellError::Return(code)));
            }
            "break" => {
                if let Some(arg) = args.get(1) {
                    match arg.parse::<usize>() {
                        Ok(0) => {
                            self.err_msg(&format!("break: Illegal number: {arg}"));
                            return Err(self.special_builtin_error(ExitStatus::FAILURE));
                        }
                        Ok(n) => {
                            if self.loop_depth == 0 {
                                Some(ExitStatus::SUCCESS)
                            } else {
                                return Err(crate::eval::EvalError::Shell(ShellError::Break(
                                    n.min(self.loop_depth),
                                )));
                            }
                        }
                        Err(_) => {
                            self.err_msg(&format!("break: Illegal number: {arg}"));
                            return Err(self.special_builtin_error(ExitStatus::FAILURE));
                        }
                    }
                } else if self.loop_depth == 0 {
                    Some(ExitStatus::SUCCESS)
                } else {
                    return Err(crate::eval::EvalError::Shell(ShellError::Break(1)));
                }
            }
            "continue" => {
                if let Some(arg) = args.get(1) {
                    match arg.parse::<usize>() {
                        Ok(0) => {
                            self.err_msg(&format!("continue: Illegal number: {arg}"));
                            return Err(self.special_builtin_error(ExitStatus::FAILURE));
                        }
                        Ok(n) => {
                            if self.loop_depth == 0 {
                                Some(ExitStatus::SUCCESS)
                            } else {
                                return Err(crate::eval::EvalError::Shell(ShellError::Continue(
                                    n.min(self.loop_depth),
                                )));
                            }
                        }
                        Err(_) => {
                            self.err_msg(&format!("continue: Illegal number: {arg}"));
                            return Err(self.special_builtin_error(ExitStatus::FAILURE));
                        }
                    }
                } else if self.loop_depth == 0 {
                    Some(ExitStatus::SUCCESS)
                } else {
                    return Err(crate::eval::EvalError::Shell(ShellError::Continue(1)));
                }
            }
            // Like dash, these special builtins abort a non-interactive
            // shell on an error (shift past `$#`, a readonly variable).
            "export" => return self.builtin_export(args).map(Some),
            "readonly" => return self.builtin_readonly(args).map(Some),
            "unset" => return self.builtin_unset(args).map(Some),
            "set" => Some(self.builtin_set(args)),
            "shift" => return self.builtin_shift(args).map(Some),
            "eval" => return self.builtin_eval(args).map(Some),
            "." | "source" => Some(self.builtin_dot(args, span)?),
            "test" | "[" => Some(self.builtin_test(args)),
            "read" => Some(self.builtin_read(args)),
            "local" => Some(self.builtin_local(args)),
            "exec" => return self.builtin_exec(args, _assigns, redirs, span).map(Some),
            "command" => Some(self.builtin_command(args, span)?),
            "type" => Some(self.builtin_type(args)),
            "wait" => Some(self.builtin_wait(args)),
            "trap" => Some(self.builtin_trap(args)),
            "kill" => Some(self.builtin_kill(args)),
            "umask" => Some(self.builtin_umask(args)),
            "getopts" => Some(self.builtin_getopts(args)),
            "printf" => Some(self.builtin_printf(args)),
            _ => None,
        };

        Ok(status)
    }

    fn builtin_echo(&self, args: &[String]) -> ExitStatus {
        let mut i = 1;
        let mut newline = true;
        let mut escape = false;

        // Check for -n and -e/-E flags
        while i < args.len() {
            if args[i] == "-n" {
                newline = false;
                i += 1;
            } else if args[i] == "-e" {
                escape = true;
                i += 1;
            } else if args[i] == "-E" {
                escape = false;
                i += 1;
            } else {
                break;
            }
        }

        let mut text = args[i..].join(" ");
        if escape {
            text = unescape_echo(&text);
        }
        if newline {
            text.push('\n');
        }
        self.write_out(&text);
        ExitStatus::SUCCESS
    }

    fn builtin_cd(&mut self, args: &[String]) -> ExitStatus {
        let dir = if args.len() > 1 {
            args[1].clone()
        } else {
            match self.vars.get_shell("HOME") {
                Some(h) => h,
                None => {
                    self.err_msg("cd: HOME not set");
                    return ExitStatus::FAILURE;
                }
            }
        };

        let path = PathBuf::from(ShellBytes::from_str_lossless(&dir).to_os_string());
        match self.resolve_cd_path(&path) {
            Ok(canonical) => {
                if canonical.is_dir() {
                    self.cwd = canonical;
                    self.cwd_is_canonical = true;
                    let _ = self
                        .vars
                        .set_bytes("PWD", ShellBytes::from_os_str(self.cwd.as_os_str()));
                    ExitStatus::SUCCESS
                } else {
                    self.err_msg(&format!("cd: {dir}: Not a directory"));
                    ExitStatus::FAILURE
                }
            }
            Err(e) => {
                self.err_msg(&format!("cd: {dir}: {e}"));
                ExitStatus::FAILURE
            }
        }
    }

    fn builtin_times(&self) -> ExitStatus {
        // POSIX exposes the shell's and its waited-for children's CPU usage.
        // `times(2)` reports clock ticks; use the platform's configured rate.
        let rate = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        let ticks_per_second = if rate > 0 { rate as f64 } else { 100.0 };
        let mut usage: libc::tms = unsafe { std::mem::zeroed() };
        unsafe { libc::times(&mut usage) };
        let format = |ticks: libc::clock_t| {
            let seconds = ticks as f64 / ticks_per_second;
            let minutes = (seconds / 60.0).floor();
            format!("{minutes:.0}m{:.6}s", seconds - minutes * 60.0)
        };
        self.write_out(&format!(
            "{} {}\n{} {}\n",
            format(usage.tms_utime),
            format(usage.tms_stime),
            format(usage.tms_cutime),
            format(usage.tms_cstime)
        ));
        ExitStatus::SUCCESS
    }

    fn builtin_export(&mut self, args: &[String]) -> crate::eval::EvalResult<ExitStatus> {
        if args.len() <= 1 {
            // Print all exported variables
            for (k, v) in self.vars.exported_env() {
                self.write_out(&format!("export {k}=\"{v}\"\n"));
            }
            return Ok(ExitStatus::SUCCESS);
        }

        for arg in &args[1..] {
            if let Some(eq) = arg.find('=') {
                let name = &arg[..eq];
                let value = &arg[eq + 1..];
                if let Err(e) = self.vars.set(name, value) {
                    self.err_msg(&format!("export: {e}"));
                    return Err(self.special_builtin_error(ExitStatus::MISUSE));
                }
                self.vars.export(name);
            } else {
                self.vars.export(arg);
            }
        }
        Ok(ExitStatus::SUCCESS)
    }

    fn builtin_readonly(&mut self, args: &[String]) -> crate::eval::EvalResult<ExitStatus> {
        for arg in &args[1..] {
            if let Some(eq) = arg.find('=') {
                let name = &arg[..eq];
                let value = &arg[eq + 1..];
                if let Err(e) = self.vars.set(name, value) {
                    self.err_msg(&format!("readonly: {e}"));
                    return Err(self.special_builtin_error(ExitStatus::MISUSE));
                }
                self.vars.set_readonly(name);
            } else {
                self.vars.set_readonly(arg);
            }
        }
        Ok(ExitStatus::SUCCESS)
    }

    fn builtin_unset(&mut self, args: &[String]) -> crate::eval::EvalResult<ExitStatus> {
        let mut unset_funcs = false;
        let mut i = 1;

        while i < args.len() {
            if args[i] == "-v" {
                unset_funcs = false;
                i += 1;
            } else if args[i] == "-f" {
                unset_funcs = true;
                i += 1;
            } else {
                break;
            }
        }

        for arg in &args[i..] {
            if unset_funcs {
                self.functions.remove(arg.as_str());
            } else if let Err(e) = self.vars.unset(arg) {
                self.err_msg(&format!("unset: {e}"));
                return Err(self.special_builtin_error(ExitStatus::MISUSE));
            }
        }
        Ok(ExitStatus::SUCCESS)
    }

    fn builtin_set(&mut self, args: &[String]) -> ExitStatus {
        if args.len() <= 1 {
            // `set` with no arguments lists exported environment variables.
            for (k, v) in self.vars.exported_env() {
                self.write_out(&format!("{k}={v}\n"));
            }
            return ExitStatus::SUCCESS;
        }

        let mut i = 1;
        while i < args.len() {
            let arg = &args[i];
            if arg == "--" {
                i += 1;
                // Remaining args become positional parameters
                self.vars.positional = args[i..].iter().cloned().map(Into::into).collect();
                return ExitStatus::SUCCESS;
            } else if arg == "-" {
                // POSIX: bare "set -" turns off -x and -v
                self.opts.xtrace = false;
                i += 1;
            } else if (arg == "-o" || arg == "+o") && i + 1 < args.len() {
                let enable = arg == "-o";
                i += 1;
                match args[i].as_str() {
                    "pipefail" => self.opts.pipefail = enable,
                    "errexit" => self.opts.errexit = enable,
                    "nounset" => self.opts.nounset = enable,
                    "xtrace" => self.opts.xtrace = enable,
                    "noglob" => self.opts.noglob = enable,
                    "noexec" => self.opts.noexec = enable,
                    other => {
                        self.err_msg(&format!("set: unknown option: {other}"));
                        return ExitStatus::FAILURE;
                    }
                }
                i += 1;
            } else if arg.starts_with('-') || arg.starts_with('+') {
                let enable = arg.starts_with('-');
                for ch in arg[1..].chars() {
                    match ch {
                        'e' => self.opts.errexit = enable,
                        'u' => self.opts.nounset = enable,
                        'x' => self.opts.xtrace = enable,
                        'f' => self.opts.noglob = enable,
                        'n' => self.opts.noexec = enable,
                        _ => {
                            self.err_msg(&format!("set: unknown option: -{ch}"));
                            return ExitStatus::FAILURE;
                        }
                    }
                }
                i += 1;
            } else if crate::var::is_shell_name_bytes(arg.as_bytes()).is_some() {
                // `set NAME [value...]` sets and exports an environment
                // variable (the ish interactive contract). Remaining words are
                // joined with spaces into the value; `set NAME` sets an empty
                // value. Explicit positional assignment stays behind `--`.
                let name = arg.clone();
                let value = args[i + 1..].join(" ");
                if let Err(e) = self.vars.set(&name, &value) {
                    self.err_msg(&format!("set: {e}"));
                    return ExitStatus::FAILURE;
                }
                self.vars.export(&name);
                return ExitStatus::SUCCESS;
            } else {
                // Positional parameters
                self.vars.positional = args[i..].iter().cloned().map(Into::into).collect();
                return ExitStatus::SUCCESS;
            }
        }
        ExitStatus::SUCCESS
    }

    fn builtin_shift(&mut self, args: &[String]) -> crate::eval::EvalResult<ExitStatus> {
        let n = match args.get(1) {
            None => 1,
            // Surrounding blanks are allowed, as in dash (`shift ' 2'`).
            Some(arg) => match arg
                .trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r'))
                .parse::<usize>()
            {
                Ok(n) => n,
                Err(_) => {
                    self.err_msg(&format!("shift: Illegal number: {arg}"));
                    return Err(self.special_builtin_error(ExitStatus::MISUSE));
                }
            },
        };
        if n > self.vars.positional.len() {
            self.err_msg("shift: can't shift that many");
            return Err(self.special_builtin_error(ExitStatus::MISUSE));
        }
        self.vars.positional = self.vars.positional[n..].to_vec();
        Ok(ExitStatus::SUCCESS)
    }

    /// Parse and execute a script inline (propagates control flow).
    /// Used by eval and dot builtins.
    fn run_inline(&mut self, source: &str) -> crate::eval::EvalResult<ExitStatus> {
        let mut parser = Parser::new(source);
        let program = match parser.parse() {
            Ok(p) => p,
            Err(e) => {
                self.err_msg(&format!("epsh: {e}"));
                return Ok(ExitStatus::MISUSE);
            }
        };
        if program.commands.is_empty() {
            return Ok(ExitStatus::SUCCESS);
        }
        let mut status = ExitStatus::SUCCESS;
        for cmd in &program.commands {
            status = self.eval_command_internal(cmd)?;
            self.exit_status = status;
        }
        Ok(status)
    }

    fn builtin_eval(&mut self, args: &[String]) -> crate::eval::EvalResult<ExitStatus> {
        if args.len() <= 1 {
            return Ok(ExitStatus::SUCCESS);
        }
        self.run_inline(&args[1..].join(" "))
    }

    fn builtin_dot(&mut self, args: &[String], _span: Span) -> crate::eval::EvalResult<ExitStatus> {
        if args.len() <= 1 {
            self.err_msg(".: filename argument required");
            return Err(self.special_builtin_error(ExitStatus::MISUSE));
        }
        let filename = &args[1];
        let filepath = self.resolve_path_bytes(&ShellBytes::from_str_lossless(filename));
        let content = match std::fs::read(&filepath) {
            Ok(bytes) => crate::encoding::bytes_to_str(&bytes),
            Err(e) => {
                self.err_msg(&format!(".: {filename}: {e}"));
                return Err(self.special_builtin_error(ExitStatus::NOT_FOUND));
            }
        };
        // Catch return — it exits the dot script, not the shell
        match self.run_inline(&content) {
            Err(crate::eval::EvalError::Shell(ShellError::Return(n))) => Ok(n),
            other => other,
        }
    }

    fn builtin_test(&self, args: &[String]) -> ExitStatus {
        let args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let args = if args[0] == "[" {
            if args.last() != Some(&"]") {
                self.err_msg("[: missing ]");
                return ExitStatus::MISUSE;
            }
            &args[1..args.len() - 1]
        } else {
            &args[1..]
        };
        test_eval(args)
    }

    fn builtin_read(&mut self, args: &[String]) -> ExitStatus {
        // Parse options
        let mut i = 1;
        let mut raw_mode = false;
        while i < args.len() && args[i].starts_with('-') {
            if args[i] == "-r" {
                raw_mode = true;
            }
            i += 1;
        }

        let var_names: Vec<&str> = if i < args.len() {
            args[i..].iter().map(|s| s.as_str()).collect()
        } else {
            vec!["REPLY"]
        };

        // Read a line char-by-char from fd 0 (works with redirections)
        let mut line = String::new();
        let mut buf = [0u8; 1];
        let mut hit_eof = true; // assume EOF until we see a newline
        let mut continued = false;
        loop {
            // SAFETY: fd 0 (stdin) is valid; buf is a live 1-byte array.
            let n = sys::read(0, buf.as_mut_ptr().cast(), 1);
            if n <= 0 {
                break; // EOF or error
            }
            let ch = buf[0] as char;
            if ch == '\n' {
                if continued {
                    continued = false;
                    continue;
                }
                hit_eof = false;
                break;
            }
            if ch == '\\' && !raw_mode {
                // Line continuation: peek at next char
                // SAFETY: fd 0 (stdin) is valid; buf is a live 1-byte array.
                let n2 = sys::read(0, buf.as_mut_ptr().cast(), 1);
                if n2 <= 0 {
                    line.push('\\');
                    break;
                }
                if buf[0] == b'\n' {
                    continued = true;
                    continue;
                }
                line.push(buf[0] as char);
                continued = false;
                continue;
            }
            continued = false;
            line.push(ch);
        }

        if hit_eof && line.is_empty() {
            // Pure EOF with no data: set variables to empty
            for name in &var_names {
                if let Err(e) = self.vars.set(name, "") {
                    self.err_msg(&format!("read: {e}"));
                    return ExitStatus::FAILURE;
                }
            }
            return ExitStatus::FAILURE;
        }

        // Split on IFS and assign to variables
        let ifs = self.vars.ifs().to_string();
        let values = crate::expand::read_split(&line, &ifs, var_names.len());
        for (name, value) in var_names.iter().zip(&values) {
            if let Err(e) = self.vars.set(name, value) {
                self.err_msg(&format!("read: {e}"));
                return ExitStatus::FAILURE;
            }
        }
        // POSIX: return >0 if EOF was detected, even if data was read
        if hit_eof {
            ExitStatus::FAILURE
        } else {
            ExitStatus::SUCCESS
        }
    }

    fn builtin_local(&mut self, args: &[String]) -> ExitStatus {
        for arg in &args[1..] {
            if let Some(eq) = arg.find('=') {
                let name = &arg[..eq];
                let value = &arg[eq + 1..];
                self.vars.make_local(name);
                let _ = self.vars.set(name, value);
            } else {
                self.vars.make_local(arg);
            }
        }
        ExitStatus::SUCCESS
    }

    fn builtin_exec(
        &mut self,
        args: &[String],
        assigns: &[Assignment],
        _redirs: &[Redir],
        _span: Span,
    ) -> crate::eval::EvalResult<ExitStatus> {
        // Redirections are applied permanently by eval_simple (is_exec flag).
        if args.len() <= 1 {
            return Ok(ExitStatus::SUCCESS);
        }

        // Defence in depth: `eval_simple` already checked this target before
        // opening redirections (see its comment); this check keeps `exec`
        // policed on its own, whatever path reaches the builtin.
        if let Some(status) = self.command_policy_denial(&args[1..]) {
            return Ok(status);
        }

        // exec with command — replace the shell with args[1..] (args[0] is "exec").
        let args_bytes: Vec<ShellBytes> = args[1..].iter().cloned().map(Into::into).collect();
        // Prefix assignments (`FOO=bar exec CMD`) are exported to CMD.
        let mut assign_bytes = Vec::with_capacity(assigns.len());
        for assign in assigns {
            let value = self.expand_string(&assign.value)?;
            assign_bytes.push((assign.name.clone(), ShellBytes::from_str_lossless(&value)));
        }
        let env = self.vars.env_for_command_os(&assign_bytes);
        let _ = std::env::set_current_dir(&self.cwd);
        let err = exec::execve_with_env(&args_bytes[0], &args_bytes, &env);
        self.err_msg(&format!("exec: {}: {err}", args[1]));
        let status = if err.kind() == std::io::ErrorKind::NotFound {
            ExitStatus::NOT_FOUND
        } else {
            ExitStatus::NOT_EXECUTABLE
        };
        // A failed exec is a special-builtin error: non-interactive shells
        // exit with it, the interactive REPL recovers and keeps the status.
        Err(crate::eval::EvalError::FailedExec(status))
    }

    fn builtin_command(
        &mut self,
        args: &[String],
        span: Span,
    ) -> crate::eval::EvalResult<ExitStatus> {
        if args.len() <= 1 {
            return Ok(ExitStatus::SUCCESS);
        }
        let (mode, i) = parse_command_options(args);
        if i >= args.len() {
            return Ok(ExitStatus::SUCCESS);
        }

        if let Some(m) = mode {
            // Describe commands instead of executing them
            let mut status = ExitStatus::SUCCESS;
            for name in &args[i..] {
                if m == 'V' {
                    // -V: verbose, like `type`
                    if self.functions.contains_key(name.as_str()) {
                        self.write_out(&format!("{name} is a function\n"));
                    } else if is_builtin(name) || self.is_embedder_builtin_registered(name) {
                        self.write_out(&format!("{name} is a shell builtin\n"));
                    } else if let Ok(path) = self.which(name) {
                        self.write_out(&format!("{name} is {path}\n"));
                    } else {
                        self.err_msg(&format!("{name}: not found"));
                        status = ExitStatus::FAILURE;
                    }
                } else {
                    // -v: terse — print path, or name for builtins/functions
                    if self.functions.contains_key(name.as_str())
                        || is_builtin(name)
                        || self.is_embedder_builtin_registered(name)
                    {
                        self.write_out(&format!("{name}\n"));
                    } else if let Ok(path) = self.which(name) {
                        self.write_out(&format!("{path}\n"));
                    } else {
                        status = ExitStatus::FAILURE;
                    }
                }
            }
            return Ok(status);
        }

        let new_args: Vec<String> = args[i..].to_vec();
        // Defence in depth, as in `builtin_exec`: `eval_simple` checked this
        // target before redirections; the builtin still checks it itself.
        if let Some(status) = self.command_policy_denial(&new_args) {
            return Ok(status);
        }

        // `command` bypasses functions but NOT builtins. External commands use
        // the embedder's handler when one is installed, like ordinary lookup.
        match self.try_builtin_with_embedder(&new_args[0], &new_args, &[], span) {
            Ok(Some(status)) => Ok(status),
            // `command` turns a special-builtin usage failure into an ordinary
            // command status so the rest of a compound list can run. A failed
            // `exec` stays fatal (dash and bash exit with 127/126 there too),
            // so `FailedExec` propagates through the `Err(error)` arm below.
            Err(crate::eval::EvalError::RecoverableSpecialBuiltin(_)) => Ok(ExitStatus::MISUSE),
            Ok(None) if self.has_external_handler() => self
                .call_external_handler(&new_args, &[])
                .map_err(crate::eval::EvalError::from),
            Ok(None) => self
                .eval_external(&new_args, &[], &[], span)
                .map_err(crate::eval::EvalError::from),
            Err(error) => Err(error),
        }
    }

    fn builtin_type(&self, args: &[String]) -> ExitStatus {
        let mut status = ExitStatus::SUCCESS;
        for name in &args[1..] {
            if self.functions.contains_key(name.as_str()) {
                self.write_out(&format!("{name} is a function\n"));
            } else if is_builtin(name) || self.is_embedder_builtin_registered(name) {
                self.write_out(&format!("{name} is a shell builtin\n"));
            } else if let Ok(path) = self.which(name) {
                self.write_out(&format!("{name} is {path}\n"));
            } else {
                self.err_msg(&format!("{name}: not found"));
                status = ExitStatus::FAILURE;
            }
        }
        status
    }

    fn which(&self, name: &str) -> Result<String, ()> {
        let name_bytes = ShellBytes::from_str_lossless(name);
        let path = self
            .vars
            .get_bytes("PATH")
            .cloned()
            .unwrap_or_else(|| ShellBytes::from(""));
        for dir in path.as_bytes().split(|b| *b == b':') {
            let mut candidate = Vec::new();
            if dir.is_empty() {
                candidate.extend_from_slice(self.cwd.as_os_str().as_bytes());
            } else {
                candidate.extend_from_slice(dir);
            }
            if !candidate.ends_with(b"/") {
                candidate.push(b'/');
            }
            candidate.extend_from_slice(name_bytes.as_bytes());
            let candidate = ShellBytes::from_vec(candidate).to_path_buf();
            if candidate.is_file() {
                return Ok(ShellBytes::from_os_str(candidate.as_os_str()).to_shell_string());
            }
        }
        Err(())
    }

    fn builtin_wait(&mut self, args: &[String]) -> ExitStatus {
        // An `Err` from `wait_background_pid` is a trapped signal: POSIX makes
        // `wait` return 128+signal at once; the trap runs after it returns.
        if args.len() == 1 {
            for pid in self.background_pids.clone() {
                if let Err(status) = self.wait_background_pid(pid) {
                    return status;
                }
            }
            self.reaped_job_statuses.clear();
            self.reaped_job_status_order.clear();
            return ExitStatus::SUCCESS;
        }

        let mut status = ExitStatus::NOT_FOUND;
        for arg in args.iter().skip(1) {
            status = if arg.starts_with('%') {
                let pids = match self.resolve_wait_job_spec(arg) {
                    WaitJobSpecResolution::Resolved(pids) => Some(pids),
                    WaitJobSpecResolution::NotFound => None,
                    WaitJobSpecResolution::Unconfigured => arg
                        .strip_prefix('%')
                        .and_then(|number| number.parse::<usize>().ok())
                        .and_then(|number| number.checked_sub(1))
                        .and_then(|index| self.owned_job_history.get(index))
                        .map(|(_, members)| members.clone()),
                };
                match pids {
                    Some(pids) if !pids.is_empty() => match pids
                        .into_iter()
                        .try_fold(ExitStatus::SUCCESS, |_, pid| self.wait_background_pid(pid))
                    {
                        Ok(status) => status,
                        Err(status) => return status,
                    },
                    _ => ExitStatus::NOT_FOUND,
                }
            } else {
                match arg.parse::<i32>() {
                    Ok(pid) if pid > 0 && arg.bytes().all(|b| b.is_ascii_digit()) => {
                        match self.wait_background_pid(pid) {
                            Ok(status) => status,
                            Err(status) => return status,
                        }
                    }
                    _ => ExitStatus::NOT_FOUND,
                }
            };
        }
        status
    }

    /// Wait for one registered background job. `Err(128+signal)` means a trapped
    /// signal interrupted the wait; the job stays registered.
    fn wait_background_pid(&mut self, pid: i32) -> Result<ExitStatus, ExitStatus> {
        let known = self.background_pids.contains(&pid)
            || self
                .owned_job_history
                .iter()
                .any(|(_, members)| members.contains(&pid));
        if let Some(status) = self.take_reaped_job_status(pid) {
            self.background_pids.retain(|&job| job != pid);
            return Ok(if known { status } else { ExitStatus::NOT_FOUND });
        }
        if !self.background_pids.contains(&pid) {
            return Ok(ExitStatus::NOT_FOUND);
        }
        let pgid = self
            .owned_job_history
            .iter()
            .find(|(_, members)| members.contains(&pid))
            .map(|(pgid, _)| *pgid);
        // Wait only for a registered job; never consume an embedder's children.
        // Poll with WNOHANG and sleep on the self-pipe, so a trapped signal ends
        // the wait; without a pipe, fall back to an uninterruptible wait.
        let wakeup = crate::signal::WaitWakeup::install().ok();
        let options = if wakeup.is_some() {
            rustix::process::WaitOptions::NOHANG
        } else {
            rustix::process::WaitOptions::empty()
        };
        let (status, raw_status) = loop {
            match rustix::process::waitpid(rustix::process::Pid::from_raw(pid), options) {
                Ok(Some((_, status))) => {
                    let raw = status.as_raw();
                    break (ExitStatus::from_wait(raw), raw);
                }
                Err(rustix::io::Errno::INTR) => continue,
                Err(rustix::io::Errno::CHILD) => {
                    self.background_pids.retain(|&job| job != pid);
                    self.child_pids.retain(|&child| child != pid);
                    return Ok(ExitStatus::NOT_FOUND);
                }
                Err(_) => return Ok(ExitStatus::FAILURE),
                Ok(None) => {}
            }
            if let Some(signal) = crate::signal::first_pending() {
                return Err(ExitStatus::from_signal(signal));
            }
            if let Some(wakeup) = &wakeup {
                wakeup.block();
            }
        };
        drop(wakeup);
        self.background_pids.retain(|&job| job != pid);
        self.child_pids.retain(|&child| child != pid);
        if let Some(pgid) = pgid {
            self.record_owned_wait_status(pgid, pid, raw_status);
            self.take_reaped_job_status(pid);
        }
        Ok(status)
    }

    fn builtin_trap(&mut self, args: &[String]) -> ExitStatus {
        if args.len() <= 1 {
            // Print current traps
            for (sig, action) in &self.traps {
                self.write_out(&format!("trap -- '{}' {}\n", action, sig));
            }
            return ExitStatus::SUCCESS;
        }
        // Skip -- if present
        let offset = if args[1] == "--" { 2 } else { 1 };
        if args.len() <= offset {
            return ExitStatus::SUCCESS;
        }
        // POSIX: when only one operand remains (no action), it's a signal name
        // and the trap is reset to default. e.g. `trap INT` resets SIGINT.
        if args.len() == offset + 1 {
            let sig = &args[offset];
            if sig == "-" {
                // `trap -` with no signals: print traps (same as bare `trap`)
                for (sig, action) in &self.traps {
                    self.write_out(&format!("trap -- '{}' {}\n", action, sig));
                }
            } else {
                let normalized = sig.to_uppercase();
                self.traps.remove(&normalized);
                if let Some(signum) = crate::signal::name_to_signal(&normalized) {
                    crate::signal::reset_handler(signum);
                }
            }
            return ExitStatus::SUCCESS;
        }
        let action = &args[offset];
        for sig_name in &args[offset + 1..] {
            let normalized = sig_name.to_uppercase();
            if action == "-" {
                self.traps.remove(&normalized);
                if let Some(signum) = crate::signal::name_to_signal(&normalized) {
                    crate::signal::reset_handler(signum);
                }
            } else if action.is_empty() {
                // trap '' SIG — ignore the signal
                self.traps.insert(normalized.clone(), action.clone());
                if let Some(signum) = crate::signal::name_to_signal(&normalized) {
                    crate::signal::ignore_signal(signum);
                }
            } else {
                self.traps.insert(normalized.clone(), action.clone());
                if let Some(signum) = crate::signal::name_to_signal(&normalized) {
                    crate::signal::install_handler(signum);
                }
            }
        }
        ExitStatus::SUCCESS
    }

    fn builtin_kill(&self, args: &[String]) -> ExitStatus {
        if args.len() <= 1 {
            self.err_msg("kill: usage: kill [-s signal | -signal] pid ...");
            return ExitStatus::MISUSE;
        }

        let mut i = 1;
        let mut signum = rustix::process::Signal::TERM.as_raw();

        // Parse signal specification
        if args[i] == "-l" || args[i] == "-L" {
            // kill -l [exit_status] — list signals
            if args.len() > i + 1 {
                // Convert exit status to signal name
                if let Ok(status) = args[i + 1].parse::<i32>() {
                    let sig = if status > 128 { status - 128 } else { status };
                    if let Some(name) = crate::signal::signal_to_name(sig) {
                        self.write_out(&format!("{name}\n"));
                        return ExitStatus::SUCCESS;
                    }
                }
                self.err_msg(&format!(
                    "kill: {}: invalid signal specification",
                    args[i + 1]
                ));
                return ExitStatus::FAILURE;
            }
            // List all signals
            for sig in 1..32 {
                if let Some(name) = crate::signal::signal_to_name(sig) {
                    self.write_out(&format!("{sig}) SIG{name}\n"));
                }
            }
            return ExitStatus::SUCCESS;
        } else if args[i] == "-s" {
            // kill -s SIGNAL pid...
            i += 1;
            if i >= args.len() {
                self.err_msg("kill: -s requires a signal name");
                return ExitStatus::MISUSE;
            }
            let sig_name = args[i].to_uppercase();
            match crate::signal::name_to_signal(&sig_name) {
                Some(s) => signum = s.as_raw(),
                None => {
                    self.err_msg(&format!("kill: {}: invalid signal specification", args[i]));
                    return ExitStatus::FAILURE;
                }
            }
            i += 1;
        } else if args[i].starts_with('-') && args[i].len() > 1 {
            let spec = &args[i][1..];
            // kill -9 pid... or kill -TERM pid...
            if let Ok(n) = spec.parse::<i32>() {
                signum = n;
            } else {
                let sig_name = spec.to_uppercase();
                match crate::signal::name_to_signal(&sig_name) {
                    Some(s) => signum = s.as_raw(),
                    None => {
                        self.err_msg(&format!("kill: {}: invalid signal specification", spec));
                        return ExitStatus::FAILURE;
                    }
                }
            }
            i += 1;
        }

        if i >= args.len() {
            self.err_msg("kill: usage: kill [-s signal | -signal] pid ...");
            return ExitStatus::MISUSE;
        }

        let mut status = ExitStatus::SUCCESS;
        for pid_str in &args[i..] {
            match pid_str.parse::<i32>() {
                Ok(pid) => {
                    if let Err(err) = kill_with_rustix(pid, signum) {
                        self.err_msg(&format!("kill: ({pid}) - {err}"));
                        status = ExitStatus::FAILURE;
                    }
                }
                Err(_) => {
                    self.err_msg(&format!("kill: {pid_str}: arguments must be process IDs"));
                    status = ExitStatus::FAILURE;
                }
            }
        }
        status
    }

    fn builtin_umask(&self, args: &[String]) -> ExitStatus {
        if args.len() <= 1 {
            // SAFETY: umask() is always safe; no invalid arguments possible.
            let mask = sys::umask(0);
            sys::umask(mask);
            self.write_out(&format!("{mask:04o}\n"));
            return ExitStatus::SUCCESS;
        }
        if let Ok(mask) = u32::from_str_radix(&args[1], 8) {
            // SAFETY: umask() is always safe; any mode_t value is valid.
            sys::umask(mask);
            ExitStatus::SUCCESS
        } else {
            self.err_msg(&format!("umask: {}: invalid mask", args[1]));
            ExitStatus::FAILURE
        }
    }

    fn builtin_getopts(&mut self, args: &[String]) -> ExitStatus {
        if args.len() < 3 {
            self.err_msg("getopts: usage: getopts optstring name [arg ...]");
            return ExitStatus::MISUSE;
        }
        let optstring = &args[1];
        let name = &args[2];
        let argv: Vec<String> = if args.len() > 3 {
            args[3..].to_vec()
        } else {
            self.vars.positional_shell_strings()
        };

        let optind: usize = self
            .vars
            .get("OPTIND")
            .and_then(|s| s.parse().ok())
            .unwrap_or(1);

        if optind < 1 || optind > argv.len() {
            let _ = self.vars.set(name, "?");
            return ExitStatus::FAILURE;
        }

        let arg = &argv[optind - 1];
        if !arg.starts_with('-') || arg == "-" || arg == "--" {
            let _ = self.vars.set(name, "?");
            return ExitStatus::FAILURE;
        }

        let optchars: Vec<char> = optstring.chars().collect();
        let arg_chars: Vec<char> = arg.chars().collect();

        // Track position within the current arg (for grouped short opts)
        let optpos: usize = self
            .vars
            .get("_OPTPOS")
            .and_then(|s| s.parse().ok())
            .unwrap_or(1);

        if optpos >= arg_chars.len() {
            // Move to next arg
            let _ = self.vars.set("OPTIND", &(optind + 1).to_string());
            let _ = self.vars.set("_OPTPOS", "1");
            return self.builtin_getopts(args);
        }

        let opt = arg_chars[optpos];

        // Find opt in optstring
        let found = optchars.iter().position(|&c| c == opt);
        match found {
            Some(pos) => {
                let _ = self.vars.set(name, &opt.to_string());
                let needs_arg = pos + 1 < optchars.len() && optchars[pos + 1] == ':';
                if needs_arg {
                    // Option argument
                    if optpos + 1 < arg_chars.len() {
                        // Argument is rest of current word
                        let optarg: String = arg_chars[optpos + 1..].iter().collect();
                        let _ = self.vars.set("OPTARG", &optarg);
                        let _ = self.vars.set("OPTIND", &(optind + 1).to_string());
                        let _ = self.vars.set("_OPTPOS", "1");
                    } else if optind < argv.len() {
                        // Argument is next word
                        let _ = self.vars.set("OPTARG", &argv[optind]);
                        let _ = self.vars.set("OPTIND", &(optind + 2).to_string());
                        let _ = self.vars.set("_OPTPOS", "1");
                    } else {
                        self.err_msg(&format!("getopts: option requires argument -- {opt}"));
                        let _ = self.vars.set(name, "?");
                        let _ = self.vars.set("OPTIND", &(optind + 1).to_string());
                        return ExitStatus::SUCCESS;
                    }
                } else {
                    let _ = self.vars.unset("OPTARG");
                    if optpos + 1 >= arg_chars.len() {
                        let _ = self.vars.set("OPTIND", &(optind + 1).to_string());
                        let _ = self.vars.set("_OPTPOS", "1");
                    } else {
                        let _ = self.vars.set("_OPTPOS", &(optpos + 1).to_string());
                    }
                }
                ExitStatus::SUCCESS
            }
            None => {
                let silent = optstring.starts_with(':');
                if silent {
                    let _ = self.vars.set("OPTARG", &opt.to_string());
                } else {
                    self.err_msg(&format!("getopts: illegal option -- {opt}"));
                }
                let _ = self.vars.set(name, "?");
                if optpos + 1 >= arg_chars.len() {
                    let _ = self.vars.set("OPTIND", &(optind + 1).to_string());
                    let _ = self.vars.set("_OPTPOS", "1");
                } else {
                    let _ = self.vars.set("_OPTPOS", &(optpos + 1).to_string());
                }
                ExitStatus::SUCCESS
            }
        }
    }

    fn builtin_printf(&self, args: &[String]) -> ExitStatus {
        if args.len() < 2 {
            self.err_msg("printf: usage: printf format [arguments]");
            return ExitStatus::FAILURE;
        }

        let format = &args[1];
        let mut arg_idx = 2;
        let fmt_chars: Vec<char> = format.chars().collect();
        let mut out = String::new();
        let mut failed = false;

        use std::fmt::Write;

        // POSIX: reuse format string while arguments remain
        loop {
            let mut i = 0;
            let arg_start = arg_idx;
            while i < fmt_chars.len() {
                if fmt_chars[i] == '\\' {
                    i += 1;
                    if i < fmt_chars.len() {
                        match fmt_chars[i] {
                            'n' => out.push('\n'),
                            't' => out.push('\t'),
                            'r' => out.push('\r'),
                            '\\' => out.push('\\'),
                            '"' => out.push('"'),
                            'a' => out.push('\x07'),
                            'b' => out.push('\x08'),
                            'f' => out.push('\x0c'),
                            'v' => out.push('\x0b'),
                            '0' => {
                                i += 1;
                                let start = i;
                                while i < fmt_chars.len()
                                    && i < start + 3
                                    && matches!(fmt_chars[i], '0'..='7')
                                {
                                    i += 1;
                                }
                                let oct: String = fmt_chars[start..i].iter().collect();
                                let n = u8::from_str_radix(&oct, 8).unwrap_or(0);
                                out.push(n as char);
                                continue;
                            }
                            c => {
                                out.push('\\');
                                out.push(c);
                            }
                        }
                        i += 1;
                    } else {
                        out.push('\\');
                    }
                } else if fmt_chars[i] == '%' {
                    i += 1;
                    if i >= fmt_chars.len() {
                        out.push('%');
                        break;
                    }
                    let mut flags = String::new();
                    while i < fmt_chars.len() && matches!(fmt_chars[i], '-' | '+' | ' ' | '0' | '#')
                    {
                        flags.push(fmt_chars[i]);
                        i += 1;
                    }
                    // A `*` width or precision takes the next operand, as an
                    // integer; a negative width left-aligns and a negative
                    // precision is ignored.
                    let mut width = 0usize;
                    if i < fmt_chars.len() && fmt_chars[i] == '*' {
                        i += 1;
                        let value = self.printf_integer(args.get(arg_idx), &mut failed);
                        arg_idx += 1;
                        if value < 0 {
                            flags.push('-');
                        }
                        width = usize::try_from(value.unsigned_abs()).unwrap_or(usize::MAX);
                    } else {
                        let mut width_s = String::new();
                        while i < fmt_chars.len() && fmt_chars[i].is_ascii_digit() {
                            width_s.push(fmt_chars[i]);
                            i += 1;
                        }
                        width = width_s.parse().unwrap_or(width);
                    }
                    let mut precision = None;
                    if i < fmt_chars.len() && fmt_chars[i] == '.' {
                        i += 1;
                        if i < fmt_chars.len() && fmt_chars[i] == '*' {
                            i += 1;
                            let value = self.printf_integer(args.get(arg_idx), &mut failed);
                            arg_idx += 1;
                            precision = usize::try_from(value).ok();
                        } else {
                            let mut prec = String::new();
                            while i < fmt_chars.len() && fmt_chars[i].is_ascii_digit() {
                                prec.push(fmt_chars[i]);
                                i += 1;
                            }
                            precision = Some(prec.parse::<usize>().unwrap_or(0));
                        }
                    }
                    if i >= fmt_chars.len() {
                        break;
                    }
                    let conv = fmt_chars[i];
                    i += 1;
                    let left_align = flags.contains('-');
                    let pad = |out: &mut String, text: &str| {
                        if left_align {
                            let _ = write!(out, "{text:<width$}");
                        } else {
                            let _ = write!(out, "{text:>width$}");
                        }
                    };
                    match conv {
                        's' => {
                            let val = args.get(arg_idx).map(|s| s.as_str()).unwrap_or("");
                            arg_idx += 1;
                            let val: String = match precision {
                                Some(p) => val.chars().take(p).collect(),
                                None => val.to_string(),
                            };
                            pad(&mut out, &val);
                        }
                        'd' | 'i' | 'u' | 'o' | 'x' | 'X' => {
                            let val = self.printf_integer(args.get(arg_idx), &mut failed);
                            arg_idx += 1;
                            out.push_str(&format_printf_integer(
                                val, conv, &flags, width, precision,
                            ));
                        }
                        'c' => {
                            let val = args
                                .get(arg_idx)
                                .and_then(|s| s.chars().next())
                                .map(String::from)
                                .unwrap_or_default();
                            arg_idx += 1;
                            pad(&mut out, &val);
                        }
                        '%' => out.push('%'),
                        'b' => {
                            let val = args.get(arg_idx).map(|s| s.as_str()).unwrap_or("");
                            arg_idx += 1;
                            let mut text = String::new();
                            let stop = unescape_printf_b(val, &mut text);
                            pad(&mut out, &text);
                            if stop {
                                // `\c` ends all output, like dash.
                                self.write_out(&out);
                                return printf_status(failed);
                            }
                        }
                        c => {
                            out.push('%');
                            out.push(c);
                        }
                    }
                } else {
                    out.push(fmt_chars[i]);
                    i += 1;
                }
            }
            // If format consumed no args, or no args remain, stop looping
            if arg_idx == arg_start || arg_idx >= args.len() {
                break;
            }
        }

        self.write_out(&out);
        printf_status(failed)
    }

    /// An integer operand of `printf`, like dash's `getintmax`: a leading
    /// quote gives the code of the next byte (`'A` is 65); otherwise a C
    /// integer with `0x` hex and `0` octal. A missing operand is 0; a bad one
    /// is reported, sets `failed`, and uses the number read so far.
    fn printf_integer(&self, arg: Option<&String>, failed: &mut bool) -> i64 {
        let Some(arg) = arg else {
            return 0;
        };
        if let Some(rest) = arg.strip_prefix(['\'', '"']) {
            let bytes = ShellBytes::from_str_lossless(rest);
            return bytes.as_bytes().first().copied().map_or(0, i64::from);
        }
        let (value, consumed) = crate::arith::parse_c_integer(arg);
        let problem = if consumed < arg.len() {
            Some(if consumed == 0 {
                "expected numeric value"
            } else {
                "not completely converted"
            })
        } else if value.is_none() {
            Some("Numerical result out of range")
        } else {
            None
        };
        if let Some(problem) = problem {
            self.err_msg(&format!("printf: {arg}: {problem}"));
            *failed = true;
        }
        value.unwrap_or(if arg.trim_start().starts_with('-') {
            i64::MIN
        } else {
            i64::MAX
        })
    }
}

fn printf_status(failed: bool) -> ExitStatus {
    if failed {
        ExitStatus::FAILURE
    } else {
        ExitStatus::SUCCESS
    }
}

/// Format a `printf` integer conversion (`d i u o x X`) with C's flags
/// (`- + space 0 #`), width and precision (minimum digits). `u o x X`
/// print the value as unsigned 64-bit, like dash.
fn format_printf_integer(
    value: i64,
    conv: char,
    flags: &str,
    width: usize,
    precision: Option<usize>,
) -> String {
    let unsigned = value as u64;
    let (mut digits, sign) = match conv {
        'o' => (format!("{unsigned:o}"), ""),
        'x' => (format!("{unsigned:x}"), ""),
        'X' => (format!("{unsigned:X}"), ""),
        'u' => (unsigned.to_string(), ""),
        _ => {
            let sign = if value < 0 {
                "-"
            } else if flags.contains('+') {
                "+"
            } else if flags.contains(' ') {
                " "
            } else {
                ""
            };
            (value.unsigned_abs().to_string(), sign)
        }
    };
    if let Some(precision) = precision {
        if precision == 0 && value == 0 {
            digits.clear();
        } else if digits.len() < precision {
            digits.insert_str(0, &"0".repeat(precision - digits.len()));
        }
    }
    let prefix = match conv {
        'o' if flags.contains('#') && !digits.starts_with('0') => "0",
        'x' if flags.contains('#') && value != 0 => "0x",
        'X' if flags.contains('#') && value != 0 => "0X",
        _ => "",
    };
    let len = sign.len() + prefix.len() + digits.len();
    if width <= len {
        format!("{sign}{prefix}{digits}")
    } else if flags.contains('-') {
        format!("{sign}{prefix}{digits}{}", " ".repeat(width - len))
    } else if flags.contains('0') && precision.is_none() {
        format!("{sign}{prefix}{}{digits}", "0".repeat(width - len))
    } else {
        format!("{}{sign}{prefix}{digits}", " ".repeat(width - len))
    }
}

/// Expand the escapes of a `printf %b` operand like dash: the `echo -e`
/// escapes, `\0NNN` and `\NNN` octal bytes, and `\c`, which ends all
/// output. Returns true when `\c` was found.
fn unescape_printf_b(s: &str, out: &mut String) -> bool {
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '\\' || i + 1 == chars.len() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let escape = chars[i + 1];
        i += 2;
        match escape {
            'c' => return true,
            '0'..='7' => {
                // `\0NNN` takes up to three digits after the 0.
                let (mut value, max_digits) = if escape == '0' {
                    (0u32, 3)
                } else {
                    (escape.to_digit(8).unwrap_or(0), 2)
                };
                let start = i;
                while i < chars.len() && i < start + max_digits {
                    let Some(digit) = chars[i].to_digit(8) else {
                        break;
                    };
                    value = value * 8 + digit;
                    i += 1;
                }
                out.push_str(&crate::encoding::bytes_to_str(&[(value & 0xff) as u8]));
            }
            'n' => out.push('\n'),
            't' => out.push('\t'),
            '\\' => out.push('\\'),
            'a' => out.push('\x07'),
            'b' => out.push('\x08'),
            'f' => out.push('\x0c'),
            'r' => out.push('\r'),
            'v' => out.push('\x0b'),
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    false
}

/// Parse the options of `command`: the describe mode (`-v`/`-V`, `None` to
/// execute) and the index of the first operand.
fn parse_command_options(args: &[String]) -> (Option<char>, usize) {
    let mut mode = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-v" => mode = Some('v'),
            "-V" => mode = Some('V'),
            "-p" => {} // -p: use default PATH (ignored for now)
            "--" => {
                i += 1;
                break;
            }
            _ => break,
        }
        i += 1;
    }
    (mode, i)
}

/// The argv `exec` or `command` would run for `argv`, unwrapping nested
/// wrappers such as `command exec CMD`. `None` when `argv` is not such a
/// wrapper or runs nothing (`exec` alone, `command -v`, `command` alone).
pub(crate) fn wrapped_command_target(argv: &[String]) -> Option<&[String]> {
    let mut target = None;
    let mut current = argv;
    loop {
        let start = match current.first().map(String::as_str) {
            Some("exec") => 1,
            Some("command") => match parse_command_options(current) {
                (None, i) => i,
                (Some(_), _) => return target,
            },
            _ => return target,
        };
        if start >= current.len() {
            return target;
        }
        current = &current[start..];
        target = Some(current);
    }
}

#[cfg(test)]
mod wait_job_status_tests {
    use super::*;

    fn shell_with_cached_job(pid: i32) -> Shell {
        let mut shell = Shell::builder().env_clear().build();
        shell.owned_job_history.push((pid, vec![pid]));
        shell.background_pids.push(pid);
        shell.reaped_job_statuses.insert(pid, ExitStatus::from(7));
        shell
    }

    #[test]
    fn wait_job_spec_removes_cached_pid_from_background_tracking() {
        let mut shell = shell_with_cached_job(4242);

        let status = shell.builtin_wait(&["wait".into(), "%1".into()]);

        assert_eq!(status.code(), 7);
        assert!(!shell.background_pids.contains(&4242));
    }

    #[test]
    fn wait_does_not_return_cached_status_for_an_unowned_pid() {
        let mut shell = Shell::builder().env_clear().build();
        shell.reaped_job_statuses.insert(4242, ExitStatus::from(7));

        let status = shell.builtin_wait(&["wait".into(), "4242".into()]);

        assert_eq!(status.code(), ExitStatus::NOT_FOUND.code());
        assert!(!shell.reaped_job_statuses.contains_key(&4242));
    }

    #[test]
    fn configured_wait_resolver_overrides_engine_job_numbers() {
        let mut shell = shell_with_cached_job(4242);
        shell.background_pids.push(5252);
        shell.reaped_job_statuses.insert(5252, ExitStatus::from(3));
        shell.set_wait_job_spec_resolver(Box::new(|spec| (spec == "%1").then_some(vec![5252])));

        let status = shell.builtin_wait(&["wait".into(), "%1".into()]);

        assert_eq!(status.code(), 3);
        assert!(shell.background_pids.contains(&4242));
        assert!(!shell.background_pids.contains(&5252));
        assert!(shell.reaped_job_statuses.contains_key(&4242));
    }

    #[test]
    fn waitpid_echild_does_not_fabricate_success_for_owned_pid() {
        let pid = i32::MAX;
        let mut shell = Shell::builder().env_clear().build();
        shell.child_pids.push(pid);
        shell.background_pids.push(pid);
        shell.owned_job_history.push((pid, vec![pid]));
        shell.owned_jobs.push(crate::eval::OwnedJob {
            pgid: pid,
            members: vec![pid],
        });

        let status = shell.wait_background_pid(pid).unwrap();

        assert_eq!(status, ExitStatus::NOT_FOUND);
        assert!(shell.poll_child_jobs().is_empty());
        assert!(!shell.reaped_job_statuses.contains_key(&pid));
    }
}

/// All builtin command names recognized by the shell.
pub const BUILTIN_NAMES: &[&str] = &[
    ":", "true", "false", "echo", "printf", "cd", "pwd", "exit", "return", "break", "continue",
    "export", "readonly", "unset", "set", "shift", "eval", ".", "source", "test", "[", "read",
    "local", "exec", "command", "type", "wait", "trap", "kill", "umask", "getopts", "times",
];

const POSIX_SPECIAL_BUILTIN_NAMES: &[&str] = &[
    ":", ".", "break", "continue", "eval", "exec", "exit", "export", "readonly", "return", "set",
    "shift", "times", "trap", "unset",
];

pub(crate) fn is_special_builtin(name: &str) -> bool {
    POSIX_SPECIAL_BUILTIN_NAMES.contains(&name)
}

/// Check if a command name is a shell builtin.
pub fn is_builtin(name: &str) -> bool {
    BUILTIN_NAMES.contains(&name)
}

fn unescape_echo(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => result.push('\n'),
                Some('t') => result.push('\t'),
                Some('\\') => result.push('\\'),
                Some('a') => result.push('\x07'),
                Some('b') => result.push('\x08'),
                Some('f') => result.push('\x0c'),
                Some('r') => result.push('\r'),
                Some('v') => result.push('\x0b'),
                Some(c) => {
                    result.push('\\');
                    result.push(c);
                }
                None => result.push('\\'),
            }
        } else {
            result.push(ch);
        }
    }
    result
}

/// exec family helpers
pub(crate) mod exec {
    use std::ffi::{CString, OsString};
    use std::os::unix::ffi::OsStrExt;

    use crate::shell_bytes::ShellBytes;

    fn execve_path(
        path: &[u8],
        c_args: &[*const std::os::raw::c_char],
        c_env: &[*const std::os::raw::c_char],
    ) -> std::io::Error {
        let Ok(c_path) = CString::new(path) else {
            return std::io::Error::from(rustix::io::Errno::INVAL);
        };
        // SAFETY: all pointers refer to live, null-terminated buffers for the
        // duration of the call. execve only returns on error.
        unsafe {
            crate::sys::execve(c_path.as_ptr(), c_args.as_ptr(), c_env.as_ptr());
        }
        std::io::Error::last_os_error()
    }

    pub fn execve_with_env(
        cmd: &ShellBytes,
        args: &[ShellBytes],
        env: &[(OsString, OsString)],
    ) -> std::io::Error {
        let Ok(c_args): Result<Vec<_>, _> = args.iter().map(ShellBytes::to_cstring).collect()
        else {
            return std::io::Error::from(rustix::io::Errno::INVAL);
        };
        let c_argv: Vec<*const std::os::raw::c_char> = c_args
            .iter()
            .map(|arg| arg.as_ptr())
            .chain(std::iter::once(std::ptr::null()))
            .collect();

        let c_env: Vec<CString> = match env
            .iter()
            .map(|(name, value)| {
                let mut bytes = name.as_bytes().to_vec();
                bytes.push(b'=');
                bytes.extend_from_slice(value.as_bytes());
                CString::new(bytes)
            })
            .collect()
        {
            Ok(env) => env,
            Err(_) => return std::io::Error::from(rustix::io::Errno::INVAL),
        };
        let c_envp: Vec<*const std::os::raw::c_char> = c_env
            .iter()
            .map(|entry| entry.as_ptr())
            .chain(std::iter::once(std::ptr::null()))
            .collect();

        if cmd.as_bytes().contains(&b'/') {
            return execve_path(cmd.as_bytes(), &c_argv, &c_envp);
        }

        let path = env
            .iter()
            .find(|(name, _)| name.as_bytes() == b"PATH")
            .map(|(_, value)| value.as_bytes())
            .unwrap_or(b"/usr/local/bin:/usr/bin:/bin");
        let mut permission_error = None;
        let mut last_error = None;
        for directory in path.split(|&byte| byte == b':') {
            let mut candidate = Vec::with_capacity(directory.len() + 1 + cmd.len());
            if directory.is_empty() {
                candidate.push(b'.');
            } else {
                candidate.extend_from_slice(directory);
            }
            candidate.push(b'/');
            candidate.extend_from_slice(cmd.as_bytes());
            let error = execve_path(&candidate, &c_argv, &c_envp);
            match error.raw_os_error() {
                Some(code) if code == libc::ENOENT || code == libc::ENOTDIR => {}
                Some(code) if code == libc::EACCES => permission_error = Some(error),
                _ => last_error = Some(error),
            }
        }

        permission_error
            .or(last_error)
            .unwrap_or_else(|| std::io::Error::from(rustix::io::Errno::NOENT))
    }
}
