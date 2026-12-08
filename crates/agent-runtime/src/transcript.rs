//! A Run's transcript, read from Pi's session file (D102).
//!
//! Pi keeps one JSONL file per session and appends every Run of it, so a Run is the
//! entries written between its start and its end. Lines we do not know are skipped:
//! a newer Pi may add entry types, and a transcript is for reading, not for replay.

use crate::lines::BoundedLines;
use control_plane_common::runtime::{Step, TranscriptEntry};
use control_plane_common::{Error, Result, SessionKey, Timestamp};
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;

/// Longest text of one step; the rest is cut, so a read of a large file stays light.
const MAX_TEXT: usize = 16 * 1024;

/// The longest session line read; a longer one is skipped. Images make lines long.
const MAX_LINE: usize = 16 * 1024 * 1024;
/// The most steps one transcript holds, however many the file claims.
const MAX_STEPS: usize = 10_000;

/// The steps of the session written within `from..=to`, oldest first.
///
/// The sessions directory is the agent's to write (G13): only regular files are read,
/// never through a symlink, and line by line.
pub(crate) async fn read(
    sessions: &Path,
    session: SessionKey,
    from: Timestamp,
    to: Timestamp,
) -> Result<Vec<TranscriptEntry>> {
    let suffix = format!("_{session}.jsonl");
    let mut files = Vec::new();
    let mut dir = match tokio::fs::read_dir(sessions).await {
        Ok(dir) => dir,
        // The agent never ran.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::internal(e)),
    };
    while let Some(entry) = dir.next_entry().await.map_err(Error::internal)? {
        if entry.file_name().to_string_lossy().ends_with(&suffix) {
            files.push(entry.path());
        }
    }
    files.sort();

    let mut steps = Vec::new();
    for path in files {
        let Some(file) = open_regular(&path).await? else {
            continue;
        };
        let mut lines = BoundedLines::new(file, MAX_LINE);
        while let Some(line) = lines.next().await.map_err(Error::internal)? {
            steps.extend(parse(&line, from, to));
            if steps.len() >= MAX_STEPS {
                steps.truncate(MAX_STEPS);
                return Ok(steps);
            }
        }
    }
    Ok(steps)
}

/// The file, if it is a regular one reached without a symlink. Non-blocking, so a
/// FIFO in its place cannot hang the read.
async fn open_regular(path: &Path) -> Result<Option<tokio::fs::File>> {
    use std::os::unix::fs::OpenOptionsExt;
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::internal(e)),
    };
    if !file.metadata().map_err(Error::internal)?.is_file() {
        return Ok(None);
    }
    Ok(Some(tokio::fs::File::from_std(file)))
}

/// The steps in one line of the session file, if it is a message within the Run.
fn parse(line: &[u8], from: Timestamp, to: Timestamp) -> Vec<TranscriptEntry> {
    let Ok(entry) = serde_json::from_slice::<Entry>(line) else {
        return Vec::new();
    };
    if entry.kind != "message" || !(from..=to).contains(&entry.timestamp) {
        return Vec::new();
    }
    let at = entry.timestamp;
    entry
        .message
        .map(steps_of)
        .unwrap_or_default()
        .into_iter()
        .map(|step| TranscriptEntry { at, step })
        .collect()
}

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "type")]
    kind: String,
    timestamp: Timestamp,
    message: Option<Value>,
}

fn steps_of(message: Value) -> Vec<Step> {
    let blocks = blocks(&message["content"]);
    match message["role"].as_str() {
        Some("user") => vec![prompt(texts(&blocks))],
        Some("assistant") => blocks
            .iter()
            .filter_map(|block| match block["type"].as_str()? {
                "text" => Some(answer(block["text"].as_str()?)),
                "thinking" => Some(thinking(block["thinking"].as_str()?)),
                "toolCall" => Some(Step::ToolCall {
                    tool: block["name"].as_str()?.to_owned(),
                    arguments: block["arguments"].clone(),
                }),
                _ => None,
            })
            .collect(),
        Some("toolResult") => {
            let (text, truncated) = cut(texts(&blocks));
            vec![Step::ToolResult {
                tool: message["toolName"].as_str().unwrap_or_default().to_owned(),
                text,
                truncated,
                is_error: message["isError"].as_bool().unwrap_or(false),
            }]
        }
        // System messages carry the prompt and tool loadout, which the card shows.
        _ => Vec::new(),
    }
}

/// Content is a string or a list of blocks.
fn blocks(content: &Value) -> Vec<Value> {
    match content {
        Value::String(text) => vec![serde_json::json!({ "type": "text", "text": text })],
        Value::Array(blocks) => blocks.clone(),
        _ => Vec::new(),
    }
}

fn texts(blocks: &[Value]) -> String {
    blocks
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn prompt(text: String) -> Step {
    let (text, truncated) = cut(text);
    Step::Prompt { text, truncated }
}

fn answer(text: &str) -> Step {
    let (text, truncated) = cut(text.to_owned());
    Step::Answer { text, truncated }
}

fn thinking(text: &str) -> Step {
    let (text, truncated) = cut(text.to_owned());
    Step::Thinking { text, truncated }
}

fn cut(mut text: String) -> (String, bool) {
    if text.len() <= MAX_TEXT {
        return (text, false);
    }
    let mut end = MAX_TEXT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    (text, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use control_plane_common::CorrelationId;

    fn at(iso: &str) -> Timestamp {
        serde_json::from_value(Value::String(iso.to_owned())).unwrap()
    }

    const SESSION: &str = r#"{"type":"session","version":3,"id":"chain-x","timestamp":"2026-11-20T10:00:00.000Z","cwd":"/agent/work"}
{"type":"message","id":"a","parentId":null,"timestamp":"2026-11-20T10:00:01.000Z","message":{"role":"user","content":"an earlier Run","timestamp":0}}
{"type":"message","id":"b","parentId":"a","timestamp":"2026-11-20T10:05:00.000Z","message":{"role":"system","content":"","timestamp":0}}
{"type":"message","id":"c","parentId":"b","timestamp":"2026-11-20T10:05:01.000Z","message":{"role":"user","content":[{"type":"text","text":"You have mail"}],"timestamp":0}}
{"type":"message","id":"d","parentId":"c","timestamp":"2026-11-20T10:05:02.000Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"read it"},{"type":"text","text":"Reading."},{"type":"toolCall","id":"t1","name":"read_messages","arguments":{"session":"chain-x"}}],"timestamp":0}}
{"type":"model_change","id":"e","parentId":"d","timestamp":"2026-11-20T10:05:03.000Z","provider":"p","modelId":"m"}
not json
{"type":"message","id":"f","parentId":"d","timestamp":"2026-11-20T10:05:04.000Z","message":{"role":"toolResult","toolCallId":"t1","toolName":"read_messages","content":[{"type":"text","text":"hi"}],"isError":true,"timestamp":0}}
"#;

    #[test]
    fn a_run_is_the_steps_within_its_time() {
        let (from, to) = (at("2026-11-20T10:05:00Z"), at("2026-11-20T10:06:00Z"));
        let steps: Vec<TranscriptEntry> = SESSION
            .lines()
            .flat_map(|line| parse(line.as_bytes(), from, to))
            .collect();
        let kinds: Vec<Step> = steps.into_iter().map(|e| e.step).collect();
        assert_eq!(
            kinds,
            [
                Step::Prompt {
                    text: "You have mail".to_owned(),
                    truncated: false
                },
                Step::Thinking {
                    text: "read it".to_owned(),
                    truncated: false
                },
                Step::Answer {
                    text: "Reading.".to_owned(),
                    truncated: false
                },
                Step::ToolCall {
                    tool: "read_messages".to_owned(),
                    arguments: serde_json::json!({ "session": "chain-x" }),
                },
                Step::ToolResult {
                    tool: "read_messages".to_owned(),
                    text: "hi".to_owned(),
                    truncated: false,
                    is_error: true,
                },
            ]
        );
    }

    #[tokio::test]
    async fn only_regular_files_are_read_never_through_a_symlink() {
        let dir = std::path::PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../target/test-transcripts"
        ))
        .join(CorrelationId::new().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let session = SessionKey::Chain(CorrelationId::new());
        let elsewhere = dir.join("someone-else.jsonl");
        std::fs::write(&elsewhere, SESSION).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.join(format!("1_{session}.jsonl"))).unwrap();
        std::os::unix::fs::symlink("/dev/zero", dir.join(format!("2_{session}.jsonl"))).unwrap();
        let (from, to) = (at("2026-11-20T10:00:00Z"), at("2026-11-20T11:00:00Z"));
        assert!(read(&dir, session, from, to).await.unwrap().is_empty());

        std::fs::copy(&elsewhere, dir.join(format!("3_{session}.jsonl"))).unwrap();
        assert_eq!(read(&dir, session, from, to).await.unwrap().len(), 6);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn long_texts_are_cut_on_a_char_boundary() {
        let (text, truncated) = cut("я".repeat(MAX_TEXT));
        assert!(truncated);
        assert!(text.len() <= MAX_TEXT);
        assert_eq!(cut("short".to_owned()), ("short".to_owned(), false));
    }
}
