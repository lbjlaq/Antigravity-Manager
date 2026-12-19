use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct UsageRoot {
    pub path: PathBuf,
    pub explicit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageSource {
    Antigravity,
    Agy,
    GeminiCli,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCounts {
    pub prompt: Option<u64>,
    pub uncached_prompt: Option<u64>,
    pub output: Option<u64>,
    pub cached: Option<u64>,
    pub thoughts: Option<u64>,
    pub tool_prompt: Option<u64>,
    pub total: Option<u64>,
}

impl TokenCounts {
    pub(crate) fn antigravity(
        input: Option<u64>,
        cached: Option<u64>,
        output: Option<u64>,
        thoughts: Option<u64>,
    ) -> Self {
        let prompt = input.zip(cached).and_then(|(a, b)| a.checked_add(b));
        let total = prompt.zip(output).and_then(|(a, b)| a.checked_add(b));
        Self {
            prompt,
            uncached_prompt: input,
            output,
            cached,
            thoughts,
            tool_prompt: None,
            total,
        }
    }
}

/// Only fields from the model record itself; never the legacy UI's estimates.
#[derive(Clone, Debug)]
pub(crate) struct RecordedTurn {
    pub timestamp_ms: i64,
    pub model: Option<String>,
    pub tokens: TokenCounts,
}

pub(crate) struct UsageTurn {
    pub session_key: std::sync::Arc<str>,
    pub record: RecordedTurn,
}

pub(crate) struct ReadOutcome {
    pub source: UsageSource,
    pub turns: Vec<UsageTurn>,
    pub skipped_files: u64,
    pub skipped_records: u64,
    pub partial: bool,
}

impl ReadOutcome {
    pub fn new(source: UsageSource) -> Self {
        Self {
            source,
            turns: Vec::new(),
            skipped_files: 0,
            skipped_records: 0,
            partial: false,
        }
    }

    pub fn skip_file(&mut self) {
        self.partial = true;
        self.skipped_files += 1;
    }

    pub fn skip_records(&mut self, count: u64) {
        self.partial |= count != 0;
        self.skipped_records += count;
    }
}
