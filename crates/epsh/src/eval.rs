use fxhash::FxHashMap;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::ops::ControlFlow;
use std::os::unix::io::{FromRawFd, RawFd};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::ast::*;
use crate::error::ExitStatus;

/// Internal execution error that keeps special-builtin recovery attached to
/// the failure as it travels through nested shell evaluation.
#[derive(Debug)]
pub(crate) enum EvalError {
    Shell(ShellError),
    RecoverableSpecialBuiltin(ExitStatus),
    /// A failed `exec CMD` (127 not found, 126 otherwise). Like
    /// `RecoverableSpecialBuiltin`, non-interactive shells exit with it and
    /// the REPL recovers, but the REPL keeps this status as `$?` instead of
    /// the 2 it reports for every other special-builtin error.
    FailedExec(ExitStatus),
}

pub(crate) type EvalResult<T> = std::result::Result<T, EvalError>;

impl From<ShellError> for EvalError {
    fn from(error: ShellError) -> Self {
        Self::Shell(error)
    }
}

impl EvalError {
    fn into_shell_error(self) -> ShellError {
        match self {
            Self::Shell(error) => error,
            Self::RecoverableSpecialBuiltin(status) | Self::FailedExec(status) => {
                ShellError::Exit(status)
            }
        }
    }
}

const INTERACTIVE_WAIT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(2);

fn is_dot_navigation(path: &Path) -> bool {
    let mut has_component = false;
    for component in path.components() {
        has_component = true;
        if !matches!(component, Component::CurDir | Component::ParentDir) {
            return false;
        }
    }
    has_component
}

/// True if `path` is a regular file with any execute bit set.
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(meta) => meta.is_file() && meta.permissions().mode() & 0o111 != 0,
        Err(_) => false,
    }
}

/// The interpreter path from a script's `#!` line, or None if the first line
/// is not a shebang (or the file cannot be read). Mirrors bash's `getinterp`.
fn read_shebang_interpreter(path: &Path) -> Option<String> {
    let mut buf = [0u8; 128];
    let mut file = std::fs::File::open(path).ok()?;
    let n = file.read(&mut buf).ok()?;
    if n < 2 || buf[0] != b'#' || buf[1] != b'!' {
        return None;
    }
    let mut i = 2;
    while i < n && buf[i].is_ascii_whitespace() {
        i += 1;
    }
    let start = i;
    while i < n && !buf[i].is_ascii_whitespace() {
        i += 1;
    }
    if start >= i {
        return None;
    }
    Some(String::from_utf8_lossy(&buf[start..i]).into_owned())
}

/// The platform's strerror text for an errno, e.g. "Not a directory".
fn prompt_error(msg: &str) -> ShellError {
    ShellError::Runtime {
        msg: format!("prompt: {msg}"),
        span: Span::default(),
    }
}

/// Whether expanding this prompt part would run commands or arithmetic.
fn prompt_part_runs_code(part: &WordPart) -> bool {
    match part {
        WordPart::CmdSubst(_) | WordPart::Backtick(_) | WordPart::Arith(_) => true,
        WordPart::DoubleQuoted(parts) => parts.iter().any(prompt_part_runs_code),
        WordPart::Param(param) => match &param.op {
            ParamOp::Default { word, .. }
            | ParamOp::Assign { word, .. }
            | ParamOp::Error { word, .. }
            | ParamOp::Alternative { word, .. }
            | ParamOp::TrimSuffixSmall(word)
            | ParamOp::TrimSuffixLarge(word)
            | ParamOp::TrimPrefixSmall(word)
            | ParamOp::TrimPrefixLarge(word) => word.iter().any(prompt_part_runs_code),
            ParamOp::Normal | ParamOp::Length | ParamOp::BadSubst => false,
        },
        WordPart::Literal(_) | WordPart::SingleQuoted(_) | WordPart::Tilde(_) => false,
    }
}

fn os_error_string(code: i32) -> String {
    unsafe {
        let msg = libc::strerror(code);
        if msg.is_null() {
            return format!("os error {code}");
        }
        std::ffi::CStr::from_ptr(msg).to_string_lossy().into_owned()
    }
}

/// The file exec would attempt for `cmd_name`: slash paths resolve against
/// `cwd`; slashless names search `path_env` like `execve_with_env`. Returns
/// None for a slashless name found in no PATH directory.
fn resolve_exec_path(cmd_name: &str, cwd: &Path, path_env: &str) -> Option<PathBuf> {
    let name_path = PathBuf::from(cmd_name);
    if cmd_name.contains('/') {
        return Some(if name_path.is_absolute() {
            name_path
        } else {
            cwd.join(name_path)
        });
    }
    for directory in path_env.split(':') {
        let dir = if directory.is_empty() {
            PathBuf::from(".")
        } else {
            PathBuf::from(directory)
        };
        let full = if dir.is_absolute() {
            dir.join(cmd_name)
        } else {
            cwd.join(dir).join(cmd_name)
        };
        if full.is_file() {
            return Some(full);
        }
    }
    None
}

/// bash-style `cmd: interp: bad interpreter: <errno>` message when `cmd`
/// resolves to an executable script whose `#!` interpreter cannot run.
/// Returns None when the error is unrelated to a shebang script.
///
/// `cwd` is the directory relative paths resolve against; `path_env` is the
/// PATH used for slashless command lookup. Embedders with a custom
/// [`Shell::set_external_handler`] handler can call this with the same cwd and
/// PATH their spawn uses to match the default exec error reporting.
pub fn bad_interpreter_message(
    cmd_name: &str,
    code: i32,
    cwd: &Path,
    path_env: &str,
) -> Option<String> {
    // E2BIG/ENOMEM are resource errors, not interpreter problems.
    if matches!(code, libc::E2BIG | libc::ENOMEM) {
        return None;
    }
    let path = resolve_exec_path(cmd_name, cwd, path_env)?;
    if !is_executable_file(&path) {
        return None;
    }
    let interp = read_shebang_interpreter(&path)?;
    Some(format!(
        "{cmd_name}: {interp}: bad interpreter: {}",
        os_error_string(code)
    ))
}

fn apply_dot_navigation(cwd: &Path, path: &Path) -> PathBuf {
    let mut result = cwd.to_path_buf();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            _ => unreachable!("is_dot_navigation filters non-navigation components"),
        }
    }
    result
}

/// Builtins safe to run in-process for command substitution.
/// Either pure (no shell state modification) or delegates to pure commands.
/// `command` is included because it dispatches to builtins/externals which
/// work correctly with the output sink capture mechanism.
/// Spawn a thread that relays data from a readable stream to a sink.
fn spawn_relay(
    stream: impl std::io::Read + Send + 'static,
    sink: Arc<Mutex<dyn Write + Send>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let mut reader = std::io::BufReader::new(stream);
        loop {
            match std::io::Read::read(&mut reader, &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Ok(mut w) = sink.lock() {
                        let _ = w.write_all(&buf[..n]);
                    }
                }
            }
        }
    })
}

fn is_command_substitution_builtin(name: &str) -> bool {
    matches!(
        name,
        "echo" | "printf" | "true" | "false" | ":" | "pwd" | "type" | "test" | "[" | "command"
    )
}
use crate::error::{ShellError, Span};
use crate::expand;
use crate::glob;
use crate::parser::Parser;
use crate::shell_bytes::ShellBytes;
use crate::sys;

pub(crate) const SINK_ROUTE_STDOUT: u8 = 0;
pub(crate) const SINK_ROUTE_STDERR: u8 = 1;
pub(crate) const SINK_ROUTE_BYPASS: u8 = 2;
pub(crate) const SINK_ROUTE_CLOSED: u8 = 3;
use crate::var::Variables;

/// Callback for external command execution.
///
/// Receives expanded argv (`argv[0]` is the command name) and the complete
/// environment the command should run with, as raw bytes: inherited
/// non-shell-name entries, exported shell variables, and any prefix assignment
/// pairs (which override exported values). This is exactly the environment
/// `eval_external` would construct (`env_for_command_os`), so a handler can
/// replace epsh's exec path without inheriting the embedder's process
/// environment. Redirections are already applied to file descriptors before
/// the handler is called. Return the exit status of the command.
pub type ExternalHandler = Box<
    dyn FnMut(&[ShellBytes], &[(ShellBytes, ShellBytes)]) -> crate::error::Result<ExitStatus>
        + Send,
>;

/// Callback for application-provided shell builtins.
///
/// The argv slice includes the command name at index 0 and preserves arbitrary
/// shell bytes. Implementations can use [`Shell::write_stdout`] and
/// [`Shell::write_stderr`] to honor configured output sinks.
pub type EmbedderBuiltinHandler =
    dyn Fn(&mut Shell, &[ShellBytes]) -> crate::error::Result<ExitStatus> + Send + Sync + 'static;

/// Initial state for a child job handed to an embedding frontend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildJobState {
    Running,
    Stopped,
}

/// Job ownership information for a child job launched or stopped by this shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildJobInfo {
    pub pgid: i32,
    pub pids: Vec<i32>,
    pub command: String,
    pub state: ChildJobState,
}

/// A frontend callback for a newly launched background job. The returned bytes
/// are written immediately through the shell's configured stderr route so a
/// command's stdout redirection cannot capture interactive job-control notices.
pub type BackgroundJobLaunchHandler = Box<dyn FnMut(&ChildJobInfo) -> Vec<u8> + Send>;

/// A frontend callback for interactive exit requests. Return true to keep the
/// REPL alive; `confirmed` is true after a previous consecutive request was held.
pub type ReplExitHandler = Box<dyn FnMut(&mut Shell, ExitStatus, bool) -> bool + Send>;

/// Resolve a frontend-owned job specification to its member process IDs.
/// Returning `None` means the specification is not known to that frontend.
pub type WaitJobSpecResolver = Box<dyn FnMut(&str) -> Option<Vec<i32>> + Send>;

pub(crate) enum WaitJobSpecResolution {
    Unconfigured,
    Resolved(Vec<i32>),
    NotFound,
}

const REAPED_JOB_STATUS_LIMIT: usize = 256;

/// A wait-status transition for one of this shell's owned job members.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildJobStatus {
    Stopped(i32),
    Continued,
    Exited(i32),
    Signaled(i32),
}

/// One process state transition observed while polling owned jobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildJobUpdate {
    pub pgid: i32,
    pub pid: i32,
    pub status: ChildJobStatus,
}

pub(crate) struct OwnedJob {
    pub(crate) pgid: i32,
    pub(crate) members: Vec<i32>,
}

struct RegisteredEmbedderBuiltin {
    handler: Arc<EmbedderBuiltinHandler>,
    shadows_regular_builtin: bool,
}

thread_local! {
    static EXTERNAL_COMMAND_CWD: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Working directory of the command currently being passed to the external
/// handler or checked by the command policy, or `None` outside those calls.
///
/// `cd` changes only the shell's own working directory, not the process's, so
/// a handler that spawns or resolves paths itself needs this to behave like
/// `eval_external`, which runs children in the shell's directory.
pub fn external_command_cwd() -> Option<PathBuf> {
    EXTERNAL_COMMAND_CWD.with(|cwd| cwd.borrow().clone())
}

/// How a writable redirection opens its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedirectOpenMode {
    /// `>` and `>|`: write-only, create, truncate.
    Truncate,
    /// `>>`: write-only, create, append.
    Append,
    /// `<>`: read-write, create, no truncation.
    ReadWrite,
}

/// A writable redirection about to be opened.
#[derive(Debug)]
pub struct RedirectOpen<'a> {
    /// Target path, resolved against the shell's working directory.
    pub path: &'a Path,
    pub mode: RedirectOpenMode,
    /// Descriptor number the opened file will be duplicated onto.
    pub fd: RawFd,
}

/// Callback that owns the `open(2)` of writable redirections.
///
/// Return `None` to use epsh's default open, or the descriptor the provider
/// opened itself. The provider must honor `mode` exactly (creation, truncation,
/// append) because epsh only duplicates the returned descriptor onto
/// [`RedirectOpen::fd`]. Errors are reported as `<path>: <error>` like default
/// open failures. Input redirections, descriptor duplication, and heredocs do
/// not call the provider.
pub type RedirectOpenHandler =
    Box<dyn FnMut(&RedirectOpen<'_>) -> Option<std::io::Result<std::os::fd::OwnedFd>> + Send>;

/// Decision returned by a [`CommandPolicyHandler`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandPolicyDecision {
    /// Run the command normally.
    Allow,
    /// Refuse the command. The reason, when non-empty, is appended to the
    /// `<argv0>: denied by policy` diagnostic.
    Deny(String),
}

/// Callback that decides whether a command may run.
///
/// Called with the expanded argv (`argv[0]` is the command name) of every
/// simple command before function, builtin, embedder-builtin or external
/// dispatch and before its redirections are opened. The target argv of
/// `exec CMD` and `command CMD` (also nested) is checked at that same point,
/// so a denied `exec` changes no descriptors, and again inside those
/// builtins. A denial writes
/// `<argv0>: denied by policy[: <reason>]` to the shell's stderr route and
/// yields status 126 without running anything. Builtin command substitutions
/// such as `$(echo ...)` take the ordinary fork path while a policy is
/// installed so they are checked too.
pub type CommandPolicyHandler = Box<dyn FnMut(&[ShellBytes]) -> CommandPolicyDecision + Send>;

/// Deepest function call nesting, as in dash: 1000 calls still leave the
/// stack roughly two thirds free in a debug build on an 8 MiB stack.
pub const MAX_FUNCTION_DEPTH: usize = 1000;

/// A POSIX shell interpreter instance.
///
/// Each `Shell` maintains its own variable scope, working directory, function
/// definitions, and options — safe for concurrent use across threads (one Shell
/// per thread; Shell itself is not Sync).
///
/// # Quick start
/// ```no_run
/// use epsh::eval::Shell;
/// let mut shell = Shell::new();
/// let exit_code = shell.run_script("echo hello");
/// ```
///
/// # Builder pattern
/// ```no_run
/// use epsh::eval::Shell;
/// use std::path::PathBuf;
/// let mut shell = Shell::builder()
///     .cwd(PathBuf::from("/project"))
///     .errexit(true)
///     .build();
/// ```
pub struct Shell {
    pub(crate) vars: Variables,
    /// Defined functions: name → AST body
    pub(crate) functions: FxHashMap<String, Command>,
    /// Last command's exit status ($?)
    pub(crate) exit_status: ExitStatus,
    /// Shell's PID ($$)
    pub(crate) pid: u32,
    /// Current working directory — per-Shell, not process-global.
    /// All relative paths (redirections, glob, source) resolve against this.
    pub(crate) cwd: PathBuf,
    /// True when `cwd` contains no unresolved symlinks.
    pub(crate) cwd_is_canonical: bool,
    /// Number of nested loops (for break/continue counting)
    pub(crate) loop_depth: usize,
    /// Function calls currently running, bounded by [`MAX_FUNCTION_DEPTH`].
    pub(crate) function_depth: usize,
    /// Shell options
    pub(crate) opts: ShellOpts,
    /// Trap handlers: signal name → command string
    pub(crate) traps: FxHashMap<String, String>,
    /// True when evaluating a condition (if test, while cond, && / || operands).
    /// Suppresses set -e (errexit). Mirrors dash's EV_TESTED flag.
    pub(crate) tested: bool,
    /// True when executing inside a forked child (pipeline stage, command subst).
    /// Subshells skip the extra fork to avoid pipe fd leaks.
    pub(crate) in_forked_child: bool,
    /// True while a trap action runs; signals arriving meanwhile wait for it.
    in_trap: bool,
    /// The status the shell is exiting with while its EXIT trap runs; a bare
    /// `exit` inside the trap keeps it, as in dash.
    pub(crate) exiting_status: Option<ExitStatus>,
    /// True when the current eval context will exit after the command completes.
    /// Allows eval_external to exec directly instead of fork+exec (dash's EV_EXIT).
    pub(crate) ev_exit: bool,
    /// Optional cancellation flag. When set to true, the shell aborts execution.
    cancel: Option<Arc<AtomicBool>>,
    /// Optional stdout sink. When set, builtin output goes here instead of fd 1.
    pub(crate) stdout_sink: Option<Arc<Mutex<dyn Write + Send>>>,
    /// Optional stderr sink. When set, error output goes here instead of fd 2.
    pub(crate) stderr_sink: Option<Arc<Mutex<dyn Write + Send>>>,
    pub(crate) stdout_redirect_depth: Arc<AtomicUsize>,
    pub(crate) stderr_redirect_depth: Arc<AtomicUsize>,
    pub(crate) stdout_sink_route: Arc<AtomicU8>,
    pub(crate) stderr_sink_route: Arc<AtomicU8>,
    /// PIDs of currently running child processes (for cancellation cleanup).
    pub(crate) child_pids: Vec<i32>,
    /// Unconsumed asynchronous jobs owned by this shell execution environment.
    pub(crate) background_pids: Vec<i32>,
    /// Wait statuses reaped by the embedder-facing job poller, retained until wait consumes them.
    pub(crate) reaped_job_statuses: FxHashMap<i32, ExitStatus>,
    pub(crate) reaped_job_status_order: VecDeque<i32>,
    stopped_jobs: Vec<StoppedJob>,
    pub(crate) owned_jobs: Vec<OwnedJob>,
    pub(crate) owned_job_history: Vec<(i32, Vec<i32>)>,
    pending_job_infos: Vec<ChildJobInfo>,
    pending_job_updates: Vec<ChildJobUpdate>,
    background_job_launch_handler: Option<BackgroundJobLaunchHandler>,
    repl_exit_handler: Option<ReplExitHandler>,
    wait_job_spec_resolver: Option<WaitJobSpecResolver>,
    repl_exit_warned: bool,
    suppress_repl_stopped_diagnostic: bool,
    current_command_text: String,
    /// Actual interactive SIGINT/SIGQUIT, distinct from an ordinary exit code.
    interrupted: Option<ExitStatus>,
    /// Optional execution deadline. When exceeded, shell aborts with TimedOut.
    timeout: Option<std::time::Instant>,
    /// Optional callback that replaces eval_external for spawning processes.
    /// Lets embedders control process creation (job control, sandboxing, etc.).
    external_handler: Option<ExternalHandler>,
    /// Application-provided builtins, separate from epsh's stable builtin set.
    embedder_builtins: FxHashMap<String, RegisteredEmbedderBuiltin>,
    /// Optional provider that opens writable redirection targets.
    pub(crate) redirect_open_handler: Option<RedirectOpenHandler>,
    /// Optional policy consulted before each command runs.
    command_policy: Option<CommandPolicyHandler>,
    /// PID of the last background command ($!).
    last_bg_pid: Option<u32>,
    /// Pending stdin fd for the next external command, set by setup_redirections
    /// when a heredoc targets fd 0 in sink mode (avoids process-wide dup2 on fd 0
    /// which would race with other threads reading stdin, e.g. nerv's input loop).
    pub(crate) pending_stdin: Option<RawFd>,
}

struct StoppedJob {
    pgid: i32,
    members: Vec<i32>,
    relays: Vec<std::thread::JoinHandle<()>>,
}

// Restore the previous foreground group and modes on every result path. A
// separate controlling-tty fd works even when a command redirects fd 0.
struct ForegroundTerminal {
    file: std::fs::File,
    group: libc::pid_t,
    modes: libc::termios,
}

fn hand_terminal(
    fd: RawFd,
    group: libc::pid_t,
    modes: Option<&libc::termios>,
) -> std::io::Result<()> {
    // SAFETY: all calls are async-signal-safe (also used by pre_exec); SIGTTOU
    // is blocked on this thread only, so a background owner can reclaim the tty.
    unsafe {
        let mut block: libc::sigset_t = std::mem::zeroed();
        let mut old = std::mem::zeroed();
        libc::sigemptyset(&mut block);
        libc::sigaddset(&mut block, libc::SIGTTOU);
        if libc::sigprocmask(libc::SIG_BLOCK, &block, &mut old) == -1 {
            return Err(std::io::Error::last_os_error());
        }
        let result = if libc::tcsetpgrp(fd, group) == -1
            || modes.is_some_and(|m| libc::tcsetattr(fd, libc::TCSADRAIN, m) == -1)
        {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        };
        libc::sigprocmask(libc::SIG_SETMASK, &old, std::ptr::null_mut());
        result
    }
}

impl ForegroundTerminal {
    fn new(active: bool) -> Option<Self> {
        if !active {
            return None;
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .ok()?;
        // SAFETY: live tty fd and target-specific termios storage.
        unsafe {
            let fd = std::os::fd::AsRawFd::as_raw_fd(&file);
            let group = libc::tcgetpgrp(fd);
            let mut modes = std::mem::zeroed();
            // A frontend can fall back while /dev/tty still exists. Never hand
            // that terminal to a job unless this shell has foreground permission.
            if group == -1 || group != libc::getpgrp() || libc::tcgetattr(fd, &mut modes) == -1 {
                return None;
            }
            Some(Self { file, group, modes })
        }
    }
    fn fd(&self) -> RawFd {
        std::os::fd::AsRawFd::as_raw_fd(&self.file)
    }
    fn give_to(&self, group: i32) -> std::io::Result<()> {
        hand_terminal(self.fd(), group, None)
    }
}

impl Drop for ForegroundTerminal {
    fn drop(&mut self) {
        let _ = hand_terminal(self.fd(), self.group, Some(&self.modes));
    }
}

/// Reap a finished child; true means no live owned child remains.
fn reap_finished_child(pid: i32) -> bool {
    loop {
        // SAFETY: wait only for a recorded engine-owned direct child.
        let result = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
        if result == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return result != 0;
    }
}

/// Shell option flags (`set -e`, `set -u`, etc.).
#[derive(Debug, Default)]
pub struct ShellOpts {
    /// -e: exit on error
    pub errexit: bool,
    /// -u: treat unset variables as error
    pub nounset: bool,
    /// -x: print commands before execution (xtrace)
    pub xtrace: bool,
    /// -o pipefail: return highest nonzero status from any pipeline stage
    pub pipefail: bool,
    /// -f: disable pathname expansion (globbing)
    pub noglob: bool,
    /// -n: parse but do not execute commands (syntax check)
    pub noexec: bool,
    /// Interactive mode: tcsetpgrp for terminal control, WUNTRACED for job control.
    pub interactive: bool,
}

impl ShellOpts {
    /// Return the POSIX `$-` flags string (e.g. "eux").
    pub fn flags_string(&self) -> String {
        let mut s = String::new();
        if self.errexit {
            s.push('e');
        }
        if self.nounset {
            s.push('u');
        }
        if self.xtrace {
            s.push('x');
        }
        if self.noglob {
            s.push('f');
        }
        if self.noexec {
            s.push('n');
        }
        if self.interactive {
            s.push('i');
        }
        s
    }
}

impl expand::ShellExpand for Shell {
    fn vars(&self) -> &Variables {
        &self.vars
    }
    fn vars_mut(&mut self) -> &mut Variables {
        &mut self.vars
    }
    fn exit_status(&self) -> ExitStatus {
        self.exit_status
    }
    fn pid(&self) -> u32 {
        self.pid
    }
    fn cwd(&self) -> &Path {
        &self.cwd
    }
    fn shell_flags(&self) -> String {
        self.opts.flags_string()
    }
    fn last_bg_pid(&self) -> Option<u32> {
        self.last_bg_pid
    }
    fn nounset(&self) -> bool {
        self.opts.nounset
    }
    fn noglob(&self) -> bool {
        self.opts.noglob
    }
    fn command_subst(&mut self, cmd: &Command) -> crate::error::Result<String> {
        self.command_subst(cmd)
    }
}

/// Builder for configuring a [`Shell`] instance.
///
/// Use [`Shell::builder()`] to configure options, then call `.build()`.
/// All settings have sensible defaults — you only need to set what you want.
pub struct ShellBuilder {
    cwd: Option<PathBuf>,
    errexit: bool,
    nounset: bool,
    xtrace: bool,
    pipefail: bool,
    noglob: bool,
    noexec: bool,
    interactive: bool,
    cancel: Option<Arc<AtomicBool>>,
    stdout_sink: Option<Arc<Mutex<dyn Write + Send>>>,
    stderr_sink: Option<Arc<Mutex<dyn Write + Send>>>,
    timeout: Option<std::time::Duration>,
    env_clear: bool,
    external_handler: Option<ExternalHandler>,
    embedder_builtins: FxHashMap<String, RegisteredEmbedderBuiltin>,
    redirect_open_handler: Option<RedirectOpenHandler>,
    command_policy: Option<CommandPolicyHandler>,
}

impl Default for ShellBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellBuilder {
    pub fn new() -> Self {
        ShellBuilder {
            cwd: None,
            errexit: false,
            nounset: false,
            xtrace: false,
            pipefail: false,
            noglob: false,
            noexec: false,
            interactive: false,
            cancel: None,
            stdout_sink: None,
            stderr_sink: None,
            timeout: None,
            env_clear: false,
            external_handler: None,
            embedder_builtins: FxHashMap::default(),
            redirect_open_handler: None,
            command_policy: None,
        }
    }

    pub fn cwd(mut self, path: PathBuf) -> Self {
        self.cwd = Some(path);
        self
    }
    pub fn errexit(mut self, v: bool) -> Self {
        self.errexit = v;
        self
    }
    pub fn nounset(mut self, v: bool) -> Self {
        self.nounset = v;
        self
    }
    pub fn xtrace(mut self, v: bool) -> Self {
        self.xtrace = v;
        self
    }
    pub fn pipefail(mut self, v: bool) -> Self {
        self.pipefail = v;
        self
    }
    /// Disable pathname expansion (globbing).
    pub fn noglob(mut self, v: bool) -> Self {
        self.noglob = v;
        self
    }
    /// Parse but do not execute commands. Useful for syntax validation.
    pub fn noexec(mut self, v: bool) -> Self {
        self.noexec = v;
        self
    }
    /// Enable interactive mode (tcsetpgrp, WUNTRACED for job control).
    pub fn interactive(mut self, v: bool) -> Self {
        self.interactive = v;
        self
    }
    pub fn cancel_flag(mut self, flag: Arc<AtomicBool>) -> Self {
        self.cancel = Some(flag);
        self
    }
    pub fn stdout_sink(mut self, sink: Arc<Mutex<dyn Write + Send>>) -> Self {
        self.stdout_sink = Some(sink);
        self
    }
    pub fn stderr_sink(mut self, sink: Arc<Mutex<dyn Write + Send>>) -> Self {
        self.stderr_sink = Some(sink);
        self
    }
    pub fn timeout(mut self, duration: std::time::Duration) -> Self {
        self.timeout = Some(duration);
        self
    }
    /// Don't inherit process environment variables.
    pub fn env_clear(mut self) -> Self {
        self.env_clear = true;
        self
    }
    /// Set a callback for external command execution.
    pub fn external_handler(mut self, handler: ExternalHandler) -> Self {
        self.external_handler = Some(handler);
        self
    }
    /// Set a provider that opens writable redirection targets.
    pub fn redirect_open_handler(mut self, handler: RedirectOpenHandler) -> Self {
        self.redirect_open_handler = Some(handler);
        self
    }
    /// Set a policy consulted before each command runs. See [`CommandPolicyHandler`].
    pub fn command_policy(mut self, handler: CommandPolicyHandler) -> Self {
        self.command_policy = Some(handler);
        self
    }

    pub fn build(self) -> Shell {
        let vars = if self.env_clear {
            Variables::new_clean()
        } else {
            Variables::new()
        };
        let (cwd, cwd_is_canonical) = match self.cwd {
            Some(cwd) => (cwd, false),
            None => (
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
                true,
            ),
        };
        Shell {
            vars,
            functions: FxHashMap::default(),
            exit_status: ExitStatus::SUCCESS,
            pid: std::process::id(),
            cwd,
            cwd_is_canonical,
            loop_depth: 0,
            function_depth: 0,
            opts: ShellOpts {
                errexit: self.errexit,
                nounset: self.nounset,
                xtrace: self.xtrace,
                pipefail: self.pipefail,
                noglob: self.noglob,
                noexec: self.noexec,
                interactive: self.interactive,
            },
            traps: FxHashMap::default(),
            tested: false,
            in_forked_child: false,
            in_trap: false,
            exiting_status: None,
            ev_exit: false,
            cancel: self.cancel,
            stdout_sink: self.stdout_sink,
            stderr_sink: self.stderr_sink,
            stdout_redirect_depth: Arc::new(AtomicUsize::new(0)),
            stderr_redirect_depth: Arc::new(AtomicUsize::new(0)),
            stdout_sink_route: Arc::new(AtomicU8::new(SINK_ROUTE_STDOUT)),
            stderr_sink_route: Arc::new(AtomicU8::new(SINK_ROUTE_STDERR)),
            child_pids: Vec::new(),
            background_pids: Vec::new(),
            reaped_job_statuses: FxHashMap::default(),
            reaped_job_status_order: VecDeque::new(),
            stopped_jobs: Vec::new(),
            owned_jobs: Vec::new(),
            owned_job_history: Vec::new(),
            pending_job_infos: Vec::new(),
            pending_job_updates: Vec::new(),
            background_job_launch_handler: None,
            repl_exit_handler: None,
            wait_job_spec_resolver: None,
            repl_exit_warned: false,
            suppress_repl_stopped_diagnostic: false,
            current_command_text: String::new(),
            interrupted: None,
            timeout: self.timeout.map(|d| std::time::Instant::now() + d),
            external_handler: self.external_handler,
            embedder_builtins: self.embedder_builtins,
            redirect_open_handler: self.redirect_open_handler,
            command_policy: self.command_policy,
            last_bg_pid: None,
            pending_stdin: None,
        }
    }
}

impl Default for Shell {
    fn default() -> Self {
        Self::new()
    }
}

impl Shell {
    /// Create a [`ShellBuilder`] for configuring a new shell instance.
    pub fn builder() -> ShellBuilder {
        ShellBuilder::new()
    }

    /// Create a new shell with default settings and inherited environment.
    pub fn new() -> Self {
        Shell {
            vars: Variables::new(),
            functions: FxHashMap::default(),
            exit_status: ExitStatus::SUCCESS,
            pid: std::process::id(),
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
            cwd_is_canonical: true,
            loop_depth: 0,
            function_depth: 0,
            opts: ShellOpts::default(),
            traps: FxHashMap::default(),
            tested: false,
            in_forked_child: false,
            in_trap: false,
            exiting_status: None,
            ev_exit: false,
            cancel: None,
            stdout_sink: None,
            stderr_sink: None,
            stdout_redirect_depth: Arc::new(AtomicUsize::new(0)),
            stderr_redirect_depth: Arc::new(AtomicUsize::new(0)),
            stdout_sink_route: Arc::new(AtomicU8::new(SINK_ROUTE_STDOUT)),
            stderr_sink_route: Arc::new(AtomicU8::new(SINK_ROUTE_STDERR)),
            child_pids: Vec::new(),
            background_pids: Vec::new(),
            reaped_job_statuses: FxHashMap::default(),
            reaped_job_status_order: VecDeque::new(),
            stopped_jobs: Vec::new(),
            owned_jobs: Vec::new(),
            owned_job_history: Vec::new(),
            pending_job_infos: Vec::new(),
            pending_job_updates: Vec::new(),
            background_job_launch_handler: None,
            repl_exit_handler: None,
            wait_job_spec_resolver: None,
            repl_exit_warned: false,
            suppress_repl_stopped_diagnostic: false,
            current_command_text: String::new(),
            interrupted: None,
            timeout: None,
            external_handler: None,
            embedder_builtins: FxHashMap::default(),
            redirect_open_handler: None,
            command_policy: None,
            last_bg_pid: None,
            pending_stdin: None,
        }
    }

    /// Set a cancellation flag. When the flag is set to true, the shell
    /// will abort execution at the next check point with `ShellError::Cancelled`.
    pub fn set_cancel_flag(&mut self, flag: Arc<AtomicBool>) {
        self.cancel = Some(flag);
    }

    /// Set an execution timeout. The shell will abort with `ShellError::TimedOut`
    /// when the deadline is exceeded, checked at the same points as cancellation.
    pub fn set_timeout(&mut self, duration: std::time::Duration) {
        self.timeout = Some(std::time::Instant::now() + duration);
    }

    /// Variable storage.
    pub fn vars(&self) -> &Variables {
        &self.vars
    }
    /// Mutable variable storage.
    pub fn vars_mut(&mut self) -> &mut Variables {
        &mut self.vars
    }
    /// Defined functions.
    pub fn functions(&self) -> &FxHashMap<String, Command> {
        &self.functions
    }

    /// Iterate over names registered as embedder builtins on this shell.
    pub fn embedder_builtin_names(&self) -> impl Iterator<Item = &str> {
        self.embedder_builtins.keys().map(String::as_str)
    }
    /// Last command's exit status (`$?`).
    pub fn exit_status(&self) -> ExitStatus {
        self.exit_status
    }
    /// Shell's PID (`$$`).
    pub fn pid(&self) -> u32 {
        self.pid
    }
    /// Current working directory.
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }
    /// Shell options.
    pub fn opts(&self) -> &ShellOpts {
        &self.opts
    }
    /// Mutable shell options.
    pub fn opts_mut(&mut self) -> &mut ShellOpts {
        &mut self.opts
    }
    /// Trap handlers.
    pub fn traps(&self) -> &FxHashMap<String, String> {
        &self.traps
    }

    /// Check cancellation flag and timeout deadline.
    fn check_cancel(&self) -> crate::error::Result<()> {
        if let Some(ref flag) = self.cancel
            && flag.load(Ordering::Relaxed)
        {
            return Err(ShellError::Cancelled);
        }
        if let Some(deadline) = self.timeout
            && std::time::Instant::now() >= deadline
        {
            return Err(ShellError::TimedOut);
        }
        Ok(())
    }

    fn capture_interactive_signal(&mut self) -> Option<ExitStatus> {
        if self.opts.interactive && !self.in_forked_child {
            let signal = crate::signal::take_interactive_signal();
            if matches!(signal, libc::SIGINT | libc::SIGQUIT) {
                let status = ExitStatus::from_signal(signal);
                self.interrupted = Some(status);
                return Some(status);
            }
        }
        None
    }

    fn check_interactive_interrupt(&mut self) -> crate::error::Result<()> {
        self.capture_interactive_signal();
        if self.opts.interactive
            && !self.in_forked_child
            && let Some(status) = self.interrupted
        {
            self.exit_status = status;
            return Err(ShellError::Exit(status));
        }
        Ok(())
    }

    fn completed_child_status(&mut self, raw: i32) -> ExitStatus {
        let status = ExitStatus::from_wait(raw);
        if self.opts.interactive
            && !self.in_forked_child
            && libc::WIFSIGNALED(raw)
            && matches!(libc::WTERMSIG(raw), libc::SIGINT | libc::SIGQUIT)
        {
            self.interrupted = Some(status);
        }
        status
    }

    /// Set a stdout sink. Builtin output will be written here instead of fd 1.
    pub fn set_stdout_sink(&mut self, sink: Arc<Mutex<dyn Write + Send>>) {
        self.stdout_sink = Some(sink);
    }

    /// Set a stderr sink. Error output will be written here instead of fd 2.
    pub fn set_stderr_sink(&mut self, sink: Arc<Mutex<dyn Write + Send>>) {
        self.stderr_sink = Some(sink);
    }

    /// Write bytes to stdout, honoring an installed output sink.
    pub fn write_stdout(&self, data: &[u8]) {
        let route = self.stdout_sink_route.load(Ordering::Relaxed);
        let sink = match route {
            SINK_ROUTE_STDOUT => self.stdout_sink.as_ref(),
            SINK_ROUTE_STDERR => self.stderr_sink.as_ref(),
            _ => None,
        };
        if let Some(sink) = sink {
            if let Ok(mut w) = sink.lock() {
                let _ = w.write_all(data);
            }
        } else {
            // SAFETY: fd 1 (stdout) is always valid; data pointer and length are from a live Vec.
            sys::write(1, data.as_ptr() as *const _, data.len());
        }
    }

    /// Write bytes to stderr, honoring an installed error sink.
    pub fn write_stderr(&self, data: &[u8]) {
        let route = self.stderr_sink_route.load(Ordering::Relaxed);
        let sink = match route {
            SINK_ROUTE_STDOUT => self.stdout_sink.as_ref(),
            SINK_ROUTE_STDERR => self.stderr_sink.as_ref(),
            _ => None,
        };
        if let Some(sink) = sink {
            if let Ok(mut w) = sink.lock() {
                let _ = w.write_all(data);
            }
        } else {
            // SAFETY: fd 2 (stderr) is always valid; data pointer and length are from a live Vec.
            sys::write(2, data.as_ptr() as *const _, data.len());
        }
    }

    /// Write shell text to stdout, decoding preserved non-UTF-8 bytes.
    pub(crate) fn write_out(&self, s: &str) {
        let data = crate::encoding::str_to_bytes(s);
        self.write_stdout(&data);
    }

    /// Write shell text to stderr, decoding preserved non-UTF-8 bytes.
    pub(crate) fn write_err(&self, s: &str) {
        let data = crate::encoding::str_to_bytes(s);
        self.write_stderr(&data);
    }

    /// Write a formatted error message to stderr.
    pub(crate) fn err_msg(&self, msg: &str) {
        self.write_err(msg);
        if !msg.ends_with('\n') {
            self.write_err("\n");
        }
    }

    /// Wait for a child process, polling the cancel flag.
    /// On cancellation, kills the child's process group and returns Cancelled.
    /// In interactive mode, uses WUNTRACED to detect stopped processes.
    /// `pgid` is the process group (for Stopped reporting); 0 means use pid.
    fn wait_child(&mut self, pid: i32) -> crate::error::Result<ExitStatus> {
        self.wait_child_pgid(pid, pid)
    }

    fn wait_child_pgid(&mut self, pid: i32, pgid: i32) -> crate::error::Result<ExitStatus> {
        if self.opts.interactive {
            return self.wait_interactive_child(pid, pgid);
        }
        // If no cancel flag or timeout, just block
        if self.cancel.is_none() && self.timeout.is_none() {
            let mut status = 0i32;
            // SAFETY: pid is a valid child PID obtained from fork().
            sys::waitpid(pid, &mut status, 0);
            self.record_owned_wait_status(pid, pid, status);
            self.child_pids.retain(|&p| p != pid);
            return Ok(ExitStatus::from_wait(status));
        }

        // Spawn a thread to do blocking waitpid; check cancel while waiting.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut status = 0i32;
            // SAFETY: pid is a valid child PID obtained from fork().
            sys::waitpid(pid, &mut status, 0);
            let _ = tx.send(status);
        });
        loop {
            // Check for result with a short timeout to allow cancel checks
            match rx.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(status) => {
                    self.child_pids.retain(|&p| p != pid);
                    return Ok(ExitStatus::from_wait(status));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.child_pids.retain(|&p| p != pid);
                    return Ok(ExitStatus::FAILURE);
                }
            }
            if let Err(e) = self.check_cancel() {
                // Cancel or timeout — kill and reap
                // SAFETY: pid is a valid child PID; negated for process group kill. SIGKILL is always valid.
                let _ = rustix::process::kill_process_group(
                    rustix::process::Pid::from_raw(pid).unwrap(),
                    rustix::process::Signal::KILL,
                );
                // The thread will complete waitpid and send the status; just drain it
                let _ = rx.recv();
                self.child_pids.retain(|&p| p != pid);
                return Err(e);
            }
        }
    }

    /// Poll only our child: no detached waiter, EINTR-as-success, or PID/PGID mixup.
    fn wait_interactive_child(&mut self, pid: i32, pgid: i32) -> crate::error::Result<ExitStatus> {
        loop {
            // A previously interrupted stage must not skip waiting for siblings.
            let error = self
                .check_cancel()
                .err()
                .or_else(|| self.capture_interactive_signal().map(ShellError::Exit));
            if let Some(error) = error {
                self.terminate_job(pgid, &[pid]);
                return Err(error);
            }
            let mut raw = 0;
            // SAFETY: exact tracked child; this thread owns its wait lifecycle.
            let result = unsafe { libc::waitpid(pid, &mut raw, libc::WNOHANG | libc::WUNTRACED) };
            if result == pid {
                if libc::WIFSTOPPED(raw) {
                    self.record_stopped_job(pgid, &[pid]);
                    self.record_owned_wait_status(pgid, pid, raw);
                    return Err(ShellError::Stopped { pid, pgid });
                }
                self.record_owned_wait_status(pgid, pid, raw);
                self.child_pids.retain(|&p| p != pid);
                return Ok(self.completed_child_status(raw));
            }
            if result == -1 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                self.child_pids.retain(|&p| p != pid);
                return Err(ShellError::Io(error));
            }
            std::thread::sleep(INTERACTIVE_WAIT_POLL_INTERVAL);
        }
    }

    /// Kill and reap only the specified engine-owned job members, never host PIDs.
    fn terminate_job(&mut self, pgid: i32, pids: &[i32]) {
        let members: Vec<i32> = pids
            .iter()
            .copied()
            .filter(|pid| self.child_pids.contains(pid) && !reap_finished_child(*pid))
            .collect();
        // SAFETY: verify a live owned member still pins the original group.
        // Individual kills also cover a child that changed its own group.
        unsafe {
            // An owned child can rejoin us; group signalling must never kill
            // this shell or an embedding application's other group members.
            if pgid > 0
                && pgid != libc::getpgrp()
                && members.iter().any(|&pid| libc::getpgid(pid) == pgid)
            {
                libc::kill(-pgid, libc::SIGKILL);
            }
            for &pid in &members {
                libc::kill(pid, libc::SIGKILL);
            }
        }
        for &pid in &members {
            while !reap_finished_child(pid) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        self.child_pids.retain(|pid| !pids.contains(pid));
        self.background_pids.retain(|pid| !pids.contains(pid));
    }

    /// Kill all tracked child processes (process groups).
    fn kill_children(&mut self) {
        if self.opts.interactive {
            let jobs = std::mem::take(&mut self.stopped_jobs);
            for pid in self.child_pids.clone() {
                // SAFETY: ownership is verified again by terminate_job before kill.
                let group = unsafe { libc::getpgid(pid) };
                self.terminate_job(group, &[pid]);
            }
            for job in jobs {
                for relay in job.relays {
                    let _ = relay.join();
                }
            }
            self.clear_child_tracking();
            return;
        }
        for &pid in &self.child_pids {
            // Kill the process group (negative PID)
            // SAFETY: pid is a valid child PID from fork(); negated for process group kill.
            let _ = rustix::process::kill_process_group(
                rustix::process::Pid::from_raw(pid).unwrap(),
                rustix::process::Signal::KILL,
            );
        }
        // Reap them
        for &pid in &self.child_pids {
            let mut status = 0i32;
            // SAFETY: pid is a valid child PID; reaping after kill.
            sys::waitpid(pid, &mut status, 0);
        }
        self.clear_child_tracking();
    }

    /// Forget child ownership after cleanup or when entering a new process.
    fn clear_child_tracking(&mut self) {
        self.child_pids.clear();
        self.background_pids.clear();
        self.reaped_job_statuses.clear();
        self.reaped_job_status_order.clear();
        self.stopped_jobs.clear();
        self.owned_jobs.clear();
        self.pending_job_infos.clear();
        self.pending_job_updates.clear();
        self.interrupted = None;
    }

    fn register_child_pid(&mut self, pid: i32) {
        self.discard_reaped_job_statuses(&[pid]);
        for (_, members) in &mut self.owned_job_history {
            members.retain(|&member| member != pid);
        }
        self.child_pids.push(pid);
    }

    fn reset_child_tracking_after_fork(&mut self) {
        // Parent relay threads do not exist here. Forget their copied handles
        // until exec/_exit rather than running thread destructors after fork.
        std::mem::forget(std::mem::take(&mut self.stopped_jobs));
        self.clear_child_tracking();
    }

    fn record_stopped_job(&mut self, pgid: i32, pids: &[i32]) {
        if !self.stopped_jobs.iter().any(|job| job.pgid == pgid) {
            self.stopped_jobs.push(StoppedJob {
                pgid,
                members: Vec::new(),
                relays: Vec::new(),
            });
        }
        let job = self
            .stopped_jobs
            .iter_mut()
            .find(|job| job.pgid == pgid)
            .unwrap();
        for &pid in pids {
            if self.child_pids.contains(&pid) && !job.members.contains(&pid) {
                job.members.push(pid);
            }
        }
        self.track_owned_job(pgid, pids, ChildJobState::Stopped);
    }

    fn track_owned_job(&mut self, pgid: i32, pids: &[i32], state: ChildJobState) {
        if let Some((_, members)) = self
            .owned_job_history
            .iter_mut()
            .find(|(group, _)| *group == pgid)
        {
            for &pid in pids {
                if !members.contains(&pid) {
                    members.push(pid);
                }
            }
        } else {
            self.owned_job_history.push((pgid, pids.to_vec()));
        }
        for &pid in pids {
            if self.child_pids.contains(&pid) && !self.background_pids.contains(&pid) {
                self.background_pids.push(pid);
            }
        }
        if let Some(job) = self.owned_jobs.iter_mut().find(|job| job.pgid == pgid) {
            for &pid in pids {
                if self.child_pids.contains(&pid) && !job.members.contains(&pid) {
                    job.members.push(pid);
                }
            }
            if let Some(info) = self
                .pending_job_infos
                .iter_mut()
                .find(|info| info.pgid == pgid)
            {
                info.pids.clone_from(&job.members);
                if state == ChildJobState::Stopped {
                    info.state = ChildJobState::Stopped;
                }
            }
        } else {
            let members: Vec<i32> = pids
                .iter()
                .copied()
                .filter(|pid| self.child_pids.contains(pid))
                .collect();
            if members.is_empty() {
                return;
            }
            self.owned_jobs.push(OwnedJob {
                pgid,
                members: members.clone(),
            });
            let info = ChildJobInfo {
                pgid,
                pids: members,
                command: self.current_command_text.clone(),
                state,
            };
            if state == ChildJobState::Running
                && let Some(mut handler) = self.background_job_launch_handler.take()
            {
                let output = handler(&info);
                self.write_stderr(&output);
                self.background_job_launch_handler = Some(handler);
                return;
            }
            self.pending_job_infos.push(info);
        }
    }

    fn record_owned_job_update(&mut self, pgid: i32, pid: i32, status: ChildJobStatus) -> bool {
        let Some(job_index) = self.owned_jobs.iter().position(|job| job.pgid == pgid) else {
            return false;
        };
        if !self.owned_jobs[job_index].members.contains(&pid) {
            return false;
        }
        self.pending_job_updates
            .push(ChildJobUpdate { pgid, pid, status });
        if matches!(
            status,
            ChildJobStatus::Exited(_) | ChildJobStatus::Signaled(_)
        ) {
            let exit_status = match status {
                ChildJobStatus::Exited(code) => code.into(),
                ChildJobStatus::Signaled(signal) => (128 + signal).into(),
                _ => unreachable!(),
            };
            self.cache_reaped_job_status(pid, exit_status);
            self.owned_jobs[job_index]
                .members
                .retain(|member| *member != pid);
            for stopped in &mut self.stopped_jobs {
                if stopped.pgid == pgid {
                    stopped.members.retain(|member| *member != pid);
                }
            }
            self.stopped_jobs
                .retain(|stopped| stopped.pgid != pgid || !stopped.members.is_empty());
        }
        self.owned_jobs.retain(|job| !job.members.is_empty());
        true
    }

    pub(crate) fn record_owned_wait_status(&mut self, pgid: i32, pid: i32, raw: i32) {
        let status = if libc::WIFSTOPPED(raw) {
            Some(ChildJobStatus::Stopped(libc::WSTOPSIG(raw)))
        } else if libc::WIFCONTINUED(raw) {
            Some(ChildJobStatus::Continued)
        } else if libc::WIFEXITED(raw) {
            Some(ChildJobStatus::Exited(libc::WEXITSTATUS(raw)))
        } else if libc::WIFSIGNALED(raw) {
            Some(ChildJobStatus::Signaled(libc::WTERMSIG(raw)))
        } else {
            None
        };
        if let Some(status) = status {
            self.record_owned_job_update(pgid, pid, status);
        }
    }

    /// Transfer newly launched/stopped child job details to the embedding frontend.
    pub fn take_new_child_jobs(&mut self) -> Vec<ChildJobInfo> {
        std::mem::take(&mut self.pending_job_infos)
    }

    /// Poll and reap only process IDs in jobs owned by this Shell instance.
    /// No unrelated children are waited for.
    pub fn poll_child_jobs(&mut self) -> Vec<ChildJobUpdate> {
        let owned: Vec<(i32, Vec<i32>)> = self
            .owned_jobs
            .iter()
            .map(|job| (job.pgid, job.members.clone()))
            .collect();
        for (pgid, members) in owned {
            for pid in members {
                if !self.child_pids.contains(&pid) {
                    continue;
                }
                loop {
                    let mut raw = 0;
                    // SAFETY: pid is a specific member tracked by this Shell; never wait for arbitrary children.
                    let result = unsafe {
                        libc::waitpid(
                            pid,
                            &mut raw,
                            libc::WNOHANG | libc::WUNTRACED | libc::WCONTINUED,
                        )
                    };
                    if result == 0 {
                        break;
                    }
                    if result == -1 {
                        if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                            continue;
                        }
                        break;
                    }
                    self.record_owned_wait_status(pgid, pid, raw);
                    if libc::WIFEXITED(raw) || libc::WIFSIGNALED(raw) {
                        self.child_pids.retain(|child| *child != pid);
                        self.background_pids.retain(|child| *child != pid);
                        break;
                    }
                }
            }
        }
        std::mem::take(&mut self.pending_job_updates)
    }

    /// Send a job-control signal only to a process group owned by this shell.
    pub fn signal_owned_job(&mut self, pgid: i32, signal: i32) -> std::io::Result<()> {
        if !self
            .owned_jobs
            .iter()
            .any(|job| job.pgid == pgid && !job.members.is_empty())
        {
            return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
        }
        // SAFETY: the exact process group was registered by this Shell.
        if unsafe { libc::kill(-pgid, signal) } == -1 {
            return Err(std::io::Error::last_os_error());
        }
        if signal == libc::SIGCONT {
            self.pending_job_updates.extend(
                self.owned_jobs
                    .iter()
                    .find(|job| job.pgid == pgid)
                    .into_iter()
                    .flat_map(|job| job.members.iter().copied())
                    .map(|pid| ChildJobUpdate {
                        pgid,
                        pid,
                        status: ChildJobStatus::Continued,
                    }),
            );
        }
        Ok(())
    }

    /// Terminate and reap stopped jobs created by this engine, never host jobs.
    /// Opt-in for frontends without job resume: SIGKILL without SIGCONT prevents
    /// stopped user code from running or grabbing the tty during cleanup.
    /// Joins retained output relays. Other embedders can retain live `Stopped` jobs.
    pub fn discard_stopped_jobs(&mut self) {
        for job in std::mem::take(&mut self.stopped_jobs) {
            self.terminate_job(job.pgid, &job.members);
            self.owned_jobs.retain(|owned| owned.pgid != job.pgid);
            self.pending_job_infos.retain(|info| info.pgid != job.pgid);
            for relay in job.relays {
                let _ = relay.join();
            }
        }
    }

    /// Build the xtrace prefix string ($PS4, default "+ ").
    fn xtrace_prefix(&self) -> String {
        self.vars.get_shell("PS4").unwrap_or_else(|| "+ ".into())
    }

    /// Set a callback that replaces the default external command execution.
    ///
    /// When set, the handler is called instead of `eval_external` for commands
    /// that are not builtins or functions. Redirections are already applied to
    /// fds before the handler runs. The handler receives:
    /// - `argv`: expanded arguments (`argv[0]` is the command name)
    /// - `env`: the complete child environment as raw byte pairs, including
    ///   inherited non-shell-name entries, exported variables, and prefix
    ///   assignments
    pub fn set_external_handler(&mut self, handler: ExternalHandler) {
        self.external_handler = Some(handler);
    }

    /// Register an application builtin without shadowing an epsh builtin.
    ///
    /// POSIX special builtins cannot be registered. Registration also fails
    /// when `name` is an epsh builtin; use
    /// [`Shell::register_embedder_builtin_shadowing_regular`] to explicitly
    /// replace a regular (non-special) epsh builtin.
    pub fn register_embedder_builtin<F>(
        &mut self,
        name: impl Into<String>,
        handler: F,
    ) -> std::result::Result<(), String>
    where
        F: Fn(&mut Shell, &[ShellBytes]) -> crate::error::Result<ExitStatus>
            + Send
            + Sync
            + 'static,
    {
        self.register_embedder_builtin_inner(name.into(), handler, false)
    }

    /// Register an application builtin that explicitly shadows a regular
    /// epsh builtin of the same name. POSIX special builtins are never
    /// shadowable. Functions still take precedence over this registration.
    pub fn register_embedder_builtin_shadowing_regular<F>(
        &mut self,
        name: impl Into<String>,
        handler: F,
    ) -> std::result::Result<(), String>
    where
        F: Fn(&mut Shell, &[ShellBytes]) -> crate::error::Result<ExitStatus>
            + Send
            + Sync
            + 'static,
    {
        self.register_embedder_builtin_inner(name.into(), handler, true)
    }

    fn register_embedder_builtin_inner<F>(
        &mut self,
        name: String,
        handler: F,
        shadows_regular_builtin: bool,
    ) -> std::result::Result<(), String>
    where
        F: Fn(&mut Shell, &[ShellBytes]) -> crate::error::Result<ExitStatus>
            + Send
            + Sync
            + 'static,
    {
        if name.is_empty() {
            return Err("embedder builtin name cannot be empty".into());
        }
        if crate::builtins::is_special_builtin(&name) {
            return Err(format!("cannot register POSIX special builtin: {name}"));
        }
        if self.embedder_builtins.contains_key(&name) {
            return Err(format!("embedder builtin already registered: {name}"));
        }
        if crate::builtins::is_builtin(&name) && !shadows_regular_builtin {
            return Err(format!(
                "epsh builtin {name} requires explicit shadowing opt-in"
            ));
        }
        self.embedder_builtins.insert(
            name,
            RegisteredEmbedderBuiltin {
                handler: Arc::new(handler),
                shadows_regular_builtin,
            },
        );
        Ok(())
    }

    /// Return whether an application builtin with `name` is registered.
    pub fn is_embedder_builtin_registered(&self, name: &str) -> bool {
        self.embedder_builtins.contains_key(name)
    }

    pub(crate) fn embedder_builtin_shadows_regular(&self, name: &str) -> bool {
        self.embedder_builtins
            .get(name)
            .is_some_and(|builtin| builtin.shadows_regular_builtin)
    }

    pub(crate) fn run_embedder_builtin(
        &mut self,
        name: &str,
        args: &[String],
    ) -> EvalResult<Option<ExitStatus>> {
        let Some(handler) = self
            .embedder_builtins
            .get(name)
            .map(|builtin| builtin.handler.clone())
        else {
            return Ok(None);
        };
        let argv = args
            .iter()
            .map(|argument| ShellBytes::from_str_lossless(argument))
            .collect::<Vec<_>>();
        handler(self, &argv).map(Some).map_err(EvalError::from)
    }

    pub(crate) fn try_builtin_with_embedder(
        &mut self,
        name: &str,
        args: &[String],
        assigns: &[Assignment],
        span: Span,
    ) -> EvalResult<Option<ExitStatus>> {
        if crate::builtins::is_special_builtin(name) {
            return self.try_builtin(name, args, assigns, &[], span);
        }
        if self.embedder_builtin_shadows_regular(name) {
            return self.run_embedder_builtin(name, args);
        }
        if let Some(status) = self.try_builtin(name, args, assigns, &[], span)? {
            return Ok(Some(status));
        }
        self.run_embedder_builtin(name, args)
    }

    /// Install a provider that owns the open of writable redirections
    /// (`>`, `>|`, `>>`, `<>`). See [`RedirectOpenHandler`].
    pub fn set_redirect_open_handler(&mut self, handler: RedirectOpenHandler) {
        self.redirect_open_handler = Some(handler);
    }

    /// Install a policy consulted before each command runs. See
    /// [`CommandPolicyHandler`].
    pub fn set_command_policy(&mut self, handler: CommandPolicyHandler) {
        self.command_policy = Some(handler);
    }

    /// Consult the command policy for `argv`. On denial, write the
    /// diagnostic and return the status the command yields instead of running.
    pub(crate) fn command_policy_denial(&mut self, argv: &[String]) -> Option<ExitStatus> {
        let cwd = self.cwd.clone();
        let policy = self.command_policy.as_mut()?;
        let argv_bytes: Vec<ShellBytes> = argv.iter().cloned().map(Into::into).collect();
        // The policy sees the shell's directory through `external_command_cwd`,
        // so it can resolve a relative `argv[0]` such as `../bin/rm`.
        let previous = EXTERNAL_COMMAND_CWD.with(|current| current.borrow_mut().replace(cwd));
        let decision = policy(&argv_bytes);
        EXTERNAL_COMMAND_CWD.with(|current| *current.borrow_mut() = previous);
        match decision {
            CommandPolicyDecision::Allow => None,
            CommandPolicyDecision::Deny(reason) => {
                let name = &argv[0];
                if reason.is_empty() {
                    self.err_msg(&format!("{name}: denied by policy"));
                } else {
                    self.err_msg(&format!("{name}: denied by policy: {reason}"));
                }
                Some(ExitStatus::NOT_EXECUTABLE)
            }
        }
    }

    /// Handle newly launched background jobs immediately instead of deferring
    /// their launch information until `take_new_child_jobs` is called.
    pub fn set_background_job_launch_handler(&mut self, handler: BackgroundJobLaunchHandler) {
        self.background_job_launch_handler = Some(handler);
    }

    /// Configure how an interactive frontend confirms exits with stopped jobs.
    pub fn set_repl_exit_handler(&mut self, handler: ReplExitHandler) {
        self.repl_exit_handler = Some(handler);
    }

    /// Let an interactive frontend resolve its own numbered job table for
    /// `wait %job`, while unconfigured shells retain epsh's historical mapping.
    pub fn set_wait_job_spec_resolver(&mut self, resolver: WaitJobSpecResolver) {
        self.wait_job_spec_resolver = Some(resolver);
    }

    pub(crate) fn resolve_wait_job_spec(&mut self, spec: &str) -> WaitJobSpecResolution {
        let Some(mut resolver) = self.wait_job_spec_resolver.take() else {
            return WaitJobSpecResolution::Unconfigured;
        };
        let result = resolver(spec).filter(|pids| !pids.is_empty());
        self.wait_job_spec_resolver = Some(resolver);
        match result {
            Some(pids) => WaitJobSpecResolution::Resolved(pids),
            None => WaitJobSpecResolution::NotFound,
        }
    }

    fn cache_reaped_job_status(&mut self, pid: i32, status: ExitStatus) {
        self.discard_reaped_job_statuses(&[pid]);
        self.reaped_job_statuses.insert(pid, status);
        self.reaped_job_status_order.push_back(pid);
        while self.reaped_job_status_order.len() > REAPED_JOB_STATUS_LIMIT {
            if let Some(expired) = self.reaped_job_status_order.pop_front() {
                self.reaped_job_statuses.remove(&expired);
            }
        }
    }

    pub(crate) fn take_reaped_job_status(&mut self, pid: i32) -> Option<ExitStatus> {
        let status = self.reaped_job_statuses.remove(&pid);
        if status.is_some() {
            self.reaped_job_status_order.retain(|&queued| queued != pid);
        }
        status
    }

    /// Discard cached statuses when they should no longer be available to `wait`.
    pub fn discard_reaped_job_statuses(&mut self, pids: &[i32]) {
        for &pid in pids {
            self.reaped_job_statuses.remove(&pid);
        }
        self.reaped_job_status_order
            .retain(|pid| !pids.contains(pid));
    }

    /// Suppress the default stopped-process diagnostic in REPL mode.
    pub fn suppress_repl_stopped_diagnostic(&mut self, suppress: bool) {
        self.suppress_repl_stopped_diagnostic = suppress;
    }

    fn request_repl_exit(&mut self, status: ExitStatus) -> bool {
        let Some(mut handler) = self.repl_exit_handler.take() else {
            self.repl_exit_warned = false;
            return false;
        };
        let blocked = handler(self, status, self.repl_exit_warned);
        self.repl_exit_warned = blocked;
        self.repl_exit_handler = Some(handler);
        blocked
    }

    pub(crate) fn has_external_handler(&self) -> bool {
        self.external_handler.is_some()
    }

    /// Set the shell's working directory.
    pub fn set_cwd(&mut self, dir: PathBuf) {
        self.cwd = dir;
        self.cwd_is_canonical = false;
    }

    pub(crate) fn resolve_cd_path(&self, path: &Path) -> std::io::Result<PathBuf> {
        if self.cwd_is_canonical && path.is_relative() && is_dot_navigation(path) {
            return Ok(apply_dot_navigation(&self.cwd, path));
        }

        let target = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        };
        target.canonicalize()
    }

    /// Set shell arguments as raw shell bytes.
    pub fn set_args_bytes(&mut self, args: &[ShellBytes]) {
        if let Some(first) = args.first() {
            self.vars.arg0 = first.clone();
        }
        self.vars.positional = args.iter().skip(1).cloned().collect();
    }

    /// Resolve a path against the shell's working directory.
    /// Absolute paths are returned as-is; relative paths are joined with `self.cwd`.
    pub fn resolve_path(&self, p: &str) -> PathBuf {
        self.resolve_path_bytes(&ShellBytes::from_str_lossless(p))
    }

    /// Resolve a path against the shell's working directory from raw shell bytes.
    pub fn resolve_path_bytes(&self, p: &ShellBytes) -> PathBuf {
        let path = PathBuf::from(p.to_os_string());
        if path.is_absolute() {
            path
        } else {
            self.cwd.join(path)
        }
    }

    /// Execute a shell script from source text.
    pub fn run_script(&mut self, source: &str) -> i32 {
        let mut parser = Parser::new(source);
        let program = match parser.parse() {
            Ok(p) => p,
            Err(e) => {
                self.err_msg(&format!("epsh: {e}"));
                return 2;
            }
        };

        self.run_program(&program).code()
    }

    /// Execute a pre-parsed program. Returns the final exit status.
    /// This is the library-facing entry point — parse once with `Parser`,
    /// then execute via `run_program`.
    pub fn run_program(&mut self, program: &crate::ast::Program) -> ExitStatus {
        match self.run_program_inner(program, false) {
            ControlFlow::Continue(_) => self.run_exit_trap(self.exit_status),
            ControlFlow::Break(status) => status,
        }
    }

    /// Evaluate one REPL line without finishing the session after a normal command.
    ///
    /// `Break` requests termination only for explicit `exit` or `errexit`.
    /// `Continue` carries the last command status and keeps the session alive.
    /// Syntax, runtime, and special-builtin errors print a diagnostic, abort the
    /// remaining line, and set `$?` to 2 (runtime/builtin errors exit with `-e`).
    /// With `interactive(true)`, actual INT/QUIT abort the remaining line and
    /// continue with 130/131 (even with `-e`); numeric exit codes alone do not.
    /// Scoped process-wide handlers interrupt builtin loops during evaluation and
    /// restore the caller's dispositions before returning to the prompt.
    /// Cancellation/timeouts continue with 130; stopped processes continue with
    /// 148, retaining owned jobs until frontend cleanup. Embedders must reset
    /// cancellation/deadlines before retrying. EXIT traps run on termination/EOF.
    pub fn eval_repl_line(&mut self, source: &str) -> ControlFlow<ExitStatus, ExitStatus> {
        self.interrupted = None;
        let _signals = if self.opts.interactive && !self.in_forked_child {
            match crate::signal::InteractiveSignalScope::install() {
                Ok(scope) => Some(scope),
                Err(error) => {
                    self.err_msg(&format!("epsh: signal setup: {error}"));
                    self.exit_status = ExitStatus::MISUSE;
                    return ControlFlow::Continue(self.exit_status);
                }
            }
        } else {
            None
        };
        let previous_command_text =
            std::mem::replace(&mut self.current_command_text, source.trim().to_owned());
        let result = match Parser::new(source).parse() {
            Ok(program) => {
                // Errors can unwind through a condition or loop before its normal
                // cleanup; evaluation context must not leak into the next line.
                let context = (self.tested, self.loop_depth, self.ev_exit);
                let result = self.run_program_inner(&program, true);
                (self.tested, self.loop_depth, self.ev_exit) = context;
                result
            }
            Err(error) => {
                self.repl_exit_warned = false;
                self.err_msg(&format!("epsh: {error}"));
                self.exit_status = ExitStatus::MISUSE;
                ControlFlow::Continue(self.exit_status)
            }
        };
        self.current_command_text = previous_command_text;
        result
    }

    /// Finish a REPL at EOF, running the EXIT trap with the last status (an
    /// `exit N` inside the trap replaces it).
    /// Do not call this after `eval_repl_line` returns `Break`.
    pub fn finish_repl(&mut self) -> ExitStatus {
        self.run_exit_trap(self.exit_status)
    }

    /// Finish a REPL at EOF unless its frontend asks to confirm the exit.
    pub fn try_finish_repl(&mut self) -> Option<ExitStatus> {
        let status = self.exit_status;
        if self.request_repl_exit(status) {
            return None;
        }
        Some(self.run_exit_trap(status))
    }

    fn run_program_inner(
        &mut self,
        program: &crate::ast::Program,
        repl: bool,
    ) -> ControlFlow<ExitStatus, ExitStatus> {
        for cmd in &program.commands {
            match self.eval_command_internal(cmd) {
                Ok(status) => {
                    self.repl_exit_warned = false;
                    self.exit_status = status;
                }
                Err(
                    error @ (EvalError::RecoverableSpecialBuiltin(n) | EvalError::FailedExec(n)),
                ) => {
                    self.repl_exit_warned = false;
                    if self.interrupted.take().is_some() {
                        self.exit_status = n;
                        return ControlFlow::Continue(n);
                    }
                    if repl {
                        if matches!(error, EvalError::FailedExec(_)) {
                            return self.repl_failed_exec(n);
                        }
                        return self.repl_shell_error();
                    }
                    return ControlFlow::Break(self.run_exit_trap(n));
                }
                Err(EvalError::Shell(e @ (ShellError::Cancelled | ShellError::TimedOut))) => {
                    self.repl_exit_warned = false;
                    self.kill_children();
                    if repl {
                        self.err_msg(&format!("epsh: {e}"));
                        self.exit_status = ExitStatus::from_signal(2);
                        return ControlFlow::Continue(self.exit_status);
                    }
                    return ControlFlow::Break(ExitStatus::from_signal(2)); // 130 = SIGINT
                }
                Err(EvalError::Shell(e @ ShellError::Stopped { .. })) => {
                    if repl {
                        if !self.suppress_repl_stopped_diagnostic {
                            self.err_msg(&format!("epsh: {e}"));
                        }
                        self.repl_exit_warned = false;
                        self.exit_status = ExitStatus::from(148);
                        return ControlFlow::Continue(self.exit_status);
                    }
                    // A foreground process was stopped (SIGTSTP). Return 148
                    // (128 + SIGTSTP) so the embedder can detect and save the job.
                    // Do not print anything — the embedder handles the UI.
                    return ControlFlow::Break(ExitStatus::from(148));
                }
                Err(EvalError::Shell(ShellError::Exit(n))) => {
                    if self.interrupted.take().is_some() {
                        self.repl_exit_warned = false;
                        self.exit_status = n;
                        return ControlFlow::Continue(n);
                    }
                    if repl && self.request_repl_exit(n) {
                        return ControlFlow::Continue(self.exit_status);
                    }
                    return ControlFlow::Break(self.run_exit_trap(n));
                }
                Err(EvalError::Shell(e)) => {
                    self.repl_exit_warned = false;
                    self.err_msg(&format!("epsh: {e}"));
                    if repl {
                        return self.repl_shell_error();
                    }
                    return ControlFlow::Break(self.run_exit_trap(ExitStatus::MISUSE));
                }
            }
            // Signals that arrived after the command's own trap check.
            if let Err(EvalError::Shell(ShellError::Exit(n))) = self.run_pending_traps() {
                return ControlFlow::Break(self.run_exit_trap(n));
            }
        }

        ControlFlow::Continue(self.exit_status)
    }

    /// Recover from a failed `exec CMD` in the REPL, keeping its 127/126 as
    /// `$?`; `set -e` still ends the session, with that status.
    fn repl_failed_exec(&mut self, status: ExitStatus) -> ControlFlow<ExitStatus, ExitStatus> {
        self.exit_status = status;
        if self.opts.errexit {
            ControlFlow::Break(self.run_exit_trap(status))
        } else {
            ControlFlow::Continue(status)
        }
    }

    fn repl_shell_error(&mut self) -> ControlFlow<ExitStatus, ExitStatus> {
        self.exit_status = ExitStatus::MISUSE;
        if self.opts.errexit {
            ControlFlow::Break(self.run_exit_trap(ExitStatus::MISUSE))
        } else {
            ControlFlow::Continue(self.exit_status)
        }
    }

    /// Run the trap actions of signals that arrived since the last check.
    ///
    /// Called after every command completes (dash's `dotrap` in `evaltree`), so
    /// traps fire before the next command, including inside builtin-only loops.
    /// `$?` is restored after the actions; an `exit` in an action propagates.
    fn run_pending_traps(&mut self) -> EvalResult<()> {
        if self.in_trap || !crate::signal::any_pending() {
            return Ok(());
        }
        self.in_trap = true;
        let saved_status = self.exit_status;
        let result = self.run_trap_actions();
        self.in_trap = false;
        if result.is_ok() {
            self.exit_status = saved_status;
        }
        result
    }

    fn run_trap_actions(&mut self) -> EvalResult<()> {
        loop {
            let pending = crate::signal::take_pending();
            if pending.is_empty() {
                return Ok(());
            }
            for sig_name in pending {
                let Some(action) = self
                    .traps
                    .get(sig_name)
                    .or_else(|| self.traps.get(&format!("SIG{sig_name}")))
                    .filter(|action| !action.is_empty())
                    .cloned()
                else {
                    continue;
                };
                if let Ok(program) = Parser::new(&action).parse() {
                    for cmd in &program.commands {
                        self.eval_command_internal(cmd)?;
                    }
                }
            }
        }
    }

    /// POSIX: a subshell resets caught traps to their default action; ignored
    /// signals stay ignored. Signals that reached the parent before the fork
    /// are dropped, and a child of a trap action is no longer inside it. The
    /// EXIT trap is handled by each fork site.
    fn reset_caught_traps_after_fork(&mut self) {
        crate::signal::clear_pending();
        // A child forked from inside a trap action runs its own traps.
        self.in_trap = false;
        self.traps.retain(|name, action| {
            if action.is_empty() || name.eq_ignore_ascii_case("EXIT") {
                return true;
            }
            if let Some(signal) = crate::signal::name_to_signal(&name.to_ascii_uppercase()) {
                crate::signal::reset_handler(signal);
            }
            false
        });
    }

    /// Run the EXIT trap if one is set.
    ///
    /// As in dash, the action sees the exit status as `$?` (and as the
    /// default of `exit`), and an `exit N` inside it replaces the status.
    /// Returns the status the shell exits with.
    pub(crate) fn run_exit_trap(&mut self, status: ExitStatus) -> ExitStatus {
        self.exit_status = status;
        let mut final_status = status;
        // Remove the trap to prevent recursive invocation
        if let Some(action) = self.traps.remove("EXIT") {
            let mut parser = Parser::new(&action);
            if let Ok(program) = parser.parse() {
                let previous = self.exiting_status.replace(status);
                for cmd in &program.commands {
                    if let Err(EvalError::Shell(ShellError::Exit(n))) =
                        self.eval_command_internal(cmd)
                    {
                        final_status = n;
                        break;
                    }
                }
                self.exiting_status = previous;
            }
        }
        self.exit_status = final_status;
        final_status
    }

    /// Set shell arguments ($0, $1, $2, ...).
    pub fn set_args(&mut self, args: &[&str]) {
        let args: Vec<ShellBytes> = args.iter().map(|s| (*s).into()).collect();
        self.set_args_bytes(&args);
    }

    /// Set a variable. Returns error if the variable is readonly.
    pub fn set_var(&mut self, name: &str, value: &str) -> Result<(), String> {
        self.vars.set(name, value)
    }

    /// Set a variable from raw shell bytes.
    pub fn set_var_bytes(&mut self, name: &str, value: ShellBytes) -> Result<(), String> {
        self.vars.set_bytes(name, value)
    }

    /// Get a variable's value.
    pub fn get_var(&self, name: &str) -> Option<&str> {
        self.vars.get(name)
    }

    /// Get a variable's raw bytes.
    pub fn get_var_bytes(&self, name: &str) -> Option<&ShellBytes> {
        self.vars.get_bytes(name)
    }

    /// Expand a word to a list of fields (with field splitting and globbing).
    pub(crate) fn expand_fields(&mut self, word: &Word) -> crate::error::Result<Vec<String>> {
        expand::expand_word_to_fields(word, self)
    }

    /// Expand a word to a single string (no field splitting or globbing).
    pub(crate) fn expand_string(&mut self, word: &Word) -> crate::error::Result<String> {
        expand::expand_word_to_string(word, self)
    }

    /// Expand a prompt string such as `PS1` or `PS2` for display.
    ///
    /// The text is read with here-document (double-quote) syntax, as dash
    /// does for prompts: single and double quotes are literal, and only
    /// `\$`, `` \` ``, `\\` and `\<newline>` are backslash escapes. Only
    /// parameter expansion is performed (POSIX); there is no field
    /// splitting, pathname expansion or tilde expansion. Command
    /// substitution and arithmetic expansion are refused with an error
    /// instead of running code or assigning variables, so displaying a
    /// prompt never executes commands. `$?` and the last exit status are
    /// left unchanged; `${var=word}` may still assign, as POSIX requires.
    /// On error (for example `${x?msg}`, `set -u`, or a refused
    /// substitution) nothing is printed and callers choose a fallback.
    /// Bytes that are not valid UTF-8 are preserved.
    pub fn expand_prompt(&mut self, prompt: &ShellBytes) -> crate::error::Result<ShellBytes> {
        let text = prompt.as_bytes();
        if !text.contains(&b'$') && !text.contains(&b'`') && !text.contains(&b'\\') {
            return Ok(prompt.clone());
        }
        // Reuse the parser's here-document body reader through a synthetic
        // `: <<DELIM` command whose delimiter is not a line of the prompt.
        let mut delimiter = b"EPSH_PROMPT_EOF".to_vec();
        while text.split(|&b| b == b'\n').any(|line| line == delimiter) {
            delimiter.push(b'_');
        }
        let mut source = b": <<".to_vec();
        source.extend_from_slice(&delimiter);
        source.push(b'\n');
        source.extend_from_slice(text);
        // A lone backslash at the very end escapes nothing in the prompt; it
        // must not join the synthetic newline (and swallow the delimiter),
        // so it is doubled into a literal backslash.
        if text.iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 1 {
            source.push(b'\\');
        }
        source.push(b'\n');
        source.extend_from_slice(&delimiter);
        source.push(b'\n');
        let program = Parser::new_bytes(&source).parse()?;
        let parts = match program.commands.as_slice() {
            [Command::Simple { redirs, .. }] => match redirs.as_slice() {
                [
                    Redir {
                        kind: RedirKind::HereDoc(HereDocBody::Parsed(parts)),
                        ..
                    },
                ] => parts.clone(),
                _ => return Err(prompt_error("unsupported prompt syntax")),
            },
            _ => return Err(prompt_error("unsupported prompt syntax")),
        };
        if parts.iter().any(prompt_part_runs_code) {
            return Err(prompt_error(
                "command substitution and arithmetic are not supported in prompts",
            ));
        }
        let word = Word {
            parts,
            span: Span::default(),
        };
        let mut expanded = expand::expand_word_to_string(&word, self)?;
        // The here-document body ends with the newline added above, unless
        // a trailing `\<newline>` continuation consumed it.
        if expanded.ends_with('\n') {
            expanded.pop();
        }
        Ok(ShellBytes::from_str_lossless(&expanded))
    }

    /// Expand word parts into a fnmatch-ready pattern string.
    /// Glob chars from quoted regions are escaped.
    pub(crate) fn expand_pattern(&mut self, word: &Word) -> crate::error::Result<String> {
        expand::expand_pattern(&word.parts, self)
    }

    /// Evaluate a command node, returning its exit status.
    pub fn eval_command(&mut self, cmd: &Command) -> crate::error::Result<ExitStatus> {
        self.eval_command_internal(cmd)
            .map_err(EvalError::into_shell_error)
    }

    pub(crate) fn eval_command_internal(&mut self, cmd: &Command) -> EvalResult<ExitStatus> {
        self.check_cancel()?;
        self.check_interactive_interrupt()?;
        if self.opts.noexec {
            return Ok(ExitStatus::SUCCESS);
        }
        let result = self.eval_command_inner(cmd);
        self.check_interactive_interrupt()?;
        let status = result?;
        self.exit_status = status;
        self.run_pending_traps()?;

        // Errexit check — mirrors dash's eval.c line 330.
        // Only fires from "leaf" nodes (simple commands, pipelines, subshells)
        // where checkexit = EV_TESTED. Compound commands (if, while, for, etc.)
        // propagate status but don't trigger errexit directly.
        // Bang (!) pipelines suppress errexit on the inverted result (POSIX).
        let is_bang = matches!(cmd, Command::Pipeline { bang: true, .. });
        let is_leaf = matches!(
            cmd,
            Command::Simple { .. }
                | Command::Pipeline { .. }
                | Command::Subshell { .. }
                | Command::Background { .. }
        );
        if self.opts.errexit && is_leaf && !self.tested && !is_bang && !status.success() {
            return Err(EvalError::Shell(ShellError::Exit(status)));
        }

        Ok(status)
    }

    fn eval_command_inner(&mut self, cmd: &Command) -> EvalResult<ExitStatus> {
        // ev_exit only applies to the final simple command in an exit context.
        // Clear it for compound commands so nested commands don't exec-direct.
        if !matches!(cmd, Command::Simple { .. }) {
            self.ev_exit = false;
        }
        match cmd {
            Command::Simple {
                assigns,
                args,
                redirs,
                span,
            } => self.eval_simple(assigns, args, redirs, *span),

            Command::Pipeline {
                commands,
                bang,
                span: _,
            } => {
                // bang (!) suppresses errexit for both the inner pipeline
                // AND the inverted result (POSIX requirement).
                let saved = self.tested;
                if *bang {
                    self.tested = true;
                }
                let status = self.eval_pipeline(commands)?;
                self.tested = saved;
                Ok(if *bang { status.inverted() } else { status })
            }

            Command::And(left, right) => {
                // Left side of && is always tested (errexit suppressed)
                let saved = self.tested;
                self.tested = true;
                let status = self.eval_command_internal(left)?;
                self.tested = saved;
                self.exit_status = status;
                if status.success() {
                    // Right side inherits parent's tested flag (like dash)
                    self.eval_command_internal(right)
                } else {
                    Ok(status)
                }
            }

            Command::Or(left, right) => {
                let saved = self.tested;
                self.tested = true;
                let status = self.eval_command_internal(left)?;
                self.tested = saved;
                self.exit_status = status;
                if !status.success() {
                    self.eval_command_internal(right)
                } else {
                    Ok(status)
                }
            }

            Command::Sequence(left, right) => {
                let status = self.eval_command_internal(left)?;
                self.exit_status = status;
                self.eval_command_internal(right)
            }

            Command::Subshell {
                body,
                redirs,
                span: _,
            } => {
                if self.in_forked_child {
                    // Already in a forked child (pipeline stage, command subst) —
                    // execute directly without double-forking. Mirrors dash's
                    // EV_EXIT optimization. Prevents pipe fd leaks.
                    let saved = self.setup_redirections(redirs)?;
                    let guard = crate::redirect::RedirectionGuard::new(
                        saved,
                        self.stdout_redirect_depth.clone(),
                        self.stderr_redirect_depth.clone(),
                        self.stdout_sink_route.clone(),
                        self.stderr_sink_route.clone(),
                    );
                    let result = self.eval_command_internal(body);
                    drop(guard);
                    result
                } else {
                    self.eval_in_subshell(body, redirs)
                }
            }

            Command::BraceGroup {
                body,
                redirs,
                span: _,
            } => {
                let saved = self.setup_redirections(redirs)?;
                let guard = crate::redirect::RedirectionGuard::new(
                    saved,
                    self.stdout_redirect_depth.clone(),
                    self.stderr_redirect_depth.clone(),
                    self.stdout_sink_route.clone(),
                    self.stderr_sink_route.clone(),
                );
                let result = self.eval_command_internal(body);
                drop(guard);
                result
            }

            Command::If {
                cond,
                then_part,
                else_part,
                ..
            } => {
                let saved = self.tested;
                self.tested = true;
                let cond_status = self.eval_command_internal(cond)?;
                self.tested = saved;
                self.exit_status = cond_status;
                if cond_status.success() {
                    self.eval_command_internal(then_part)
                } else if let Some(else_part) = else_part {
                    self.eval_command_internal(else_part)
                } else {
                    Ok(ExitStatus::SUCCESS)
                }
            }

            Command::While { cond, body, .. } => {
                self.loop_depth += 1;
                let mut last_status = ExitStatus::SUCCESS;
                loop {
                    self.check_cancel()?;
                    let saved = self.tested;
                    self.tested = true;
                    let cond_status = self.eval_command_internal(cond)?;
                    self.tested = saved;
                    self.exit_status = cond_status;
                    if !cond_status.success() {
                        break;
                    }
                    match self.eval_command_internal(body) {
                        Ok(s) => last_status = s,
                        Err(EvalError::Shell(ShellError::Break(1))) => break,
                        Err(EvalError::Shell(ShellError::Break(n))) if n > 1 => {
                            self.loop_depth -= 1;
                            return Err(EvalError::Shell(ShellError::Break(n - 1)));
                        }
                        Err(EvalError::Shell(ShellError::Continue(1))) => continue,
                        Err(EvalError::Shell(ShellError::Continue(n))) if n > 1 => {
                            self.loop_depth -= 1;
                            return Err(EvalError::Shell(ShellError::Continue(n - 1)));
                        }
                        Err(e) => {
                            self.loop_depth -= 1;
                            return Err(e);
                        }
                    }
                }
                self.loop_depth -= 1;
                Ok(last_status)
            }

            Command::Until { cond, body, .. } => {
                self.loop_depth += 1;
                let mut last_status = ExitStatus::SUCCESS;
                loop {
                    self.check_cancel()?;
                    let saved = self.tested;
                    self.tested = true;
                    let cond_status = self.eval_command_internal(cond)?;
                    self.tested = saved;
                    self.exit_status = cond_status;
                    if cond_status.success() {
                        break;
                    }
                    match self.eval_command_internal(body) {
                        Ok(s) => last_status = s,
                        Err(EvalError::Shell(ShellError::Break(1))) => break,
                        Err(EvalError::Shell(ShellError::Break(n))) if n > 1 => {
                            self.loop_depth -= 1;
                            return Err(EvalError::Shell(ShellError::Break(n - 1)));
                        }
                        Err(EvalError::Shell(ShellError::Continue(1))) => continue,
                        Err(EvalError::Shell(ShellError::Continue(n))) if n > 1 => {
                            self.loop_depth -= 1;
                            return Err(EvalError::Shell(ShellError::Continue(n - 1)));
                        }
                        Err(e) => {
                            self.loop_depth -= 1;
                            return Err(e);
                        }
                    }
                }
                self.loop_depth -= 1;
                Ok(last_status)
            }

            Command::For {
                var, words, body, ..
            } => {
                let word_list = if let Some(words) = words {
                    let mut expanded = Vec::new();
                    for w in words {
                        expanded.extend(self.expand_fields(w)?);
                    }
                    expanded
                } else {
                    // No 'in' clause: use positional parameters
                    self.vars.positional_shell_strings()
                };

                self.loop_depth += 1;
                let mut last_status = ExitStatus::SUCCESS;
                for value in &word_list {
                    self.check_cancel()?;
                    if let Err(e) = self.vars.set(var, value) {
                        // Like dash, assigning a readonly loop variable
                        // aborts a non-interactive shell; the REPL recovers.
                        self.err_msg(&e);
                        self.loop_depth -= 1;
                        return Err(EvalError::RecoverableSpecialBuiltin(ExitStatus::MISUSE));
                    }
                    match self.eval_command_internal(body) {
                        Ok(s) => last_status = s,
                        Err(EvalError::Shell(ShellError::Break(1))) => break,
                        Err(EvalError::Shell(ShellError::Break(n))) if n > 1 => {
                            self.loop_depth -= 1;
                            return Err(EvalError::Shell(ShellError::Break(n - 1)));
                        }
                        Err(EvalError::Shell(ShellError::Continue(1))) => continue,
                        Err(EvalError::Shell(ShellError::Continue(n))) if n > 1 => {
                            self.loop_depth -= 1;
                            return Err(EvalError::Shell(ShellError::Continue(n - 1)));
                        }
                        Err(e) => {
                            self.loop_depth -= 1;
                            return Err(e);
                        }
                    }
                }
                self.loop_depth -= 1;
                Ok(last_status)
            }

            Command::Case { word, arms, .. } => {
                let expanded = expand::remove_glob_escapes(&self.expand_string(word)?);

                for arm in arms {
                    for pattern in &arm.patterns {
                        let pat = self.expand_pattern(pattern)?;
                        if glob::fnmatch(&pat, &expanded) {
                            if let Some(ref body) = arm.body {
                                return self.eval_command_internal(body);
                            } else {
                                return Ok(ExitStatus::SUCCESS);
                            }
                        }
                    }
                }
                Ok(ExitStatus::SUCCESS)
            }

            Command::FuncDef { name, body, .. } => {
                self.functions.insert(name.clone(), *body.clone());
                Ok(ExitStatus::SUCCESS)
            }

            Command::Not(cmd) => {
                let saved = self.tested;
                self.tested = true;
                let status = self.eval_command_internal(cmd)?;
                self.tested = saved;
                Ok(status.inverted())
            }

            Command::Background { cmd, redirs } => {
                // Fork and run in background
                self.eval_background(cmd, redirs)
            }
        }
    }

    /// Evaluate a simple command (the most common case).
    fn eval_simple(
        &mut self,
        assigns: &[Assignment],
        args: &[Word],
        redirs: &[Redir],
        span: Span,
    ) -> EvalResult<ExitStatus> {
        // Expand arguments
        let mut expanded_args: Vec<String> = Vec::new();
        for arg in args {
            expanded_args.extend(self.expand_fields(arg)?);
        }

        // No command name: just apply assignments to the shell environment.
        // Return current exit_status (may have been set by command substitutions
        // during argument expansion — e.g., `$(false)` with empty result).
        if expanded_args.is_empty() {
            // xtrace for bare assignments
            if self.opts.xtrace && !assigns.is_empty() {
                let mut trace = self.xtrace_prefix();
                for assign in assigns {
                    let value = self.expand_string(&assign.value)?;
                    if !trace.ends_with(' ') {
                        trace.push(' ');
                    }
                    trace.push_str(&assign.name);
                    trace.push('=');
                    trace.push_str(&value);
                }
                trace.push('\n');
                self.write_err(&trace);
            }
            // Like dash, redirections without a command are opened (creating
            // or truncating their targets, through the redirect-open handler
            // and its policy) and closed again. They are in place while the
            // assignments expand (`A=$(cat) < f` reads f), which apply in
            // order only when every redirection succeeded.
            // A failed redirection here is reported and sets status 2 without
            // ending the shell, as in dash (`< missing || echo alt`).
            let saved_fds = match self.setup_redirections(redirs) {
                Ok(saved_fds) => saved_fds,
                Err(error @ (ShellError::Io(_) | ShellError::Runtime { .. })) => {
                    self.err_msg(&format!("epsh: {error}"));
                    return Ok(ExitStatus::MISUSE);
                }
                Err(error) => return Err(error.into()),
            };
            let _redirection_guard = crate::redirect::RedirectionGuard::new(
                saved_fds,
                self.stdout_redirect_depth.clone(),
                self.stderr_redirect_depth.clone(),
                self.stdout_sink_route.clone(),
                self.stderr_sink_route.clone(),
            );
            for assign in assigns {
                let value = self.expand_string(&assign.value)?;
                self.vars
                    .set(&assign.name, &value)
                    .map_err(|msg| ShellError::Runtime { msg, span })?;
            }
            return Ok(self.exit_status);
        }

        // xtrace: print $PS4, assignments, then args (like dash's evalcommand)
        if self.opts.xtrace {
            let mut trace = self.xtrace_prefix();
            for assign in assigns {
                if let Ok(value) = self.expand_string(&assign.value) {
                    if !trace.ends_with(' ') {
                        trace.push(' ');
                    }
                    trace.push_str(&assign.name);
                    trace.push('=');
                    trace.push_str(&value);
                }
            }
            for arg in &expanded_args {
                if !trace.ends_with(' ') {
                    trace.push(' ');
                }
                trace.push_str(arg);
            }
            trace.push('\n');
            self.write_err(&trace);
        }

        // The policy runs before redirections are opened, so a denied
        // command neither runs nor creates or truncates its targets.
        if let Some(status) = self.command_policy_denial(&expanded_args) {
            return Ok(status);
        }
        // `exec CMD` and `command CMD` would apply redirections (permanently
        // for exec) before their builtins check CMD, so check it here first:
        // a denied target must neither create nor truncate redirection
        // targets, nor leave exec's descriptors rewired. `builtin_exec` and
        // `builtin_command` deliberately keep their own check (defence in
        // depth): this one only guards the redirection ordering of the
        // `eval_simple` path, while theirs guards every way the builtins run.
        // An allowed target is therefore asked about twice, so policy
        // callbacks must be side-effect free (or idempotent).
        if self.command_policy.is_some()
            && let Some(target) = crate::builtins::wrapped_command_target(&expanded_args)
            && let Some(status) = self.command_policy_denial(target)
        {
            return Ok(status);
        }

        let cmd_name = &expanded_args[0];

        // exec is special: its redirections are permanent (no save/restore)
        let is_exec = cmd_name == "exec";

        // Setup redirections before executing (applies to builtins, functions, externals)
        let saved_fds = self.setup_redirections(redirs)?;
        let mut redirection_guard = crate::redirect::RedirectionGuard::new(
            saved_fds,
            self.stdout_redirect_depth.clone(),
            self.stderr_redirect_depth.clone(),
            self.stdout_sink_route.clone(),
            self.stderr_sink_route.clone(),
        );

        // Every outcome, including builtin errors, falls through to the
        // descriptor restoration below.
        let result = (|| -> EvalResult<ExitStatus> {
            let is_special = crate::builtins::is_special_builtin(cmd_name);
            if !is_special && let Some(func_body) = self.functions.get(cmd_name).cloned() {
                self.ev_exit = false; // function body may have multiple commands
                return self.eval_function(&func_body, &expanded_args, assigns, &[], span);
            }
            if let Some(status) =
                self.run_builtin_with_assignments(cmd_name, &expanded_args, assigns, span)?
            {
                return Ok(status);
            }
            if self.external_handler.is_some() {
                self.call_external_handler(&expanded_args, assigns)
                    .map_err(EvalError::from)
            } else {
                self.eval_external(&expanded_args, assigns, &[], span)
                    .map_err(EvalError::from)
            }
        })();

        if is_exec {
            // exec redirections are permanent — close saved copies instead of restoring.
            redirection_guard.persist();
        } else {
            drop(redirection_guard);
        }
        result
    }

    /// Run a builtin with its prefix assignments (`X=1 cmd`), as POSIX and
    /// dash do: before a special builtin (`X=1 eval ...`) they are set in the
    /// shell and persist; before a regular builtin (`IFS=: read a b`) they are
    /// in effect only while it runs. Assigning a readonly variable is an error
    /// that aborts a non-interactive shell. `exec` handles its own
    /// assignments, which go to the command it runs. Returns `None` when
    /// `name` is not a builtin, leaving the assignments to the external path.
    fn run_builtin_with_assignments(
        &mut self,
        name: &str,
        args: &[String],
        assigns: &[Assignment],
        span: Span,
    ) -> EvalResult<Option<ExitStatus>> {
        let is_special = crate::builtins::is_special_builtin(name);
        let is_builtin = is_special
            || crate::builtins::is_builtin(name)
            || self.is_embedder_builtin_registered(name);
        if assigns.is_empty() || name == "exec" || !is_builtin {
            return self.try_builtin_with_embedder(name, args, assigns, span);
        }
        // Assignments apply in order, so `A=1 B=$A eval ...` sees A in B.
        let mut saved: Vec<(&str, Option<ShellBytes>)> = Vec::new();
        let mut result = Ok(());
        for assign in assigns {
            let value = match self.expand_string(&assign.value) {
                Ok(value) => value,
                Err(error) => {
                    result = Err(EvalError::from(error));
                    break;
                }
            };
            if !is_special {
                saved.push((&assign.name, self.vars.get_bytes(&assign.name).cloned()));
            }
            if let Err(msg) = self.vars.set(&assign.name, &value) {
                self.err_msg(&msg);
                result = Err(EvalError::RecoverableSpecialBuiltin(ExitStatus::MISUSE));
                break;
            }
        }
        let result = match result {
            Ok(()) => self.try_builtin_with_embedder(name, args, assigns, span),
            Err(error) => Err(error),
        };
        for (name, value) in saved.into_iter().rev() {
            let _ = match value {
                Some(value) => self.vars.set_bytes(name, value),
                None => self.vars.unset(name),
            };
        }
        result
    }

    /// Run an external command through the embedder's handler.
    ///
    /// Builds the complete child environment for the handler: inherited
    /// non-shell-name entries, exported shell variables, and prefix
    /// assignments (which override exported values). This mirrors what
    /// eval_external would hand to exec, so the handler's child inherits
    /// nothing from the embedder's process environment beyond the store.
    pub(crate) fn call_external_handler(
        &mut self,
        args: &[String],
        assigns: &[Assignment],
    ) -> crate::error::Result<ExitStatus> {
        let mut assign_bytes: Vec<(String, ShellBytes)> = Vec::with_capacity(assigns.len());
        for assign in assigns {
            let value = self.expand_string(&assign.value)?;
            assign_bytes.push((assign.name.clone(), ShellBytes::from_str_lossless(&value)));
        }
        let env_pairs: Vec<(ShellBytes, ShellBytes)> = self
            .vars
            .env_for_command_os(&assign_bytes)
            .into_iter()
            .map(|(name, value)| {
                (
                    ShellBytes::from_os_string(name),
                    ShellBytes::from_os_string(value),
                )
            })
            .collect();
        let args_bytes: Vec<ShellBytes> = args.iter().cloned().map(Into::into).collect();
        let handler = self
            .external_handler
            .as_mut()
            .expect("call_external_handler requires an installed handler");
        let previous = EXTERNAL_COMMAND_CWD.with(|cwd| cwd.borrow_mut().replace(self.cwd.clone()));
        let result = handler(&args_bytes, &env_pairs);
        EXTERNAL_COMMAND_CWD.with(|cwd| *cwd.borrow_mut() = previous);
        result
    }

    /// Evaluate a function call.
    ///
    /// Calls nest at most [`MAX_FUNCTION_DEPTH`] deep, like dash, so runaway
    /// recursion (`f() { f; }; f`) ends with an error instead of overflowing
    /// the stack.
    fn eval_function(
        &mut self,
        body: &Command,
        args: &[String],
        assigns: &[Assignment],
        redirs: &[Redir],
        _span: Span,
    ) -> EvalResult<ExitStatus> {
        // Save and set positional parameters (take avoids clone)
        let saved_positional = std::mem::replace(
            &mut self.vars.positional,
            args[1..].iter().cloned().map(Into::into).collect(),
        );

        // Push scope for local variables
        self.vars.push_scope();

        // Apply temporary assignments
        for assign in assigns {
            let value = self.expand_string(&assign.value)?;
            self.vars.make_local(&assign.name);
            let _ = self.vars.set(&assign.name, &value);
        }

        // Setup redirections
        let saved_fds = self.setup_redirections(redirs)?;
        let guard = crate::redirect::RedirectionGuard::new(
            saved_fds,
            self.stdout_redirect_depth.clone(),
            self.stderr_redirect_depth.clone(),
            self.stdout_sink_route.clone(),
            self.stderr_sink_route.clone(),
        );

        // Execute function body
        let result = if self.function_depth >= MAX_FUNCTION_DEPTH {
            Err(EvalError::Shell(ShellError::Runtime {
                msg: format!("maximum function recursion depth ({MAX_FUNCTION_DEPTH}) reached"),
                span: _span,
            }))
        } else {
            self.function_depth += 1;
            let result = self.eval_command_internal(body);
            self.function_depth -= 1;
            match result {
                Ok(s) => Ok(s),
                Err(EvalError::Shell(ShellError::Return(n))) => Ok(n),
                Err(e) => Err(e),
            }
        };

        // Restore state
        drop(guard);
        self.vars.pop_scope();
        self.vars.positional = saved_positional;

        result
    }

    /// Handle exec/spawn failure — report error and return appropriate status.
    fn handle_exec_error(
        &self,
        e: &std::io::Error,
        cmd_name: &str,
    ) -> crate::error::Result<ExitStatus> {
        // An executable script whose interpreter is broken surfaces as a bare
        // ENOTDIR/ENOENT/EACCES; report it bash-style instead of a raw errno.
        if let Some(code) = e.raw_os_error() {
            let path_env = self
                .vars
                .get("PATH")
                .unwrap_or("/usr/local/bin:/usr/bin:/bin");
            if let Some(msg) = bad_interpreter_message(cmd_name, code, &self.cwd, path_env) {
                self.err_msg(&msg);
                return Ok(ExitStatus::NOT_EXECUTABLE);
            }
        }
        if e.kind() == std::io::ErrorKind::NotFound {
            self.err_msg(&format!("{cmd_name}: not found"));
            Ok(ExitStatus::NOT_FOUND)
        } else if e.kind() == std::io::ErrorKind::PermissionDenied {
            self.err_msg(&format!("{cmd_name}: permission denied"));
            Ok(ExitStatus::NOT_EXECUTABLE)
        } else {
            Err(ShellError::Io(std::io::Error::new(e.kind(), e.to_string())))
        }
    }

    /// Execute an external command.
    pub(crate) fn eval_external(
        &mut self,
        args: &[String],
        assigns: &[Assignment],
        redirs: &[Redir],
        _span: Span,
    ) -> crate::error::Result<ExitStatus> {
        self.check_cancel()?;
        let saved = self.setup_redirections(redirs)?;
        let args_bytes: Vec<ShellBytes> = args.iter().cloned().map(Into::into).collect();
        let mut assign_bytes = Vec::new();
        for assign in assigns {
            let value = self.expand_string(&assign.value)?;
            assign_bytes.push((assign.name.clone(), ShellBytes::from_str_lossless(&value)));
        }

        // When ev_exit is set (pipeline child about to _exit), exec directly
        // instead of fork+exec. Mirrors dash's shellexec fast-path.
        if self.ev_exit {
            // Avoid mutating the process environment after fork: another thread
            // may hold Rust's environment lock when the child is created.
            let env = self.vars.env_for_command_os(&assign_bytes);
            let _ = std::env::set_current_dir(&self.cwd);
            let err = crate::builtins::exec::execve_with_env(&args_bytes[0], &args_bytes, &env);
            self.restore_redirections(saved);
            return self.handle_exec_error(&err, &args[0]);
        }

        let mut cmd = std::process::Command::new(args_bytes[0].to_os_string());
        cmd.args(args_bytes.iter().skip(1).map(ShellBytes::to_os_string));
        cmd.current_dir(&self.cwd);
        // Keep the fast posix_spawn path for batch mode. Interactive children
        // must reset ignored signals and establish foreground ownership before exec.
        let terminal = ForegroundTerminal::new(self.opts.interactive && !self.in_forked_child);
        if self.opts.interactive {
            use std::os::unix::process::CommandExt;
            let foreground = !self.in_forked_child;
            let tty = terminal.as_ref().map(ForegroundTerminal::fd);
            // SAFETY: the hook uses only async-signal-safe libc operations; no
            // allocation, locks, environment access, or Rust evaluation after fork.
            unsafe {
                cmd.pre_exec(move || {
                    if foreground {
                        if libc::setpgid(0, 0) == -1 {
                            return Err(std::io::Error::last_os_error());
                        }
                        if let Some(fd) = tty {
                            hand_terminal(fd, libc::getpid(), None)?;
                        }
                    }
                    crate::signal::reset_job_signals()
                });
            }
        }

        // Set environment: exported vars + temporary assignments
        cmd.env_clear();
        for (k, v) in self.vars.env_for_command_os(&assign_bytes) {
            cmd.env(k, v);
        }

        // When sinks are set, capture child stdout/stderr and relay to sinks.
        if self.stdout_sink.is_some() {
            cmd.stdout(std::process::Stdio::piped());
        }
        if self.stderr_sink.is_some() {
            cmd.stderr(std::process::Stdio::piped());
        }
        // Consume a pending heredoc stdin fd: setup_redirections stored this
        // instead of dup2-ing onto fd 0 to avoid racing with the host's stdin reader.
        if let Some(fd) = self.pending_stdin.take() {
            let file = unsafe { std::fs::File::from_raw_fd(fd) };
            cmd.stdin(file);
        }

        let result = match cmd.spawn() {
            Ok(mut child) => {
                let child_id = child.id() as i32;
                // Isolate in own process group from parent (allows posix_spawn path)
                // SAFETY: child_id is a valid PID just returned by spawn().
                if !self.opts.interactive || !self.in_forked_child {
                    let _ = rustix::process::setpgid(
                        rustix::process::Pid::from_raw(child_id),
                        rustix::process::Pid::from_raw(child_id),
                    );
                }
                self.register_child_pid(child_id);

                // Spawn relay threads for sinks, keeping handles to join later
                let mut handles = Vec::new();
                if let Some(stdout) = child.stdout.take() {
                    handles.push(spawn_relay(stdout, self.stdout_sink.clone().unwrap()));
                }
                if let Some(stderr) = child.stderr.take() {
                    handles.push(spawn_relay(stderr, self.stderr_sink.clone().unwrap()));
                }

                if self.opts.interactive {
                    let group = if self.in_forked_child {
                        rustix::process::getpgrp().as_raw_pid()
                    } else {
                        child_id
                    };
                    let status = self.wait_child_pgid(child_id, group);
                    if let Err(ShellError::Stopped { pgid, .. }) = &status {
                        let job = self
                            .stopped_jobs
                            .iter_mut()
                            .find(|job| job.pgid == *pgid)
                            .expect("wait recorded this stopped child");
                        job.relays.extend(handles);
                    } else {
                        for handle in handles {
                            let _ = handle.join();
                        }
                    }
                    self.restore_redirections(saved);
                    return status;
                }

                // Cancel-aware wait: spawn thread for blocking wait, check cancel in loop
                let wait_result = if self.cancel.is_some() || self.timeout.is_some() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    std::thread::spawn(move || {
                        let _ = tx.send(child.wait());
                    });
                    loop {
                        match rx.recv_timeout(std::time::Duration::from_millis(50)) {
                            Ok(result) => break result,
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                                break Err(std::io::Error::other("wait thread panicked"));
                            }
                        }
                        if let Err(e) = self.check_cancel() {
                            // Kill via PID since child was moved to the thread
                            // SAFETY: child_id is a valid PID from the spawned process.
                            let _ = rustix::process::kill_process(
                                rustix::process::Pid::from_raw(child_id).unwrap(),
                                rustix::process::Signal::KILL,
                            );
                            let _ = rx.recv(); // wait for the thread to finish
                            self.child_pids.retain(|&p| p != child_id);
                            for h in handles {
                                let _ = h.join();
                            }
                            self.restore_redirections(saved);
                            return Err(e);
                        }
                    }
                } else {
                    child.wait()
                };
                self.child_pids.retain(|&p| p != child_id);

                // Join relay threads to ensure all output is flushed
                for h in handles {
                    let _ = h.join();
                }

                match wait_result {
                    Ok(status) => Ok(ExitStatus::from(status.code().unwrap_or(128))),
                    Err(e) => Err(ShellError::Io(e)),
                }
            }
            Err(e) => self.handle_exec_error(&e, &args[0]),
        };

        self.restore_redirections(saved);
        result
    }

    /// Execute a pipeline.
    fn eval_pipeline(&mut self, commands: &[Command]) -> EvalResult<ExitStatus> {
        if commands.len() == 1 {
            return self.eval_command_internal(&commands[0]);
        }

        // Create pipes between stages
        let mut pipes: Vec<(RawFd, RawFd)> = Vec::new();
        for _ in 0..commands.len() - 1 {
            let mut fds = [0i32; 2];
            // SAFETY: fds is a valid 2-element array for pipe() to write into.
            if sys::pipe(fds.as_mut_ptr()) != 0 {
                return Err(EvalError::Shell(ShellError::Io(
                    std::io::Error::last_os_error(),
                )));
            }
            pipes.push((fds[0], fds[1]));
        }

        let foreground = self.opts.interactive && !self.in_forked_child;
        let terminal = ForegroundTerminal::new(foreground);
        let mut gate = if foreground {
            match rustix::pipe::pipe() {
                Ok(fds) => Some(fds),
                Err(error) => {
                    for &(r, w) in &pipes {
                        sys::close(r);
                        sys::close(w);
                    }
                    return Err(EvalError::Shell(ShellError::Io(error.into())));
                }
            }
        } else {
            None
        };
        let mut children = Vec::new();
        let mut pgid: i32 = 0; // first child's PID becomes the pipeline's PGID

        for (i, cmd) in commands.iter().enumerate() {
            // SAFETY: Standard POSIX fork/dup2/close/setpgid pattern. Pipe fds are
            // valid from pipe() above. Child sets up its stdin/stdout from pipe fds
            // then closes all pipe fds before executing.
            unsafe {
                let pid = sys::fork();
                if pid < 0 {
                    // Fork failed — clean up pipes and kill already-forked children
                    for &(r, w) in &pipes {
                        sys::close(r);
                        sys::close(w);
                    }
                    drop(gate); // Unblock already-forked stages before reaping.
                    self.kill_children();
                    return Err(EvalError::Shell(ShellError::Io(
                        std::io::Error::last_os_error(),
                    )));
                }

                if pid == 0 {
                    self.reset_child_tracking_after_fork();
                    self.reset_caught_traps_after_fork();
                    if self.opts.interactive {
                        let _ = crate::signal::reset_job_signals();
                    }
                    // Child: join pipeline process group
                    // First child creates the group (pgid==0 → setpgid(0,0))
                    // Subsequent children join it
                    if !self.opts.interactive || foreground {
                        let _ = rustix::process::setpgid(
                            None,
                            if pgid == 0 {
                                None
                            } else {
                                rustix::process::Pid::from_raw(pgid)
                            },
                        );
                    }
                    if let Some((reader, writer)) = gate.take() {
                        drop(writer);
                        let mut byte = [0u8];
                        while rustix::io::read(&reader, &mut byte) == Err(rustix::io::Errno::INTR) {
                        }
                        drop(reader);
                    }
                    self.in_forked_child = true;
                    // Connect stdin from previous pipe
                    if i > 0 {
                        sys::dup2(pipes[i - 1].0, 0);
                    }
                    // Connect stdout to next pipe
                    if i < commands.len() - 1 {
                        sys::dup2(pipes[i].1, 1);
                    }
                    // Close all pipe fds
                    for &(read_fd, write_fd) in &pipes {
                        sys::close(read_fd);
                        sys::close(write_fd);
                    }

                    // Mark this as exit context — eval_external can exec
                    // directly instead of fork+exec (dash's EV_EXIT).
                    self.ev_exit = true;
                    let status = match self.eval_command_internal(cmd) {
                        Ok(s) => s,
                        Err(EvalError::Shell(ShellError::Exit(n)))
                        | Err(EvalError::RecoverableSpecialBuiltin(n))
                        | Err(EvalError::FailedExec(n)) => n,
                        Err(_) => ExitStatus::FAILURE,
                    };
                    sys::exit_child(status);
                }

                // Parent: also call setpgid to avoid race with child
                if pgid == 0 {
                    pgid = pid; // first child's PID is the group leader
                }
                if !self.opts.interactive || foreground {
                    let _ = rustix::process::setpgid(
                        rustix::process::Pid::from_raw(pid),
                        rustix::process::Pid::from_raw(pgid),
                    );
                }
                children.push(pid);
                self.register_child_pid(pid);
            }
        }

        // Parent: close all pipe fds
        for &(read_fd, write_fd) in &pipes {
            // SAFETY: fds are valid from pipe() and not yet closed in parent.
            sys::close(read_fd);
            sys::close(write_fd);
        }

        if let Some(tty) = &terminal
            && let Err(error) = tty.give_to(pgid)
        {
            drop(gate);
            // SAFETY: this process group and all listed PIDs are ours.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
            for &pid in &children {
                let mut status = 0;
                sys::waitpid(pid, &mut status, 0);
                self.child_pids.retain(|&p| p != pid);
            }
            return Err(EvalError::Shell(ShellError::Io(error)));
        }
        drop(gate); // All stages may now run, including terminal readers.

        // Wait for all children, checking cancel between stages
        let mut last_status = ExitStatus::SUCCESS;
        let mut pipefail_status = ExitStatus::SUCCESS;
        for (i, &pid) in children.iter().enumerate() {
            match self.wait_child_pgid(pid, pgid) {
                Ok(stage_status) => {
                    if !stage_status.success() {
                        pipefail_status = stage_status;
                    }
                    if i == children.len() - 1 {
                        last_status = stage_status;
                    }
                }
                Err(ShellError::Stopped { pid, pgid }) if self.opts.interactive => {
                    self.record_stopped_job(pgid, &children);
                    return Err(EvalError::Shell(ShellError::Stopped { pid, pgid }));
                }
                Err(e @ (ShellError::Cancelled | ShellError::TimedOut)) => {
                    self.kill_children();
                    return Err(EvalError::Shell(e));
                }
                Err(e @ ShellError::Exit(_)) if self.interrupted.is_some() => {
                    self.terminate_job(pgid, &children);
                    return Err(EvalError::Shell(e));
                }
                Err(e) => return Err(EvalError::Shell(e)),
            }
        }

        if self.opts.pipefail && !pipefail_status.success() {
            Ok(pipefail_status)
        } else {
            Ok(last_status)
        }
    }

    /// Execute a command in a subshell (fork).
    fn eval_in_subshell(&mut self, body: &Command, redirs: &[Redir]) -> EvalResult<ExitStatus> {
        // SAFETY: Standard POSIX fork pattern. Child isolates into its own
        // process group, executes the body, then _exit()s. Parent waits.
        let terminal = ForegroundTerminal::new(self.opts.interactive && !self.in_forked_child);
        unsafe {
            let pid = sys::fork();
            if pid < 0 {
                return Err(EvalError::Shell(ShellError::Io(
                    std::io::Error::last_os_error(),
                )));
            }

            if pid == 0 {
                self.reset_child_tracking_after_fork();
                self.reset_caught_traps_after_fork();
                if self.opts.interactive {
                    let _ = crate::signal::reset_job_signals();
                }
                // Child — isolate in own process group
                let _ = rustix::process::setpgid(None, None);
                if let Some(tty) = &terminal {
                    let _ = tty.give_to(libc::getpid());
                }
                let parent_exit_trap = self
                    .traps
                    .remove("EXIT")
                    .or_else(|| self.traps.remove("exit"));
                drop(parent_exit_trap); // parent EXIT trap doesn't run in subshell
                self.in_forked_child = true;

                let _saved = match self.setup_redirections(redirs) {
                    Ok(s) => s,
                    Err(_) => sys::exit_child(ExitStatus::FAILURE),
                };
                let status = match self.eval_command_internal(body) {
                    Ok(s) => s,
                    Err(EvalError::Shell(ShellError::Exit(n)))
                    | Err(EvalError::RecoverableSpecialBuiltin(n))
                    | Err(EvalError::FailedExec(n)) => n,
                    Err(_) => ExitStatus::FAILURE,
                };
                // Run subshell's own EXIT trap if it set one
                let status = self.run_exit_trap(status);
                sys::exit_child(status);
            }

            // Parent
            self.register_child_pid(pid);
            Ok(self.wait_child(pid)?)
        }
    }

    /// Execute a command in the background.
    fn eval_background(&mut self, cmd: &Command, redirs: &[Redir]) -> EvalResult<ExitStatus> {
        // SAFETY: Standard POSIX fork pattern. Child isolates into its own
        // process group and runs the command. Parent does not wait (background).
        unsafe {
            let pid = sys::fork();
            if pid < 0 {
                return Err(EvalError::Shell(ShellError::Io(
                    std::io::Error::last_os_error(),
                )));
            }

            if pid == 0 {
                self.reset_child_tracking_after_fork();
                self.reset_caught_traps_after_fork();
                if self.opts.interactive {
                    let _ = crate::signal::reset_job_signals();
                }
                let _ = rustix::process::setpgid(None, None);
                self.in_forked_child = true;
                let _saved = match self.setup_redirections(redirs) {
                    Ok(s) => s,
                    Err(_) => sys::exit_child(ExitStatus::FAILURE),
                };
                let status = match self.eval_command_internal(cmd) {
                    Ok(s) => s,
                    Err(EvalError::Shell(ShellError::Exit(n)))
                    | Err(EvalError::RecoverableSpecialBuiltin(n))
                    | Err(EvalError::FailedExec(n)) => n,
                    Err(_) => ExitStatus::FAILURE,
                };
                sys::exit_child(status);
            }

            self.register_child_pid(pid);
            self.background_pids.push(pid);
            self.last_bg_pid = Some(pid as u32);
            // The leader establishes its own group in the child; repeat it in
            // the parent to close the setpgid race before exposing the job.
            let _ = rustix::process::setpgid(
                rustix::process::Pid::from_raw(pid),
                rustix::process::Pid::from_raw(pid),
            );
            self.track_owned_job(pid, &[pid], ChildJobState::Running);
            // Don't wait — background process
            Ok(ExitStatus::SUCCESS)
        }
    }

    /// Execute a command substitution and return its output.
    pub fn command_subst(&mut self, cmd: &Command) -> crate::error::Result<String> {
        // In-process command substitution for safe builtins: capture output without forking.
        // Pure builtins (echo, printf, true, false, :, pwd, type, test/[) don't
        // modify shell state, so running them in-process is safe and avoids the
        // fork+pipe+waitpid overhead entirely.
        if let Command::Simple {
            assigns,
            args,
            redirs,
            span,
        } = cmd
            && assigns.is_empty()
            && redirs.is_empty()
            && !args.is_empty()
            // A policy must see the command, which the fork path guarantees.
            && self.command_policy.is_none()
        {
            let mut expanded = Vec::new();
            let expand_ok = (|| -> crate::error::Result<()> {
                for a in args {
                    expanded.extend(self.expand_fields(a)?);
                }
                Ok(())
            })();
            if expand_ok.is_ok()
                && !expanded.is_empty()
                && is_command_substitution_builtin(&expanded[0])
            {
                // Capture output to buffer instead of forking
                let saved_sink = self.stdout_sink.take();
                let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
                self.stdout_sink = Some(buf.clone());
                let saved_route = self
                    .stdout_sink_route
                    .swap(SINK_ROUTE_STDOUT, Ordering::Relaxed);
                let status = self.try_builtin(&expanded[0], &expanded, &[], &[], *span);
                self.stdout_sink_route.store(saved_route, Ordering::Relaxed);
                self.stdout_sink = saved_sink;
                if let Ok(Some(s)) = status {
                    self.exit_status = s;
                    let captured = buf.lock().unwrap();
                    let mut output = crate::encoding::bytes_to_str(&captured);
                    while output.ends_with('\n') {
                        output.pop();
                    }
                    return Ok(output);
                }
                // Fallback: not a builtin after all, continue to fork path
            }
        }

        // $(<file) optimization: read file directly without forking
        if let Command::Simple {
            assigns,
            args,
            redirs,
            ..
        } = cmd
            && assigns.is_empty()
            && args.is_empty()
            && redirs.len() == 1
            && let RedirKind::Input(ref word) = redirs[0].kind
        {
            let filename = self.expand_string(word)?;
            let filepath = self.resolve_path_bytes(&ShellBytes::from_str_lossless(&filename));
            match std::fs::read(&filepath) {
                Ok(bytes) => {
                    let mut content = crate::encoding::bytes_to_str(&bytes);
                    // Remove trailing newlines (like command substitution)
                    while content.ends_with('\n') {
                        content.pop();
                    }
                    self.exit_status = ExitStatus::SUCCESS;
                    return Ok(content);
                }
                Err(e) => {
                    self.err_msg(&format!("epsh: {filename}: {e}"));
                    self.exit_status = ExitStatus::FAILURE;
                    return Err(ShellError::Runtime {
                        msg: format!("{filename}: {e}"),
                        span: redirs[0].span,
                    });
                }
            }
        }

        let mut fds = [0i32; 2];
        // SAFETY: Standard POSIX pipe+fork pattern for command substitution.
        // Child redirects stdout to write end of pipe, parent reads from read end.
        // All fds are valid from pipe(). from_raw_fd takes ownership of fds[0].
        unsafe {
            if sys::pipe(fds.as_mut_ptr()) != 0 {
                return Err(ShellError::Io(std::io::Error::last_os_error()));
            }

            let pid = sys::fork();
            if pid < 0 {
                sys::close(fds[0]);
                sys::close(fds[1]);
                return Err(ShellError::Io(std::io::Error::last_os_error()));
            }

            if pid == 0 {
                self.reset_child_tracking_after_fork();
                self.reset_caught_traps_after_fork();
                if self.opts.interactive {
                    let _ = crate::signal::reset_job_signals();
                }
                // Child: redirect stdout to write end of pipe
                let _ = rustix::process::setpgid(None, None);
                self.in_forked_child = true;
                sys::close(fds[0]);
                sys::dup2(fds[1], 1);
                sys::close(fds[1]);
                // Command-substitution stdout belongs to the pipe, not a
                // parent-provided sink copied across fork.
                self.stdout_sink = None;

                let status = match self.eval_command_internal(cmd) {
                    Ok(s) => s,
                    Err(EvalError::Shell(ShellError::Exit(n)))
                    | Err(EvalError::RecoverableSpecialBuiltin(n))
                    | Err(EvalError::FailedExec(n)) => n,
                    Err(_) => ExitStatus::FAILURE,
                };
                let status = self.run_exit_trap(status);
                sys::exit_child(status);
            }

            // Parent: read from read end
            sys::close(fds[1]);
            self.register_child_pid(pid);

            let mut raw_output = Vec::new();
            let mut read_file = std::fs::File::from_raw_fd(fds[0]);
            let _ = read_file.read_to_end(&mut raw_output);
            let mut output = crate::encoding::bytes_to_str(&raw_output);

            self.exit_status = self.wait_child(pid)?;

            // Remove trailing newlines (POSIX requirement)
            while output.ends_with('\n') {
                output.pop();
            }

            Ok(output)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(shell: &mut Shell, text: &str) -> crate::error::Result<String> {
        shell
            .expand_prompt(&ShellBytes::from(text))
            .map(|bytes| String::from_utf8(bytes.into_vec()).unwrap())
    }

    #[test]
    fn expand_prompt_performs_parameter_expansion_in_double_quote_syntax() {
        let mut shell = Shell::builder().env_clear().build();
        shell.set_var("PWD", "/work dir").unwrap();
        shell.set_var("HOME", "/home/u").unwrap();
        assert_eq!(prompt(&mut shell, "$PWD $ ").unwrap(), "/work dir $ ");
        assert_eq!(
            prompt(&mut shell, "${PWD#/work} ${UNSET:-def}> ").unwrap(),
            " dir def> "
        );
        // Quotes are literal and no field splitting, globbing or tilde expansion applies.
        assert_eq!(
            prompt(&mut shell, "'a'  \"b\" * ~ ").unwrap(),
            "'a'  \"b\" * ~ "
        );
        assert_eq!(prompt(&mut shell, "\\$PWD\\\\").unwrap(), "$PWD\\");
        assert_eq!(
            prompt(&mut shell, "line1\nline2 ").unwrap(),
            "line1\nline2 "
        );
        assert_eq!(prompt(&mut shell, "").unwrap(), "");
    }

    #[test]
    fn expand_prompt_keeps_status_and_survives_a_delimiter_line() {
        let mut shell = Shell::builder().env_clear().build();
        shell.exit_status = ExitStatus::from(3);
        assert_eq!(prompt(&mut shell, "[$?] ").unwrap(), "[3] ");
        assert_eq!(
            prompt(&mut shell, "EPSH_PROMPT_EOF\n$?").unwrap(),
            "EPSH_PROMPT_EOF\n3"
        );
        assert!(prompt(&mut shell, "${x?boom}").is_err());
        assert_eq!(shell.exit_status(), ExitStatus::from(3));
    }

    #[test]
    fn expand_prompt_never_runs_commands() {
        let mut shell = Shell::builder().env_clear().build();
        for text in ["$(x=1)", "`x=1`", "$((x=1))", "${y:-$(x=1)}"] {
            assert!(prompt(&mut shell, text).is_err(), "{text:?}");
        }
        assert_eq!(shell.get_var("x"), None);
    }

    #[test]
    fn expand_prompt_preserves_non_utf8_bytes() {
        let mut shell = Shell::builder().env_clear().build();
        shell
            .set_var_bytes("V", ShellBytes::from_vec(b"v\xff".to_vec()))
            .unwrap();
        let expanded = shell
            .expand_prompt(&ShellBytes::from_vec(b"\xfe$V".to_vec()))
            .unwrap();
        assert_eq!(expanded.as_bytes(), b"\xfev\xff");
    }

    #[test]
    fn reaped_job_status_cache_is_bounded_and_evicts_oldest() {
        let mut shell = Shell::builder().env_clear().build();
        for pid in 1..=(REAPED_JOB_STATUS_LIMIT as i32 + 1) {
            shell.cache_reaped_job_status(pid, ExitStatus::from(pid % 100));
        }

        assert_eq!(shell.reaped_job_statuses.len(), REAPED_JOB_STATUS_LIMIT);
        assert_eq!(shell.take_reaped_job_status(1), None);
        assert_eq!(
            shell.take_reaped_job_status(REAPED_JOB_STATUS_LIMIT as i32 + 1),
            Some(ExitStatus::from((REAPED_JOB_STATUS_LIMIT as i32 + 1) % 100))
        );
    }

    #[test]
    fn reported_job_statuses_are_removed_from_cache() {
        let mut shell = Shell::builder().env_clear().build();
        shell.cache_reaped_job_status(101, ExitStatus::from(7));
        shell.cache_reaped_job_status(102, ExitStatus::from(8));

        shell.discard_reaped_job_statuses(&[101]);

        assert!(!shell.reaped_job_statuses.contains_key(&101));
        assert!(shell.reaped_job_statuses.contains_key(&102));
        assert_eq!(shell.reaped_job_status_order, VecDeque::from([102]));
    }

    #[test]
    fn wait_returns_status_after_job_poller_reaps_child() {
        let mut shell = Shell::builder().env_clear().build();
        assert_eq!(shell.run_script("(exit 7) & p=$!"), 0);
        let pid = shell.get_var("p").unwrap().parse::<i32>().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut reaped = false;
        while std::time::Instant::now() < deadline {
            let updates = shell.poll_child_jobs();
            if updates.iter().any(|update| {
                update.pid == pid && matches!(update.status, ChildJobStatus::Exited(7))
            }) {
                reaped = true;
                break;
            }
            std::thread::yield_now();
        }
        assert!(reaped, "job poller did not report the child's exit");
        assert_eq!(shell.run_script(&format!("wait {pid}")), 7);
    }

    #[test]
    fn run_echo() {
        let mut shell = Shell::new();
        let status = shell.run_script("echo hello");
        assert_eq!(status, 0);
    }

    #[test]
    fn dot_navigation_is_lexically_resolved() {
        assert!(is_dot_navigation(Path::new(".././..")));
        assert!(!is_dot_navigation(Path::new("../child")));
        assert!(!is_dot_navigation(Path::new("/../")));

        assert_eq!(
            apply_dot_navigation(Path::new("/tmp/a"), Path::new(".././..")),
            Path::new("/")
        );
        assert_eq!(
            apply_dot_navigation(Path::new("/"), Path::new("../..")),
            Path::new("/")
        );
    }

    #[test]
    fn run_true_false() {
        let mut shell = Shell::new();
        assert_eq!(shell.run_script("true"), 0);
        assert_eq!(shell.run_script("false"), 1);
    }

    #[test]
    fn run_variable_assignment() {
        let mut shell = Shell::new();
        shell.run_script("FOO=bar");
        assert_eq!(shell.get_var("FOO"), Some("bar"));
    }

    #[test]
    fn run_variable_expansion() {
        let mut shell = Shell::new();
        shell.run_script("X=hello");
        assert_eq!(shell.get_var("X"), Some("hello"));
    }

    #[test]
    fn repl_failed_exec_keeps_its_not_found_or_not_executable_status() {
        let stderr = Arc::new(Mutex::new(Vec::<u8>::new()));
        let mut shell = Shell::builder()
            .stdout_sink(Arc::new(Mutex::new(Vec::<u8>::new())))
            .stderr_sink(stderr.clone())
            .build();
        assert!(matches!(
            shell.eval_repl_line("exec /nonexistent/epsh-no-such-command"),
            ControlFlow::Continue(status) if status.code() == 127
        ));

        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain-file");
        std::fs::write(&plain, "not a program\n").unwrap();
        assert!(matches!(
            shell.eval_repl_line(&format!("exec {}", plain.display())),
            ControlFlow::Continue(status) if status.code() == 126
        ));
        let stderr = String::from_utf8(stderr.lock().unwrap().clone()).unwrap();
        assert!(stderr.contains("exec: /nonexistent/epsh-no-such-command: "));
        assert!(stderr.contains(&format!("exec: {}: ", plain.display())));
    }

    #[test]
    fn repl_other_special_builtin_errors_keep_status_two() {
        let mut shell = Shell::builder()
            .stdout_sink(Arc::new(Mutex::new(Vec::<u8>::new())))
            .stderr_sink(Arc::new(Mutex::new(Vec::<u8>::new())))
            .build();
        // `.` of a missing file carries 127 internally, yet the REPL reports 2.
        for line in [". /nonexistent/epsh-no-such-file", ".", "break foo"] {
            assert!(
                matches!(
                    shell.eval_repl_line(line),
                    ControlFlow::Continue(status) if status.code() == 2
                ),
                "{line}"
            );
        }
    }

    #[test]
    fn repl_clears_special_builtin_failure_after_recovery() {
        let mut shell = Shell::new();
        assert!(matches!(
            shell.eval_repl_line("break foo"),
            ControlFlow::Continue(_)
        ));
        assert!(matches!(
            shell.eval_repl_line("exit 7"),
            ControlFlow::Break(status) if status.code() == 7
        ));
    }

    #[test]
    fn repl_explicit_exit_after_caught_special_builtin_failure_exits_shell() {
        let mut shell = Shell::new();
        assert!(matches!(
            shell.eval_repl_line("{ command break foo; exit 5; }"),
            ControlFlow::Break(status) if status.code() == 5
        ));
    }

    #[test]
    fn repl_command_exit_after_caught_special_builtin_failure_exits_shell() {
        let mut shell = Shell::new();
        assert!(matches!(
            shell.eval_repl_line("{ command break foo; command exit 3; }"),
            ControlFlow::Break(status) if status.code() == 3
        ));
    }

    #[test]
    fn repl_command_eval_exit_after_caught_special_builtin_failure_exits_shell() {
        let mut shell = Shell::new();
        assert!(matches!(
            shell.eval_repl_line("{ command break foo; command eval 'exit 3'; }"),
            ControlFlow::Break(status) if status.code() == 3
        ));
    }

    #[test]
    fn caught_special_builtin_error_does_not_taint_later_command_dispatch() {
        let mut shell = Shell::new();
        let first = Parser::new("command break foo").parse().unwrap();
        assert_eq!(
            shell.eval_command(&first.commands[0]).unwrap(),
            ExitStatus::MISUSE
        );

        let second = Parser::new("command eval 'exit 3'").parse().unwrap();
        assert!(matches!(
            shell.eval_command(&second.commands[0]),
            Err(ShellError::Exit(status)) if status.code() == 3
        ));
    }

    #[test]
    fn command_dot_missing_file_recovers_and_continues() {
        let stdout = Arc::new(Mutex::new(Vec::<u8>::new()));
        let stderr = Arc::new(Mutex::new(Vec::<u8>::new()));
        let mut shell = Shell::builder()
            .stdout_sink(stdout.clone())
            .stderr_sink(stderr)
            .build();
        let missing = std::env::temp_dir().join(format!(
            "epsh-t0c-missing-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let command = format!("command . {}; echo after", missing.display());

        assert!(matches!(
            shell.eval_repl_line(&command),
            ControlFlow::Continue(status) if status.code() == 0
        ));
        assert_eq!(&*stdout.lock().unwrap(), b"after\n");

        let script_stdout = Arc::new(Mutex::new(Vec::<u8>::new()));
        let mut script_shell = Shell::builder()
            .stdout_sink(script_stdout.clone())
            .stderr_sink(Arc::new(Mutex::new(Vec::<u8>::new())))
            .build();
        assert_eq!(script_shell.run_script(&command), 0);
        assert_eq!(&*script_stdout.lock().unwrap(), b"after\n");
    }

    #[test]
    fn repl_clears_caught_special_builtin_failure_after_compound_succeeds() {
        let mut shell = Shell::new();
        assert!(matches!(
            shell.eval_repl_line("{ command break foo; after=yes; }"),
            ControlFlow::Continue(_)
        ));
        assert_eq!(shell.get_var("after"), Some("yes"));
    }

    #[test]
    fn run_and_list() {
        let mut shell = Shell::new();
        assert_eq!(shell.run_script("true && true"), 0);
        assert_eq!(shell.run_script("false && true"), 1);
        assert_eq!(shell.run_script("true && false"), 1);
    }

    #[test]
    fn run_or_list() {
        let mut shell = Shell::new();
        assert_eq!(shell.run_script("false || true"), 0);
        assert_eq!(shell.run_script("true || false"), 0);
        assert_eq!(shell.run_script("false || false"), 1);
    }

    #[test]
    fn run_if_true() {
        let mut shell = Shell::new();
        shell.run_script("if true; then X=yes; else X=no; fi");
        assert_eq!(shell.get_var("X"), Some("yes"));
    }

    #[test]
    fn run_if_false() {
        let mut shell = Shell::new();
        shell.run_script("if false; then X=yes; else X=no; fi");
        assert_eq!(shell.get_var("X"), Some("no"));
    }

    #[test]
    fn run_for_loop() {
        let mut shell = Shell::new();
        shell.run_script("RESULT=''; for x in a b c; do RESULT=\"${RESULT}${x}\"; done");
        assert_eq!(shell.get_var("RESULT"), Some("abc"));
    }

    #[test]
    fn run_while_loop() {
        let mut shell = Shell::new();
        // Use a counter that doesn't need arithmetic expansion
        shell.run_script("I=x; while test $I != xxx; do I=${I}x; done");
        assert_eq!(shell.get_var("I"), Some("xxx"));
    }

    #[test]
    fn run_function() {
        let mut shell = Shell::new();
        shell.run_script("greet() { RESULT=$1; }; greet world");
        assert_eq!(shell.get_var("RESULT"), Some("world"));
    }

    #[test]
    fn run_case() {
        let mut shell = Shell::new();
        shell.run_script("X=b; case $X in a) R=first;; b) R=second;; esac");
        assert_eq!(shell.get_var("R"), Some("second"));
    }

    #[test]
    fn run_negation() {
        let mut shell = Shell::new();
        assert_eq!(shell.run_script("! true"), 1);
        assert_eq!(shell.run_script("! false"), 0);
    }

    #[test]
    fn run_exit_status() {
        let mut shell = Shell::new();
        shell.run_script("false");
        assert_eq!(shell.exit_status, ExitStatus::FAILURE);
        shell.run_script("true");
        assert_eq!(shell.exit_status, ExitStatus::SUCCESS);
    }

    #[test]
    fn run_pipeline_external() {
        let mut shell = Shell::new();
        // Simple pipeline test using external commands
        let status = shell.run_script("echo hello | cat");
        assert_eq!(status, 0);
    }

    #[test]
    fn run_pipeline_external_preserves_shell_environment() {
        let output = tempfile::NamedTempFile::new().unwrap();
        let output_path = output.path().to_string_lossy();
        let mut shell = Shell::builder().env_clear().build();
        shell.set_var("EPSH_PIPELINE_ENV", "works").unwrap();
        shell.vars_mut().export("EPSH_PIPELINE_ENV");

        let status = shell.run_script(&format!(
            "/usr/bin/env | /usr/bin/grep EPSH_PIPELINE_ENV > {output_path}"
        ));
        assert_eq!(status, 0);
        assert_eq!(
            std::fs::read_to_string(output.path()).unwrap(),
            "EPSH_PIPELINE_ENV=works\n"
        );
    }

    #[test]
    fn run_set_errexit() {
        let mut shell = Shell::new();
        // set -e should cause exit on first failure
        // The script sets X=before, then false fails, so X=after never runs
        let status = shell.run_script("set -e; X=before; false; X=after");
        assert_eq!(status, 1);
        assert_eq!(shell.get_var("X"), Some("before"));
    }

    #[test]
    fn run_test_builtin() {
        let mut shell = Shell::new();
        assert_eq!(shell.run_script("test -z ''"), 0);
        assert_eq!(shell.run_script("test -z 'notempty'"), 1);
        assert_eq!(shell.run_script("test -n 'notempty'"), 0);
        assert_eq!(shell.run_script("[ 1 -eq 1 ]"), 0);
        assert_eq!(shell.run_script("[ 1 -eq 2 ]"), 1);
    }

    #[test]
    fn run_arithmetic_expansion() {
        let mut shell = Shell::new();
        shell.run_script("X=$((2 + 3 * 4))");
        assert_eq!(shell.get_var("X"), Some("14"));
    }

    #[test]
    fn run_arithmetic_with_variables() {
        let mut shell = Shell::new();
        shell.run_script("A=10; B=3; C=$((A + B))");
        assert_eq!(shell.get_var("C"), Some("13"));
    }

    #[test]
    fn run_arithmetic_assignment() {
        let mut shell = Shell::new();
        shell.run_script("I=0; I=$((I + 1)); I=$((I + 1)); I=$((I + 1))");
        assert_eq!(shell.get_var("I"), Some("3"));
    }

    #[test]
    fn run_while_with_arithmetic() {
        let mut shell = Shell::new();
        shell.run_script("I=0; while test $I -lt 5; do I=$((I + 1)); done");
        assert_eq!(shell.get_var("I"), Some("5"));
    }

    #[test]
    fn run_subshell() {
        let mut shell = Shell::new();
        // Subshell changes shouldn't affect parent
        shell.run_script("X=outer; (X=inner)");
        assert_eq!(shell.get_var("X"), Some("outer"));
    }

    #[test]
    fn run_local_vars() {
        let mut shell = Shell::new();
        shell.run_script("X=global; f() { local X=local; }; f");
        assert_eq!(shell.get_var("X"), Some("global"));
    }

    #[test]
    fn run_shift() {
        let mut shell = Shell::new();
        shell.set_args(&["test", "a", "b", "c"]);
        shell.run_script("shift; R=$1");
        assert_eq!(shell.get_var("R"), Some("b"));
    }

    #[test]
    fn run_command_substitution() {
        let mut shell = Shell::new();
        shell.run_script("X=$(echo hello)");
        assert_eq!(shell.get_var("X"), Some("hello"));
    }

    #[test]
    fn run_command_substitution_backtick() {
        let mut shell = Shell::new();
        shell.run_script("X=`echo world`");
        assert_eq!(shell.get_var("X"), Some("world"));
    }

    #[test]
    fn run_nested_command_substitution() {
        let mut shell = Shell::new();
        shell.run_script("X=$(echo $(echo nested))");
        assert_eq!(shell.get_var("X"), Some("nested"));
    }

    #[test]
    fn run_command_substitution_in_args() {
        let mut shell = Shell::new();
        // echo receives the output of the subcommand
        let status = shell.run_script("R=$(echo hello world); true");
        assert_eq!(status, 0);
        assert_eq!(shell.get_var("R"), Some("hello world"));
    }

    #[test]
    fn run_heredoc() {
        let mut shell = Shell::new();
        shell.run_script("R=$(cat <<EOF\nhello world\nEOF\n)");
        assert_eq!(shell.get_var("R"), Some("hello world"));
    }

    #[test]
    fn run_test_compound() {
        let mut shell = Shell::new();
        assert_eq!(shell.run_script("[ 1 -eq 1 -a 2 -eq 2 ]"), 0);
        assert_eq!(shell.run_script("[ 1 -eq 1 -a 2 -eq 3 ]"), 1);
        assert_eq!(shell.run_script("[ 1 -eq 2 -o 2 -eq 2 ]"), 0);
        assert_eq!(shell.run_script("[ 1 -eq 2 -o 2 -eq 3 ]"), 1);
    }

    #[test]
    fn run_test_file_ops() {
        let mut shell = Shell::new();
        assert_eq!(shell.run_script("test -d /tmp"), 0);
        assert_eq!(shell.run_script("test -f /tmp"), 1);
        assert_eq!(shell.run_script("test -e /nonexistent"), 1);
    }

    #[test]
    fn run_trap() {
        let mut shell = Shell::new();
        shell.run_script("trap 'echo caught' INT");
        assert!(shell.traps.contains_key("INT"));
    }

    // Regression test: heredoc stdin must not dup2 fd 0 in the parent process.
    //
    // When epsh runs on a background thread with stdout/stderr sinks (as nerv
    // does), the old code did dup2(pipe_read_fd, 0) in the parent to set up
    // heredoc stdin.  dup2 is process-wide, so between setup_redirections and
    // restore_redirections the main thread's fd 0 pointed at the (soon-to-be-
    // exhausted) pipe instead of the terminal.  The main thread read EOF and
    // set should_quit, causing nerv to exit mid-session.
    //
    // The fix: when sinks are set, store the heredoc pipe read fd in
    // Shell::pending_stdin and apply it via cmd.stdin() after fork so that
    // the parent's fd 0 is never touched.
    #[test]
    fn heredoc_with_sinks_does_not_corrupt_fd0() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        let corrupted = Arc::new(AtomicBool::new(false));
        let corrupted_clone = corrupted.clone();

        // Watcher thread: continuously polls fd 0 to detect corruption.
        // fcntl(0, F_GETFD) returns -1 if fd 0 is closed/replaced with a pipe
        // that has already been consumed.
        let watcher = std::thread::spawn(move || {
            for _ in 0..2000 {
                let r = rustix::io::fcntl_getfd(unsafe { std::os::fd::BorrowedFd::borrow_raw(0) });
                if r.is_err() {
                    corrupted_clone.store(true, Ordering::Relaxed);
                }
                std::thread::sleep(std::time::Duration::from_micros(50));
            }
        });

        // Run 20 heredoc commands via sinks on a background thread, mirroring
        // how nerv's epsh tool runs commands.
        let worker = std::thread::spawn(move || {
            for i in 0..20 {
                let out: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
                let out2 = out.clone();
                let script = format!("python3 - << 'PYEOF'\nprint('iter {i}')\nPYEOF");
                let mut shell = Shell::builder()
                    .stdout_sink(Arc::new(Mutex::new(crate::eval::tests::VecSink(out2))))
                    .stderr_sink(Arc::new(Mutex::new(std::io::sink())))
                    .build();
                let status = shell.run_script(&script);
                assert_eq!(status, 0, "iter {i} failed");
                let output = String::from_utf8_lossy(&out.lock().unwrap()).into_owned();
                assert!(
                    output.contains(&format!("iter {i}")),
                    "bad output at iter {i}: {output:?}"
                );
            }
        });

        worker.join().unwrap();
        watcher.join().unwrap();

        assert!(
            !corrupted.load(Ordering::Relaxed),
            "fd 0 was corrupted during heredoc execution (dup2 race)"
        );
    }

    pub(super) struct VecSink(pub Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for VecSink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
}
