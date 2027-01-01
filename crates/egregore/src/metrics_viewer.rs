//! The `MetricsViewer` capability: runs one read-only query of a mod over the published tables.
//!
//! Queries run on a dedicated in-memory database holding only the published tables. Populated tables stay cached across
//! queries until their backing SQLite store or machine config changes.

mod cache;
mod day;
mod names;
mod published;
mod rows;
mod skills;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use capnp::capability::Rc;
use egregore_contracts::Result;
use egregore_contracts::error::Error;
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::metrics::{MetricsAnswer, MetricsQuery, QUERY_TIME_LIMIT};
use egregore_contracts::wire::metrics::{read_query, write_answer};
use egregore_divining_server::StoreHandle;
use egregore_factory_ledger::StateReader;
use egregore_factory_rules::daemon::DaemonConfig;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use oneironautics::log::open_log_read_only;
use oneironautics::metrics::MetricsReader;
use tokio::sync::{Mutex, OwnedMutexGuard};
use tokio::time::timeout_at;

use self::cache::MetricsCache;
use self::day::LocalDayCache;
use self::published::{Parameters, check_time, ran_too_long};
use self::rows::{BoardRecords, Records, skill_rows};
use self::skills::installed_skills;
use crate::live_machine::Live;
use crate::off_thread::off_thread;

/// Shared server-side cache of populated published tables.
type SharedCache = Arc<Mutex<Option<MetricsCache>>>;

/// Where `MetricsViewer` reads from.
#[derive(Clone)]
pub(crate) struct MetricsSources {
    pub(crate) divining: StoreHandle,
    pub(crate) db_path: PathBuf,
    /// The memory log. A machine without one has no rows for what it holds.
    pub(crate) memory_path: PathBuf,
    /// Names the projects, and lists where their skills are.
    pub(crate) config: Live<DaemonConfig>,
    /// The home directory, whose skills agents can use.
    pub(crate) home: PathBuf,
    /// The time zone of every day and time in the published tables.
    pub(crate) zone: TimeZone,
}

/// Returns a `MetricsViewer` that reads `sources`.
pub(crate) fn metrics_viewer_client(sources: MetricsSources) -> fc::metrics_viewer::Client {
    capnp_rpc::new_client(MetricsViewerServer { sources, cache: Arc::new(Mutex::new(None)) })
}

struct MetricsViewerServer {
    sources: MetricsSources,
    cache: SharedCache,
}

impl fc::metrics_viewer::Server for MetricsViewerServer {
    async fn query(
        self: Rc<Self>,
        params: fc::metrics_viewer::QueryParams,
        mut results: fc::metrics_viewer::QueryResults,
    ) -> capnp::Result<()> {
        let query = read_query(params.get()?.get_query()?)?;
        let answer = self.sources.answer_with_cache(Arc::clone(&self.cache), query, QUERY_TIME_LIMIT).await?;
        write_answer(results.get().init_answer(), &answer);
        Ok(())
    }
}

/// Everything resolved before populating missing tables and running a query.
struct QueryPlan {
    tables: BTreeSet<&'static str>,
    missing: BTreeSet<&'static str>,
    config: Arc<DaemonConfig>,
    since: String,
    deadline: Instant,
}

/// Result of the first blocking phase: either answered directly from cached/local stores or waiting on board queries.
enum QueryStep {
    Answered(MetricsAnswer),
    NeedBoard { guard: OwnedMutexGuard<Option<MetricsCache>>, plan: QueryPlan },
}

impl MetricsSources {
    /// Copies the tables that `query` reads and runs it, all within `time_limit`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the query is refused or runs too long, and [`Error::Database`] if a store cannot
    /// be read.
    #[cfg(test)]
    async fn answer(&self, query: MetricsQuery, time_limit: Duration) -> Result<MetricsAnswer> {
        self.answer_with_cache(Arc::new(Mutex::new(None)), query, time_limit).await
    }

    /// Answers `query` using `cache`, refreshing only tables whose backing store or config changed, within `time_limit`.
    async fn answer_with_cache(
        &self,
        cache: SharedCache,
        query: MetricsQuery,
        time_limit: Duration,
    ) -> Result<MetricsAnswer> {
        let deadline = Instant::now() + time_limit;
        check_time(deadline)?;
        let since = query.since.as_deref().map(calendar_day).transpose()?.unwrap_or_default();
        let guard = timeout_at(deadline.into(), cache.lock_owned()).await.map_err(|_elapsed| ran_too_long())?;

        let sources = self.clone();
        let query_first = query.clone();
        let step = off_thread(move || {
            let outcome = sources.prepare_or_run(guard, &query_first, since, deadline);
            // A store stops a read at the deadline with an error of its own, which names no limit.
            outcome.or_else(|err| check_time(deadline).and(Err(err)))
        })
        .await?;

        match step {
            QueryStep::Answered(answer) => Ok(answer),
            QueryStep::NeedBoard { mut guard, plan } => {
                let board = timeout_at(deadline.into(), self.board_records(&plan.missing))
                    .await
                    .map_err(|_elapsed| ran_too_long())??;
                let sources = self.clone();
                off_thread(move || {
                    let cache =
                        guard.as_mut().ok_or_else(|| Error::Database("metrics cache not initialized".to_owned()))?;
                    let outcome = sources.fill_and_run(cache, &plan, board, &query);
                    outcome.or_else(|err| check_time(deadline).and(Err(err)))
                })
                .await
            }
        }
    }

    async fn board_records(&self, missing: &BTreeSet<&str>) -> Result<BoardRecords> {
        let mut board = BoardRecords::default();
        if missing.contains("reviews") {
            board.spec_verdicts = self.divining.spec_verdicts().await?;
        }
        if missing.contains("answers") {
            board.answers = self.divining.given_answers().await?;
        }
        Ok(board)
    }

    fn prepare_or_run(
        &self,
        mut guard: OwnedMutexGuard<Option<MetricsCache>>,
        query: &MetricsQuery,
        since: String,
        deadline: Instant,
    ) -> Result<QueryStep> {
        check_time(deadline)?;
        let cache = match guard.as_mut() {
            Some(cache) => cache,
            None => guard.insert(MetricsCache::new()?),
        };
        let tables = cache.database.tables_read_by(&query.sql, deadline)?;
        let config = self.config.current();
        cache.sync(&self.db_path, &self.memory_path, &config)?;
        let missing = cache.missing_from(&tables);
        let plan = QueryPlan { tables, missing, config, since, deadline };
        if plan.missing.contains("reviews") || plan.missing.contains("answers") {
            return Ok(QueryStep::NeedBoard { guard, plan });
        }
        let answer = self.fill_and_run(cache, &plan, BoardRecords::default(), query)?;
        Ok(QueryStep::Answered(answer))
    }

    fn fill_and_run(
        &self,
        cache: &mut MetricsCache,
        plan: &QueryPlan,
        board: BoardRecords,
        query: &MetricsQuery,
    ) -> Result<MetricsAnswer> {
        let deadline = plan.deadline;
        check_time(deadline)?;
        let needs_skills = plan.tables.contains("skills");
        let needs_memory =
            plan.missing.iter().any(|table| is_memory_table(table)) || (needs_skills && cache.used_skills.is_none());
        let needs_ledger = plan.missing.iter().any(|table| is_ledger_table(table));

        let memory = if needs_memory { self.memory(deadline)? } else { None };
        let ledger = if needs_ledger {
            let mut reader = StateReader::open(&self.db_path)?;
            reader.stop_at(deadline)?;
            Some(reader)
        } else {
            None
        };

        let mut records = Records {
            names: &cache.names,
            zone: &self.zone,
            db_path: &self.db_path,
            ledger,
            memory,
            board,
            work: &mut cache.recorded_work,
        };

        for &table in &plan.missing {
            if table == "skills" {
                continue;
            }
            let rows = records.rows_of(table)?;
            cache.database.replace(table, rows, deadline)?;
            cache.filled.insert(table);
            check_time(deadline)?;
        }

        if needs_skills {
            if cache.used_skills.is_none() {
                cache.used_skills = Some(records.used_skills()?);
            }
            let mut all_skills = installed_skills(&self.home, &plan.config);
            if let Some(used) = &cache.used_skills {
                all_skills.extend(used.iter().cloned());
            }
            if cache.published_skills.as_ref() != Some(&all_skills) || !cache.filled.contains("skills") {
                cache.database.replace("skills", skill_rows(&all_skills), deadline)?;
                cache.published_skills = Some(all_skills);
                cache.filled.insert("skills");
            }
            check_time(deadline)?;
        }

        let parameters = Parameters {
            since: plan.since.clone(),
            project: query.project.as_deref().map(|project| cache.names.published(project)),
        };
        cache.database.run(&query.sql, &parameters, deadline)
    }

    /// Opens the memory log, whose reads stop at `deadline`.
    fn memory(&self, deadline: Instant) -> Result<Option<MetricsReader>> {
        if !self.memory_path.exists() {
            return Ok(None);
        }
        let days = LocalDayCache::new(self.zone.clone());
        let day_of = move |time: &str| days.day_of(time);
        open_log_read_only(&self.memory_path)
            .and_then(|log| MetricsReader::new(log, deadline, day_of))
            .map(Some)
            .map_err(|err| Error::Database(format!("the memory log at {}: {err}", self.memory_path.display())))
    }
}

fn is_memory_table(table: &str) -> bool {
    matches!(table, "skill_uses" | "tokens" | "sessions" | "tool_calls")
}

fn is_ledger_table(table: &str) -> bool {
    matches!(
        table,
        "reviews" | "answers" | "snags" | "issues" | "pull_requests" | "runs" | "step_changes" | "usage_limits"
    )
}

/// Returns `since` if it is a day written as the `day` columns are, which compare as text.
fn calendar_day(since: &str) -> Result<String> {
    match since.parse::<Date>() {
        Ok(day) if day.to_string() == since => Ok(since.to_owned()),
        _ => Err(Error::Validation(format!("`since` is a day such as `2026-12-22`, and not `{since}`"))),
    }
}

#[cfg(test)]
mod tests;
