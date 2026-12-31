//! Daemon passes and spec reviews over a factory whose tracker, forge, terminals, and worktrees live in memory.

mod adversarial_review;
mod archon_pull_requests;
mod ci_repair_delay;
mod conflict;
mod daemon_loop;
mod daemon_pass;
mod factory_status;
mod issue_questions;
mod lints;
mod mentions;
mod operator_choices;
mod operator_work;
mod published;
mod pull_request_changes;
mod review_desk;
mod review_triage;
mod spec_reviews_pending;
mod spec_stage;
mod spec_store;
mod stalled_runs;
mod world;
