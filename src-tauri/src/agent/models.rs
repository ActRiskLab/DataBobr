use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const AGENT_EVENT_NAME: &str = "databobr://agent-event";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentPhase {
    Idle,
    Discovering,
    Sizing,
    Probing,
    AwaitingUser,
    Executing,
    Auditing,
    Completed,
    Cancelled,
    Error,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VolumeTier {
    Small,
    Medium,
    Large,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TableSizeEstimate {
    pub table: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approximate_rows: Option<u64>,
    pub is_partitioned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partition_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VolumeAssessment {
    pub tier: VolumeTier,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_rows: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_cost: Option<f64>,
    pub has_full_scan_warning: bool,
    pub has_motion_warning: bool,
    pub has_partition_filter: bool,
    pub has_row_limit: bool,
    #[serde(default)]
    pub tables: Vec<TableSizeEstimate>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_scope_hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explain_excerpt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentQuestionOption {
    pub label: String,
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentQuestionItem {
    pub id: String,
    pub prompt: String,
    #[serde(default)]
    pub options: Vec<AgentQuestionOption>,
    #[serde(default = "default_true")]
    pub allow_free_text: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentPendingQuestion {
    pub question_id: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hypothesis: Option<String>,
    #[serde(default)]
    pub questions: Vec<AgentQuestionItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ColumnQualityMetric {
    pub column: String,
    pub non_null_count: u64,
    pub null_count: u64,
    pub non_null_pct: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub empty_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub distinct_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_description: Option<String>,
    #[serde(default)]
    pub catalog_tags: Vec<String>,
    pub suggested_criticality: String,
    pub rationale: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct JoinAuditMetric {
    pub base_rows: u64,
    pub result_rows: u64,
    pub fan_out_ratio: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unmatched_pct: Option<f64>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DqReport {
    pub target_label: String,
    pub row_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sampled_scope: Option<String>,
    #[serde(default)]
    pub key_columns: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicate_key_groups: Option<u64>,
    #[serde(default)]
    pub columns: Vec<ColumnQualityMetric>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub join_audit: Option<JoinAuditMetric>,
    #[serde(default)]
    pub criticality_ideas: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SqlProposal {
    pub id: String,
    pub title: String,
    pub sql: String,
    pub target_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_content: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentToolStep {
    pub id: String,
    pub tool_name: String,
    pub phase: AgentPhase,
    pub status: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sql: Option<String>,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentMessage {
    pub id: String,
    pub role: String,
    pub content: String,
    pub created_at: String,
    #[serde(default)]
    pub steps: Vec<AgentToolStep>,
}

/// Internal OpenAI-compatible conversation message persisted for seamless multi-turn resumption.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LlmMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<LlmToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LlmToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub call_type: String,
    pub function: LlmFunctionCall,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LlmFunctionCall {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionSummary {
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub raw_data_mode: bool,
    pub phase: AgentPhase,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentSession {
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub raw_data_mode: bool,
    pub phase: AgentPhase,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub messages: Vec<AgentMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_question: Option<AgentPendingQuestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_sizing: Option<VolumeAssessment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_dq_report: Option<DqReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_sql_proposal: Option<SqlProposal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sql_proposals: Vec<SqlProposal>,
    #[serde(default, skip_serializing)]
    pub llm_history: Vec<LlmMessage>,
}

impl AgentSession {
    pub fn summary(&self) -> AgentSessionSummary {
        AgentSessionSummary {
            id: self.id.clone(),
            title: self.title.clone(),
            connection_id: self.connection_id.clone(),
            connection_name: self.connection_name.clone(),
            database: self.database.clone(),
            schema: self.schema.clone(),
            raw_data_mode: self.raw_data_mode,
            phase: self.phase,
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStreamEvent {
    pub session_id: String,
    pub kind: String,
    pub phase: AgentPhase,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<AgentToolStep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<AgentMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_question: Option<AgentPendingQuestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sizing: Option<VolumeAssessment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dq_report: Option<DqReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sql_proposal: Option<SqlProposal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
