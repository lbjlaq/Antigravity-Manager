use crate::{
    antigravity, gemini_cli, ReadOutcome, ScanBudget, TokenCounts, UsageRoot, UsageSource,
};
use chrono::{DateTime, Offset, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub struct UsageRoots {
    pub antigravity_home: Option<UsageRoot>,
    pub gemini_home: Option<UsageRoot>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRange {
    pub start_ts_ms: Option<i64>,
    pub end_ts_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidRange;

impl std::fmt::Display for InvalidRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid local usage time range")
    }
}

impl std::error::Error for InvalidRange {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceStatus {
    Unconfigured,
    Complete,
    Partial,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageSummary {
    pub recorded_turns: u64,
    pub sessions: u64,
    pub tokens: TokenCounts,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyUsage {
    pub date: String,
    #[serde(flatten)]
    pub summary: UsageSummary,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelUsage {
    pub model: Option<String>,
    #[serde(flatten)]
    pub summary: UsageSummary,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceUsage {
    pub source: UsageSource,
    pub status: SourceStatus,
    pub skipped_files: u64,
    pub skipped_records: u64,
    pub summary: UsageSummary,
    pub daily: Vec<DailyUsage>,
    pub models: Vec<ModelUsage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalUsageReport {
    pub sources: Vec<SourceUsage>,
}

impl UsageRange {
    pub fn validate(self) -> Result<(), InvalidRange> {
        if self
            .start_ts_ms
            .zip(self.end_ts_ms)
            .is_some_and(|(start, end)| start > end)
            || [self.start_ts_ms, self.end_ts_ms]
                .into_iter()
                .flatten()
                .any(|ts| DateTime::<Utc>::from_timestamp_millis(ts).is_none())
        {
            return Err(InvalidRange);
        }
        Ok(())
    }

    fn contains(self, time: i64) -> bool {
        self.start_ts_ms.is_none_or(|start| time >= start)
            && self.end_ts_ms.is_none_or(|end| time <= end)
    }
}

#[derive(Default)]
struct Bucket {
    summary: UsageSummary,
    sessions: HashSet<Arc<str>>,
}

impl Bucket {
    fn add(&mut self, session: &Arc<str>, tokens: TokenCounts) {
        let summary = &mut self.summary;
        if summary.recorded_turns == 0 {
            summary.tokens = tokens;
        } else {
            let add = |a: Option<u64>, b: Option<u64>| a?.checked_add(b?);
            let sum = summary.tokens;
            summary.tokens = TokenCounts {
                prompt: add(sum.prompt, tokens.prompt),
                uncached_prompt: add(sum.uncached_prompt, tokens.uncached_prompt),
                output: add(sum.output, tokens.output),
                cached: add(sum.cached, tokens.cached),
                thoughts: add(sum.thoughts, tokens.thoughts),
                tool_prompt: add(sum.tool_prompt, tokens.tool_prompt),
                total: add(sum.total, tokens.total),
            };
        }
        summary.recorded_turns += 1;
        if self.sessions.insert(Arc::clone(session)) {
            summary.sessions += 1;
        }
    }
}

fn summarize<Tz: chrono::TimeZone>(
    source: UsageSource,
    outcome: Option<ReadOutcome>,
    range: UsageRange,
    timezone: &Tz,
) -> SourceUsage {
    let mut result = SourceUsage {
        source,
        status: SourceStatus::Unconfigured,
        skipped_files: 0,
        skipped_records: 0,
        summary: UsageSummary::default(),
        daily: Vec::new(),
        models: Vec::new(),
    };
    let Some(outcome) = outcome else {
        return result;
    };
    debug_assert_eq!(outcome.source, source);
    let mut summary = Bucket::default();
    let mut daily = BTreeMap::<_, Bucket>::new();
    let mut models = BTreeMap::<_, Bucket>::new();
    result.skipped_files = outcome.skipped_files;
    result.skipped_records = outcome.skipped_records;
    for turn in outcome.turns {
        let record = turn.record;
        if !range.contains(record.timestamp_ms) {
            continue;
        }
        let date = DateTime::<Utc>::from_timestamp_millis(record.timestamp_ms)
            .and_then(|dt| {
                let utc = dt.naive_utc();
                let offset = timezone.offset_from_utc_datetime(&utc).fix();
                utc.checked_add_offset(offset)
            })
            .map(|dt| dt.date());
        let Some(date) = date else {
            result.skipped_records += 1;
            continue;
        };
        summary.add(&turn.session_key, record.tokens);
        daily
            .entry(date)
            .or_default()
            .add(&turn.session_key, record.tokens);
        models
            .entry(record.model)
            .or_default()
            .add(&turn.session_key, record.tokens);
    }
    result.status = if outcome.partial || result.skipped_records > 0 {
        SourceStatus::Partial
    } else {
        SourceStatus::Complete
    };
    result.summary = summary.summary;
    result.daily = daily
        .into_iter()
        .map(|(date, bucket)| DailyUsage {
            date: date.to_string(),
            summary: bucket.summary,
        })
        .collect();
    result.models = models
        .into_iter()
        .map(|(model, bucket)| ModelUsage {
            model,
            summary: bucket.summary,
        })
        .collect();
    result
}

pub fn collect<Tz: chrono::TimeZone>(
    roots: &UsageRoots,
    range: UsageRange,
    timezone: &Tz,
) -> Result<LocalUsageReport, InvalidRange> {
    range.validate()?;
    let mut budget = ScanBudget::default();
    let [desktop, agy] = roots
        .antigravity_home
        .as_ref()
        .map(|root| antigravity::read(root, &mut budget).map(Some))
        .unwrap_or([None, None]);
    let gemini = roots
        .gemini_home
        .as_ref()
        .map(|root| gemini_cli::read(root, &mut budget));
    Ok(LocalUsageReport {
        sources: [
            (UsageSource::Antigravity, desktop),
            (UsageSource::Agy, agy),
            (UsageSource::GeminiCli, gemini),
        ]
        .into_iter()
        .map(|(source, outcome)| summarize(source, outcome, range, timezone))
        .collect(),
    })
}
