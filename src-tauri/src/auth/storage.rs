//! Account storage module - manages reading and writing accounts.json

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

use crate::types::{
    parse_chatgpt_id_token_claims, AccountsStore, AppSettings, AuthData, AuthDotJson, StoredAccount,
};

pub fn sync_active_account_tokens(store: &mut AccountsStore, auth: &AuthDotJson) -> bool {
    let Some(active_id) = store.active_account_id.as_deref() else {
        return false;
    };
    let Some(tokens) = auth.tokens.as_ref() else {
        return false;
    };
    let Some(account) = store
        .accounts
        .iter_mut()
        .find(|account| account.id == active_id)
    else {
        return false;
    };
    let AuthData::ChatGPT {
        id_token,
        access_token,
        refresh_token,
        account_id,
    } = &mut account.auth_data
    else {
        return false;
    };

    let stored_account_id = parse_chatgpt_id_token_claims(id_token)
        .account_id
        .or_else(|| account_id.clone());
    let current_account_id = parse_chatgpt_id_token_claims(&tokens.id_token)
        .account_id
        .or_else(|| tokens.account_id.clone());
    let (Some(stored_account_id), Some(current_account_id)) =
        (stored_account_id, current_account_id)
    else {
        return false;
    };
    if stored_account_id != current_account_id {
        return false;
    }

    let changed = *id_token != tokens.id_token
        || *access_token != tokens.access_token
        || *refresh_token != tokens.refresh_token
        || account_id.as_ref() != Some(&current_account_id);
    if !changed {
        return false;
    }

    id_token.clone_from(&tokens.id_token);
    access_token.clone_from(&tokens.access_token);
    refresh_token.clone_from(&tokens.refresh_token);
    *account_id = Some(current_account_id);
    true
}

/// Get the path to the codex-switcher config directory
pub fn get_config_dir() -> Result<PathBuf> {
    #[cfg(test)]
    {
        Ok(super::test_support::home_dir()?.join(".codex-switcher"))
    }

    #[cfg(not(test))]
    {
        let home = dirs::home_dir().context("Could not find home directory")?;
        Ok(home.join(".codex-switcher"))
    }
}

/// Get the path to accounts.json
pub fn get_accounts_file() -> Result<PathBuf> {
    Ok(get_config_dir()?.join("accounts.json"))
}

pub fn get_settings_file() -> Result<PathBuf> {
    Ok(get_config_dir()?.join("settings.json"))
}

// Other Switcher builds can be interrupted between updating auth.json and
// accounts.json. This branch does not own their switch transaction. Never
// consume a cached credential or overwrite that state while recovery is due.
pub(crate) fn check_pending_switch() -> Result<()> {
    if get_config_dir()?.join("switch.pending").try_exists()? {
        anyhow::bail!("An account switch is pending. Reopen the Switcher build that started it to finish recovery.");
    }
    Ok(())
}

/// Load the accounts store from disk
pub fn load_accounts() -> Result<AccountsStore> {
    check_pending_switch()?;
    let path = get_accounts_file()?;

    if !path.try_exists()? {
        return Ok(AccountsStore::default());
    }

    let content = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read accounts file: {}", path.display()))?;

    let store: AccountsStore = serde_json::from_str(&content)
        .with_context(|| format!("Failed to parse accounts file: {}", path.display()))?;

    Ok(store)
}

pub fn load_app_settings() -> Result<AppSettings> {
    let path = get_settings_file()?;

    if !path.exists() {
        return Ok(AppSettings::default());
    }

    let content = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read settings file: {}", path.display()))?;

    let settings: AppSettings = serde_json::from_str(&content)
        .with_context(|| format!("Failed to parse settings file: {}", path.display()))?;

    Ok(settings)
}

pub fn save_app_settings(settings: &AppSettings) -> Result<()> {
    let path = get_settings_file()?;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create config directory: {}", parent.display()))?;
    }

    let content = serde_json::to_string_pretty(settings).context("Failed to serialize settings")?;
    fs::write(&path, content)
        .with_context(|| format!("Failed to write settings file: {}", path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o600);
        fs::set_permissions(&path, perms)?;
    }

    Ok(())
}

// Coordinate batch lookups with atomic replacement, including other instances.
// Release the guard before starting any request.
pub(crate) fn open_account_lock() -> Result<fs::File> {
    let dir = get_config_dir()?;
    fs::create_dir_all(&dir)?;
    let guard = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("accounts.lock"))?;

    Ok(guard)
}

/// Hold the same lock from the initial read through replacement. Locking
/// just the rename lets a stale writer undo edits or restore deleted accounts.
/// Never keep this guard across a network request.
pub(crate) struct AccountWrite {
    _lock: fs::File,
}

const STAGING_PREFIX: &str = ".switcher-accounts-";
const STAGING_CHARS: usize = 16;

fn staging_file() -> tempfile::Builder<'static, 'static> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(STAGING_PREFIX).rand_bytes(STAGING_CHARS);
    builder
}

impl AccountWrite {
    fn lock() -> Result<Self> {
        let file = open_account_lock()?;
        file.lock().context("Failed to lock account storage")?;
        Ok(Self { _lock: file })
    }

    pub(crate) fn begin() -> Result<(Self, AccountsStore)> {
        let guard = Self::lock()?;
        Ok((guard, load_accounts()?))
    }

    pub(crate) fn save(&self, store: &AccountsStore) -> Result<()> {
        use std::io::Write;
        check_pending_switch()?;
        let path = get_accounts_file()?;
        // All writers acquire the lock before staging. Only our own interrupted
        // writes can have this exact filename pattern while we hold it.
        for entry in fs::read_dir(get_config_dir()?)? {
            let entry = entry?;
            let name = entry.file_name();
            if name
                .to_str()
                .and_then(|s| s.strip_prefix(STAGING_PREFIX))
                .is_some_and(|s| {
                    s.len() == STAGING_CHARS && s.bytes().all(|c| c.is_ascii_alphanumeric())
                })
                && entry.file_type()?.is_file()
            {
                fs::remove_file(entry.path()).context("Cannot clear interrupted account write")?;
            }
        }
        let content =
            serde_json::to_string_pretty(store).context("Failed to serialize accounts store")?;
        #[cfg(windows)]
        let mut tmp = windows_store::replacement(&path)?;
        #[cfg(not(windows))]
        let mut tmp = staging_file().tempfile_in(get_config_dir()?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tmp.as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        tmp.write_all(content.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist(&path)
            .map_err(|error| error.error)
            .with_context(|| format!("Failed to replace accounts file: {}", path.display()))?;
        Ok(())
    }
}

#[cfg(windows)]
mod windows_store {
    use std::{
        fs, io,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        path::Path,
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, GENERIC_WRITE},
        Security::{
            GetKernelObjectSecurity, GetSecurityDescriptorControl, SetKernelObjectSecurity,
            SetSecurityDescriptorControl, DACL_SECURITY_INFORMATION,
            PROTECTED_DACL_SECURITY_INFORMATION, SE_DACL_AUTO_INHERITED, SE_DACL_AUTO_INHERIT_REQ,
            SE_DACL_PROTECTED,
        },
        Storage::FileSystem::{FILE_SHARE_DELETE, WRITE_DAC},
    };

    // Keep an existing file's access rules, including disabled inheritance.
    // No other reader can open the staging file while it is being prepared.
    pub(super) fn replacement(path: &Path) -> io::Result<tempfile::NamedTempFile> {
        let tmp = super::staging_file().make_in(path.parent().unwrap(), |p| {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .access_mode(GENERIC_WRITE | WRITE_DAC)
                .share_mode(FILE_SHARE_DELETE)
                .open(p)
        })?;
        let source = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(tmp),
            Err(error) => return Err(error),
        };
        let mut size = 0;
        // SAFETY: both handles stay live. The first call sizes the aligned
        // self-relative descriptor, used only after a successful second call.
        unsafe {
            let handle = source.as_raw_handle();
            GetKernelObjectSecurity(
                handle,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                0,
                &mut size,
            );
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || size == 0 {
                return Err(err);
            }
            let mut storage = vec![0u64; (size as usize).div_ceil(8)];
            let descriptor = storage.as_mut_ptr().cast();
            let mut control = 0;
            let mut revision = 0;
            if GetKernelObjectSecurity(
                handle,
                DACL_SECURITY_INFORMATION,
                descriptor,
                size,
                &mut size,
            ) == 0
                || GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) == 0
            {
                return Err(io::Error::last_os_error());
            }
            // Windows retains the auto-inherited flag only when both bits are set.
            if control & SE_DACL_AUTO_INHERITED != 0
                && SetSecurityDescriptorControl(
                    descriptor,
                    SE_DACL_AUTO_INHERIT_REQ,
                    SE_DACL_AUTO_INHERIT_REQ,
                ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let mut flags = DACL_SECURITY_INFORMATION;
            if control & SE_DACL_PROTECTED != 0 {
                flags |= PROTECTED_DACL_SECURITY_INFORMATION;
            }
            if SetKernelObjectSecurity(tmp.as_file().as_raw_handle(), flags, descriptor) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(tmp)
    }

    #[test]
    fn replacement_preserves_protected_account_permissions() {
        use std::{os::windows::process::CommandExt, process::Command};
        let _home = crate::auth::test_support::TestHome::new();
        let store = super::AccountsStore::default();
        super::save_accounts(&store).unwrap();
        let path = super::get_accounts_file().unwrap();
        let acl = |protect: bool| {
            let output = Command::new("powershell.exe")
                .creation_flags(0x08000000)
                .env("STORE_TEST_PATH", &path)
                .env("PROTECT", if protect { "1" } else { "0" })
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    r#"
                $ErrorActionPreference = 'Stop'
                $p = $env:STORE_TEST_PATH
                if ($env:PROTECT -eq '1') {
                    $acl = [System.IO.File]::GetAccessControl($p)
                    $acl.SetAccessRuleProtection($true, $true)
                    [System.IO.File]::SetAccessControl($p, $acl)
                }
                $acl = [System.IO.File]::GetAccessControl($p)
                if (!$acl.AreAccessRulesProtected) { throw 'Inheritance enabled' }
                $acl.GetSecurityDescriptorSddlForm([System.Security.AccessControl.AccessControlSections]::Access)
                "#,
                ])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        };
        let before = acl(true);
        super::save_accounts(&store).unwrap();
        assert!(
            before == acl(false),
            "Changed the protected access control list"
        );
    }
}

/// Replace the entire store. Use AccountWrite::begin for edits.
pub fn save_accounts(store: &AccountsStore) -> Result<()> {
    AccountWrite::lock()?.save(store)
}

/// Add a new account to the store
pub fn add_account(account: StoredAccount) -> Result<StoredAccount> {
    let (writer, mut store) = AccountWrite::begin()?;

    let stored = add_account_to_store(&mut store, account)?;
    writer.save(&store)?;
    Ok(stored)
}

fn add_account_to_store(
    store: &mut AccountsStore,
    account: StoredAccount,
) -> Result<StoredAccount> {
    // Check for duplicate names
    if store.accounts.iter().any(|a| a.name == account.name) {
        anyhow::bail!("An account with name '{}' already exists", account.name);
    }

    let account_clone = account.clone();
    store.accounts.push(account);
    Ok(account_clone)
}

/// Remove an account by ID
pub fn remove_account(account_id: &str) -> Result<()> {
    let (writer, mut store) = AccountWrite::begin()?;

    let initial_len = store.accounts.len();
    store.accounts.retain(|a| a.id != account_id);

    if store.accounts.len() == initial_len {
        anyhow::bail!("Account not found: {account_id}");
    }

    // If we removed the active account, clear it or set to first available
    if store.active_account_id.as_deref() == Some(account_id) {
        store.active_account_id = store.accounts.first().map(|a| a.id.clone());
    }

    writer.save(&store)?;
    Ok(())
}

/// Update the active account ID
pub fn set_active_account(account_id: &str) -> Result<()> {
    let (writer, mut store) = AccountWrite::begin()?;

    // Verify the account exists
    if !store.accounts.iter().any(|a| a.id == account_id) {
        anyhow::bail!("Account not found: {account_id}");
    }

    store.active_account_id = Some(account_id.to_string());
    writer.save(&store)?;
    Ok(())
}

/// Get an account by ID
pub fn get_account(account_id: &str) -> Result<Option<StoredAccount>> {
    let store = load_accounts()?;
    Ok(store.accounts.into_iter().find(|a| a.id == account_id))
}

/// Get the currently active account
pub fn get_active_account() -> Result<Option<StoredAccount>> {
    let store = load_accounts()?;
    let active_id = match &store.active_account_id {
        Some(id) => id,
        None => return Ok(None),
    };
    Ok(store.accounts.into_iter().find(|a| a.id == *active_id))
}

/// Update an account's last_used_at timestamp
pub fn touch_account(account_id: &str) -> Result<()> {
    let (writer, mut store) = AccountWrite::begin()?;

    if let Some(account) = store.accounts.iter_mut().find(|a| a.id == account_id) {
        account.last_used_at = Some(chrono::Utc::now());
        writer.save(&store)?;
    }

    Ok(())
}

/// Update an account's metadata (name, email, plan_type, subscription expiry)
pub fn update_account_metadata(
    account_id: &str,
    name: Option<String>,
    email: Option<String>,
    plan_type: Option<String>,
    subscription_expires_at: Option<Option<DateTime<Utc>>>,
) -> Result<StoredAccount> {
    let (writer, mut store) = AccountWrite::begin()?;

    // Check for duplicate names first (if renaming)
    if let Some(ref new_name) = name {
        if store
            .accounts
            .iter()
            .any(|a| a.id != account_id && a.name == *new_name)
        {
            anyhow::bail!("An account with name '{new_name}' already exists");
        }
    }

    // Now find and update the account
    let account = store
        .accounts
        .iter_mut()
        .find(|a| a.id == account_id)
        .context("Account not found")?;

    let mut changed = false;

    if let Some(new_name) = name {
        if account.name != new_name {
            account.name = new_name;
            changed = true;
        }
    }

    if let Some(new_email) = email {
        if account.email.as_ref() != Some(&new_email) {
            account.email = Some(new_email);
            changed = true;
        }
    }

    if let Some(new_plan_type) = plan_type {
        if account.plan_type.as_ref() != Some(&new_plan_type) {
            account.plan_type = Some(new_plan_type);
            changed = true;
        }
    }

    if let Some(subscription_expires_at) = subscription_expires_at {
        if account.subscription_expires_at != subscription_expires_at {
            account.subscription_expires_at = subscription_expires_at;
            changed = true;
        }
    }

    let updated = account.clone();
    if changed {
        writer.save(&store)?;
    }
    Ok(updated)
}

/// Update ChatGPT OAuth tokens for an account and return the updated account.
pub fn update_account_chatgpt_tokens(
    account_id: &str,
    expected: &AuthData,
    id_token: String,
    access_token: String,
    refresh_token: String,
    chatgpt_account_id: Option<String>,
    email: Option<String>,
    plan_type: Option<String>,
    subscription_expires_at: Option<DateTime<Utc>>,
) -> Result<StoredAccount> {
    let (writer, mut store) = AccountWrite::begin()?;

    let account = store
        .accounts
        .iter_mut()
        .find(|a| a.id == account_id)
        .context("Account not found")?;

    match &mut account.auth_data {
        AuthData::ChatGPT {
            id_token: stored_id_token,
            access_token: stored_access_token,
            refresh_token: stored_refresh_token,
            account_id: stored_account_id,
        } => {
            if !matches!(expected, AuthData::ChatGPT {
                id_token, access_token, refresh_token, account_id
            } if id_token == stored_id_token && access_token == stored_access_token
                && refresh_token == stored_refresh_token && account_id == stored_account_id)
            {
                anyhow::bail!("Account credentials changed during refresh. Please retry.");
            }
            *stored_id_token = id_token;
            *stored_access_token = access_token;
            *stored_refresh_token = refresh_token;
            if let Some(new_account_id) = chatgpt_account_id {
                *stored_account_id = Some(new_account_id);
            }
        }
        AuthData::ApiKey { .. } => {
            anyhow::bail!("Cannot update OAuth tokens for an API key account");
        }
    }

    if let Some(new_email) = email {
        account.email = Some(new_email);
    }

    if let Some(new_plan_type) = plan_type {
        account.plan_type = Some(new_plan_type);
    }

    if let Some(subscription_expires_at) = subscription_expires_at {
        account.subscription_expires_at = Some(subscription_expires_at);
    }

    let updated = account.clone();
    writer.save(&store)?;
    Ok(updated)
}

// Scanning is cheaper for short lists. Index larger lists once per menu rebuild
// without cloning account IDs or keeping a cache across mask changes.
pub(crate) fn mask_lookup(ids: &[String]) -> impl Fn(&str) -> bool + '_ {
    let index = (ids.len() > 32).then(|| {
        ids.iter()
            .map(String::as_str)
            .collect::<std::collections::HashSet<_>>()
    });
    move |id| match &index {
        Some(set) => set.contains(id),
        None => ids.iter().any(|masked| masked == id),
    }
}

/// Get the list of masked account IDs
pub fn get_masked_account_ids() -> Result<Vec<String>> {
    let store = load_accounts()?;
    Ok(store.masked_account_ids.clone())
}

/// Set the list of masked account IDs
pub fn set_masked_account_ids(ids: Vec<String>) -> Result<()> {
    let (writer, mut store) = AccountWrite::begin()?;
    store.masked_account_ids = ids;
    writer.save(&store)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_interrupted_write_is_cleared_without_touching_other_files() {
        let _home = crate::auth::test_support::TestHome::new();
        let dir = super::get_config_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let (_, orphan) = super::staging_file()
            .tempfile_in(&dir)
            .unwrap()
            .keep()
            .unwrap();
        let other = dir.join(".switcher-accounts-user-backup");
        std::fs::write(&other, "keep").unwrap();
        super::save_accounts(&AccountsStore::default()).unwrap();
        assert!(!orphan.exists());
        assert_eq!(std::fs::read_to_string(other).unwrap(), "keep");
    }

    #[test]
    fn a_late_token_response_cannot_overwrite_a_new_login() {
        let _home = crate::auth::test_support::TestHome::new();
        let original = account("sample", "workspace", "old");
        let mut current = original.clone();
        current.auth_data = account("sample", "workspace", "new").auth_data;
        super::add_account(current).unwrap();
        assert!(super::update_account_chatgpt_tokens(
            &original.id,
            &original.auth_data,
            "late".into(),
            "late".into(),
            "late".into(),
            None,
            None,
            None,
            None
        )
        .is_err());
        let saved = super::get_account(&original.id).unwrap().unwrap();
        assert_eq!(refresh_token(&saved), "refresh-new");
    }

    #[test]
    fn masking_cannot_restore_an_account_deleted_by_another_writer() {
        let home = crate::auth::test_support::TestHome::new();
        let keep =
            super::add_account(StoredAccount::new_api_key("keep".into(), "test".into())).unwrap();
        let remove =
            super::add_account(StoredAccount::new_api_key("remove".into(), "test".into())).unwrap();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                home.run_worker(|| {
                    start.wait();
                    super::remove_account(&remove.id).unwrap();
                })
            });
            start.wait();
            super::set_masked_account_ids(vec![keep.id.clone()]).unwrap();
        });
        let store = super::load_accounts().unwrap();
        assert_eq!(store.accounts.len(), 1);
        assert_eq!(store.accounts[0].id, keep.id);
        assert_eq!(store.masked_account_ids, [keep.id]);
    }

    #[test]
    fn concurrent_account_additions_preserve_every_completed_write() {
        let home = crate::auth::test_support::TestHome::new();
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for index in 0..8 {
                let (home, start) = (&home, &start);
                scope.spawn(move || {
                    home.run_worker(|| {
                        start.wait();
                        super::add_account(StoredAccount::new_api_key(
                            format!("worker-{index}"),
                            "test".into(),
                        ))
                        .unwrap();
                    })
                });
            }
        });
        assert_eq!(super::load_accounts().unwrap().accounts.len(), 8);
    }

    use super::{add_account_to_store, sync_active_account_tokens};
    use crate::types::{AccountsStore, AuthData, AuthDotJson, StoredAccount, TokenData};
    use base64::Engine;

    fn account(name: &str, account_id: &str, suffix: &str) -> StoredAccount {
        StoredAccount::new_chatgpt(
            name.into(),
            None,
            None,
            None,
            format!("id-{suffix}"),
            format!("access-{suffix}"),
            format!("refresh-{suffix}"),
            Some(account_id.into()),
        )
    }

    fn auth(account_id: &str, suffix: &str) -> AuthDotJson {
        AuthDotJson {
            openai_api_key: None,
            tokens: Some(TokenData {
                id_token: format!("id-{suffix}"),
                access_token: format!("access-{suffix}"),
                refresh_token: format!("refresh-{suffix}"),
                account_id: Some(account_id.into()),
            }),
            last_refresh: None,
        }
    }

    fn refresh_token(account: &StoredAccount) -> &str {
        match &account.auth_data {
            AuthData::ChatGPT { refresh_token, .. } => refresh_token,
            AuthData::ApiKey { .. } => panic!("expected ChatGPT account"),
        }
    }

    fn id_token_with_account_id(account_id: &str, suffix: &str) -> String {
        let payload =
            format!(r#"{{"https://api.openai.com/auth":{{"chatgpt_account_id":"{account_id}"}}}}"#);
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload);
        format!("header.{encoded}.{suffix}")
    }

    #[test]
    fn adding_account_does_not_change_the_active_account() {
        let active = StoredAccount::new_api_key("A".into(), "sk-a".into());
        let active_id = active.id.clone();
        let stores = [
            AccountsStore::default(),
            AccountsStore {
                accounts: vec![active],
                active_account_id: Some(active_id),
                ..AccountsStore::default()
            },
        ];

        for mut store in stores {
            let expected_active_id = store.active_account_id.clone();

            add_account_to_store(
                &mut store,
                StoredAccount::new_api_key("B".into(), "sk-b".into()),
            )
            .unwrap();

            assert_eq!(store.active_account_id, expected_active_id);
        }
    }

    #[test]
    fn preserves_rotated_tokens_before_switching_away_and_back() {
        let account_a = account("A", "workspace-a", "a1");
        let account_a_id = account_a.id.clone();
        let account_b = account("B", "workspace-b", "b1");
        let account_b_id = account_b.id.clone();
        let mut store = AccountsStore {
            accounts: vec![account_a, account_b],
            active_account_id: Some(account_a_id.clone()),
            ..AccountsStore::default()
        };

        assert!(!sync_active_account_tokens(
            &mut store,
            &auth("workspace-b", "wrong-account")
        ));
        assert_eq!(refresh_token(&store.accounts[0]), "refresh-a1");

        let mut auth_without_top_level_id = auth("workspace-b", "missing-id");
        let tokens = auth_without_top_level_id.tokens.as_mut().unwrap();
        tokens.id_token = id_token_with_account_id("workspace-b", "signature");
        tokens.account_id = None;
        assert!(!sync_active_account_tokens(
            &mut store,
            &auth_without_top_level_id
        ));
        assert_eq!(refresh_token(&store.accounts[0]), "refresh-a1");

        let mut auth_without_identity = auth("workspace-a", "unknown");
        auth_without_identity.tokens.as_mut().unwrap().account_id = None;
        assert!(!sync_active_account_tokens(
            &mut store,
            &auth_without_identity
        ));
        assert_eq!(refresh_token(&store.accounts[0]), "refresh-a1");

        assert!(sync_active_account_tokens(
            &mut store,
            &auth("workspace-a", "a2")
        ));
        store.active_account_id = Some(account_b_id);

        let restored_a = store
            .accounts
            .iter()
            .find(|account| account.id == account_a_id)
            .unwrap();
        let AuthData::ChatGPT { refresh_token, .. } = &restored_a.auth_data else {
            panic!("expected ChatGPT account");
        };
        assert_eq!(refresh_token, "refresh-a2");
    }

    #[test]
    fn rejects_live_tokens_when_stored_account_identity_is_unknown() {
        let mut account = account("A", "workspace-a", "a1");
        let account_id = account.id.clone();
        let AuthData::ChatGPT {
            id_token,
            account_id: chatgpt_account_id,
            ..
        } = &mut account.auth_data
        else {
            panic!("expected ChatGPT account");
        };
        *id_token = "opaque-id-token".into();
        *chatgpt_account_id = None;

        let mut store = AccountsStore {
            accounts: vec![account],
            active_account_id: Some(account_id),
            ..AccountsStore::default()
        };

        assert!(!sync_active_account_tokens(
            &mut store,
            &auth("workspace-a", "a2")
        ));
        assert_eq!(refresh_token(&store.accounts[0]), "refresh-a1");
    }

    #[test]
    fn derives_stored_identity_from_id_token_and_backfills_account_id() {
        let mut account = account("A", "workspace-a", "a1");
        let account_id = account.id.clone();
        let AuthData::ChatGPT {
            id_token,
            account_id: chatgpt_account_id,
            ..
        } = &mut account.auth_data
        else {
            panic!("expected ChatGPT account");
        };
        *id_token = id_token_with_account_id("workspace-a", "stored");
        *chatgpt_account_id = None;

        let mut store = AccountsStore {
            accounts: vec![account],
            active_account_id: Some(account_id),
            ..AccountsStore::default()
        };

        assert!(sync_active_account_tokens(
            &mut store,
            &auth("workspace-a", "a2")
        ));
        let AuthData::ChatGPT { account_id, .. } = &store.accounts[0].auth_data else {
            panic!("expected ChatGPT account");
        };
        assert_eq!(account_id.as_deref(), Some("workspace-a"));
        assert_eq!(refresh_token(&store.accounts[0]), "refresh-a2");
    }
}
