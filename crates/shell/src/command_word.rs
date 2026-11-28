//! Shared shell command-name-position scanner built on `epsh`'s lexer.
//!
//! Used by interactive alias expansion (`crate::aliases`), Tab completion
//! (`crate::completion`), and syntax highlighting (`crate::highlighter`).

use epsh::ast::WordPart;
use epsh::lexer::{Lexer, PendingHereDoc, Token, parts_have_quoting, parts_to_text};

/// One unquoted literal word in command-name position, with char offsets.
pub(crate) struct CommandWord {
    pub(crate) name: String,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// Scanner state for finding command-name positions in one input text.
pub(crate) struct CommandPosition {
    expect_command: bool,
    redirection_target: bool,
    /// `Some(strip_tabs)` after `<<`/`<<-`, until the delimiter word.
    heredoc_delimiter: Option<bool>,
    pending_heredocs: Vec<PendingHereDoc>,
    /// After `case`, until the word `in`.
    case_header: bool,
    /// Between `in`/`;;` and the `)` that ends a case pattern list.
    case_patterns: bool,
    after_lparen: bool,
}

impl Default for CommandPosition {
    /// Every input text starts in command-name position.
    fn default() -> Self {
        Self {
            expect_command: true,
            redirection_target: false,
            heredoc_delimiter: None,
            pending_heredocs: Vec::new(),
            case_header: false,
            case_patterns: false,
            after_lparen: false,
        }
    }
}

impl CommandPosition {
    /// Whether the next word is in command-name position (not a redirection
    /// target, here-document delimiter, or `case` pattern).
    pub(crate) fn is_command_position(&self) -> bool {
        self.expect_command
            && !self.redirection_target
            && self.heredoc_delimiter.is_none()
            && !self.case_patterns
    }

    /// Raw `expect_command` flag at the end of a scanned fragment (for alias
    /// expansion recursion).
    pub(crate) fn expect_command(&self) -> bool {
        self.expect_command
    }

    fn separator(&mut self, expect_command: bool) {
        self.expect_command = expect_command;
        self.redirection_target = false;
        self.after_lparen = false;
    }
}

/// Scan `text` with `epsh`'s lexer, invoking `on_command_word` for each
/// unquoted literal word in command-name position. If the callback returns
/// `Some(next_expect_command)`, that overrides whether the next word is in
/// command-name position (used by alias expansion).
pub(crate) fn scan(
    text: &str,
    mut on_command_word: impl FnMut(CommandWord) -> Option<bool>,
) -> CommandPosition {
    let chars = text.chars().collect::<Vec<_>>();
    let mut lexer = Lexer::new(text);
    let mut state = CommandPosition::default();
    loop {
        lexer.recognize_reserved = state.is_command_position();
        let Ok((token, span)) = lexer.next_token() else {
            // Leave the rest for epsh to diagnose.
            break;
        };
        let start = span.offset.min(chars.len());
        let end = lexer.span().offset.min(chars.len());
        match token {
            Token::Eof => break,
            Token::Newline => {
                // Here-document bodies follow the newline; skip them whole.
                let mut failed = false;
                for heredoc in std::mem::take(&mut state.pending_heredocs) {
                    if lexer.read_heredoc_body(&heredoc).is_err() {
                        failed = true;
                        break;
                    }
                }
                if failed {
                    break;
                }
                state.separator(true);
            }
            Token::Word(parts, had_quoting) => {
                let io_number = !had_quoting
                    && literal(&parts)
                        .is_some_and(|text| text.bytes().all(|byte| byte.is_ascii_digit()))
                    && matches!(chars.get(end), Some('<' | '>'));
                if io_number {
                    continue;
                }
                if let Some(strip_tabs) = state.heredoc_delimiter.take() {
                    state.pending_heredocs.push(PendingHereDoc {
                        delimiter: parts_to_text(&parts).into(),
                        strip_tabs,
                        quoted: had_quoting || parts_have_quoting(&parts),
                    });
                    continue;
                }
                if std::mem::take(&mut state.redirection_target) {
                    continue;
                }
                let word = if had_quoting { None } else { literal(&parts) };
                if state.case_patterns {
                    if word.as_deref() == Some("esac") {
                        state.case_patterns = false;
                        state.expect_command = false;
                    }
                    continue;
                }
                if std::mem::take(&mut state.case_header) {
                    if word.as_deref() == Some("in") {
                        state.case_patterns = true;
                        continue;
                    }
                    state.case_header = true;
                }
                state.after_lparen = false;
                if !state.expect_command {
                    continue;
                }
                state.expect_command = false;
                let Some(name) = word else { continue };
                if let Some(next_expect_command) = on_command_word(CommandWord { name, start, end })
                {
                    state.expect_command = next_expect_command;
                }
            }
            Token::Assignment { name, value } => {
                if let Some(strip_tabs) = state.heredoc_delimiter.take() {
                    state.pending_heredocs.push(PendingHereDoc {
                        delimiter: format!("{name}={}", parts_to_text(&value)).into(),
                        strip_tabs,
                        quoted: parts_have_quoting(&value),
                    });
                } else {
                    // A prefix assignment keeps the command-name position.
                    state.redirection_target = false;
                }
            }
            token if state.case_patterns => {
                if token == Token::RParen {
                    state.case_patterns = false;
                    state.expect_command = true;
                }
            }
            Token::Semi | Token::Amp | Token::Pipe | Token::And | Token::Or => {
                state.separator(true);
            }
            Token::LParen => {
                state.separator(true);
                state.after_lparen = true;
            }
            Token::RParen => {
                // `name()` is a function definition: its body follows.
                let function_definition = state.after_lparen;
                state.separator(function_definition);
            }
            Token::SemiSemi => {
                state.separator(false);
                state.case_patterns = true;
            }
            Token::DLess | Token::DLessDash => {
                state.heredoc_delimiter = Some(token == Token::DLessDash);
            }
            token if token.is_redir() => state.redirection_target = true,
            Token::If
            | Token::Then
            | Token::Else
            | Token::Elif
            | Token::Do
            | Token::While
            | Token::Until
            | Token::Bang
            | Token::Lbrace => state.separator(true),
            Token::Case => {
                state.separator(false);
                state.case_header = true;
            }
            _ => state.separator(false),
        }
    }
    state
}

/// Whether a word immediately following `prefix` is in command-name position.
pub(crate) fn command_position(prefix: &str) -> bool {
    scan(prefix, |_| None).is_command_position()
}

/// The text of a word made of one unquoted literal part.
fn literal(parts: &[WordPart]) -> Option<String> {
    match parts {
        [WordPart::Literal(text)] => Some(text.to_shell_string()),
        _ => None,
    }
}
