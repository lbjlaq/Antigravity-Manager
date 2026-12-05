use am_local_usage::{collect, UsageRoot, UsageRoots};
use chrono::Local;
use std::{env, path::PathBuf};

pub use am_local_usage::{
    DailyUsage, InvalidRange, LocalUsageReport, ModelUsage, SourceStatus, SourceUsage, TokenCounts,
    UsageRange, UsageSource, UsageSummary,
};

fn system_home() -> Option<PathBuf> {
    // On Windows Node's os.homedir() (Gemini CLI) honors USERPROFILE, while
    // dirs::home_dir() uses the known folder even in a redirected profile.
    #[cfg(windows)]
    if let Some(profile) = env::var_os("USERPROFILE").filter(|p| !p.is_empty()) {
        return Some(profile.into());
    }
    dirs::home_dir()
}

/// Read recorded usage without opening account storage or contacting any service.
pub fn get_local_recorded_usage(range: UsageRange) -> Result<LocalUsageReport, InvalidRange> {
    let home = system_home().map(|path| UsageRoot {
        path,
        explicit: false,
    });
    let gemini_home = env::var_os("GEMINI_CLI_HOME")
        .filter(|path| !path.is_empty())
        .map(|path| UsageRoot {
            path: path.into(),
            explicit: true,
        })
        .or_else(|| home.clone());
    collect(
        &UsageRoots {
            antigravity_home: home,
            gemini_home,
        },
        range,
        &Local,
    )
}
