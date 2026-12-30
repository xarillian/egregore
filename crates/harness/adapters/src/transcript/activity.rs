//! Finds when a session last acted, from the end of its transcripts.

use std::fs::{self, File};
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::mem;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use egregore_contracts::time::parse_rfc3339_epoch_secs;
use egregore_harness_core::HarnessKind;
use egregore_harness_core::transcript::NormalizedEvent;
use rustix::fs::{Mode, OFlags};

use super::events;

/// Bytes of the first block read from the end of a file.
const BLOCK: u64 = 64 * 1024;

/// Most bytes read from the end of one file. An agent names the path, so without a limit it could make the daemon read
/// any file on the machine to its start.
const MAX_READ: u64 = 64 * 1024 * 1024;

/// Returns the time of the newest tool call, tool result, or message from the agent in the session at `transcript`
/// (Unix epoch seconds), or `None` when it has none or the file does not exist yet. A user message, and any other record
/// that the harness writes, does not count. For Claude Code, the entries of the session's subagents count too.
///
/// It reads each file from its end, up to 64 MiB.
///
/// # Errors
///
/// Returns an error if a file cannot be read, or if one is not a regular file.
pub fn newest_entry_at(harness: HarnessKind, transcript: &Path, session_id: &str) -> io::Result<Option<u64>> {
    let mut files = Vec::new();
    for path in transcript_files(harness, transcript, session_id)? {
        if let Some(metadata) = unless_missing(fs::metadata(&path))? {
            files.push((epoch_secs(metadata.modified()?)?, path));
        }
    }
    files.sort();
    let mut newest = None;
    for (modified_at, path) in files.into_iter().rev() {
        // A file holds no entry newer than its last write.
        if newest.is_some_and(|newest| modified_at <= newest) {
            break;
        }
        if let Some(file) = open(&path)? {
            newest = newest.max(last_entry_at(harness, file)?);
        }
    }
    Ok(newest)
}

fn transcript_files(harness: HarnessKind, transcript: &Path, session_id: &str) -> io::Result<Vec<PathBuf>> {
    let mut files = vec![transcript.to_path_buf()];
    if let (HarnessKind::Claude, Some(project)) = (harness, transcript.parent()) {
        add_jsonl_files(&project.join(session_id).join("subagents"), &mut files)?;
    }
    Ok(files)
}

/// Adds each `.jsonl` file below `dir` to `files`, at any depth, since the agents of a workflow write to
/// `workflows/<id>/`. It follows no symbolic link to a directory, which could lead back to `dir`.
fn add_jsonl_files(dir: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    let Some(entries) = unless_missing(fs::read_dir(dir))? else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            add_jsonl_files(&path, files)?;
        } else if path.extension().is_some_and(|extension| extension == "jsonl") {
            files.push(path);
        }
    }
    Ok(())
}

/// Opens the regular file at `path`, or returns `None` when nothing is there.
fn open(path: &Path) -> io::Result<Option<File>> {
    // Without `NONBLOCK`, opening a named pipe waits for a writer.
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let opened = rustix::fs::open(path, flags, Mode::empty()).map_err(io::Error::from);
    let Some(file) = unless_missing(opened)?.map(File::from) else {
        return Ok(None);
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a regular file", path.display())));
    }
    Ok(Some(file))
}

fn unless_missing<T>(found: io::Result<T>) -> io::Result<Option<T>> {
    match found {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        found => found.map(Some),
    }
}

fn epoch_secs(at: SystemTime) -> io::Result<u64> {
    at.duration_since(UNIX_EPOCH).map(|since| since.as_secs()).map_err(io::Error::other)
}

/// Returns the time of the last entry in `file` that counts. A line that is not JSON is skipped, because the agent may
/// still be writing it.
fn last_entry_at(harness: HarnessKind, file: File) -> io::Result<Option<u64>> {
    let mut lines = LinesFromEnd::of(file)?;
    while let Some(line) = lines.previous()? {
        let entry_at = serde_json::from_slice(&line).ok().and_then(|record| acted_at(harness, &record));
        if entry_at.is_some() {
            return Ok(entry_at);
        }
    }
    Ok(None)
}

/// Returns the time of `record` when it holds something that the agent did.
fn acted_at(harness: HarnessKind, record: &serde_json::Value) -> Option<u64> {
    let acted = |event: &NormalizedEvent| matches!(event.kind.as_str(), "assistant" | "tool_call" | "tool_result");
    events(harness, record).iter().filter(|event| acted(event)).find_map(|event| parse_rfc3339_epoch_secs(&event.at))
}

/// The lines of a file, last to first.
struct LinesFromEnd {
    file: File,
    /// Where `held` starts in the file.
    start: u64,
    /// Where reading stops: the start of the file, or [`MAX_READ`] before its end.
    floor: u64,
    /// The size of the next block. It doubles while no line break is found, so that a long line is not copied once for
    /// each block.
    block: u64,
    /// Bytes read and not returned yet.
    held: Vec<u8>,
}

impl LinesFromEnd {
    fn of(file: File) -> io::Result<Self> {
        let end = file.metadata()?.len();
        Ok(Self { file, start: end, floor: end.saturating_sub(MAX_READ), block: BLOCK, held: Vec::new() })
    }

    /// Returns the line before the last one returned, or `None` at the start.
    fn previous(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            if let Some(line_break) = self.held.iter().rposition(|byte| *byte == b'\n') {
                let line = self.held.split_off(line_break + 1);
                self.held.truncate(line_break);
                self.block = BLOCK;
                return Ok(Some(line));
            }
            if self.start == self.floor {
                return Ok((!self.held.is_empty()).then(|| mem::take(&mut self.held)));
            }
            self.read_block()?;
        }
    }

    /// Puts the block before `held` in front of it.
    fn read_block(&mut self) -> io::Result<()> {
        let size = self.block.min(self.start - self.floor);
        self.start -= size;
        self.block *= 2;
        self.file.seek(SeekFrom::Start(self.start))?;
        let mut block = Vec::new();
        self.file.by_ref().take(size).read_to_end(&mut block)?;
        block.append(&mut self.held);
        self.held = block;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use egregore_harness_core::HarnessKind;
    use egregore_test_support::git::TempRepo;
    use proptest::prelude::*;
    use proptest::sample::select;
    use serde_json::{Value, json};

    use super::{BLOCK, acted_at, newest_entry_at};
    use egregore_contracts::time::rfc3339_utc;

    const SESSION: &str = "8ee3ad3c";

    #[derive(Debug, Clone, Copy)]
    enum Entry {
        ToolCall,
        ToolResult,
        Message,
        UserMessage,
        /// A message that the harness injected, or a queued prompt.
        Injected,
    }

    const ENTRIES: [Entry; 5] =
        [Entry::ToolCall, Entry::ToolResult, Entry::Message, Entry::UserMessage, Entry::Injected];

    /// Returns `entry` at `at` as `harness` writes it.
    fn record(harness: HarnessKind, entry: Entry, at: u64) -> Value {
        let at = rfc3339_utc(at).expect("time");
        match harness {
            HarnessKind::Claude => claude_record(entry, &at),
            HarnessKind::Antigravity => agy_record(entry, &at),
            HarnessKind::Pi => pi_record(entry, &at),
        }
    }

    fn claude_record(entry: Entry, at: &str) -> Value {
        let said = |role: &str, content: Value| json!({ "type": role, "timestamp": at, "message": { "role": role, "content": content } });
        match entry {
            Entry::ToolCall => {
                said("assistant", json!([{ "type": "tool_use", "id": "8", "name": "Bash", "input": {} }]))
            }
            Entry::ToolResult => said("user", json!([{ "type": "tool_result", "tool_use_id": "8", "content": "ok" }])),
            Entry::Message => said("assistant", json!([{ "type": "text", "text": "on it" }])),
            Entry::UserMessage => said("user", json!("carry on")),
            Entry::Injected => json!({
                "type": "attachment", "timestamp": at,
                "attachment": { "type": "queued_command", "prompt": "Egregore stall watch: you are the implementing agent" }
            }),
        }
    }

    fn agy_record(entry: Entry, at: &str) -> Value {
        let step = |source: &str, kind: &str, content: &str| json!({ "source": source, "type": kind, "status": "DONE", "created_at": at, "content": content });
        match entry {
            Entry::ToolCall => json!({
                "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": at,
                "tool_calls": [{ "name": "run_command", "args": {} }]
            }),
            Entry::ToolResult => step("MODEL", "GENERIC", "ok"),
            Entry::Message => step("MODEL", "PLANNER_RESPONSE", "on it"),
            Entry::UserMessage => step("USER_EXPLICIT", "USER_INPUT", "carry on"),
            Entry::Injected => step("SYSTEM_SDK", "SYSTEM_MESSAGE", "reminder"),
        }
    }

    fn pi_record(entry: Entry, at: &str) -> Value {
        let said = |role: &str, content: Value| json!({ "type": "message", "timestamp": at, "message": { "role": role, "content": content } });
        let text = |text: &str| json!([{ "type": "text", "text": text }]);
        match entry {
            Entry::ToolCall => {
                said("assistant", json!([{ "type": "toolCall", "id": "8", "name": "bash", "arguments": {} }]))
            }
            Entry::ToolResult => said("toolResult", text("ok")),
            Entry::Message => said("assistant", text("on it")),
            Entry::UserMessage => said("user", text("carry on")),
            Entry::Injected => said("system", text("reminder")),
        }
    }

    /// A project directory that holds the transcript of [`SESSION`].
    struct Project(TempRepo);

    impl Project {
        fn new() -> Self {
            Self(TempRepo::new("activity").expect("directory"))
        }

        fn write(&self, relative: &str, lines: &[Value]) {
            let lines: String = lines.iter().map(|line| format!("{line}\n")).collect();
            self.0.write(relative, &lines).expect("transcript");
        }

        fn newest(&self, harness: HarnessKind) -> std::io::Result<Option<u64>> {
            newest_entry_at(harness, &self.0.path.join("8ee3ad3c.jsonl"), SESSION)
        }
    }

    #[test]
    fn a_tool_call_a_tool_result_and_a_message_count_and_a_user_or_injected_message_does_not() {
        for harness in HarnessKind::ALL {
            // Setup
            let project = Project::new();

            // Execute
            let newest = ENTRIES.map(|entry| {
                project.write("8ee3ad3c.jsonl", &[record(harness, Entry::Message, 100), record(harness, entry, 200)]);
                project.newest(harness).expect("readable")
            });

            // Assert
            assert_eq!(newest, [Some(200), Some(200), Some(200), Some(100), Some(100)], "{harness:?}");
        }
    }

    #[test]
    fn what_claude_code_records_beside_the_conversation_does_not_count() {
        // Setup
        let project = Project::new();
        let at = rfc3339_utc(900).expect("time");
        let beside = ["queue-operation", "mode", "last-prompt"].map(|kind| json!({ "type": kind, "timestamp": at }));
        let entry = record(HarnessKind::Claude, Entry::ToolCall, 100);
        project.write("8ee3ad3c.jsonl", &[vec![entry], beside.to_vec()].concat());

        // Execute
        let newest = project.newest(HarnessKind::Claude).expect("readable");

        // Assert
        assert_eq!(newest, Some(100));
    }

    #[test]
    fn an_entry_of_a_subagent_or_of_a_workflows_agent_counts() {
        for written in ["subagents/agent-1.jsonl", "subagents/workflows/wf_1/agent-2.jsonl"] {
            // Setup
            let project = Project::new();
            project.write("8ee3ad3c.jsonl", &[record(HarnessKind::Claude, Entry::ToolCall, 100)]);
            project.write(&format!("{SESSION}/{written}"), &[record(HarnessKind::Claude, Entry::ToolResult, 300)]);

            // Execute
            let newest = project.newest(HarnessKind::Claude).expect("readable");

            // Assert
            assert_eq!(newest, Some(300), "{written}");
        }
    }

    #[test]
    fn a_half_written_last_line_is_skipped_and_an_entry_longer_than_a_block_is_read() {
        // Setup
        let project = Project::new();
        let mut long = record(HarnessKind::Pi, Entry::ToolResult, 200);
        let output = "x".repeat(usize::try_from(BLOCK).expect("size") * 5);
        long["message"]["content"] = json!([{ "type": "text", "text": output }]);
        let first = record(HarnessKind::Pi, Entry::Message, 100);
        let half = r#"{"type":"message","timestamp":"1970-01-01T00:05:00Z","message":{"role":"assi"#;
        project.0.write("8ee3ad3c.jsonl", &format!("{first}\n{long}\n{half}")).expect("transcript");

        // Execute
        let newest = project.newest(HarnessKind::Pi).expect("readable");

        // Assert
        assert_eq!(newest, Some(200));
    }

    #[test]
    fn a_missing_transcript_has_no_entry_and_a_named_pipe_is_an_error_at_once() {
        // Setup
        let project = Project::new();

        // Execute
        let missing = project.newest(HarnessKind::Claude).expect("nothing to read");
        let made = Command::new("mkfifo").arg(project.0.path.join("8ee3ad3c.jsonl")).status().expect("mkfifo");
        let pipe = project.newest(HarnessKind::Claude);

        // Assert
        assert!(made.success());
        assert_eq!(missing, None);
        assert!(pipe.is_err_and(|err| err.to_string().contains("not a regular file")));
    }

    /// Reads the whole file at `path` forward and returns the time of the last entry that counts.
    fn last_entry_read_forward(harness: HarnessKind, path: &Path) -> Option<u64> {
        let text = fs::read_to_string(path).expect("transcript");
        let entries = text.lines().filter_map(|line| acted_at(harness, &serde_json::from_str(line).ok()?));
        entries.fold(None, |_, at| Some(at))
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn reading_from_the_end_finds_what_reading_the_whole_file_forward_finds(
            harness in select(&HarnessKind::ALL[..]),
            lines in prop::collection::vec((select(&ENTRIES[..]), 0_u64..1_000_000, 0_usize..100_000, any::<bool>()), 0..12),
            ends_with_a_line_break in any::<bool>(),
        ) {
            // Setup
            let project = Project::new();
            let written: Vec<String> = lines
                .into_iter()
                .map(|(entry, at, padding, whole)| {
                    let mut record = record(harness, entry, at);
                    record["padding"] = "é".repeat(padding).into();
                    let line = record.to_string();
                    if whole { line } else { line.chars().take(line.chars().count() / 2).collect() }
                })
                .collect();
            let end = if ends_with_a_line_break { "\n" } else { "" };
            project.0.write("8ee3ad3c.jsonl", &format!("{}{end}", written.join("\n"))).expect("transcript");

            // Execute
            let newest = project.newest(harness).expect("readable");

            // Assert
            let forward = last_entry_read_forward(harness, &project.0.path.join("8ee3ad3c.jsonl"));
            prop_assert_eq!(newest, forward);
        }
    }
}
