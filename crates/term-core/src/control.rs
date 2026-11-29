use serde_json::{Map, Value, json};
use std::fmt;

pub const MAX_REQUEST_LINE_BYTES: usize = 1024 * 1024;
pub const PROTOCOL_VERSION: u64 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ControlDirection {
    Right,
    Down,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextScope {
    Screen,
    LastBlock,
}

/// Window chrome named by the `ui` command: `up` is the friendly mode of
/// `nulix up`, `classic` the plain look.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ControlUiMode {
    Up,
    Classic,
}

impl ControlUiMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Classic => "classic",
        }
    }
}

/// Builds the `ui` command result: the window mode after the request.
pub fn ui_result(mode: ControlUiMode) -> Value {
    json!({ "mode": mode.as_str() })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ControlCommand {
    List,
    NewTab,
    Split {
        pane: Option<u64>,
        direction: ControlDirection,
    },
    Focus {
        pane: u64,
    },
    Close {
        pane: u64,
    },
    SendText {
        pane: Option<u64>,
        text: String,
    },
    GetText {
        pane: Option<u64>,
        scope: TextScope,
    },
    /// Describes one shell-integration block of a pane (`block` is its id;
    /// `None` selects the newest block that ran a command).
    Block {
        pane: Option<u64>,
        block: Option<u64>,
    },
    /// Stops a persistent `nulix-server` session; windows refuse it.
    Shutdown,
    /// Upgrades this connection to the attach stream (`crate::attach`) of a
    /// `nulix-server` session; windows refuse it.
    Attach,
    /// Queries the window's UI mode (`mode: None`) or switches it; the result
    /// is [`ui_result`] of the mode after the request.
    Ui {
        mode: Option<ControlUiMode>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ControlRequest {
    pub id: u64,
    pub command: ControlCommand,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ControlErrorCode {
    MalformedJson,
    UnknownVersion,
    UnknownCommand,
    MissingArguments,
    InvalidArguments,
    LineTooLarge,
    Timeout,
    Unavailable,
    NotFound,
    /// The requested item existed but was discarded (for example a block whose
    /// scrollback was evicted).
    Evicted,
    OperationRefused,
    Internal,
}

impl ControlErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MalformedJson => "MALFORMED_JSON",
            Self::UnknownVersion => "UNKNOWN_VERSION",
            Self::UnknownCommand => "UNKNOWN_COMMAND",
            Self::MissingArguments => "MISSING_ARGUMENTS",
            Self::InvalidArguments => "INVALID_ARGUMENTS",
            Self::LineTooLarge => "LINE_TOO_LARGE",
            Self::Timeout => "TIMEOUT",
            Self::Unavailable => "UNAVAILABLE",
            Self::NotFound => "NOT_FOUND",
            Self::Evicted => "EVICTED",
            Self::OperationRefused => "OPERATION_REFUSED",
            Self::Internal => "INTERNAL",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ControlError {
    pub id: Option<u64>,
    pub code: ControlErrorCode,
    pub message: String,
}

impl ControlError {
    pub fn new(code: ControlErrorCode, message: impl Into<String>) -> Self {
        Self {
            id: None,
            code,
            message: message.into(),
        }
    }

    pub fn for_request(
        id: Option<u64>,
        code: ControlErrorCode,
        message: impl Into<String>,
    ) -> Self {
        Self {
            id,
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for ControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for ControlError {}

#[derive(Clone, Debug, PartialEq)]
pub enum ControlOutcome {
    Success(Value),
    Failure(ControlError),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ControlResponse {
    pub id: Option<u64>,
    pub outcome: ControlOutcome,
}

fn error_from_value(id: Option<u64>, code: &str, message: &str) -> ControlError {
    let code = match code {
        "MALFORMED_JSON" => ControlErrorCode::MalformedJson,
        "UNKNOWN_VERSION" => ControlErrorCode::UnknownVersion,
        "UNKNOWN_COMMAND" => ControlErrorCode::UnknownCommand,
        "MISSING_ARGUMENTS" => ControlErrorCode::MissingArguments,
        "INVALID_ARGUMENTS" => ControlErrorCode::InvalidArguments,
        "LINE_TOO_LARGE" => ControlErrorCode::LineTooLarge,
        "TIMEOUT" => ControlErrorCode::Timeout,
        "UNAVAILABLE" => ControlErrorCode::Unavailable,
        "NOT_FOUND" => ControlErrorCode::NotFound,
        "EVICTED" => ControlErrorCode::Evicted,
        "OPERATION_REFUSED" => ControlErrorCode::OperationRefused,
        _ => ControlErrorCode::Internal,
    };
    ControlError::for_request(id, code, message)
}

fn raw_id(value: &Value) -> Option<u64> {
    value.get("id").and_then(Value::as_u64)
}

fn required_u64(object: &Map<String, Value>, key: &str) -> Result<u64, ControlErrorCode> {
    let Some(value) = object.get(key) else {
        return Err(ControlErrorCode::MissingArguments);
    };
    value.as_u64().ok_or(ControlErrorCode::InvalidArguments)
}

fn optional_u64(object: &Map<String, Value>, key: &str) -> Result<Option<u64>, ControlErrorCode> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or(ControlErrorCode::InvalidArguments),
    }
}

fn allowed_fields(object: &Map<String, Value>, fields: &[&str]) -> bool {
    object.keys().all(|key| fields.contains(&key.as_str()))
}

fn command_from_object(object: &Map<String, Value>) -> Result<ControlCommand, ControlErrorCode> {
    let command = object.get("cmd").and_then(Value::as_str).ok_or_else(|| {
        if object.contains_key("cmd") {
            ControlErrorCode::InvalidArguments
        } else {
            ControlErrorCode::MissingArguments
        }
    })?;
    let base = ["v", "id", "cmd"];
    match command {
        "list" if allowed_fields(object, &base) => Ok(ControlCommand::List),
        "new-tab" if allowed_fields(object, &base) => Ok(ControlCommand::NewTab),
        "shutdown" if allowed_fields(object, &base) => Ok(ControlCommand::Shutdown),
        "attach" if allowed_fields(object, &base) => Ok(ControlCommand::Attach),
        "split" => {
            if !allowed_fields(object, &["v", "id", "cmd", "pane", "direction"]) {
                return Err(ControlErrorCode::InvalidArguments);
            }
            let direction = match object.get("direction") {
                Some(Value::String(direction)) if direction == "right" => ControlDirection::Right,
                Some(Value::String(direction)) if direction == "down" => ControlDirection::Down,
                Some(_) => return Err(ControlErrorCode::InvalidArguments),
                None => return Err(ControlErrorCode::MissingArguments),
            };
            Ok(ControlCommand::Split {
                pane: optional_u64(object, "pane")?,
                direction,
            })
        }
        "focus" | "close" => {
            if !allowed_fields(object, &["v", "id", "cmd", "pane"]) {
                return Err(ControlErrorCode::InvalidArguments);
            }
            let pane = required_u64(object, "pane")?;
            if command == "focus" {
                Ok(ControlCommand::Focus { pane })
            } else {
                Ok(ControlCommand::Close { pane })
            }
        }
        "send-text" => {
            if !allowed_fields(object, &["v", "id", "cmd", "pane", "text"]) {
                return Err(ControlErrorCode::InvalidArguments);
            }
            let text = object.get("text").and_then(Value::as_str).ok_or_else(|| {
                if object.contains_key("text") {
                    ControlErrorCode::InvalidArguments
                } else {
                    ControlErrorCode::MissingArguments
                }
            })?;
            Ok(ControlCommand::SendText {
                pane: optional_u64(object, "pane")?,
                text: text.to_owned(),
            })
        }
        "get-text" => {
            if !allowed_fields(object, &["v", "id", "cmd", "pane", "scope"]) {
                return Err(ControlErrorCode::InvalidArguments);
            }
            let scope = match object.get("scope") {
                None => TextScope::Screen,
                Some(Value::String(scope)) if scope == "screen" => TextScope::Screen,
                Some(Value::String(scope)) if scope == "last-block" => TextScope::LastBlock,
                Some(_) => return Err(ControlErrorCode::InvalidArguments),
            };
            Ok(ControlCommand::GetText {
                pane: optional_u64(object, "pane")?,
                scope,
            })
        }
        "block" => {
            if !allowed_fields(object, &["v", "id", "cmd", "pane", "block"]) {
                return Err(ControlErrorCode::InvalidArguments);
            }
            Ok(ControlCommand::Block {
                pane: optional_u64(object, "pane")?,
                block: optional_u64(object, "block")?,
            })
        }
        "ui" => {
            if !allowed_fields(object, &["v", "id", "cmd", "mode"]) {
                return Err(ControlErrorCode::InvalidArguments);
            }
            let mode = match object.get("mode") {
                None => None,
                Some(Value::String(mode)) if mode == "up" => Some(ControlUiMode::Up),
                Some(Value::String(mode)) if mode == "classic" => Some(ControlUiMode::Classic),
                Some(_) => return Err(ControlErrorCode::InvalidArguments),
            };
            Ok(ControlCommand::Ui { mode })
        }
        "list" | "new-tab" | "shutdown" | "attach" => Err(ControlErrorCode::InvalidArguments),
        _ => Err(ControlErrorCode::UnknownCommand),
    }
}

/// Ends the `NOT_FOUND` message of a `block` request for a pane that has not
/// run any command yet; `nulixctl wait` keeps polling on it.
pub const NO_COMMAND_BLOCK: &str = "has not run a command";

/// Builds the `block` command result for one pane's model, shared by the
/// window and the session server. Missing blocks map to `NOT_FOUND` and
/// discarded ones to `EVICTED`; text no longer retained is reported through
/// `command_unavailable`, never as partial text.
pub fn block_result(
    pane: u64,
    model: &crate::model::Model,
    block: Option<u64>,
) -> Result<Value, (ControlErrorCode, String)> {
    use crate::blocks::{BlockLookupError, BlockQuery, BlockState};
    use crate::model::BlockText;
    let query = block.map_or(BlockQuery::Last, BlockQuery::Id);
    let metadata = model.block_metadata(query).map_err(|error| match error {
        BlockLookupError::NotFound(id) => (
            ControlErrorCode::NotFound,
            format!("block {id} does not exist in pane {pane}"),
        ),
        BlockLookupError::Evicted(id) => (
            ControlErrorCode::Evicted,
            format!("block {id} of pane {pane} was evicted"),
        ),
        BlockLookupError::NoCommandBlock => (
            ControlErrorCode::NotFound,
            format!("pane {pane} {NO_COMMAND_BLOCK}"),
        ),
    })?;
    let millis = |time: Option<std::time::SystemTime>| {
        time.and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|elapsed| elapsed.as_millis() as u64)
    };
    let mut result = Map::from_iter([
        ("pane".to_owned(), json!(pane)),
        ("id".to_owned(), json!(metadata.id)),
        (
            "state".to_owned(),
            json!(match metadata.state {
                BlockState::Prompt => "prompt",
                BlockState::Input => "input",
                BlockState::Running => "running",
                BlockState::Finished => "finished",
                BlockState::Cancelled => "cancelled",
            }),
        ),
        (
            "cwd".to_owned(),
            json!(
                metadata
                    .cwd
                    .as_ref()
                    .map(|cwd| String::from_utf8_lossy(&cwd.path).into_owned())
            ),
        ),
        ("exit_status".to_owned(), json!(metadata.exit_status)),
        (
            "started_at_ms".to_owned(),
            json!(millis(metadata.started_at)),
        ),
        (
            "finished_at_ms".to_owned(),
            json!(millis(metadata.finished_at)),
        ),
        (
            "duration_ms".to_owned(),
            json!(
                metadata
                    .duration()
                    .map(|elapsed| elapsed.as_millis() as u64)
            ),
        ),
    ]);
    match metadata.command {
        BlockText::Available(text) => {
            result.insert("command".to_owned(), json!(text));
        }
        BlockText::Unavailable(reason) => {
            result.insert("command".to_owned(), Value::Null);
            result.insert("command_unavailable".to_owned(), json!(reason.as_str()));
        }
    }
    Ok(Value::Object(result))
}

/// A live pane as the `list` command describes it.
#[derive(Clone, Copy)]
pub struct ListPane<'a> {
    pub cwd: &'a std::path::Path,
    pub title: &'a str,
    pub model: &'a crate::model::Model,
}

/// Builds one pane entry of the `list` command result, shared by the window
/// and the session server so both report the same fields. A pane id with no
/// live pane (`None`) reports an empty cwd and title, state `unknown`, and a
/// null `last_exit_status`.
pub fn list_pane_entry(id: u64, focused: bool, pane: Option<ListPane<'_>>) -> Value {
    json!({
        "id": id,
        "cwd": pane.map(|pane| pane.cwd.to_string_lossy().into_owned()).unwrap_or_default(),
        "title": pane.map(|pane| pane.title.to_owned()).unwrap_or_default(),
        "focused": focused,
        "state": pane.map_or("unknown", |pane| pane.model.blocks().activity().as_str()),
        "last_exit_status": pane.and_then(|pane| pane.model.blocks().last_exit_status()),
    })
}

pub fn parse_request(line: &[u8]) -> Result<ControlRequest, ControlError> {
    if line.len() > MAX_REQUEST_LINE_BYTES {
        return Err(ControlError::new(
            ControlErrorCode::LineTooLarge,
            "request line exceeds 1 MiB",
        ));
    }
    let content = line.strip_suffix(b"\n").unwrap_or(line);
    let content = content.strip_suffix(b"\r").unwrap_or(content);
    let value: Value = serde_json::from_slice(content).map_err(|_| {
        ControlError::new(ControlErrorCode::MalformedJson, "malformed JSON request")
    })?;
    let Some(object) = value.as_object() else {
        return Err(ControlError::new(
            ControlErrorCode::InvalidArguments,
            "request must be a JSON object",
        ));
    };
    let id = raw_id(&value);
    let version = object
        .get("v")
        .ok_or_else(|| {
            ControlError::for_request(
                id,
                ControlErrorCode::MissingArguments,
                "missing protocol version",
            )
        })?
        .as_u64()
        .ok_or_else(|| {
            ControlError::for_request(
                id,
                ControlErrorCode::InvalidArguments,
                "protocol version must be an unsigned integer",
            )
        })?;
    if version != PROTOCOL_VERSION {
        return Err(ControlError::for_request(
            id,
            ControlErrorCode::UnknownVersion,
            "unsupported protocol version",
        ));
    }
    let id = object
        .get("id")
        .ok_or_else(|| {
            ControlError::for_request(
                None,
                ControlErrorCode::MissingArguments,
                "missing request id",
            )
        })?
        .as_u64()
        .ok_or_else(|| {
            ControlError::for_request(
                None,
                ControlErrorCode::InvalidArguments,
                "request id must be an unsigned integer",
            )
        })?;
    let command = command_from_object(object)
        .map_err(|code| ControlError::for_request(Some(id), code, "invalid command arguments"))?;
    Ok(ControlRequest { id, command })
}

pub fn serialize_request(request: &ControlRequest) -> Result<Vec<u8>, serde_json::Error> {
    let mut object = Map::from_iter([
        ("v".to_owned(), json!(PROTOCOL_VERSION)),
        ("id".to_owned(), json!(request.id)),
    ]);
    let (name, args) = match &request.command {
        ControlCommand::List => ("list", Vec::new()),
        ControlCommand::NewTab => ("new-tab", Vec::new()),
        ControlCommand::Shutdown => ("shutdown", Vec::new()),
        ControlCommand::Attach => ("attach", Vec::new()),
        ControlCommand::Split { pane, direction } => {
            let mut args = Vec::new();
            if let Some(pane) = pane {
                args.push(("pane", json!(pane)));
            }
            args.push((
                "direction",
                json!(match direction {
                    ControlDirection::Right => "right",
                    ControlDirection::Down => "down",
                }),
            ));
            ("split", args)
        }
        ControlCommand::Ui { mode } => (
            "ui",
            mode.map(|mode| vec![("mode", json!(mode.as_str()))])
                .unwrap_or_default(),
        ),
        ControlCommand::Focus { pane } => ("focus", vec![("pane", json!(pane))]),
        ControlCommand::Close { pane } => ("close", vec![("pane", json!(pane))]),
        ControlCommand::SendText { pane, text } => {
            let mut args = Vec::new();
            if let Some(pane) = pane {
                args.push(("pane", json!(pane)));
            }
            args.push(("text", json!(text)));
            ("send-text", args)
        }
        ControlCommand::Block { pane, block } => {
            let mut args = Vec::new();
            if let Some(pane) = pane {
                args.push(("pane", json!(pane)));
            }
            if let Some(block) = block {
                args.push(("block", json!(block)));
            }
            ("block", args)
        }
        ControlCommand::GetText { pane, scope } => {
            let mut args = Vec::new();
            if let Some(pane) = pane {
                args.push(("pane", json!(pane)));
            }
            args.push((
                "scope",
                json!(match scope {
                    TextScope::Screen => "screen",
                    TextScope::LastBlock => "last-block",
                }),
            ));
            ("get-text", args)
        }
    };
    object.insert("cmd".to_owned(), json!(name));
    for (key, value) in args {
        object.insert(key.to_owned(), value);
    }
    let mut bytes = serde_json::to_vec(&Value::Object(object))?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub fn serialize_response(response: &ControlResponse) -> Result<Vec<u8>, serde_json::Error> {
    let value = match &response.outcome {
        ControlOutcome::Success(result) => {
            json!({ "v": PROTOCOL_VERSION, "id": response.id, "ok": true, "result": result })
        }
        ControlOutcome::Failure(error) => {
            json!({ "v": PROTOCOL_VERSION, "id": response.id.or(error.id), "ok": false, "error": { "code": error.code.as_str(), "message": error.message } })
        }
    };
    let mut bytes = serde_json::to_vec(&value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub fn parse_response(line: &[u8]) -> Result<ControlResponse, ControlError> {
    let content = line.strip_suffix(b"\n").unwrap_or(line);
    let content = content.strip_suffix(b"\r").unwrap_or(content);
    let value: Value = serde_json::from_slice(content).map_err(|_| {
        ControlError::new(ControlErrorCode::MalformedJson, "malformed JSON response")
    })?;
    let object = value.as_object().ok_or_else(|| {
        ControlError::new(
            ControlErrorCode::InvalidArguments,
            "response must be a JSON object",
        )
    })?;
    let id = object.get("id").and_then(Value::as_u64);
    if object.get("v").and_then(Value::as_u64) != Some(PROTOCOL_VERSION) {
        return Err(ControlError::for_request(
            id,
            ControlErrorCode::UnknownVersion,
            "unsupported response version",
        ));
    }
    match object.get("ok").and_then(Value::as_bool) {
        Some(true) => Ok(ControlResponse {
            id,
            outcome: ControlOutcome::Success(object.get("result").cloned().unwrap_or(Value::Null)),
        }),
        Some(false) => {
            let error = object
                .get("error")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    ControlError::for_request(
                        id,
                        ControlErrorCode::InvalidArguments,
                        "response error is missing",
                    )
                })?;
            let code = error.get("code").and_then(Value::as_str).ok_or_else(|| {
                ControlError::for_request(
                    id,
                    ControlErrorCode::InvalidArguments,
                    "response error code is missing",
                )
            })?;
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ControlError::for_request(
                        id,
                        ControlErrorCode::InvalidArguments,
                        "response error message is missing",
                    )
                })?;
            Ok(ControlResponse {
                id,
                outcome: ControlOutcome::Failure(error_from_value(id, code, message)),
            })
        }
        None => Err(ControlError::for_request(
            id,
            ControlErrorCode::InvalidArguments,
            "response ok flag must be a boolean",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ControlCommand, ControlDirection, ControlErrorCode, MAX_REQUEST_LINE_BYTES, TextScope,
        parse_request,
    };

    fn parse(source: &str) -> Result<super::ControlRequest, super::ControlError> {
        parse_request(source.as_bytes())
    }

    #[test]
    fn parses_every_v1_command_and_its_optional_defaults() {
        let cases = [
            (r#"{"v":1,"id":1,"cmd":"list"}"#, ControlCommand::List),
            (r#"{"v":1,"id":2,"cmd":"new-tab"}"#, ControlCommand::NewTab),
            (
                r#"{"v":1,"id":9,"cmd":"shutdown"}"#,
                ControlCommand::Shutdown,
            ),
            (r#"{"v":1,"id":10,"cmd":"attach"}"#, ControlCommand::Attach),
            (
                r#"{"v":1,"id":3,"cmd":"split","direction":"right"}"#,
                ControlCommand::Split {
                    pane: None,
                    direction: ControlDirection::Right,
                },
            ),
            (
                r#"{"v":1,"id":4,"cmd":"focus","pane":7}"#,
                ControlCommand::Focus { pane: 7 },
            ),
            (
                r#"{"v":1,"id":5,"cmd":"close","pane":7}"#,
                ControlCommand::Close { pane: 7 },
            ),
            (
                r#"{"v":1,"id":6,"cmd":"send-text","text":"echo hi\n"}"#,
                ControlCommand::SendText {
                    pane: None,
                    text: "echo hi\n".into(),
                },
            ),
            (
                r#"{"v":1,"id":7,"cmd":"get-text"}"#,
                ControlCommand::GetText {
                    pane: None,
                    scope: TextScope::Screen,
                },
            ),
        ];

        for (source, expected) in cases {
            assert_eq!(parse(source).unwrap().command, expected, "{source}");
        }
    }

    #[test]
    fn distinguishes_protocol_error_classes() {
        let cases = [
            ("{", ControlErrorCode::MalformedJson),
            (
                r#"{"v":2,"id":1,"cmd":"list"}"#,
                ControlErrorCode::UnknownVersion,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"unknown"}"#,
                ControlErrorCode::UnknownCommand,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"focus"}"#,
                ControlErrorCode::MissingArguments,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"focus","pane":"bad"}"#,
                ControlErrorCode::InvalidArguments,
            ),
        ];

        for (source, code) in cases {
            assert_eq!(parse(source).unwrap_err().code, code, "{source}");
        }
    }

    #[test]
    fn validates_each_command_argument_shape() {
        let cases = [
            (
                r#"{"v":1,"id":1,"cmd":"split"}"#,
                ControlErrorCode::MissingArguments,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"split","direction":"left"}"#,
                ControlErrorCode::InvalidArguments,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"send-text"}"#,
                ControlErrorCode::MissingArguments,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"send-text","text":1}"#,
                ControlErrorCode::InvalidArguments,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"focus"}"#,
                ControlErrorCode::MissingArguments,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"focus","pane":-1}"#,
                ControlErrorCode::InvalidArguments,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"close"}"#,
                ControlErrorCode::MissingArguments,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"close","pane":"one"}"#,
                ControlErrorCode::InvalidArguments,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"new-tab","extra":true}"#,
                ControlErrorCode::InvalidArguments,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"get-text","scope":null}"#,
                ControlErrorCode::InvalidArguments,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"get-text","scope":"all"}"#,
                ControlErrorCode::InvalidArguments,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"list","extra":true}"#,
                ControlErrorCode::InvalidArguments,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"shutdown","pane":1}"#,
                ControlErrorCode::InvalidArguments,
            ),
            (
                r#"{"v":1,"id":1,"cmd":"attach","session":"x"}"#,
                ControlErrorCode::InvalidArguments,
            ),
        ];

        for (source, code) in cases {
            assert_eq!(parse(source).unwrap_err().code, code, "{source}");
        }
    }

    #[test]
    fn serializer_round_trips_requests_and_response_errors() {
        let request = super::ControlRequest {
            id: 23,
            command: ControlCommand::GetText {
                pane: Some(9),
                scope: TextScope::LastBlock,
            },
        };
        let bytes = super::serialize_request(&request).unwrap();
        assert_eq!(bytes.iter().filter(|byte| **byte == b'\n').count(), 1);
        assert_eq!(parse_request(&bytes).unwrap(), request);
        let response = super::ControlResponse {
            id: Some(23),
            outcome: super::ControlOutcome::Failure(super::ControlError::for_request(
                Some(23),
                ControlErrorCode::NotFound,
                "missing pane",
            )),
        };
        let bytes = super::serialize_response(&response).unwrap();
        assert_eq!(super::parse_response(&bytes).unwrap(), response);
    }

    #[test]
    fn block_command_parses_round_trips_and_rejects_bad_ids() {
        assert_eq!(
            parse(r#"{"v":1,"id":3,"cmd":"block"}"#).unwrap().command,
            ControlCommand::Block {
                pane: None,
                block: None
            }
        );
        let request = super::ControlRequest {
            id: 4,
            command: ControlCommand::Block {
                pane: Some(2),
                block: Some(5),
            },
        };
        let bytes = super::serialize_request(&request).unwrap();
        assert_eq!(parse_request(&bytes).unwrap(), request);
        for source in [
            r#"{"v":1,"id":1,"cmd":"block","block":"x"}"#,
            r#"{"v":1,"id":1,"cmd":"block","scope":"screen"}"#,
        ] {
            assert_eq!(
                parse(source).unwrap_err().code,
                ControlErrorCode::InvalidArguments,
                "{source}"
            );
        }
        let response = super::ControlResponse {
            id: Some(4),
            outcome: super::ControlOutcome::Failure(super::ControlError::for_request(
                Some(4),
                ControlErrorCode::Evicted,
                "block 1 was evicted",
            )),
        };
        let bytes = super::serialize_response(&response).unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("\"EVICTED\""));
        assert_eq!(super::parse_response(&bytes).unwrap(), response);
    }

    #[test]
    fn block_result_describes_a_block_or_names_why_it_is_missing() {
        use std::time::{Duration, UNIX_EPOCH};
        let at = |millis| UNIX_EPOCH + Duration::from_millis(millis);
        let mut model = crate::model::Model::new(20, 4);
        model.feed_at(b"\x1b]7;file://box/srv\x1b\\", at(1_000));
        model.feed_at(b"\x1b]133;A\x1b\\$ \x1b]133;B\x1b\\make\r\n", at(1_000));
        model.feed_at(b"\x1b]133;C\x1b\\", at(1_500));
        model.feed_at(b"\x1b]133;D;2\x1b\\", at(4_000));
        assert_eq!(
            super::block_result(7, &model, None).unwrap(),
            serde_json::json!({
                "pane": 7,
                "id": 1,
                "state": "finished",
                "command": "make",
                "cwd": "/srv",
                "exit_status": 2,
                "started_at_ms": 1_500,
                "finished_at_ms": 4_000,
                "duration_ms": 2_500,
            })
        );
        assert_eq!(
            super::block_result(7, &model, Some(9)).unwrap_err(),
            (
                ControlErrorCode::NotFound,
                "block 9 does not exist in pane 7".to_owned()
            )
        );
        assert_eq!(
            super::block_result(7, &crate::model::Model::new(20, 4), None).unwrap_err(),
            (
                ControlErrorCode::NotFound,
                "pane 7 has not run a command".to_owned()
            )
        );

        let mut evicted = crate::model::Model::with_scrollback_limit(12, 2, 1);
        evicted.feed(
            b"\x1b]133;A\x1b\\\x1b]133;B\x1b\\cmd\r\n\x1b]133;C\x1b\\a\r\nb\r\nc\x1b]133;D;0\x1b\\",
        );
        let result = super::block_result(1, &evicted, None).unwrap();
        assert_eq!(result["command"], serde_json::Value::Null);
        assert_eq!(result["command_unavailable"], "anchors-missing");
        assert!(result["duration_ms"].as_u64().is_some());
    }

    #[test]
    fn list_pane_entry_describes_a_pane_or_falls_back_to_defaults() {
        use super::{ListPane, list_pane_entry};
        let mut model = crate::model::Model::new(20, 4);
        model.feed(b"\x1b]133;A\x1b\\$ \x1b]133;B\x1b\\false\r\n\x1b]133;C\x1b\\");
        model.feed(b"\x1b]133;D;1\x1b\\\x1b]133;A\x1b\\$ ");
        let pane = ListPane {
            cwd: std::path::Path::new("/srv/app"),
            title: "build",
            model: &model,
        };
        let entry = list_pane_entry(3, true, Some(pane));
        assert_eq!(
            entry,
            serde_json::json!({
                "id": 3,
                "cwd": "/srv/app",
                "title": "build",
                "focused": true,
                "state": "idle",
                "last_exit_status": 1,
            })
        );
        assert_eq!(
            serde_json::to_string(&entry).unwrap(),
            r#"{"cwd":"/srv/app","focused":true,"id":3,"last_exit_status":1,"state":"idle","title":"build"}"#
        );

        let mut running = crate::model::Model::new(20, 4);
        running.feed(b"\x1b]133;A\x1b\\$ \x1b]133;B\x1b\\sleep 9\r\n\x1b]133;C\x1b\\");
        let entry = list_pane_entry(
            4,
            false,
            Some(ListPane {
                cwd: std::path::Path::new(""),
                title: "",
                model: &running,
            }),
        );
        assert_eq!(entry["state"], "running");
        assert_eq!(entry["last_exit_status"], serde_json::Value::Null);

        assert_eq!(
            list_pane_entry(9, false, None),
            serde_json::json!({
                "id": 9,
                "cwd": "",
                "title": "",
                "focused": false,
                "state": "unknown",
                "last_exit_status": null,
            })
        );
    }

    #[test]
    fn ui_command_queries_or_sets_the_window_mode() {
        use super::{ControlUiMode, ui_result};
        assert_eq!(
            parse(r#"{"v":1,"id":1,"cmd":"ui"}"#).unwrap().command,
            ControlCommand::Ui { mode: None }
        );
        assert_eq!(
            parse(r#"{"v":1,"id":2,"cmd":"ui","mode":"up"}"#)
                .unwrap()
                .command,
            ControlCommand::Ui {
                mode: Some(ControlUiMode::Up)
            }
        );
        assert_eq!(
            parse(r#"{"v":1,"id":3,"cmd":"ui","mode":"classic"}"#)
                .unwrap()
                .command,
            ControlCommand::Ui {
                mode: Some(ControlUiMode::Classic)
            }
        );
        for mode in [None, Some(ControlUiMode::Up), Some(ControlUiMode::Classic)] {
            let request = super::ControlRequest {
                id: 8,
                command: ControlCommand::Ui { mode },
            };
            let bytes = super::serialize_request(&request).unwrap();
            assert_eq!(parse_request(&bytes).unwrap(), request);
        }
        assert_eq!(
            super::serialize_request(&super::ControlRequest {
                id: 8,
                command: ControlCommand::Ui { mode: None },
            })
            .unwrap(),
            b"{\"cmd\":\"ui\",\"id\":8,\"v\":1}\n".to_vec()
        );
        for source in [
            r#"{"v":1,"id":1,"cmd":"ui","mode":"down"}"#,
            r#"{"v":1,"id":1,"cmd":"ui","mode":"Up"}"#,
            r#"{"v":1,"id":1,"cmd":"ui","mode":1}"#,
            r#"{"v":1,"id":1,"cmd":"ui","mode":null}"#,
            r#"{"v":1,"id":1,"cmd":"ui","pane":1}"#,
        ] {
            assert_eq!(
                parse(source).unwrap_err().code,
                ControlErrorCode::InvalidArguments,
                "{source}"
            );
        }
        assert_eq!(
            ui_result(ControlUiMode::Up),
            serde_json::json!({"mode": "up"})
        );
        assert_eq!(
            ui_result(ControlUiMode::Classic),
            serde_json::json!({"mode": "classic"})
        );
    }

    #[test]
    fn rejects_a_request_line_above_one_mebibyte() {
        let mut request = format!(
            r#"{{"v":1,"id":1,"cmd":"list","pad":"{}"}}"#,
            "x".repeat(MAX_REQUEST_LINE_BYTES)
        );
        assert!(request.len() > MAX_REQUEST_LINE_BYTES);
        assert_eq!(
            parse_request(request.as_bytes()).unwrap_err().code,
            ControlErrorCode::LineTooLarge
        );
        request.clear();
    }
}
