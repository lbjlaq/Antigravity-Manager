//! Read-only telemetry from local client histories. Callers choose the roots.

pub mod antigravity;
mod gemini_cli;
mod report;
mod scan;
mod types;

pub use report::{
    collect, DailyUsage, InvalidRange, LocalUsageReport, ModelUsage, SourceStatus, SourceUsage,
    UsageRange, UsageRoots, UsageSummary,
};
use scan::ScanBudget;
use types::{ReadOutcome, UsageTurn};
pub use types::{TokenCounts, UsageRoot, UsageSource};
