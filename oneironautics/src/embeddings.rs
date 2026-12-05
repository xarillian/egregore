//! Semantic chunk embedding and vector similarity search backed by `chorus-embed`.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rusqlite::{Connection, TransactionBehavior, params};

use crate::error::{Error, Result};
use crate::log::EVERYWHERE;

/// Event kinds embedded into `event_vectors`; tool payloads remain keyword-only.
pub const EMBEDDED_KINDS: [&str; 3] = ["user", "assistant", "thinking"];
/// Maximum character length of one embedded event chunk.
pub const CHUNK_CHARS: usize = 2000;

const GEMMA_FILENAME: &str = "embeddinggemma-2-Q8_0.gguf";
const GEMMA_QUERY_PREFIX: &str = "task: search result | query: ";
const GEMMA_DOCUMENT_PREFIX: &str = "title: none | text: ";

/// Vector match ranked by cosine similarity against a query embedding.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorMatch {
    pub id: i64,
    pub chunk: i64,
    pub score: f64,
}

/// Query and document embedding results paired by entity type.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NearestMatches {
    pub events: Vec<VectorMatch>,
    pub facts: Vec<VectorMatch>,
}

/// Strategy interface for text embedding models.
pub trait Embedder {
    /// Returns the stored model identifier matched against `event_vectors.model`.
    fn model_name(&self) -> &str;

    /// Embeds search query strings as unit-length float32 vectors.
    ///
    /// # Errors
    ///
    /// Returns [`Error::EmbedderUnavailable`] or [`Error::EmbedderFailed`].
    fn embed_queries(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>>;

    /// Embeds event/fact document strings as unit-length float32 vectors.
    ///
    /// # Errors
    ///
    /// Returns [`Error::EmbedderUnavailable`] or [`Error::EmbedderFailed`].
    fn embed_documents(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>>;
}

/// Local `chorus-embed` subprocess embedder using `embeddinggemma-2-Q8_0.gguf`.
#[derive(Debug, Clone)]
pub struct ChorusEmbedder {
    binary: PathBuf,
    model_path: PathBuf,
    model_name: String,
}

impl ChorusEmbedder {
    /// Resolves `chorus-embed` and `embeddinggemma-2-Q8_0.gguf` from standard install locations.
    #[must_use]
    pub fn discover() -> Self {
        let binary = discover_binary();
        let model_path = discover_model();
        let model_name = model_path.file_name().and_then(|s| s.to_str()).unwrap_or(GEMMA_FILENAME).to_owned();
        Self { binary, model_path, model_name }
    }

    /// Constructs an embedder with explicit `binary` and `model_path`.
    #[must_use]
    pub fn with_paths(binary: PathBuf, model_path: PathBuf) -> Self {
        let model_name = model_path.file_name().and_then(|s| s.to_str()).unwrap_or(GEMMA_FILENAME).to_owned();
        Self { binary, model_path, model_name }
    }

    fn run_embed(&self, prefixed: &[String]) -> Result<Vec<Vec<f32>>> {
        if !self.binary.is_file() {
            return Err(Error::EmbedderUnavailable(format!(
                "{} is not built; run oneironautics/embed/build.sh",
                self.binary.display()
            )));
        }
        if !self.model_path.is_file() {
            return Err(Error::EmbedderUnavailable(format!(
                "{} is missing; run oneironautics/embed/build.sh",
                self.model_path.display()
            )));
        }
        if prefixed.is_empty() {
            return Ok(Vec::new());
        }

        let mut child = Command::new(&self.binary)
            .arg(&self.model_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| Error::EmbedderFailed(format!("failed spawning chorus-embed: {err}")))?;

        if let Some(mut stdin) = child.stdin.take() {
            let joined = prefixed.join("\0");
            stdin
                .write_all(joined.as_bytes())
                .map_err(|err| Error::EmbedderFailed(format!("failed writing stdin to chorus-embed: {err}")))?;
        }

        let output = child
            .wait_with_output()
            .map_err(|err| Error::EmbedderFailed(format!("failed running chorus-embed: {err}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::EmbedderFailed(format!("chorus-embed failed: {}", stderr.trim())));
        }

        parse_vectors(&output.stdout)
    }
}

impl Embedder for ChorusEmbedder {
    fn model_name(&self) -> &str {
        &self.model_name
    }

    fn embed_queries(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let prefixed: Vec<String> = texts.iter().map(|t| format!("{GEMMA_QUERY_PREFIX}{t}")).collect();
        self.run_embed(&prefixed)
    }

    fn embed_documents(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let prefixed: Vec<String> = texts.iter().map(|t| format!("{GEMMA_DOCUMENT_PREFIX}{t}")).collect();
        self.run_embed(&prefixed)
    }
}

/// Splits `text` into chunks of up to [`CHUNK_CHARS`] Unicode scalar values.
#[must_use]
pub fn chunks_of(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut count = 0usize;
    for ch in text.chars() {
        current.push(ch);
        count += 1;
        if count == CHUNK_CHARS {
            chunks.push(std::mem::take(&mut current));
            count = 0;
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Embeds unindexed events and facts under `embedder`, clearing stale vectors from older models.
///
/// # Errors
///
/// Returns [`Error::Sqlite`], [`Error::EmbedderUnavailable`], or [`Error::EmbedderFailed`].
pub fn embed_new_text(conn: &mut Connection, embedder: &dyn Embedder) -> Result<()> {
    let model = embedder.model_name();
    conn.execute("DELETE FROM event_vectors WHERE model != ?1", [model])?;
    conn.execute("DELETE FROM fact_vectors WHERE model != ?1", [model])?;

    let mut chunk_items: Vec<(i64, i64, String)> = Vec::new();
    {
        let kinds_json = serde_json::to_string(&EMBEDDED_KINDS)?;
        let mut stmt = conn.prepare(
            "SELECT id, content FROM events
             WHERE kind IN (SELECT value FROM json_each(?1)) AND content != ''
               AND NOT EXISTS (SELECT 1 FROM event_vectors WHERE event_id = events.id AND model = ?2)
             ORDER BY id",
        )?;
        let rows = stmt.query_map(params![kinds_json, model], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (id, content) = row?;
            for (idx, chunk_text) in chunks_of(&content).into_iter().enumerate() {
                let chunk_num = i64::try_from(idx).unwrap_or(i64::MAX);
                chunk_items.push((id, chunk_num, chunk_text));
            }
        }
    }

    let mut fact_items: Vec<(i64, String)> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, fact FROM facts
             WHERE NOT EXISTS (SELECT 1 FROM fact_vectors WHERE fact_id = facts.id AND model = ?1)",
        )?;
        let rows = stmt.query_map([model], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            fact_items.push(row?);
        }
    }

    if chunk_items.is_empty() && fact_items.is_empty() {
        return Ok(());
    }

    let mut doc_refs: Vec<&str> = Vec::with_capacity(chunk_items.len() + fact_items.len());
    for (_, _, text) in &chunk_items {
        doc_refs.push(text.as_str());
    }
    for (_, text) in &fact_items {
        doc_refs.push(text.as_str());
    }

    let vectors = embedder.embed_documents(&doc_refs)?;
    if vectors.len() != doc_refs.len() {
        return Err(Error::EmbedderFailed(format!(
            "embedder returned {} vectors for {} inputs",
            vectors.len(),
            doc_refs.len()
        )));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    {
        let mut insert_event =
            tx.prepare("INSERT OR IGNORE INTO event_vectors (event_id, chunk, model, vector) VALUES (?1, ?2, ?3, ?4)")?;
        let mut insert_fact =
            tx.prepare("INSERT OR IGNORE INTO fact_vectors (fact_id, model, vector) VALUES (?1, ?2, ?3)")?;

        for (i, (id, chunk, _)) in chunk_items.iter().enumerate() {
            if let Some(vec_f32) = vectors.get(i) {
                insert_event.execute(params![id, chunk, model, encode_f32_blob(vec_f32)])?;
            }
        }
        let offset = chunk_items.len();
        for (i, (id, _)) in fact_items.iter().enumerate() {
            if let Some(vec_f32) = vectors.get(offset + i) {
                insert_fact.execute(params![id, model, encode_f32_blob(vec_f32)])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

/// Ranks stored events and facts by cosine similarity to `query`.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying vector tables fails.
pub fn nearest(
    conn: &Connection,
    query: &[f32],
    model: &str,
    project: Option<&str>,
    limit: usize,
) -> Result<NearestMatches> {
    let event_rows = {
        let mut stmt = conn.prepare(
            "SELECT v.event_id, v.chunk, v.vector
             FROM event_vectors v
             JOIN events e ON e.id = v.event_id
             JOIN sessions s ON s.id = e.session_id
             WHERE v.model = ?1 AND (?2 IS NULL OR s.project = ?2)",
        )?;
        let rows = stmt.query_map(params![model, project], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Vec<u8>>(2)?))
        })?;
        let mut collected = Vec::new();
        for row in rows {
            collected.push(row?);
        }
        collected
    };

    let fact_rows = {
        let mut stmt = conn.prepare(&format!(
            "SELECT v.fact_id, 0, v.vector
             FROM fact_vectors v
             JOIN facts f ON f.id = v.fact_id
             WHERE v.model = ?1 AND (?2 IS NULL OR f.project IN (?2, '{EVERYWHERE}'))"
        ))?;
        let rows = stmt.query_map(params![model, project], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Vec<u8>>(2)?))
        })?;
        let mut collected = Vec::new();
        for row in rows {
            collected.push(row?);
        }
        collected
    };

    Ok(NearestMatches { events: best_per_id(event_rows, query, limit), facts: best_per_id(fact_rows, query, limit) })
}

fn best_per_id(rows: Vec<(i64, i64, Vec<u8>)>, query: &[f32], limit: usize) -> Vec<VectorMatch> {
    let mut best: HashMap<i64, VectorMatch> = HashMap::new();
    for (id, chunk, blob) in rows {
        let Some(score) = dot_blob(query, &blob) else {
            continue;
        };
        let replace = match best.get(&id) {
            None => true,
            Some(prev) => score > prev.score,
        };
        if replace {
            best.insert(id, VectorMatch { id, chunk, score });
        }
    }
    let mut values: Vec<VectorMatch> = best.into_values().collect();
    values.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal));
    values.truncate(limit);
    values
}

fn dot_blob(query: &[f32], blob: &[u8]) -> Option<f64> {
    if blob.len() != query.len().saturating_mul(4) {
        return None;
    }
    let mut sum = 0.0_f64;
    for (&q, &chunk) in query.iter().zip(blob.as_chunks::<4>().0) {
        let val = f32::from_le_bytes(chunk);
        sum += f64::from(q) * f64::from(val);
    }
    Some(sum)
}

fn encode_f32_blob(values: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len().saturating_mul(4));
    for v in values {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

fn parse_vectors(bytes: &[u8]) -> Result<Vec<Vec<f32>>> {
    let mut vectors = Vec::new();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let Some(dim_slice) = bytes.get(cursor..cursor + 4) else {
            return Err(Error::EmbedderFailed("truncated dimension header from chorus-embed".to_owned()));
        };
        let dim = usize::try_from(u32::from_le_bytes([dim_slice[0], dim_slice[1], dim_slice[2], dim_slice[3]]))
            .map_err(|err| Error::EmbedderFailed(format!("dimension overflow: {err}")))?;
        cursor += 4;
        let byte_len = dim.saturating_mul(4);
        let Some(vec_bytes) = bytes.get(cursor..cursor + byte_len) else {
            return Err(Error::EmbedderFailed("truncated vector payload from chorus-embed".to_owned()));
        };
        let mut vec = Vec::with_capacity(dim);
        for &chunk in vec_bytes.as_chunks::<4>().0 {
            vec.push(f32::from_le_bytes(chunk));
        }
        vectors.push(vec);
        cursor += byte_len;
    }
    Ok(vectors)
}

fn discover_binary() -> PathBuf {
    if let Ok(explicit) = std::env::var("ONEIRONAUTICS_EMBED_BIN")
        && !explicit.trim().is_empty()
    {
        return PathBuf::from(explicit);
    }
    if let Ok(egregore) = std::env::var("EGREGORE_DIR") {
        let candidate = PathBuf::from(egregore).join("oneironautics").join("embed").join("chorus-embed");
        if candidate.is_file() {
            return candidate;
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home_dir = PathBuf::from(home);
        let repo_candidate = home_dir
            .join("dev")
            .join("projects")
            .join("egregore")
            .join("oneironautics")
            .join("embed")
            .join("chorus-embed");
        if repo_candidate.is_file() {
            return repo_candidate;
        }
        let legacy_candidate = home_dir.join(".agents").join("memory").join("embed").join("chorus-embed");
        if legacy_candidate.is_file() {
            return legacy_candidate;
        }
        return repo_candidate;
    }
    Path::new("oneironautics/embed/chorus-embed").to_path_buf()
}

fn discover_model() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join(".cache").join("agents").join("models").join(GEMMA_FILENAME),
        None => PathBuf::from(GEMMA_FILENAME),
    }
}
