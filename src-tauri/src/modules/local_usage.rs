use am_local_usage::{collect, InvalidRange, LocalUsageReport, UsageRange, UsageRoot, UsageRoots};
use std::{env, path::PathBuf, time::Duration};

#[derive(Clone, Copy)]
pub enum LocalUsageAccess {
    Desktop,
    Server,
}

fn system_home() -> Option<PathBuf> {
    // Like Gemini CLI's os.homedir(), honor redirected Windows profiles.
    #[cfg(windows)]
    if let Some(profile) = env::var_os("USERPROFILE").filter(|p| !p.is_empty()) {
        return Some(profile.into());
    }
    dirs::home_dir()
}

fn explicit_root(key: &str) -> Option<UsageRoot> {
    env::var_os(key).map(|path| UsageRoot {
        path: path.into(),
        explicit: true,
    })
}

fn roots(access: LocalUsageAccess) -> UsageRoots {
    let (home, gemini_override) = match access {
        LocalUsageAccess::Desktop => (
            system_home().map(|path| UsageRoot {
                path,
                explicit: false,
            }),
            explicit_root("GEMINI_CLI_HOME").filter(|root| !root.path.as_os_str().is_empty()),
        ),
        LocalUsageAccess::Server => {
            let Some(home) = explicit_root("ABV_LOCAL_USAGE_HOME") else {
                return UsageRoots::default();
            };
            // An invalid opt-in is reported as partial by the collector, but
            // must never enable scans via an override or process Home.
            let gemini_override = home
                .path
                .is_absolute()
                .then(|| explicit_root("ABV_LOCAL_USAGE_GEMINI_HOME"))
                .flatten();
            (Some(home), gemini_override)
        }
    };
    UsageRoots {
        gemini_home: gemini_override.or_else(|| home.clone()),
        antigravity_home: home,
    }
}

/// Read only host-selected history, without opening gateway state.
pub fn get_report(
    access: LocalUsageAccess,
    range: UsageRange,
) -> Result<LocalUsageReport, InvalidRange> {
    range.validate()?;
    collect(&roots(access), range, &chrono::Local)
}

#[derive(Debug)]
pub enum ReportError {
    InvalidRange,
    Busy,
    ScanFailed,
}

impl std::fmt::Display for ReportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRange => std::fmt::Display::fmt(&InvalidRange, f),
            Self::Busy => f.write_str("local usage scan is busy"),
            Self::ScanFailed => f.write_str("local usage scan failed"),
        }
    }
}

pub async fn get_report_async(
    access: LocalUsageAccess,
    range: UsageRange,
) -> Result<LocalUsageReport, ReportError> {
    static SCAN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    range.validate().map_err(|_| ReportError::InvalidRange)?;
    let guard = tokio::time::timeout(Duration::from_secs(5), SCAN.lock())
        .await
        .map_err(|_| ReportError::Busy)?;
    tokio::task::spawn_blocking(move || {
        // Cancelling an IPC/HTTP request does not cancel a running blocking task.
        let _guard = guard;
        get_report(access, range).map_err(|_| ReportError::InvalidRange)
    })
    .await
    .map_err(|_| ReportError::ScanFailed)?
}
