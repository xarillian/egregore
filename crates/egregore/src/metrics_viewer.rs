//! The `MetricsViewer` capability: runs one read-only query of a mod over the published tables.
//!
//! Each query copies the tables that it reads from the stores into an empty in-memory database, and runs there.

mod names;
mod published;
mod rows;
mod skills;

use std::cell::OnceCell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use capnp::capability::Rc;
use egregore_contracts::Result;
use egregore_contracts::error::Error;
use egregore_contracts::factory_capnp as fc;
use egregore_contracts::metrics::{MetricsAnswer, MetricsQuery, QUERY_TIME_LIMIT};
use egregore_contracts::time::parse_rfc3339_epoch_secs;
use egregore_contracts::wire::metrics::{read_query, write_answer};
use egregore_divining_server::StoreHandle;
use egregore_factory_ledger::StateReader;
use egregore_factory_rules::daemon::DaemonConfig;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use oneironautics::log::open_log_read_only;
use oneironautics::metrics::MetricsReader;
use tokio::time::timeout_at;

use self::names::ProjectNames;
use self::published::{Parameters, PublishedDatabase, check_time, ran_too_long};
use self::rows::{BoardRecords, Records, day};
use crate::live_machine::Live;
use crate::off_thread::off_thread;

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
    capnp_rpc::new_client(MetricsViewerServer { sources })
}

struct MetricsViewerServer {
    sources: MetricsSources,
}

impl fc::metrics_viewer::Server for MetricsViewerServer {
    async fn query(
        self: Rc<Self>,
        params: fc::metrics_viewer::QueryParams,
        mut results: fc::metrics_viewer::QueryResults,
    ) -> capnp::Result<()> {
        let query = read_query(params.get()?.get_query()?)?;
        let answer = self.sources.answer(query, QUERY_TIME_LIMIT).await?;
        write_answer(results.get().init_answer(), &answer);
        Ok(())
    }
}

impl MetricsSources {
    /// Copies the tables that `query` reads and runs it, all within `time_limit`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the query is refused or runs too long, and [`Error::Database`] if a store cannot
    /// be read.
    async fn answer(&self, query: MetricsQuery, time_limit: Duration) -> Result<MetricsAnswer> {
        let deadline = Instant::now() + time_limit;
        let sql = query.sql.clone();
        let compile = move || {
            let mut database = PublishedDatabase::new(deadline)?;
            let tables = database.tables_read_by(&sql)?;
            Ok((database, tables))
        };
        let (database, tables) = off_thread(compile).await?;
        let board =
            timeout_at(deadline.into(), self.board_records(&tables)).await.map_err(|_elapsed| ran_too_long())??;
        let sources = self.clone();
        off_thread(move || {
            let answer = sources.copy_and_run(database, &tables, board, &query, deadline);
            // A store stops a read at the deadline with an error of its own, which names no limit.
            answer.or_else(|err| check_time(deadline).and(Err(err)))
        })
        .await
    }

    async fn board_records(&self, tables: &BTreeSet<&str>) -> Result<BoardRecords> {
        let mut board = BoardRecords::default();
        if tables.contains("reviews") {
            board.spec_verdicts = self.divining.spec_verdicts().await?;
        }
        if tables.contains("answers") {
            board.answers = self.divining.given_answers().await?;
        }
        Ok(board)
    }

    fn copy_and_run(
        &self,
        mut database: PublishedDatabase,
        tables: &BTreeSet<&'static str>,
        board: BoardRecords,
        query: &MetricsQuery,
        deadline: Instant,
    ) -> Result<MetricsAnswer> {
        let config = self.config.current();
        let names = ProjectNames::new(&config.projects);
        let parameters = Parameters {
            since: query.since.as_deref().map(calendar_day).transpose()?.unwrap_or_default(),
            project: query.project.as_deref().map(|project| names.published(project)),
        };
        let mut ledger = StateReader::open(&self.db_path)?;
        ledger.stop_at(deadline)?;
        let records = Records {
            names,
            zone: self.zone.clone(),
            ledger,
            memory: self.memory(deadline)?,
            board,
            home: self.home.clone(),
            config,
            work: OnceCell::new(),
        };
        for table in tables {
            database.fill(table, records.rows_of(table)?)?;
            check_time(deadline)?;
        }
        database.run(&query.sql, &parameters)
    }

    /// Opens the memory log, whose reads stop at `deadline`.
    fn memory(&self, deadline: Instant) -> Result<Option<MetricsReader>> {
        if !self.memory_path.exists() {
            return Ok(None);
        }
        let zone = self.zone.clone();
        let day_of = move |time: &str| day(parse_rfc3339_epoch_secs(time)?, &zone).ok();
        open_log_read_only(&self.memory_path)
            .and_then(|log| MetricsReader::new(log, deadline, day_of))
            .map(Some)
            .map_err(|err| Error::Database(format!("the memory log at {}: {err}", self.memory_path.display())))
    }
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
