mod aliases;
mod command_word;
mod completion;
mod highlighter;
mod history_hint;
mod jobs;
mod nulix_ui;
mod policy;
mod prompt;
mod repl;
mod sysinfo;
mod terminal;
mod vault;
mod vault_cmd;

fn main() {
    epsh::cli::run(Some(repl::run));
}
