use super::format::Account;
use std::{
    fs::{File, OpenOptions, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
    time::Duration,
};

const FILE_NAME: &str = "qwen-accounts.json";

fn read_at(path: &Path) -> Result<Vec<Account>, String> {
    match std::fs::read(path) {
        Ok(data) => serde_json::from_slice(&data)
            .map_err(|_| "The Manager's Qwen account file is invalid".into()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("Could not read the Qwen account file: {error}")),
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
        std::fs::create_dir_all(&directory)
            .map_err(|error| format!("Could not create Qwen account directory: {error}"))?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("qwen-accounts.lock"))
            .map_err(|error| format!("Could not open the Qwen account lock: {error}"))?;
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
        .map_err(|_| "The Qwen account store is busy".to_string())?
        .map_err(|error| format!("Could not lock the Qwen account store: {error}"))?;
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
            .map_err(|_| "Could not serialize the Qwen account store".to_string())?;
        crate::utils::fs::write_atomic(&self.path, &bytes)
    }
}
