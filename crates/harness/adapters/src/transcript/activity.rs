//! Finds when a session last acted, what its agent last wrote, and what its last requests used, from the end of its
//! transcripts.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::mem;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use egregore_contracts::time::parse_rfc3339_epoch_secs;
use egregore_harness_core::HarnessKind;
use egregore_harness_core::transcript::{NormalizedEvent, RequestUsage};
use rustix::fs::{Mode, OFlags};

use super::{claude, events, usage};

/// Bytes of the first block read from the end of a file.
const BLOCK: u64 = 64 * 1024;

/// Most bytes read from the end of one file. An agent names the path, so without a limit it could keep the daemon busy
/// with a long file that holds no entry.
const MAX_READ: u64 = 8 * 1024 * 1024;

/// When a session last acted, as far as its transcripts could be read.
#[derive(Debug)]
pub struct NewestEntry {
    /// The time of the newest entry (Unix epoch seconds), or `None` when no entry was found.
    pub at: Option<u64>,
    /// The first error, if a file could not be read. The other files still give `at`.
    pub read: io::Result<()>,
}

/// Whether a read of a session also collects the models that answered its main transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelCapture {
    /// Read only when the session last acted.
    Skip,
    /// Read both when the session last acted and every model that answered in its own transcript.
    OwnTranscript,
}

/// When a session last acted and which models answered its own transcript, as far as its files could be read.
#[derive(Debug)]
pub struct SessionActivity {
    /// The time of the newest entry (Unix epoch seconds), or `None` when no entry was found.
    pub at: Option<u64>,
    /// Each model that answered in the session's own transcript, mapped to its newest request time (Unix epoch seconds).
    pub models: BTreeMap<String, u64>,
    /// The first error, if a file could not be read. The other files still give `at` and `models`.
    pub read: io::Result<()>,
}

/// Reads when one session last acted and which models answered it, and remembers each file that it read so unchanged
/// files are not read again and appended transcripts scan only their new tail.
#[derive(Debug, Default)]
pub struct SessionReader {
    files_read: BTreeMap<PathBuf, FileRead>,
}

#[derive(Debug)]
struct FileRead {
    last_write: LastWrite,
    entry_at: Option<u64>,
    /// Models answered in this file, or `None` when it was read with [`ModelCapture::Skip`].
    models: Option<BTreeMap<String, u64>>,
}

/// The time of the last write to a file, and the file's length after it. They sort by time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct LastWrite {
    at: SystemTime,
    len: u64,
}

impl SessionReader {
    /// Returns the time of the newest tool call, tool result, or message from the agent in the session at `transcript`.
    /// A user message, and any other record that the harness writes, does not count. For Claude Code, the entries of the
    /// session's subagents count too.
    ///
    /// It reads each changed file from its end, up to 8 MiB. A file that does not exist yet has no entry, and one that is
    /// not a regular file is an error.
    pub fn newest_entry_at(&mut self, harness: HarnessKind, transcript: &Path, session_id: &str) -> NewestEntry {
        let SessionActivity { at, read, .. } = self.read_activity(harness, transcript, session_id, ModelCapture::Skip);
        NewestEntry { at, read }
    }

    /// Reads when the session at `transcript` last acted across its main and Claude Code subagent transcripts, and,
    /// when `capture` is [`ModelCapture::OwnTranscript`], collects every model that answered in `transcript` itself.
    ///
    /// Unchanged files return their cached result. When `transcript` grows in place, only the newly appended bytes are
    /// scanned, up to 8 MiB. A file that does not exist yet has no entry, and one that is not a regular file is an error.
    pub fn read_activity(
        &mut self,
        harness: HarnessKind,
        transcript: &Path,
        session_id: &str,
        capture: ModelCapture,
    ) -> SessionActivity {
        let mut activity = SessionActivity { at: None, models: BTreeMap::new(), read: Ok(()) };
        if let Some(last_write) = activity.keep_error(last_write(transcript)).flatten()
            && let Some((entry_at, models)) =
                activity.keep_error(self.read_file(harness, transcript.to_path_buf(), last_write, capture))
        {
            activity.at = entry_at;
            activity.models = models;
        }
        let mut subagents = Vec::new();
        activity.keep_error(add_subagent_transcripts(harness, transcript, session_id, &mut subagents));
        let mut files = Vec::new();
        for path in subagents {
            if let Some(last_write) = activity.keep_error(last_write(&path)).flatten() {
                files.push((last_write, path));
            }
        }
        files.sort();
        for (last_write, path) in files.into_iter().rev() {
            // A file holds no entry newer than its last write.
            if activity.at.is_some_and(|at| last_write.at < UNIX_EPOCH + Duration::from_secs(at)) {
                break;
            }
            if let Some((last, _)) = activity.keep_error(self.read_file(harness, path, last_write, ModelCapture::Skip))
            {
                activity.at = activity.at.max(last);
            }
        }
        activity
    }

    fn read_file(
        &mut self,
        harness: HarnessKind,
        path: PathBuf,
        last_write: LastWrite,
        capture: ModelCapture,
    ) -> io::Result<(Option<u64>, BTreeMap<String, u64>)> {
        if let Some(read) = self.files_read.get(&path)
            && read.last_write == last_write
            && (capture == ModelCapture::Skip || read.models.is_some())
        {
            return Ok((read.entry_at, read.models.clone().unwrap_or_default()));
        }
        match capture {
            ModelCapture::Skip => {
                let entry_at = last_entry_at(harness, &path)?;
                self.files_read.insert(path, FileRead { last_write, entry_at, models: None });
                Ok((entry_at, BTreeMap::new()))
            }
            ModelCapture::OwnTranscript => {
                let prev = self.files_read.get(&path).filter(|read| {
                    read.models.is_some() && last_write.len > read.last_write.len && last_write.at >= read.last_write.at
                });
                let stop_at = prev.map(|read| read.last_write.len);
                let (new_entry_at, mut models) = scan_entry_and_models(harness, &path, stop_at)?;
                let entry_at = match prev {
                    Some(prev) => {
                        if let Some(prev_models) = &prev.models {
                            for (model, at) in prev_models {
                                models.entry(model.clone()).and_modify(|seen| *seen = (*seen).max(*at)).or_insert(*at);
                            }
                        }
                        new_entry_at.or(prev.entry_at)
                    }
                    None => new_entry_at,
                };
                self.files_read.insert(path, FileRead { last_write, entry_at, models: Some(models.clone()) });
                Ok((entry_at, models))
            }
        }
    }
}

impl SessionActivity {
    /// Returns what `found` holds, or keeps its error unless an earlier one is kept.
    fn keep_error<T>(&mut self, found: io::Result<T>) -> Option<T> {
        match found {
            Ok(found) => Some(found),
            Err(err) => {
                if self.read.is_ok() {
                    self.read = Err(err);
                }
                None
            }
        }
    }
}

/// Adds the transcript of each subagent of the session to `paths`. After an error, `paths` holds those found so far.
fn add_subagent_transcripts(
    harness: HarnessKind,
    transcript: &Path,
    session_id: &str,
    paths: &mut Vec<PathBuf>,
) -> io::Result<()> {
    match harness {
        HarnessKind::Claude => claude::add_subagent_transcripts(transcript, session_id, paths),
        // An agy subagent is a session of its own, and pi has none.
        HarnessKind::Antigravity | HarnessKind::Pi => Ok(()),
    }
}

/// Returns the last write to the file at `path`, or `None` when nothing is there.
fn last_write(path: &Path) -> io::Result<Option<LastWrite>> {
    let Some(metadata) = unless_missing(fs::metadata(path))? else {
        return Ok(None);
    };
    Ok(Some(LastWrite { at: metadata.modified()?, len: metadata.len() }))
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

pub(super) fn unless_missing<T>(found: io::Result<T>) -> io::Result<Option<T>> {
    match found {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        found => found.map(Some),
    }
}

/// Returns the last message that the agent wrote in the session at `transcript`, or `None` when the last 8 MiB hold none.
/// The messages of Claude Code's subagents are in files of their own, so they never count.
///
/// # Errors
///
/// Returns an error if `transcript` cannot be read or is not a regular file.
pub fn last_message(harness: HarnessKind, transcript: &Path) -> io::Result<Option<String>> {
    last_record(transcript, |record| {
        let written = events(harness, record).into_iter().rfind(|event| event.kind == "assistant")?;
        Some(written.content)
    })
}

/// Returns what each model request since `since` (Unix epoch seconds) used in the session at `transcript`, newest first,
/// from the last 8 MiB. The requests of Claude Code's subagents are in files of their own, so they never count.
///
/// # Errors
///
/// Returns an error if `transcript` cannot be read or is not a regular file.
pub fn requests_since(harness: HarnessKind, transcript: &Path, since: u64) -> io::Result<Vec<RequestUsage>> {
    let mut requests: Vec<RequestUsage> = Vec::new();
    let _first_older: Option<()> = last_record(transcript, |record| {
        let request = usage(harness, record)?;
        if parse_rfc3339_epoch_secs(&request.at).is_some_and(|at| at < since) {
            return Some(());
        }
        // Claude Code repeats a request's usage on each line that the request wrote.
        if requests.last().is_none_or(|newer| newer.key != request.key) {
            requests.push(request);
        }
        None
    })?;
    Ok(requests)
}

/// Returns the time of the last entry in the file at `path` that counts.
fn last_entry_at(harness: HarnessKind, path: &Path) -> io::Result<Option<u64>> {
    last_record(path, |record| acted_at(harness, record))
}

/// Scans `path` from its end in one pass for both the newest entry time and every answered model with its newest
/// timestamp. When `stop_at` is set, stops after processing the line that starts at or before `stop_at`.
fn scan_entry_and_models(
    harness: HarnessKind,
    path: &Path,
    stop_at: Option<u64>,
) -> io::Result<(Option<u64>, BTreeMap<String, u64>)> {
    let Some(file) = open(path)? else {
        return Ok((None, BTreeMap::new()));
    };
    let mut lines = LinesFromEnd::of(file)?;
    let mut entry_at = None;
    let mut models: BTreeMap<String, u64> = BTreeMap::new();
    while let Some((line, line_start)) = lines.previous_with_start()? {
        if let Ok(record) = serde_json::from_slice::<serde_json::Value>(&line) {
            if entry_at.is_none() {
                entry_at = acted_at(harness, &record);
            }
            if let Some(request) = usage(harness, &record).filter(|request| !request.model.is_empty())
                && let Some(at) = parse_rfc3339_epoch_secs(&request.at)
            {
                models.entry(request.model).and_modify(|seen| *seen = (*seen).max(at)).or_insert(at);
            }
        }
        if stop_at.is_some_and(|offset| line_start <= offset) {
            break;
        }
    }
    Ok((entry_at, models))
}

/// Returns what `read` finds in the last record of the file at `path` that holds it. A line that is not JSON is skipped,
/// because the agent may still be writing it.
fn last_record<T>(path: &Path, mut read: impl FnMut(&serde_json::Value) -> Option<T>) -> io::Result<Option<T>> {
    let Some(file) = open(path)? else {
        return Ok(None);
    };
    let mut lines = LinesFromEnd::of(file)?;
    while let Some(line) = lines.previous()? {
        let found = serde_json::from_slice(&line).ok().and_then(|record| read(&record));
        if found.is_some() {
            return Ok(found);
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
    /// Bytes read and not returned yet.
    held: Vec<u8>,
}

impl LinesFromEnd {
    fn of(file: File) -> io::Result<Self> {
        let end = file.metadata()?.len();
        Ok(Self { file, start: end, floor: end.saturating_sub(MAX_READ), held: Vec::new() })
    }

    /// Returns the line before the last one returned, or `None` at the start.
    fn previous(&mut self) -> io::Result<Option<Vec<u8>>> {
        Ok(self.previous_with_start()?.map(|(line, _)| line))
    }

    /// Returns the line before the last one returned together with its starting byte offset in the file.
    fn previous_with_start(&mut self) -> io::Result<Option<(Vec<u8>, u64)>> {
        loop {
            if let Some(line_break) = self.held.iter().rposition(|byte| *byte == b'\n') {
                let line = self.held.split_off(line_break + 1);
                let offset = u64::try_from(line_break + 1).map_err(io::Error::other)?;
                self.held.truncate(line_break);
                return Ok(Some((line, self.start + offset)));
            }
            if self.start == self.floor {
                return Ok((!self.held.is_empty()).then(|| (mem::take(&mut self.held), self.start)));
            }
            self.read_block()?;
        }
    }

    /// Puts the block before `held` in front of it.
    fn read_block(&mut self) -> io::Result<()> {
        // Read at least as much as is held, so that a long line is not copied once for each block.
        let held = u64::try_from(self.held.len()).map_err(io::Error::other)?;
        let size = held.max(BLOCK).min(self.start - self.floor);
        self.start -= size;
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
    use std::time::{Duration, SystemTime};

    use egregore_harness_core::HarnessKind;
    use egregore_test_support::git::TempRepo;
    use proptest::prelude::*;
    use proptest::sample::select;
    use serde_json::{Value, json};

    use super::{BLOCK, ModelCapture, NewestEntry, SessionReader, acted_at, last_message, requests_since};
    use egregore_contracts::time::rfc3339_utc;

    const SESSION: &str = "8ee3ad3c";
    const TRANSCRIPT: &str = "8ee3ad3c.jsonl";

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
            let transcript = self.0.path.join(TRANSCRIPT);
            let NewestEntry { at, read } = SessionReader::default().newest_entry_at(harness, &transcript, SESSION);
            read.map(|()| at)
        }
    }

    #[test]
    fn a_tool_call_a_tool_result_and_a_message_count_and_a_user_or_injected_message_does_not() {
        for harness in HarnessKind::ALL {
            // Setup
            let project = Project::new();

            // Execute
            let newest = ENTRIES.map(|entry| {
                project.write(TRANSCRIPT, &[record(harness, Entry::Message, 100), record(harness, entry, 200)]);
                project.newest(harness).expect("readable")
            });

            // Assert
            assert_eq!(newest, [Some(200), Some(200), Some(200), Some(100), Some(100)], "{harness:?}");
        }
    }

    #[test]
    fn the_last_message_is_the_newest_text_of_the_agent_itself_even_before_a_later_tool_call() {
        for harness in HarnessKind::ALL {
            // Setup
            let project = Project::new();
            let transcript = project.0.path.join(TRANSCRIPT);
            let missing = last_message(harness, &transcript).expect("nothing to read");
            let later = [Entry::ToolCall, Entry::ToolResult, Entry::UserMessage, Entry::Injected];
            let later = later.map(|entry| record(harness, entry, 200));
            project.write(TRANSCRIPT, &later);
            let none_written = last_message(harness, &transcript).expect("readable");
            project.write(TRANSCRIPT, &[vec![record(harness, Entry::Message, 100)], later.to_vec()].concat());

            // Execute
            let written = last_message(harness, &transcript).expect("readable");

            // Assert
            assert_eq!([missing, none_written, written], [None, None, Some("on it".to_owned())], "{harness:?}");
        }
    }

    #[test]
    fn what_claude_code_records_beside_the_conversation_does_not_count() {
        // Setup
        let project = Project::new();
        let at = rfc3339_utc(900).expect("time");
        let beside = ["queue-operation", "mode", "last-prompt"].map(|kind| json!({ "type": kind, "timestamp": at }));
        let entry = record(HarnessKind::Claude, Entry::ToolCall, 100);
        project.write(TRANSCRIPT, &[vec![entry], beside.to_vec()].concat());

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
            project.write(TRANSCRIPT, &[record(HarnessKind::Claude, Entry::ToolCall, 100)]);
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
        project.0.write(TRANSCRIPT, &format!("{first}\n{long}\n{half}")).expect("transcript");

        // Execute
        let newest = project.newest(HarnessKind::Pi).expect("readable");

        // Assert
        assert_eq!(newest, Some(200));
    }

    #[test]
    fn a_request_that_claude_wrote_on_several_lines_counts_once_and_an_older_one_not_at_all() {
        // Setup
        let project = Project::new();
        let request = |id: &str, at: u64, output: u64| {
            json!({
                "type": "assistant", "timestamp": rfc3339_utc(at).expect("time"),
                "message": { "id": id, "role": "assistant", "model": "opus", "usage": { "output_tokens": output } }
            })
        };
        let result = record(HarnessKind::Claude, Entry::ToolResult, 210);
        let lines =
            [request("m1", 199, 5), request("m2", 200, 7), request("m2", 200, 7), result, request("m3", 220, 9)];
        project.write(TRANSCRIPT, &lines);

        // Execute
        let requests = requests_since(HarnessKind::Claude, &project.0.path.join(TRANSCRIPT), 200).expect("transcript");

        // Assert
        let used: Vec<(&str, u64)> = requests.iter().map(|used| (used.key.as_str(), used.output_tokens)).collect();
        assert_eq!(used, [("m3", 9), ("m2", 7)]);
    }

    #[test]
    fn reading_activity_captures_every_model_written_between_reads_including_completed_lines() {
        // Setup
        let project = Project::new();
        let request = |id: &str, at: u64, model: &str| {
            json!({
                "type": "assistant", "timestamp": rfc3339_utc(at).expect("time"),
                "message": { "id": id, "role": "assistant", "model": model, "usage": { "output_tokens": 5 } }
            })
        };
        let result = record(HarnessKind::Claude, Entry::ToolResult, 130);
        let initial = [request("m1", 100, "opus"), request("m2", 110, "<synthetic>"), request("m3", 120, ""), result];
        let half_model = request("m4", 140, "sonnet").to_string();
        let (half, rest) = half_model.split_at(half_model.len() / 2);
        let transcript = project.0.path.join(TRANSCRIPT);
        let mut reader = SessionReader::default();
        let mut read = || {
            let activity = reader.read_activity(HarnessKind::Claude, &transcript, SESSION, ModelCapture::OwnTranscript);
            activity.read.expect("transcript");
            (activity.at, activity.models)
        };

        // Execute
        let missing = read();
        let mut text: String = initial.iter().map(|line| format!("{line}\n")).collect();
        text.push_str(half);
        project.0.write(TRANSCRIPT, &text).expect("transcript");
        let [first, unchanged] = [read(), read()];
        text.push_str(rest);
        text.push('\n');
        text.push_str(&request("m5", 150, "haiku").to_string());
        text.push('\n');
        project.0.write(TRANSCRIPT, &text).expect("transcript");
        let after_append = read();

        // Assert
        let models = |pairs: &[(&str, u64)]| pairs.iter().map(|(m, at)| ((*m).to_owned(), *at)).collect();
        assert_eq!(missing, (None, models(&[])));
        assert_eq!(first, (Some(130), models(&[("opus", 100)])));
        assert_eq!(unchanged, first);
        assert_eq!(after_append, (Some(130), models(&[("haiku", 150), ("opus", 100), ("sonnet", 140)])));
    }

    #[test]
    fn reading_two_transcripts_with_matching_metadata_keeps_each_files_models_separate() {
        // Setup
        let project = Project::new();
        let request = |model: &str| {
            json!({
                "type": "assistant", "timestamp": rfc3339_utc(100).expect("time"),
                "message": { "id": "m1", "role": "assistant", "model": model, "usage": { "output_tokens": 5 } }
            })
        };
        let written_at = SystemTime::now();
        for (name, model) in [("a.jsonl", "model-a"), ("b.jsonl", "model-b")] {
            project.write(name, &[request(model)]);
            let file = fs::File::options().write(true).open(project.0.path.join(name)).expect("transcript");
            file.set_modified(written_at).expect("time");
        }
        let mut reader = SessionReader::default();

        // Execute
        let first = reader.read_activity(
            HarnessKind::Claude,
            &project.0.path.join("a.jsonl"),
            "a",
            ModelCapture::OwnTranscript,
        );
        let second = reader.read_activity(
            HarnessKind::Claude,
            &project.0.path.join("b.jsonl"),
            "b",
            ModelCapture::OwnTranscript,
        );

        // Assert
        assert_eq!(first.models.keys().collect::<Vec<_>>(), ["model-a"]);
        assert_eq!(second.models.keys().collect::<Vec<_>>(), ["model-b"]);
    }

    #[test]
    fn a_missing_transcript_has_no_entry_and_a_named_pipe_is_an_error_at_once() {
        // Setup
        let project = Project::new();

        // Execute
        let missing = project.newest(HarnessKind::Claude).expect("nothing to read");
        let made = Command::new("mkfifo").arg(project.0.path.join(TRANSCRIPT)).status().expect("mkfifo");
        let pipe = project.newest(HarnessKind::Claude);

        // Assert
        assert!(made.success());
        assert_eq!(missing, None);
        assert!(pipe.is_err_and(|err| err.to_string().contains("not a regular file")));
    }

    #[test]
    fn a_subagent_transcript_that_cannot_be_read_is_an_error_beside_the_newest_entry_of_the_others() {
        // Setup
        let project = Project::new();
        project.write(TRANSCRIPT, &[record(HarnessKind::Claude, Entry::ToolCall, 100)]);
        let subagents = project.0.path.join(SESSION).join("subagents");
        fs::create_dir_all(&subagents).expect("directory");
        std::os::unix::fs::symlink(&project.0.path, subagents.join("agent-1.jsonl")).expect("link to a directory");

        // Execute
        let transcript = project.0.path.join(TRANSCRIPT);
        let newest = SessionReader::default().newest_entry_at(HarnessKind::Claude, &transcript, SESSION);

        // Assert
        assert_eq!(newest.at, Some(100));
        assert!(newest.read.is_err_and(|err| err.to_string().contains("not a regular file")));
    }

    #[test]
    fn a_file_is_read_again_only_after_its_length_or_its_time_of_writing_changes() {
        // Setup
        let project = Project::new();
        let transcript = project.0.path.join(TRANSCRIPT);
        let written_at = SystemTime::now();
        let mut reader = SessionReader::default();
        let mut newest_after = |entry_at: u64, written_at: SystemTime| {
            project.write(TRANSCRIPT, &[record(HarnessKind::Pi, Entry::Message, entry_at)]);
            let file = fs::File::options().write(true).open(&transcript).expect("transcript");
            file.set_modified(written_at).expect("time of writing");
            reader.newest_entry_at(HarnessKind::Pi, &transcript, SESSION).at
        };

        // Execute
        let first = newest_after(100, written_at);
        let unchanged = newest_after(200, written_at);
        let changed = newest_after(300, written_at + Duration::from_nanos(1000));

        // Assert
        assert_eq!((first, unchanged, changed), (Some(100), Some(100), Some(300)));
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
            project.0.write(TRANSCRIPT, &format!("{}{end}", written.join("\n"))).expect("transcript");

            // Execute
            let newest = project.newest(harness).expect("readable");

            // Assert
            let forward = last_entry_read_forward(harness, &project.0.path.join(TRANSCRIPT));
            prop_assert_eq!(newest, forward);
        }
    }
}
