//! Embedded DataBobr Data Discovery & Analytics Agent.
//!
//! Combines Catalog + Code Discovery (OpenMetadata, Confluence, linked `.sql`/`.py`
//! scripts), mandatory Preflight Sizing (`get_approximate_row_count` + `EXPLAIN`),
//! silent read-only probing with Aggregates-Only default + explicit Raw Sample toggle,
//! structured `ask_user` clarifications, 4-tier security execution, and DQ auditing.

pub mod code_discovery;
pub mod llm_client;
pub mod models;
pub mod profiler;
pub mod runner;
pub mod sizing;
pub mod store;
pub mod tools;

#[cfg(test)]
mod complex_e2e_tests;
#[cfg(test)]
mod live_e2e_tests;
#[cfg(test)]
mod tests;

pub use models::{
    AgentMessage, AgentPendingQuestion, AgentPhase, AgentSession, AgentSessionSummary,
    AgentStreamEvent, AgentToolStep, ColumnQualityMetric, DqReport, JoinAuditMetric, SqlProposal,
    VolumeAssessment, VolumeTier, AGENT_EVENT_NAME,
};
