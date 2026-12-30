//! Limit store reads during a usage refresh without keeping credentials between refreshes.
use crate::types::{AccountsStore, StoredAccount};
use std::collections::HashMap;
use std::time::{Duration, Instant};

// The caller pulls one item as each network slot becomes available. A stalled
// request never blocks the next snapshot, and slow batches pick up account edits.
pub(super) fn usage_accounts(
    ids: Vec<String>,
    mut load: impl FnMut() -> anyhow::Result<AccountsStore>,
    mut now: impl FnMut() -> Instant,
) -> impl Iterator<Item = (String, Result<StoredAccount, String>)> {
    let mut by_id = HashMap::new();
    let mut loaded = now();
    let mut remaining = 0;
    ids.into_iter().map(move |id| {
        if remaining == 0 || now().duration_since(loaded) >= Duration::from_secs(2) {
            by_id.clear();
            remaining = 0;
            let store = match load() {
                Ok(store) => store,
                Err(error) => return (id, Err(error.to_string())),
            };
            for account in store.accounts {
                by_id.entry(account.id.clone()).or_insert(account);
            }
            loaded = now();
            remaining = 64;
        }
        remaining -= 1;
        let account = by_id
            .remove(&id)
            .ok_or_else(|| format!("Account not found: {id}"));
        (id, account)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refreshes_after_64_lookups_and_only_returns_requested_accounts() {
        let accounts: Vec<_> = (0..70)
            .map(|i| StoredAccount::new_api_key(i.to_string(), "fake".into()))
            .collect();
        let ids = accounts[2..].iter().rev().map(|a| a.id.clone()).collect();
        let mut reads = 0;
        let rows: Vec<_> = usage_accounts(
            ids,
            || {
                reads += 1;
                Ok(AccountsStore {
                    accounts: accounts.clone(),
                    ..Default::default()
                })
            },
            Instant::now,
        )
        .collect();
        assert_eq!(reads, 2);
        assert_eq!(rows.len(), 68);
        for ((id, row), expected) in rows.into_iter().zip(accounts.iter().rev()) {
            assert_eq!(id, expected.id);
            assert_eq!(row.unwrap().id, id);
        }
    }

    #[test]
    fn slow_queue_observes_deletions_and_recovers_from_read_failure() {
        let start = Instant::now();
        let now = std::cell::Cell::new(start);
        let account = StoredAccount::new_api_key("test".into(), "fake".into());
        let ids = vec!["a".into(), "missing".into(), account.id.clone()];
        let mut stores = [
            Err(anyhow::anyhow!("busy")),
            Ok(AccountsStore {
                accounts: vec![account],
                ..Default::default()
            }),
            Ok(AccountsStore::default()),
        ]
        .into_iter();
        let mut rows = usage_accounts(ids, || stores.next().unwrap(), || now.get());
        assert_eq!(rows.next().unwrap().1.unwrap_err(), "busy");
        assert_eq!(
            rows.next().unwrap().1.unwrap_err(),
            "Account not found: missing"
        );
        now.set(start + Duration::from_secs(2));
        assert!(rows.next().unwrap().1.is_err());
    }
}
