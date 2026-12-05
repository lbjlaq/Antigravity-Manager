use am_core::stats::{
    get_local_recorded_usage, SourceStatus, UsageRange, UsageSource, UsageSummary,
};
use anyhow::{bail, Context, Result};
use chrono::{Days, Local, NaiveDate, TimeDelta, TimeZone};
use comfy_table::Table;

fn first_in_day(day: NaiveDate) -> Option<i64> {
    let midnight = day.and_hms_opt(0, 0, 0)?;
    // Some zones change offset at midnight. In a gap, use the first valid
    // local second; in an overlap, use the earlier occurrence.
    (0..86_400).find_map(|seconds| {
        let local = midnight.checked_add_signed(TimeDelta::seconds(seconds))?;
        Local
            .from_local_datetime(&local)
            .earliest()
            .map(|dt| dt.timestamp_millis())
    })
}

fn range_bounds(range: &str, date: Option<&str>) -> Result<UsageRange> {
    let mut bounds = UsageRange::default();
    if let Some(date) = date {
        let day = NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d")
            .context("Invalid --date, expected YYYY-MM-DD")?;
        bounds.start_ts_ms =
            Some(first_in_day(day).context("Date does not exist in the local timezone")?);
        let next = day.succ_opt().context("Date is out of range")?;
        // A date-line change can skip the entire next calendar day.
        let next_start = first_in_day(next)
            .or_else(|| next.succ_opt().and_then(first_in_day))
            .context("The end of this date is out of range")?;
        bounds.end_ts_ms = next_start.checked_sub(1);
    } else {
        let days_back = match range.to_ascii_lowercase().as_str() {
            "today" | "1d" | "24h" => 0,
            "7d" | "7days" | "week" => 6,
            "30d" | "30days" | "month" => 29,
            "all" => return Ok(bounds),
            _ => bail!("Unsupported --range for local stats; use today, 7d, 30d, or all"),
        };
        let today = Local::now().date_naive();
        let start = today
            .checked_sub_days(Days::new(days_back))
            .context("Date is out of range")?;
        bounds.start_ts_ms = Some(
            first_in_day(start)
                .or_else(|| start.succ_opt().and_then(first_in_day))
                .context("The start of this range is out of range")?,
        );
    }
    bounds.validate()?;
    Ok(bounds)
}

fn table(label: &str) -> Table {
    let mut table = Table::new();
    table.set_header([
        label,
        "Turns",
        "Sessions",
        "Prompt",
        "Uncached",
        "Output",
        "Cached",
        "Thoughts",
        "Tool prompt",
        "Total",
    ]);
    table
}

fn add_row(table: &mut Table, label: &str, summary: &UsageSummary) {
    let t = &summary.tokens;
    let mut values = vec![
        label.to_owned(),
        summary.recorded_turns.to_string(),
        summary.sessions.to_string(),
    ];
    values.extend(
        [
            t.prompt,
            t.uncached_prompt,
            t.output,
            t.cached,
            t.thoughts,
            t.tool_prompt,
            t.total,
        ]
        .map(|n| n.map_or_else(|| "—".to_owned(), |v| v.to_string())),
    );
    table.add_row(values);
}

pub fn run(view: &str, range: &str, date: Option<&str>, json: bool) -> Result<()> {
    let (models, daily) = match view.to_ascii_lowercase().as_str() {
        "all" => (true, true),
        "model" | "models" => (true, false),
        "timeline" | "time" => (false, true),
        "app" | "host" => (false, false),
        "account" | "acc" => bail!("Local stats are not attributed to accounts"),
        _ => bail!("Unsupported --view for local stats; use all, app, model, or timeline"),
    };
    let report = get_local_recorded_usage(range_bounds(range, date)?)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }

    println!("Recorded local usage (— = unknown; not billing or quota)");
    for source in report.sources {
        let name = match source.source {
            UsageSource::Antigravity => "Antigravity desktop / IDE",
            UsageSource::Agy => "Antigravity CLI (agy)",
            UsageSource::GeminiCli => "Gemini CLI",
        };
        let status = match source.status {
            SourceStatus::Unconfigured => "not configured",
            SourceStatus::Partial => "partial scan",
            SourceStatus::Complete => "scan complete",
        };
        println!(
            "\n{name} ({status}; skipped {} files, {} records)",
            source.skipped_files, source.skipped_records
        );
        if source.summary.recorded_turns == 0 {
            println!("No recorded turns in this range.");
            continue;
        }
        let mut summary = table("Scope");
        add_row(&mut summary, "Source", &source.summary);
        println!("{summary}");
        if models {
            let mut table = table("Model");
            for row in source.models {
                // Model labels originate in history; never emit terminal controls.
                let model = row
                    .model
                    .as_deref()
                    .map(|m| m.chars().filter(|c| !c.is_control()).collect::<String>());
                add_row(
                    &mut table,
                    model.as_deref().unwrap_or("Unknown model"),
                    &row.summary,
                );
            }
            println!("{table}");
        }
        if daily {
            let mut table = table("Local date");
            for row in source.daily {
                add_row(&mut table, &row.date, &row.summary);
            }
            println!("{table}");
        }
    }
    Ok(())
}
