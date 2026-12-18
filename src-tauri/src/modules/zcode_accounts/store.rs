use super::format::Account;
use std::{
    fs::{File, OpenOptions, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
    time::Duration,
};

const FILE_NAME: &str = "zcode-accounts.json";

fn read_at(path: &Path) -> Result<Vec<Account>, String> {
    match std::fs::read(path) {
        Ok(data) => serde_json::from_slice(&data)
            .map_err(|_| "The Manager's ZCode account file is invalid".into()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("Could not read the ZCode account file: {error}")),
    }
}

pub(super) fn read() -> Result<Vec<Account>, String> {
    read_at(&super::super::account::get_data_dir()?.join(FILE_NAME))
}

pub(super) struct Locked {
    _lock: File,
    path: PathBuf,
    pub accounts: Vec<Account>,
}

impl Locked {
    pub async fn open() -> Result<Self, String> {
        let directory = super::super::account::get_data_dir()?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("zcode-accounts.lock"))
            .map_err(|error| format!("Could not open the ZCode account lock: {error}"))?;
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match lock.try_lock() {
                    Ok(()) => break Ok(()),
                    Err(TryLockError::WouldBlock) => {
                        tokio::time::sleep(Duration::from_millis(40)).await
                    }
                    Err(TryLockError::Error(error)) => break Err(error),
                }
            }
        })
        .await
        .map_err(|_| "The ZCode account store is busy".to_string())?
        .map_err(|error| format!("Could not lock the ZCode account store: {error}"))?;
        let path = directory.join(FILE_NAME);
        let accounts = read_at(&path)?;
        Ok(Self {
            _lock: lock,
            path,
            accounts,
        })
    }

    pub fn save(&self) -> Result<(), String> {
        let bytes = serde_json::to_vec(&self.accounts)
            .map_err(|_| "Could not serialize the ZCode account store".to_string())?;
        crate::utils::fs::write_atomic(&self.path, &bytes)
    }
}
