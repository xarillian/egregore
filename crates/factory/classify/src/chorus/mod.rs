//! Local `chorus-decide` adapter implementing [`ClassifierBackend`] with a decision model on this machine.

use std::collections::BTreeMap;
use std::io::{self, Read, Write as _};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Deserialize;

use egregore_factory_rules::decision::LocalDecisionModel;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    ClassificationRequest, ClassificationResponse, ClassifierAnswer, ClassifierBackend, ClassifierUsage,
};

mod queue;

pub use queue::DecisionQueue;

// Loading the model and answering one request takes about 10 s on a laptop, so this only stops a hung process.
const DECISION_TIMEOUT: Duration = Duration::from_secs(300);
const POLL_INTERVAL: Duration = Duration::from_millis(20);
const EXCERPT_CHARS: usize = 200;
// Clef-Flash measured about 3.2 bytes per token on egregore's own diffs, so 3 errs toward refusing a request that
// would barely fit over loading a model only to have it fail.
const BYTES_PER_TOKEN: usize = 3;

/// Runs one `chorus-decide` process per request, which loads the model, answers one JSON line, and exits.
///
/// Requests wait in a [`DecisionQueue`], so one model process runs on the machine at a time, and a request too large
/// for the model's context is refused before any process starts.
#[derive(Debug, Clone)]
pub struct ChorusDecideAdapter {
    name: String,
    command: Vec<String>,
    model_path: PathBuf,
    context_size: usize,
    queue: DecisionQueue,
    timeout: Duration,
}

/// Exit status and captured output of one finished `chorus-decide` run.
struct Finished {
    status: ExitStatus,
    sent: io::Result<()>,
    stdout: String,
    stderr: String,
}

/// One stdout line holding either answers on success or the error that kept the model from answering.
#[derive(Debug, Deserialize)]
struct DecideLine {
    answers: Option<BTreeMap<String, ClassifierAnswer>>,
    #[serde(default)]
    usage: ClassifierUsage,
    error: Option<DecideError>,
}

#[derive(Debug, Deserialize)]
struct DecideError {
    code: String,
    message: String,
}

impl ChorusDecideAdapter {
    /// Creates an adapter that runs `model.command` with `model.path` for the local model `name`, one request at a time
    /// in `queue`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if `model.command` is empty or sets an invalid `--context-size`.
    pub fn new(name: impl Into<String>, model: &LocalDecisionModel, queue: DecisionQueue) -> Result<Self> {
        let name = name.into();
        if model.command.is_empty() {
            return Err(Error::Config(format!("decision.models.{name}.command must not be empty")));
        }
        Ok(Self {
            context_size: model.context_size()?,
            name,
            command: model.command.clone(),
            model_path: model.path.clone(),
            queue,
            timeout: DECISION_TIMEOUT,
        })
    }

    /// Returns this adapter stopping any run that takes longer than `timeout`.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Refuses a request whose estimated size exceeds the model's context, since the model would load only to fail.
    fn check_fits(&self, line: &str) -> Result<()> {
        let estimate = line.len().div_ceil(BYTES_PER_TOKEN);
        if estimate <= self.context_size {
            return Ok(());
        }
        Err(Error::TooLargeForModel(self.described(&format!(
            "the request is about {estimate} tokens, more than the model's {}-token context, so egregore did not start \
             the model",
            self.context_size
        ))))
    }

    fn run(&self, line: String) -> Result<Finished> {
        let mut child = self.spawn()?;
        let sender = send(&mut child, line);
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        let status = self.wait(&mut child)?;
        Ok(Finished {
            status,
            sent: joined(sender)?,
            stdout: lossy(&joined(stdout)?.map_err(|err| self.failure(&format!("could not read stdout: {err}")))?),
            stderr: lossy(&joined(stderr)?.map_err(|err| self.failure(&format!("could not read stderr: {err}")))?),
        })
    }

    fn spawn(&self) -> Result<Child> {
        let (program, args) = self.command.split_first().ok_or_else(|| self.failure("command is empty"))?;
        Command::new(program)
            .args(args)
            .arg(&self.model_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| {
                self.failure(&format!(
                    "could not start `{program}`: {err}; check decision.models.{}.command and PATH",
                    self.name
                ))
            })
    }

    fn wait(&self, child: &mut Child) -> Result<ExitStatus> {
        let started = Instant::now();
        loop {
            if let Some(status) =
                child.try_wait().map_err(|err| self.failure(&format!("could not wait for the process: {err}")))?
            {
                return Ok(status);
            }
            if started.elapsed() >= self.timeout {
                let stopped = match child.kill().and_then(|()| child.wait()) {
                    Ok(_) => "stopped it".to_owned(),
                    Err(err) => format!("could not stop it: {err}"),
                };
                return Err(self.failure(&format!("gave no answer within {:?}; egregore {stopped}", self.timeout)));
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn answer(&self, finished: Finished) -> Result<ClassificationResponse> {
        if !finished.status.success() {
            let stderr = finished.stderr.trim();
            let reason = if stderr.is_empty() { "nothing on stderr" } else { stderr };
            return Err(self.failure(&format!("exited with {}: {reason}", finished.status)));
        }
        finished.sent.map_err(|err| self.failure(&format!("could not send the request: {err}")))?;
        let line = finished
            .stdout
            .lines()
            .find(|line| !line.trim().is_empty())
            .ok_or_else(|| self.failure("exited without printing an answer"))?;
        let parsed: DecideLine = serde_json::from_str(line).map_err(|err| {
            self.failure(&format!("printed a line that is not a decision ({err}): {}", excerpt(line)))
        })?;
        match parsed {
            DecideLine { error: Some(error), .. } => {
                Err(self.failure(&format!("rejected the request with {}: {}", error.code, error.message)))
            }
            DecideLine { answers: Some(answers), usage, error: None } => {
                Ok(ClassificationResponse { model: format!("chorus:{}", self.name), usage, answers })
            }
            DecideLine { answers: None, error: None, .. } => {
                Err(self.failure(&format!("printed neither answers nor an error: {}", excerpt(line))))
            }
        }
    }

    fn failure(&self, detail: &str) -> Error {
        Error::Classifier(self.described(detail))
    }

    fn described(&self, detail: &str) -> String {
        format!("local decision model `{}` ({}): {detail}", self.name, self.model_path.display())
    }
}

impl ClassifierBackend for ChorusDecideAdapter {
    fn label(&self) -> &str {
        &self.name
    }

    fn evaluate(&self, request: &ClassificationRequest) -> Result<ClassificationResponse> {
        let line = serde_json::to_string(request)
            .map_err(|err| self.failure(&format!("could not encode the request: {err}")))?;
        self.check_fits(&line)?;
        let turn = self.queue.wait_turn()?;
        let finished = self.run(line);
        drop(turn);
        self.answer(finished?)
    }
}

/// Writes `line` to the child's stdin on its own thread and closes it, so a child that never reads cannot block us.
fn send(child: &mut Child, line: String) -> JoinHandle<io::Result<()>> {
    let stdin = child.stdin.take();
    thread::spawn(move || {
        let Some(mut stdin) = stdin else {
            return Err(io::Error::other("stdin was not piped"));
        };
        stdin.write_all(line.as_bytes())?;
        stdin.write_all(b"\n")
    })
}

/// Reads `source` to its end on its own thread, so a full pipe cannot stall the child.
fn drain(source: Option<impl Read + Send + 'static>) -> JoinHandle<io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut source) = source {
            source.read_to_end(&mut bytes)?;
        }
        Ok(bytes)
    })
}

fn joined<T>(handle: JoinHandle<T>) -> Result<T> {
    handle.join().map_err(|panic| Error::Classifier(format!("chorus-decide pipe thread panicked: {panic:?}")))
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn excerpt(line: &str) -> String {
    line.chars().take(EXCERPT_CHARS).collect()
}
