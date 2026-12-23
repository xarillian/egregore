//! `egregore divine proposals`: the operator's rulings on rank weight proposals.

use std::io::{self, Write as _};
use std::process::ExitCode;

use clap::{Args, Subcommand};
use egregore_contracts::error::Result;
use egregore_divining_domain::{ProposalDecision, ProposalStatus, WeightProposal};
use egregore_divining_server::{rpc_list_proposals, rpc_resolve_proposal};
use egregore_divining_store::DiviningStore;
use serde::Serialize;

use super::views::print_json;
use super::{CommonTarget, Transport, run_with_rpc, select_transport};
use crate::OutputFormat;
use crate::wiring::now_epoch_secs;

#[derive(Subcommand)]
pub(crate) enum ProposalAction {
    /// List weight proposals (newest first).
    List(ProposalListArgs),
    /// Approve a pending weight proposal and activate its weights atomically.
    Approve(ProposalResolveArgs),
    /// Reject a pending weight proposal.
    Reject(ProposalResolveArgs),
}

#[derive(Args)]
pub(crate) struct ProposalListArgs {
    /// Show only pending proposals.
    #[arg(long)]
    pending: bool,
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
    #[command(flatten)]
    target: CommonTarget,
}

#[derive(Args)]
pub(crate) struct ProposalResolveArgs {
    /// Weight proposal identifier (for example, `wp-1`).
    id: String,
    #[command(flatten)]
    target: CommonTarget,
}

pub(super) fn handle_proposals(action: ProposalAction) -> Result<ExitCode> {
    match action {
        ProposalAction::List(args) => {
            let mut proposals = match select_transport(&args.target)? {
                Transport::Rpc(sock) => run_with_rpc(&sock, |svc| async move { rpc_list_proposals(&svc).await })?,
                Transport::Direct(db) => DiviningStore::open(&db)?.list_weight_proposals()?,
            };
            if args.pending {
                proposals.retain(|p| p.status == ProposalStatus::Pending);
            }
            print_proposals(&proposals, args.format)
        }
        ProposalAction::Approve(args) => resolve_proposal(&args, ProposalDecision::Approve),
        ProposalAction::Reject(args) => resolve_proposal(&args, ProposalDecision::Reject),
    }
}

fn resolve_proposal(args: &ProposalResolveArgs, decision: ProposalDecision) -> Result<ExitCode> {
    let now = now_epoch_secs();
    let id = args.id.clone();
    let resolved = match select_transport(&args.target)? {
        Transport::Rpc(sock) => {
            run_with_rpc(&sock, |svc| async move { rpc_resolve_proposal(&svc, &id, decision, now).await })?
        }
        Transport::Direct(db) => DiviningStore::open(&db)?.resolve_weight_proposal(&id, decision, now)?,
    };
    writeln!(io::stdout().lock(), "Proposal {} {}.", resolved.id, resolved.status.as_str())?;
    Ok(ExitCode::SUCCESS)
}

fn print_proposals(proposals: &[WeightProposal], format: OutputFormat) -> Result<ExitCode> {
    match format {
        OutputFormat::Json => {
            let views: Vec<ProposalView> = proposals.iter().map(ProposalView::from_proposal).collect();
            print_json(&views)?;
        }
        OutputFormat::Text => {
            let mut out = io::stdout().lock();
            if proposals.is_empty() {
                writeln!(out, "No proposals.")?;
            }
            for p in proposals {
                writeln!(
                    out,
                    "{} [{}] by {} (seq {}) {}",
                    p.id,
                    p.status.as_str(),
                    p.proposer_id,
                    p.based_on_seq,
                    p.rationale
                )?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[derive(Serialize)]
struct ProposalView {
    id: String,
    proposer_id: String,
    status: &'static str,
    rationale: String,
    based_on_seq: u64,
    created_at: u64,
    resolved_at: Option<u64>,
}

impl ProposalView {
    fn from_proposal(p: &WeightProposal) -> Self {
        Self {
            id: p.id.clone(),
            proposer_id: p.proposer_id.clone(),
            status: p.status.as_str(),
            rationale: p.rationale.clone(),
            based_on_seq: p.based_on_seq.value(),
            created_at: p.created_at,
            resolved_at: p.resolved_at,
        }
    }
}
