use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Product {
    Cli,
    Desktop,
    Ide,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Release {
    pub version: String,
    pub execution_id: String,
}

impl Product {
    fn cli_directory() -> Result<PathBuf> {
        if cfg!(windows) {
            Ok(dirs::data_local_dir()
                .context("Missing local application directory")?
                .join("agy/bin"))
        } else {
            Ok(dirs::home_dir()
                .context("Missing home directory")?
                .join(".local/bin"))
        }
    }

    pub async fn installed(self) -> Result<Option<String>> {
        if self == Self::Cli {
            let exe = Self::cli_directory()?.join(if cfg!(windows) { "agy.exe" } else { "agy" });
            let mut command = tokio::process::Command::new(if exe.is_file() {
                exe
            } else {
                PathBuf::from("agy")
            });
            #[cfg(windows)]
            command.creation_flags(0x08000000);
            let output = tokio::time::timeout(
                Duration::from_secs(5),
                command.arg("--version").kill_on_drop(true).output(),
            )
            .await?;
            let output = match output {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                result => result?,
            };
            if !output.status.success() {
                bail!("agy --version failed: {}", output.status);
            }
            return crate::version::extract_semver(&String::from_utf8_lossy(&output.stdout))
                .map(Some)
                .context("Unrecognized agy version");
        }
        let target = if self == Self::Ide {
            crate::types::TargetHost::Ide
        } else {
            crate::types::TargetHost::App
        };
        tokio::task::spawn_blocking(move || {
            let Some(path) = crate::version::locate_target_executable(target) else {
                return Ok(None);
            };
            Ok(Some(
                crate::version::get_antigravity_version_with_path(target, Some(&path))?
                    .short_version,
            ))
        })
        .await?
    }

    pub async fn install(self, version: &str) -> Result<()> {
        static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _guard = INSTALL
            .try_lock()
            .map_err(|_| anyhow!("An installation is already running"))?;
        let release = self
            .releases()
            .await?
            .into_iter()
            .find(|r| r.version == version)
            .context("Version is no longer in the official catalog")?;
        let url = self.asset(&release, std::env::consts::OS, std::env::consts::ARCH)?;
        let dir = tempfile::tempdir()?;
        let filename = url.rsplit('/').next().context("Missing package name")?;
        let package = dir.path().join(filename.replace("%20", " "));
        let checksum = if self == Self::Cli {
            let os = if cfg!(target_os = "macos") {
                "darwin"
            } else {
                std::env::consts::OS
            };
            let arch = if cfg!(target_arch = "aarch64") {
                "arm64"
            } else {
                "amd64"
            };
            #[derive(Deserialize)]
            struct Manifest {
                version: String,
                sha512: String,
            }
            let manifest: Manifest = crate::runtime::shared_http_client()
                .get(format!("https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/{os}_{arch}.json"))
                .send().await?.error_for_status()?.json().await?;
            (manifest.version == version).then_some(manifest.sha512)
        } else {
            None
        };
        let mut response = crate::runtime::shared_http_client()
            .get(&url)
            .timeout(Duration::from_secs(900))
            .send()
            .await?
            .error_for_status()?;
        let mut file = tokio::fs::File::create(&package).await?;
        use sha2::{Digest, Sha512};
        use tokio::io::AsyncWriteExt;
        let mut hash = checksum.as_ref().map(|_| Sha512::new());
        while let Some(chunk) = response.chunk().await? {
            if let Some(hash) = hash.as_mut() {
                hash.update(&chunk);
            }
            file.write_all(&chunk).await?;
        }
        if let (Some(hash), Some(expected)) = (hash, checksum) {
            if !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(&expected) {
                bail!("CLI package checksum does not match the official manifest");
            }
        }
        file.flush().await?;
        drop(file);
        install_package(self, package, dir.path().to_owned()).await?;
        crate::version::clear_version_cache();
        let detected = self.installed().await?;
        if !detected
            .as_deref()
            .is_some_and(|v| crate::version::compare_version(v, version).is_eq())
        {
            bail!(
                "Installer finished; expected {version}, detected {}",
                detected.as_deref().unwrap_or("no installation")
            );
        }
        Ok(())
    }
    pub async fn releases(self) -> Result<Vec<Release>> {
        let service = match self {
            Self::Cli => "cli",
            Self::Desktop => "hub",
            Self::Ide => "ide",
        };
        let url = format!(
            "https://antigravity-{service}-auto-updater-974169037036.us-central1.run.app/releases"
        );
        let mut releases: Vec<Release> = crate::runtime::shared_http_client()
            .get(url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        releases.retain(|r| r.valid() && (self != Self::Desktop || !r.version.starts_with("1.")));
        if self == Self::Ide {
            let page = crate::runtime::shared_http_client()
                .get("https://antigravity.google/download/")
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?;
            if let Some(latest) = ide_download_release(&page) {
                releases.insert(0, latest);
            }
        }
        releases.sort_by(|a, b| crate::version::compare_version(&b.version, &a.version));
        releases.dedup_by(|a, b| a.version == b.version);
        if releases.is_empty() {
            bail!("No official releases available");
        }
        Ok(releases)
    }

    pub fn asset(self, release: &Release, os: &str, arch: &str) -> Result<String> {
        if !release.valid() {
            bail!("Invalid release");
        }
        let (folder_arch, file_arch) = match arch {
            "aarch64" => ("arm", "arm64"),
            "x86_64" => ("x64", "x64"),
            _ => bail!("Unsupported architecture: {arch}"),
        };
        let platform = match os {
            "windows" => "windows",
            "macos" => "darwin",
            "linux" => "linux",
            _ => bail!("Unsupported operating system: {os}"),
        };
        let build = format!("{}-{}", release.version, release.execution_id);
        let root = "https://storage.googleapis.com/antigravity-public";
        let folder = format!("{platform}-{folder_arch}");
        let url = match self {
            Self::Cli => {
                let name = match os {
                    "macos" => format!("cli_mac_{file_arch}.tar.gz"),
                    "windows" => format!("cli_windows_{file_arch}.exe"),
                    _ => format!("cli_linux_{file_arch}.tar.gz"),
                };
                format!("{root}/antigravity-cli/{build}/{folder}/{name}")
            }
            Self::Desktop => {
                let name = match os {
                    "windows" if release.version == "2.0.0" => "Antigravity.exe".into(),
                    "windows" => format!("Antigravity-{file_arch}.exe"),
                    "macos" => "Antigravity.dmg".into(),
                    _ => "Antigravity.tar.gz".into(),
                };
                format!("{root}/antigravity-hub/{build}/{folder}/{name}")
            }
            Self::Ide => {
                let folder = if os == "windows" {
                    format!("windows-{file_arch}")
                } else {
                    folder
                };
                let ext = match os {
                    "windows" => "exe",
                    "macos" => "dmg",
                    _ => "tar.gz",
                };
                let name = if release.version.starts_with("1.") {
                    "Antigravity"
                } else {
                    "Antigravity%20IDE"
                };
                format!("https://edgedl.me.gvt1.com/edgedl/release2/j0qc3/antigravity/stable/{build}/{folder}/{name}.{ext}")
            }
        };
        Ok(url)
    }
}

fn ide_download_release(page: &str) -> Option<Release> {
    let prefix = "https://edgedl.me.gvt1.com/edgedl/release2/j0qc3/antigravity/stable/";
    page.split(prefix).skip(1).find_map(|link| {
        let (build, path) = link.split_once('/')?;
        if !path.split('"').next()?.contains("Antigravity%20IDE.") {
            return None;
        }
        let (version, execution_id) = build.split_once('-')?;
        let release = Release {
            version: version.into(),
            execution_id: execution_id.into(),
        };
        release.valid().then_some(release)
    })
}

async fn run(program: &std::path::Path, args: &[&std::ffi::OsStr]) -> Result<()> {
    let mut command = tokio::process::Command::new(program);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let status = command
        .args(args)
        .status()
        .await
        .with_context(|| format!("Starting {}", program.display()))?;
    if !status.success() {
        bail!("{} exited with {}", program.display(), status);
    }
    Ok(())
}

async fn install_cli_binary(payload: &std::path::Path, directory: &std::path::Path) -> Result<()> {
    let target = directory.join(if cfg!(windows) { "agy.exe" } else { "agy" });
    let temporary = tempfile::NamedTempFile::new_in(&directory)?.into_temp_path();
    tokio::fs::copy(payload, &temporary).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o755)).await?;
    }
    let backup = tempfile::tempdir_in(&directory)?;
    let previous = backup.path().join("previous");
    if target.is_file() {
        if tokio::fs::hard_link(&target, &previous).await.is_err() {
            tokio::fs::copy(&target, &previous).await?;
        }
    }
    temporary.persist(&target)?;
    let result = run(
        &target,
        &["install".as_ref(), "--dir".as_ref(), directory.as_os_str()],
    )
    .await;
    if result.is_err() {
        if previous.exists() {
            if let Err(e) = tokio::fs::rename(&previous, &target).await {
                bail!(
                    "CLI setup failed ({result:?}); restore {} manually ({e})",
                    backup.keep().display()
                );
            }
        } else {
            tokio::fs::remove_file(&target).await?;
        }
    }
    result
}

async fn install_package(product: Product, package: PathBuf, staging: PathBuf) -> Result<()> {
    use std::path::Path;
    if product == Product::Cli {
        let directory = Product::cli_directory()?;
        tokio::fs::create_dir_all(&directory).await?;
        let payload = if cfg!(windows) {
            package
        } else {
            run(
                Path::new("tar"),
                &[
                    "-xzf".as_ref(),
                    package.as_os_str(),
                    "-C".as_ref(),
                    staging.as_os_str(),
                    "antigravity".as_ref(),
                ],
            )
            .await?;
            staging.join("antigravity")
        };
        return install_cli_binary(&payload, &directory).await;
    }
    #[cfg(windows)]
    return match product {
        Product::Desktop => run(&package, &["/S".as_ref()]).await,
        Product::Ide => {
            run(
                &package,
                &[
                    "/SP-".as_ref(),
                    "/VERYSILENT".as_ref(),
                    "/SUPPRESSMSGBOXES".as_ref(),
                    "/NORESTART".as_ref(),
                    "/MERGETASKS=!runcode".as_ref(),
                ],
            )
            .await
        }
        Product::Cli => unreachable!("CLI installation handled above"),
    };
    #[cfg(unix)]
    {
        let ide = product == Product::Ide;
        #[cfg(target_os = "macos")]
        let (parent, name) = {
            let name = if ide {
                "Antigravity IDE.app"
            } else {
                "Antigravity.app"
            };
            let system = PathBuf::from("/Applications");
            let user = dirs::home_dir()
                .context("Missing home directory")?
                .join("Applications");
            (
                if system.join(name).exists() {
                    system
                } else {
                    user
                },
                name,
            )
        };
        #[cfg(target_os = "linux")]
        let (parent, name) = (
            dirs::data_local_dir().context("Missing application directory")?,
            if ide {
                "antigravity-ide"
            } else {
                "antigravity"
            },
        );
        tokio::fs::create_dir_all(&parent).await?;
        let prepared = tempfile::tempdir_in(&parent)?;
        let next = prepared.path().join(name);
        #[cfg(target_os = "macos")]
        {
            let mount = staging.join("mounted");
            tokio::fs::create_dir(&mount).await?;
            run(
                Path::new("/usr/bin/hdiutil"),
                &[
                    "attach".as_ref(),
                    "-readonly".as_ref(),
                    "-nobrowse".as_ref(),
                    "-mountpoint".as_ref(),
                    mount.as_os_str(),
                    package.as_os_str(),
                ],
            )
            .await?;
            let copied = run(
                Path::new("/usr/bin/ditto"),
                &[mount.join(name).as_os_str(), next.as_os_str()],
            )
            .await;
            run(
                Path::new("/usr/bin/hdiutil"),
                &["detach".as_ref(), mount.as_os_str()],
            )
            .await?;
            copied?;
        }
        #[cfg(target_os = "linux")]
        {
            tokio::fs::create_dir(&next).await?;
            run(
                Path::new("tar"),
                &[
                    "-xzf".as_ref(),
                    package.as_os_str(),
                    "-C".as_ref(),
                    next.as_os_str(),
                    "--strip-components=1".as_ref(),
                ],
            )
            .await?;
        }
        let target = parent.join(name);
        let backup = prepared.path().join("previous");
        let had_previous = target.exists();
        if had_previous {
            tokio::fs::rename(&target, &backup).await?;
        }
        if let Err(error) = tokio::fs::rename(next, &target).await {
            if had_previous && tokio::fs::rename(&backup, &target).await.is_err() {
                bail!(
                    "Install failed ({error}); previous version retained under {}",
                    prepared.keep().display()
                );
            }
            return Err(error.into());
        }
        Ok(())
    }
}

impl Release {
    fn valid(&self) -> bool {
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        self.version.split('.').count() == 3
            && self.version.split('.').all(digits)
            && digits(&self.execution_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn failed_cli_setup_restores_previous_binary() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir
            .path()
            .join(if cfg!(windows) { "agy.exe" } else { "agy" });
        let broken = dir.path().join("invalid-payload");
        std::fs::write(&target, b"original").unwrap();
        std::fs::write(&broken, b"invalid executable").unwrap();
        assert!(install_cli_binary(&broken, dir.path()).await.is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        std::fs::remove_file(&target).unwrap();
        assert!(install_cli_binary(&broken, dir.path()).await.is_err());
        assert!(!target.exists());
    }

    #[test]
    fn windows_artifacts_use_product_specific_names() {
        let release = Release {
            version: "2.0.0".into(),
            execution_id: "123".into(),
        };
        for (product, ending) in [
            (Product::Cli, "windows-arm/cli_windows_arm64.exe"),
            (Product::Desktop, "windows-arm/Antigravity.exe"),
            (Product::Ide, "windows-arm64/Antigravity%20IDE.exe"),
        ] {
            assert!(product
                .asset(&release, "windows", "aarch64")
                .unwrap()
                .ends_with(ending));
        }
    }

    #[test]
    fn recognizes_latest_ide_on_download_page() {
        let page = r#"<a href="https://edgedl.me.gvt1.com/edgedl/release2/j0qc3/antigravity/stable/2.10.0-5643617398816768/windows-x64/Antigravity%20IDE.exe">"#;
        assert_eq!(ide_download_release(page).unwrap().version, "2.10.0");
        assert!(ide_download_release(&page.replace("5643617398816768", "../other")).is_none());
    }

    #[tokio::test]
    #[ignore = "queries official online release feeds"]
    async fn live_product_catalogs() {
        for product in [Product::Cli, Product::Desktop, Product::Ide] {
            let releases = product.releases().await.unwrap();
            let latest = &releases[0];
            let url = product
                .asset(latest, std::env::consts::OS, std::env::consts::ARCH)
                .unwrap();
            crate::runtime::shared_http_client()
                .head(url)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
            eprintln!(
                "{product:?}: {} versions, latest {}, installed {:?}",
                releases.len(),
                latest.version,
                product.installed().await.unwrap()
            );
        }
    }
}
