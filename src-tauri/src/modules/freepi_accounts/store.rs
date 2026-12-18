use super::format::Account;
use std::{
    fs::{File, OpenOptions, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
    time::Duration,
};

const FILE_NAME: &str = "freepi-accounts.json";

fn read_at(path: &Path) -> Result<Vec<Account>, String> {
    match std::fs::read(path) {
        Ok(data) => serde_json::from_slice(&data)
            .map_err(|_| "The Manager's Freepi account file is invalid".into()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("Could not read the Freepi account file: {error}")),
    }
}

pub(super) fn read() -> Result<Vec<Account>, String> {
    let mut accounts = read_at(&super::super::account::get_data_dir()?.join(FILE_NAME))?;
    for account in &mut accounts {
        account.record.ensure_session_id();
    }
    Ok(accounts)
}

pub(super) struct Locked {
    _lock: File,
    path: PathBuf,
    pub accounts: Vec<Account>,
}

impl Locked {
    pub async fn open() -> Result<Self, String> {
        let directory = super::super::account::get_data_dir()?;
        std::fs::create_dir_all(&directory)
            .map_err(|error| format!("Could not create Freepi account directory: {error}"))?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("freepi-accounts.lock"))
            .map_err(|error| format!("Could not open the Freepi account lock: {error}"))?;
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
        .map_err(|_| "The Freepi account store is busy".to_string())?
        .map_err(|error| format!("Could not lock the Freepi account store: {error}"))?;
        let path = directory.join(FILE_NAME);
        let mut accounts = read_at(&path)?;
        for account in &mut accounts {
            account.record.ensure_session_id();
        }
        Ok(Self {
            _lock: lock,
            path,
            accounts,
        })
    }

    pub fn save(&self) -> Result<(), String> {
        let bytes = serde_json::to_vec(&self.accounts)
            .map_err(|_| "Could not serialize the Freepi account store".to_string())?;
        crate::utils::fs::write_atomic(&self.path, &bytes)
    }
}
