use super::limit_overrides::EnvConfigError;
use super::system_ram::{MemoryDetectError, SystemMemoryInfo, detect_system_memory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Bounds applied when normalizing AST output into `evidence` rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceLimits {
    /// Largest number of evidence items kept per file; excess items are
    /// discarded and recorded in a truncation `Diagnostic`.
    pub max_items_per_file: usize,
    /// Largest serialized JSON payload kept for one evidence item; larger
    /// items are discarded.
    pub max_payload_bytes_per_item: usize,
    /// Largest cumulative serialized payload kept per file; once reached,
    /// remaining items are discarded.
    pub max_payload_bytes_per_file: usize,
}

#[cfg(test)]
impl Default for EvidenceLimits {
    fn default() -> Self {
        Self {
            max_items_per_file: 100_000,
            max_payload_bytes_per_item: 256 * 1024,
            max_payload_bytes_per_file: 64 * 1024 * 1024,
        }
    }
}

/// Largest TEXT/BLOB the bundled SQLite can store (`SQLITE_MAX_LENGTH` = 1e9).
pub(crate) const SQLITE_MAX_VALUE_BYTES: u64 = 1_000_000_000;

/// Resource ceilings for sync, SQL query, Tree-sitter structure, and paging.
///
/// Every field except `evidence` can be overridden by the human in
/// `~/.slugthug/slugaudit/config.json` or via `SLUGAUDIT_<FIELD>` environment
/// variables. Set-but-invalid values or `0` fail closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceLimits {
    /// Largest single file read into memory for hashing and indexing.
    pub max_file_bytes: u64,
    /// Largest file content a grammar is run on (`oversize_for_parse` above it).
    pub max_parse_bytes: u64,
    /// Wall-clock budget in milliseconds for parsing one file.
    pub max_parse_wall_clock_ms: u64,
    /// Cap on the sum of sampled file sizes in one publish.
    pub max_total_import_bytes: u64,
    /// Cap on serialized JSON bytes returned by one `query` or `leads` page.
    pub max_query_response_bytes: usize,
    /// Default page size in serialized JSON bytes when `page_bytes` is omitted.
    pub default_page_bytes: usize,
    /// Maximum SQL text length accepted by `query` (UTF-8 bytes).
    pub max_query_sql_bytes: usize,
    /// Cap on SQLite virtual-machine steps per `query` execution.
    pub max_query_vm_steps: u32,
    /// Wall-clock budget for one `query` execution.
    pub max_query_wall_clock: Duration,
    /// Largest single TEXT or BLOB column value `query` returns.
    pub max_query_value_bytes: usize,
    /// Maximum Tree-sitter query text length for `structure` (UTF-8 bytes).
    pub max_structure_query_bytes: usize,
    /// Maximum capture matches returned on one `structure` page.
    pub max_structure_matches: usize,
    /// Wall-clock budget for one `structure` execution.
    pub max_structure_execution_time: Duration,
    /// Wall-clock budget for one sync operation across discovery, parse, and publish.
    pub max_sync_wall_clock: Duration,
    /// Total bytes of paged results retained in the result store.
    pub max_result_store_bytes: u64,
    /// Seconds an unfinished paged result stays protected from reclaim after its last page.
    pub result_active_grace_secs: u64,
    /// Per-file bounds applied when normalizing evidence into rows.
    pub evidence: EvidenceLimits,
}

const DEFAULT_BASELINE_MEMORY: SystemMemoryInfo = SystemMemoryInfo {
    total_bytes: 16 * 1024 * 1024 * 1024,
    available_bytes: 16 * 1024 * 1024 * 1024,
};

impl Default for ResourceLimits {
    fn default() -> Self {
        adaptive_limits(DEFAULT_BASELINE_MEMORY)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
/// Named resource-limit presets an operator selects via `SLUGAUDIT_PROFILE`
/// or the global `config.json`.
pub enum AuditProfile {
    /// Everyday coding assistant mode: fast, responsive, conservative budgets.
    Lean,
    /// Deep security audit and due-diligence mode: large file limits, up to 200,000 evidence items per file, generous time budgets.
    Audit,
    /// Adaptive mode: automatically scales limits based on host physical RAM and available memory.
    #[default]
    Adaptive,
}

impl AuditProfile {
    #[must_use]
    /// Case-insensitive parse of a profile name; anything unrecognized is `None`
    /// (`profile_from_env` reports the discarded setting).
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "lean" => Some(Self::Lean),
            "audit" => Some(Self::Audit),
            "adaptive" => Some(Self::Adaptive),
            _ => None,
        }
    }
}

/// What a valid `SLUGAUDIT_PROFILE` is, for the startup error.
const PROFILE_EXPECTED: &str = "one of `lean`, `audit`, `adaptive`";

/// Resolves `SLUGAUDIT_PROFILE`.
///
/// An unset variable means the operator chose no profile: `Ok(None)` and the
/// default applies. A variable that IS set but is not a known profile (or is
/// not Unicode) is operator intent that cannot be honored, so it is an
/// error naming the variable (never the value) and startup fails closed.
///
/// # Errors
///
/// Returns [`EnvConfigError`] for a set-but-invalid value.
pub(crate) fn profile_from_env() -> Result<Option<AuditProfile>, EnvConfigError> {
    match std::env::var("SLUGAUDIT_PROFILE") {
        Err(std::env::VarError::NotPresent) => Ok(None),
        // `VarError::NotUnicode`'s Display prints lossy bytes rather than a
        // clean type hint, so only the variable name is reported.
        Err(std::env::VarError::NotUnicode(_)) => Err(EnvConfigError::NotUnicode {
            variable: "SLUGAUDIT_PROFILE".to_owned(),
            expected: PROFILE_EXPECTED.to_owned(),
        }),
        Ok(raw) => AuditProfile::parse_str(&raw)
            .map(Some)
            .ok_or_else(|| EnvConfigError::Invalid {
                variable: "SLUGAUDIT_PROFILE".to_owned(),
                expected: PROFILE_EXPECTED.to_owned(),
            }),
    }
}

/// Default `query`/`leads` page size in every profile: small enough that a
/// client which passes a tool result to the model unbounded is not flooded,
/// large enough for a useful page. Clamped to `max_query_response_bytes`.
pub(crate) const DEFAULT_PAGE_BYTES: usize = 64 * 1024;

/// Largest file content a grammar is run on, in every profile (see
/// `ResourceLimits::max_parse_bytes`). Parse time and memory grow with the
/// input, so this is what bounds them; it is not scaled with RAM because the
/// cost it bounds is per parse, not per host.
pub(crate) const DEFAULT_MAX_PARSE_BYTES: u64 = 2 * 1024 * 1024;

/// Wall-clock allowance for every parse of one file, in milliseconds, in
/// every profile (see `ResourceLimits::max_parse_wall_clock_ms`). Well above
/// a normal parse (a 2 MiB file parses in well under a second) and far below
/// the sync budget, so one pathological file costs seconds, not the sync.
pub(crate) const DEFAULT_MAX_PARSE_WALL_CLOCK_MS: u64 = 5_000;

/// Longest tree-sitter query text `structure` compiles, in every profile (see
/// `ResourceLimits::max_structure_query_bytes`). Query compilation cost grows
/// with the text and has no deadline of its own, so the text is bounded
/// instead; 16 KiB is far above any query a model writes by hand.
pub(crate) const DEFAULT_MAX_STRUCTURE_QUERY_BYTES: usize = 16 * 1024;

/// How many times `max_query_response_bytes` the result store may hold (see
/// `ResourceLimits::max_result_store_bytes`): four maximal responses.
const RESULT_STORE_BUDGET_FACTOR: u64 = 4;

/// Seconds an unfinished paged result stays protected after its last page, in
/// every profile (see `ResourceLimits::result_active_grace_secs`).
pub(crate) const DEFAULT_RESULT_ACTIVE_GRACE_SECS: u64 = 900;

/// The result store budget derived from a profile's response ceiling.
pub(super) fn result_store_budget(max_query_response_bytes: usize) -> u64 {
    // KEEP saturating: a budget ceiling clamped at u64::MAX behaves identically, since no result file can exceed u64::MAX bytes
    (max_query_response_bytes as u64).saturating_mul(RESULT_STORE_BUDGET_FACTOR)
}

/// The complete limit set for one profile. `Adaptive` scales the import
/// budget from detected host memory.
///
/// # Errors
///
/// Returns [`MemoryDetectError`] for `Adaptive` when host memory cannot be
/// detected; `Lean` and `Audit` need no detection.
pub fn limits_for_profile(profile: AuditProfile) -> Result<ResourceLimits, MemoryDetectError> {
    limits_for_profile_with(profile, detect_system_memory)
}

/// [`limits_for_profile`] with the memory detector supplied.
pub(crate) fn limits_for_profile_with(
    profile: AuditProfile,
    detect: impl FnOnce() -> Result<SystemMemoryInfo, MemoryDetectError>,
) -> Result<ResourceLimits, MemoryDetectError> {
    match profile {
        AuditProfile::Lean => Ok(lean_limits()),
        AuditProfile::Audit => Ok(audit_limits()),
        AuditProfile::Adaptive => Ok(adaptive_limits(detect()?)),
    }
}

/// Conservative laptop budgets: fast to satisfy, bounded in every dimension.
pub(super) fn lean_limits() -> ResourceLimits {
    ResourceLimits {
        max_file_bytes: 32 * 1024 * 1024,
        max_parse_bytes: DEFAULT_MAX_PARSE_BYTES,
        max_parse_wall_clock_ms: DEFAULT_MAX_PARSE_WALL_CLOCK_MS,
        max_total_import_bytes: 2 * 1024 * 1024 * 1024,
        max_query_response_bytes: 32 * 1024 * 1024,
        default_page_bytes: DEFAULT_PAGE_BYTES,
        max_query_sql_bytes: 50_000,
        max_query_vm_steps: 5_000_000,
        max_query_wall_clock: Duration::from_secs(10),
        max_query_value_bytes: 32 * 1024 * 1024,
        max_structure_query_bytes: DEFAULT_MAX_STRUCTURE_QUERY_BYTES,
        max_structure_matches: 2_000,
        max_structure_execution_time: Duration::from_secs(10),
        max_sync_wall_clock: Duration::from_secs(30),
        max_result_store_bytes: result_store_budget(32 * 1024 * 1024),
        result_active_grace_secs: DEFAULT_RESULT_ACTIVE_GRACE_SECS,
        evidence: EvidenceLimits {
            max_items_per_file: 50_000,
            max_payload_bytes_per_item: 128 * 1024,
            max_payload_bytes_per_file: 32 * 1024 * 1024,
        },
    }
}

/// Deep-audit budgets: large files, uncapped AST blocks, generous time.
fn audit_limits() -> ResourceLimits {
    ResourceLimits {
        max_file_bytes: 256 * 1024 * 1024,
        max_parse_bytes: DEFAULT_MAX_PARSE_BYTES,
        max_parse_wall_clock_ms: DEFAULT_MAX_PARSE_WALL_CLOCK_MS,
        max_total_import_bytes: 32 * 1024 * 1024 * 1024,
        max_query_response_bytes: 256 * 1024 * 1024,
        default_page_bytes: DEFAULT_PAGE_BYTES,
        max_query_sql_bytes: 200_000,
        max_query_vm_steps: 50_000_000,
        max_query_wall_clock: Duration::from_mins(1),
        max_query_value_bytes: 256 * 1024 * 1024,
        max_structure_query_bytes: DEFAULT_MAX_STRUCTURE_QUERY_BYTES,
        max_structure_matches: 20_000,
        max_structure_execution_time: Duration::from_mins(1),
        max_sync_wall_clock: Duration::from_secs(90),
        max_result_store_bytes: result_store_budget(256 * 1024 * 1024),
        result_active_grace_secs: DEFAULT_RESULT_ACTIVE_GRACE_SECS,
        evidence: EvidenceLimits {
            max_items_per_file: 200_000,
            max_payload_bytes_per_item: 512 * 1024,
            max_payload_bytes_per_file: 256 * 1024 * 1024,
        },
    }
}

/// Budgets scaled from detected host memory.
pub(crate) fn adaptive_limits(ram: SystemMemoryInfo) -> ResourceLimits {
    // SQLite cannot store a value larger than `SQLITE_MAX_LENGTH`;
    // clamping here keeps a per-file skip from becoming a failed
    // publish at the insert.
    let max_file = (ram.total_bytes / 10).clamp(32 * 1024 * 1024, SQLITE_MAX_VALUE_BYTES);
    let import_floor = (4_u64 * 1024 * 1024 * 1024).min((ram.total_bytes / 2).max(max_file));
    let import_budget = (ram.available_bytes / 2).max(import_floor);
    ResourceLimits {
        max_file_bytes: max_file,
        max_parse_bytes: DEFAULT_MAX_PARSE_BYTES,
        max_parse_wall_clock_ms: DEFAULT_MAX_PARSE_WALL_CLOCK_MS,
        max_total_import_bytes: import_budget,
        max_query_response_bytes: max_file as usize,
        default_page_bytes: DEFAULT_PAGE_BYTES,
        max_query_sql_bytes: 200_000,
        max_query_vm_steps: 50_000_000,
        max_query_wall_clock: Duration::from_mins(1),
        max_query_value_bytes: max_file as usize,
        max_structure_query_bytes: DEFAULT_MAX_STRUCTURE_QUERY_BYTES,
        max_structure_matches: 20_000,
        max_structure_execution_time: Duration::from_mins(1),
        max_sync_wall_clock: Duration::from_secs(90),
        max_result_store_bytes: result_store_budget(max_file as usize),
        result_active_grace_secs: DEFAULT_RESULT_ACTIVE_GRACE_SECS,
        evidence: EvidenceLimits {
            max_items_per_file: 200_000,
            max_payload_bytes_per_item: 512 * 1024,
            max_payload_bytes_per_file: max_file as usize,
        },
    }
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "profile_tests.rs"]
mod profile_tests;
