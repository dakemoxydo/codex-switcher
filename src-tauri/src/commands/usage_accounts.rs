//! A batch-local account index. Never keep credentials across refreshes.
use crate::auth::{get_account, get_accounts_file, load_accounts, open_account_lock};
use crate::types::StoredAccount;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs::File;
use std::time::SystemTime;

// save_accounts uses atomic replacement. Compare the file identity as well as
// timestamps so same-size replacements do not inherit another file's cache.
// Retaining an open handle between calls would break replacement on Windows.
struct Snapshot {
    version: Version,
    accounts: HashMap<String, StoredAccount>,
}

#[derive(PartialEq)]
struct Version {
    volume: u64,
    id: u128,
    changed: (i64, i64),
    size: u64,
    modified: SystemTime,
}

#[cfg(unix)]
fn version(file: &File) -> Option<Version> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata().ok()?;
    Some(Version {
        volume: metadata.dev(),
        id: metadata.ino() as u128,
        changed: (metadata.ctime(), metadata.ctime_nsec()),
        size: metadata.len(),
        modified: metadata.modified().ok()?,
    })
}

#[cfg(windows)]
fn version(file: &File) -> Option<Version> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, FileIdInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO, FILE_ID_INFO,
    };
    let mut info = FILE_ID_INFO::default();
    let mut times = FILE_BASIC_INFO::default();
    // SAFETY: the live file handle and both correctly sized output buffers
    // outlive these calls. Unsupported file systems fall back to a normal read.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            std::ptr::from_mut(&mut info).cast(),
            std::mem::size_of_val(&info) as u32,
        ) != 0
            && GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileBasicInfo,
                std::ptr::from_mut(&mut times).cast(),
                std::mem::size_of_val(&times) as u32,
            ) != 0
    };
    if !ok || times.ChangeTime == 0 || info.FileId.Identifier == [0; 16] {
        return None;
    }
    let metadata = file.metadata().ok()?;
    Some(Version {
        volume: info.VolumeSerialNumber,
        id: u128::from_le_bytes(info.FileId.Identifier),
        changed: (times.CreationTime, times.ChangeTime),
        size: metadata.len(),
        modified: metadata.modified().ok()?,
    })
}

#[cfg(not(any(unix, windows)))]
fn version(_: &File) -> Option<Version> {
    None
}

fn lookup(snapshot: &mut Option<Snapshot>, id: &str) -> Result<StoredAccount> {
    crate::auth::check_pending_switch()?;
    let path = get_accounts_file()?;
    let read_version = || File::open(&path).ok().as_ref().and_then(version);
    let current = read_version();
    let missing = || format!("Account not found: {id}");
    if let (Some(previous), Some(version)) = (snapshot.as_mut(), &current) {
        if previous.version == *version {
            return previous.accounts.remove(id).with_context(missing);
        }
    }

    *snapshot = None;
    let store = load_accounts()?;
    // Only cache a stable read.
    let Some(before) = current.filter(|before| read_version().as_ref() == Some(before)) else {
        return store
            .accounts
            .into_iter()
            .find(|a| a.id == id)
            .with_context(missing);
    };
    let mut accounts = HashMap::with_capacity(store.accounts.len());
    for account in store.accounts {
        accounts.entry(account.id.clone()).or_insert(account);
    }
    let row = accounts.remove(id);
    *snapshot = Some(Snapshot {
        version: before,
        accounts,
    });
    row.with_context(missing)
}

pub(super) fn usage_accounts(
    ids: Vec<String>,
) -> impl Iterator<Item = (String, Result<StoredAccount, String>)> {
    let mut snapshot = None;
    // Keep only the lock file open. The guard must never span a network await.
    let mut lock = open_account_lock().ok();
    ids.into_iter().map(move |id| {
        let account = if let Some(file) =
            lock.as_ref().filter(|file| file.try_lock_shared().is_ok())
        {
            let row = lookup(&mut snapshot, &id);
            if file.unlock().is_err() {
                lock = None;
            }
            row
        } else {
            // Read-only storage or a concurrent writer. An atomic replacement
            // leaves either complete version readable without using the cache.
            snapshot = None;
            get_account(&id).and_then(|row| row.with_context(|| format!("Account not found: {id}")))
        }
        .map_err(|error| error.to_string());
        (id, account)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{save_accounts, test_support::TestHome};
    use crate::types::{AccountsStore, AuthData};
    use std::fs;

    fn fixture() -> (TestHome, AccountsStore, Vec<String>) {
        let home = TestHome::new();
        let store = AccountsStore {
            accounts: (0..5)
                .map(|i| StoredAccount::new_api_key(i.to_string(), "old".into()))
                .collect(),
            ..Default::default()
        };
        save_accounts(&store).unwrap();
        let ids = store.accounts.iter().map(|a| a.id.clone()).collect();
        (home, store, ids)
    }

    #[test]
    fn a_switch_pending_in_another_build_blocks_cached_and_uncached_reads() {
        let (_home, _store, ids) = fixture();
        let mut rows = usage_accounts(ids);
        rows.next().unwrap().1.unwrap();
        let marker = crate::auth::get_config_dir()
            .unwrap()
            .join("switch.pending");
        fs::write(&marker, "broken").unwrap();
        assert!(rows.next().unwrap().1.is_err());
        assert!(load_accounts().is_err());
        assert!(marker.exists());
        fs::remove_file(marker).unwrap();
        rows.next().unwrap().1.unwrap();
    }

    #[test]
    fn queued_reads_see_same_size_replacement_deletion_and_file_removal() {
        let (_home, mut store, ids) = fixture();
        let path = get_accounts_file().unwrap();
        let before = fs::metadata(&path).unwrap();
        let mut rows = usage_accounts(ids);
        rows.next().unwrap().1.unwrap();
        store.accounts[1].auth_data = AuthData::ApiKey { key: "new".into() };
        save_accounts(&store).unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(before.modified().unwrap())
            .unwrap();
        assert_eq!(before.len(), fs::metadata(&path).unwrap().len());
        assert!(
            matches!(rows.next().unwrap().1.unwrap().auth_data, AuthData::ApiKey { key } if key == "new")
        );
        store.accounts.remove(2);
        save_accounts(&store).unwrap();
        assert!(rows.next().unwrap().1.is_err());
        fs::remove_file(&path).unwrap();
        assert!(rows.next().unwrap().1.is_err());
        save_accounts(&store).unwrap();
        rows.next().unwrap().1.unwrap();
    }

    #[test]
    fn concurrent_writer_bypasses_the_index_and_releases_the_reader() {
        let (_home, mut store, ids) = fixture();
        let mut rows = usage_accounts(ids);
        rows.next().unwrap().1.unwrap();
        let guard = open_account_lock().unwrap();
        guard
            .try_lock()
            .expect("lookup must release its lock before returning");
        store.accounts.remove(1);
        fs::write(
            get_accounts_file().unwrap(),
            serde_json::to_vec(&store).unwrap(),
        )
        .unwrap();
        assert!(rows.next().unwrap().1.is_err());
        drop(guard);
        rows.next().unwrap().1.unwrap();
    }

    #[test]
    fn malformed_store_never_uses_cached_credentials() {
        let (_home, store, ids) = fixture();
        let mut rows = usage_accounts(ids);
        rows.next().unwrap().1.unwrap();
        let path = get_accounts_file().unwrap();
        fs::write(&path, "broken").unwrap();
        assert!(rows.next().unwrap().1.is_err());
        save_accounts(&store).unwrap();
        rows.next().unwrap().1.unwrap();
    }
}
