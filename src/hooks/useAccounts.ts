import { createUsageBatch, readDesktopUsage } from "../lib/usageBatch.ts";
import { useState, useEffect, useCallback, useRef } from "react";
import type {
  AccountInfo,
  UsageInfo,
  AccountWithUsage,
  WarmupSummary,
  ImportAccountsSummary,
} from "../types";
import { invokeBackend, isTauriRuntime, type FileSource } from "../lib/platform";

export function useAccounts() {
  const [accounts, setAccounts] = useState<AccountWithUsage[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const accountsRef = useRef<AccountWithUsage[]>([]);
  const lifecycle = useRef(new AbortController());
  const usageOwners = useRef(new Map<string, symbol>());
  const metadataRefreshInFlightRef = useRef(new Set<string>());
  // Orders login starts and cancels, so a late cancel never stops a newer login.
  // Kept here because the login dialog is remounted each time it closes.
  const oauthOrderRef = useRef<Promise<unknown>>(Promise.resolve());
  const maxConcurrentUsageRequests = 10;

  useEffect(() => {
    accountsRef.current = accounts;
  }, [accounts]);

  const buildUsageError = useCallback(
    (accountId: string, message: string, planType: string | null): UsageInfo => ({
      account_id: accountId,
      plan_type: planType,
      primary_used_percent: null,
      primary_window_minutes: null,
      primary_resets_at: null,
      secondary_used_percent: null,
      secondary_window_minutes: null,
      secondary_resets_at: null,
      has_credits: null,
      unlimited_credits: null,
      credits_balance: null,
      error: message,
    }),
    []
  );

  // Push freshly polled usage down to the tray (single poller feeds the tray menu).
  const reportUsageToTray = useCallback((usages: UsageInfo[]) => {
    if (!isTauriRuntime() || usages.length === 0) return;
    void invokeBackend("report_usage", { usages }).catch(() => {});
  }, []);

  const runWithConcurrency = useCallback(
    async <T,>(
      items: T[],
      worker: (item: T) => Promise<void>,
      concurrency: number
    ) => {
      if (items.length === 0) return;
      const limit = Math.min(Math.max(concurrency, 1), items.length);
      let index = 0;
      const runners = Array.from({ length: limit }, async () => {
        while (true) {
          const current = index++;
          if (current >= items.length) return;
          await worker(items[current]);
        }
      });
      await Promise.allSettled(runners);
    },
    []
  );

  const loadAccounts = useCallback(async (preserveUsage = false) => {
    const { signal } = lifecycle.current;
    try {
      setLoading(true);
      setError(null);
      const accountList = await invokeBackend<AccountInfo[]>("list_accounts");
      if (signal.aborted) return [];
      if (usageOwners.current.size) {
        const present = new Set(accountList.map((account) => account.id));
        for (const id of usageOwners.current.keys()) {
          if (!present.has(id)) usageOwners.current.delete(id);
        }
      }
      
      if (preserveUsage) {
        // Preserve existing usage data when just updating account info
        setAccounts((prev) => {
          const usageMap = new Map(
            prev.map((a) => [a.id, { usage: a.usage, usageLoading: a.usageLoading }])
          );
          return accountList.map((a) => ({
            ...a,
            usage: usageMap.get(a.id)?.usage,
            usageLoading: usageMap.get(a.id)?.usageLoading,
          }));
        });
      } else {
        setAccounts(accountList.map((a) => ({ ...a, usageLoading: false })));
      }
      return accountList;
    } catch (err) {
      if (!signal.aborted) setError(err instanceof Error ? err.message : String(err));
      return [];
    } finally {
      if (!signal.aborted) setLoading(false);
    }
  }, []);

  const refreshMetadata = useCallback(
    async (
      accountList?: AccountInfo[] | AccountWithUsage[]
    ) => {
      const list = accountList ?? accountsRef.current;
      const { signal } = lifecycle.current;
      const dueAccounts = list.filter(
        (account) => !metadataRefreshInFlightRef.current.has(account.id)
      );

      // Mark attempts before starting requests so overlapping refresh cycles
      // cannot issue duplicate metadata calls for the same account.
      dueAccounts.forEach((account) => {
        metadataRefreshInFlightRef.current.add(account.id);
      });

      await runWithConcurrency(
        dueAccounts,
        async (account) => {
          try {
            if (signal.aborted) return;
            const metadata = await invokeBackend<AccountInfo>("refresh_account_metadata", {
              accountId: account.id,
            });
            if (signal.aborted) return;
            setAccounts((prev) => {
              const index = prev.findIndex((item) => item.id === account.id);
              const item = prev[index];
              if (
                !item ||
                (item.plan_type === metadata.plan_type &&
                  item.subscription_expires_at === metadata.subscription_expires_at)
              ) return prev;
              const next = prev.slice();
              next[index] = {
                ...item,
                plan_type: metadata.plan_type,
                subscription_expires_at: metadata.subscription_expires_at,
              };
              return next;
            });
          } catch (err) {
            console.warn("Failed to refresh account metadata:", err);
          } finally {
            metadataRefreshInFlightRef.current.delete(account.id);
          }
        },
        maxConcurrentUsageRequests
      );
    },
    [maxConcurrentUsageRequests, runWithConcurrency]
  );

  const refreshUsage = useCallback(
    async (
      accountList?: AccountInfo[] | AccountWithUsage[],
      options?: { refreshMetadata?: boolean }
    ) => {
      try {
        const list = accountList ?? accountsRef.current;
        if (lifecycle.current.signal.aborted || list.length === 0) {
          return;
        }

        // Explicit refreshes include metadata, but run it beside usage so a
        // slow accounts endpoint never delays healthy rate-limit updates.
        const metadataPromise = options?.refreshMetadata
          ? refreshMetadata(list)
          : Promise.resolve();

        const accountIds = list.map((account) => account.id);
        const accountIdSet = new Set(accountIds);
        const batch = createUsageBatch(accountIdSet, usageOwners.current, (results) => {
          setAccounts((prev) =>
            prev.map((account) => {
              const usage = results.get(account.id);
              return usage ? { ...account, usage, usageLoading: false } : account;
            })
          );
        }, lifecycle.current.signal);

        setAccounts((prev) =>
          prev.map((account) =>
            accountIdSet.has(account.id)
              ? { ...account, usageLoading: true }
              : account
          )
        );

        if (isTauriRuntime() && accountIdSet.size > 1) {
          await readDesktopUsage(list, batch.add, buildUsageError, async (accountIds, receive) => {
            const { Channel } = await import("@tauri-apps/api/core");
            return invokeBackend<UsageInfo[]>("get_usage_batch", {
              accountIds,
              preview: new Channel<UsageInfo>(receive),
            });
          });
        } else {
          await runWithConcurrency(
            list,
            async (account) => {
              try {
                if (!batch.owns(account.id)) return;
                const usage = await invokeBackend<UsageInfo>("get_usage", {
                  deferTray: true,
                  accountId: account.id,
                });
                batch.add(account.id, usage);
              } catch (err) {
                console.error("Failed to refresh usage:", err);
                const message = err instanceof Error ? err.message : String(err);
                batch.add(
                  account.id,
                  buildUsageError(account.id, message, account.plan_type ?? null)
                );
              }
            },
            maxConcurrentUsageRequests
          );
        }

        reportUsageToTray(batch.finish());
        await metadataPromise;
      } catch (err) {
        console.error("Failed to refresh usage:", err);
        throw err;
      }
    },
    [
      buildUsageError,
      maxConcurrentUsageRequests,
      refreshMetadata,
      reportUsageToTray,
      runWithConcurrency,
    ]
  );

  const refreshSingleUsage = useCallback(async (
    accountId: string,
    options?: { refreshMetadata?: boolean }
  ) => {
    if (lifecycle.current.signal.aborted) {
      return buildUsageError(accountId, "Usage refresh cancelled", null);
    }
    // Newer reads supersede pending responses, including the tray report.
    const owner = Symbol();
    usageOwners.current.set(accountId, owner);
    try {
      const account = accountsRef.current.find((item) => item.id === accountId);
      const metadataPromise = options?.refreshMetadata && account
        ? refreshMetadata([account])
        : Promise.resolve();

      setAccounts((prev) =>
        prev.map((a) =>
          a.id === accountId ? { ...a, usageLoading: true } : a
        )
      );
      const usage = await invokeBackend<UsageInfo>("get_usage", { accountId, deferTray: true });
      // The warm-up caller must not act on a superseded reading either.
      if (usageOwners.current.get(accountId) !== owner) {
        return buildUsageError(accountId, "Usage refresh superseded", account?.plan_type ?? null);
      }
      setAccounts((prev) =>
        prev.map((a) =>
          a.id === accountId ? { ...a, usage, usageLoading: false } : a
        )
      );
      reportUsageToTray([usage]);
      await metadataPromise;
      return usageOwners.current.get(accountId) === owner
        ? usage
        : buildUsageError(accountId, "Usage refresh superseded", account?.plan_type ?? null);
    } catch (err) {
      if (usageOwners.current.get(accountId) !== owner) throw err;
      console.error("Failed to refresh single usage:", err);
      const message = err instanceof Error ? err.message : String(err);
      setAccounts((prev) =>
        prev.map((a) =>
          a.id === accountId
            ? {
                ...a,
                usage: buildUsageError(accountId, message, a.plan_type ?? null),
                usageLoading: false,
              }
            : a
        )
      );
      throw err;
    } finally {
      if (usageOwners.current.get(accountId) === owner) usageOwners.current.delete(accountId);
    }
  }, [buildUsageError, refreshMetadata, reportUsageToTray]);

  const warmupAccount = useCallback(async (accountId: string) => {
    try {
      await invokeBackend("warmup_account", { accountId });
    } catch (err) {
      console.error("Failed to warm up account:", err);
      throw err;
    }
  }, []);

  const warmupAllAccounts = useCallback(async () => {
    try {
      return await invokeBackend<WarmupSummary>("warmup_all_accounts");
    } catch (err) {
      console.error("Failed to warm up all accounts:", err);
      throw err;
    }
  }, []);

  const switchAccount = useCallback(
    async (accountId: string, expectedActiveId?: string, operationId?: string) => {
      const command = operationId ? "switch_during_transition"
        : expectedActiveId ? "switch_account_if_current" : "switch_account";
      const warning = await invokeBackend<string | null>(command, { accountId, expectedActiveId, operationId });
      const updated = await loadAccounts(true);
      if (!updated.some(account => account.id === accountId && account.is_active)) {
        return [warning, "Account switched, but the account list could not be verified. Refresh it before switching again."].filter(Boolean).join(" ");
      }
      return warning;
    },
    [loadAccounts]
  );

  const deleteAccount = useCallback(
    async (accountId: string) => {
      try {
        await invokeBackend("delete_account", { accountId });
        // Account activation can change while deletion is in flight. Re-read
        // backend metadata without discarding the latest cached usage.
        await loadAccounts(true);
      } catch (err) {
        throw err;
      }
    },
    [loadAccounts]
  );

  const renameAccount = useCallback(
    async (accountId: string, newName: string) => {
      try {
        await invokeBackend("rename_account", { accountId, newName });
        await loadAccounts(true); // Preserve usage data
      } catch (err) {
        throw err;
      }
    },
    [loadAccounts]
  );

  const importFromFile = useCallback(
    async (source: FileSource, name: string) => {
      try {
        if (typeof source === "string") {
          await invokeBackend<AccountInfo>("add_account_from_file", { path: source, name });
        } else {
          const contents = await source.text();
          await invokeBackend<AccountInfo>("add_account_from_auth_json_text", {
            name,
            contents,
          });
        }
        const accountList = await loadAccounts();
        await refreshUsage(accountList);
      } catch (err) {
        throw err;
      }
    },
    [loadAccounts, refreshUsage]
  );

  const startOAuthLogin = useCallback(async (accountName: string, reauthAccountId?: string) => {
    try {
      const start = oauthOrderRef.current.then(() =>
        invokeBackend<{ auth_url: string; callback_port: number }>("start_login", {
          accountName,
          reauthAccountId,
        })
      );
      oauthOrderRef.current = start.catch(() => {});
      return await start;
    } catch (err) {
      throw err;
    }
  }, []);

  const completeOAuthLogin = useCallback(async () => {
    try {
      const account = await invokeBackend<AccountInfo>("complete_login");
      // The login is saved: let the dialog close instead of still offering Cancel.
      void loadAccounts().then(refreshUsage).catch(() => {});
      return account;
    } catch (err) {
      throw err;
    }
  }, [loadAccounts, refreshUsage]);

  const exportAccountsSlimText = useCallback(async () => {
    try {
      return await invokeBackend<string>("export_accounts_slim_text");
    } catch (err) {
      throw err;
    }
  }, []);

  const importAccountsSlimText = useCallback(
    async (payload: string) => {
      try {
        const summary = await invokeBackend<ImportAccountsSummary>("import_accounts_slim_text", {
          payload,
        });
        const accountList = await loadAccounts();
        await refreshUsage(accountList);
        return summary;
      } catch (err) {
        throw err;
      }
    },
    [loadAccounts, refreshUsage]
  );

  const exportAccountsFullEncryptedFile = useCallback(
    async (path: string) => {
      try {
        await invokeBackend("export_accounts_full_encrypted_file", { path });
      } catch (err) {
        throw err;
      }
    },
    []
  );

  const importAccountsFullEncryptedFile = useCallback(
    async (path: string) => {
      try {
        const summary = await invokeBackend<ImportAccountsSummary>(
          "import_accounts_full_encrypted_file",
          { path }
        );
        const accountList = await loadAccounts();
        await refreshUsage(accountList);
        return summary;
      } catch (err) {
        throw err;
      }
    },
    [loadAccounts, refreshUsage]
  );

  const cancelOAuthLogin = useCallback(async () => {
    const cancel = oauthOrderRef.current
      .then(() => invokeBackend("cancel_login"))
      .catch((err) => console.error("Failed to cancel login:", err));
    oauthOrderRef.current = cancel;
    await cancel;
  }, []);

  const loadMaskedAccountIds = useCallback(async () => {
    try {
      return await invokeBackend<string[]>("get_masked_account_ids");
    } catch (err) {
      console.error("Failed to load masked account IDs:", err);
      return [];
    }
  }, []);

  const saveMaskedAccountIds = useCallback(async (ids: string[]) => {
    try {
      await invokeBackend("set_masked_account_ids", { ids });
    } catch (err) {
      console.error("Failed to save masked account IDs:", err);
      return;
    }
    if (isTauriRuntime()) {
      const { emitTo } = await import("@tauri-apps/api/event");
      await emitTo("tray", "codex-masks-changed", ids).catch(() => {});
    }
  }, []);

  useEffect(() => {
    if (lifecycle.current.signal.aborted) lifecycle.current = new AbortController();
    const scope = lifecycle.current;
    loadAccounts().then((accountList) => {
      if (scope.signal.aborted) return;
      void refreshUsage(accountList);
      // Populate live expiry immediately. The native background process keeps
      // its cache current while a desktop webview is hidden or suspended.
      void refreshMetadata(accountList);
    });
    
    // Auto-refresh usage every 60 seconds (same as official Codex CLI)
    const usageInterval = setInterval(() => {
      // A slow batch may span several polling intervals. Let it finish.
      const idle = accountsRef.current.filter((a) => !usageOwners.current.has(a.id));
      refreshUsage(idle).catch(() => {});
    }, 60000);

    const metadataInterval = !isTauriRuntime()
      ? setInterval(() => {
          refreshMetadata().catch(() => {});
        }, 6 * 60 * 60 * 1000)
      : undefined;
    
    return () => {
      scope.abort();
      usageOwners.current.clear();
      clearInterval(usageInterval);
      if (metadataInterval !== undefined) clearInterval(metadataInterval);
    };
  }, [loadAccounts, refreshMetadata, refreshUsage]);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    const subscription = import("@tauri-apps/api/event").then(({ listen }) =>
      listen("accounts-changed", () => void loadAccounts(true))
    );
    return () => void subscription.then((unlisten) => unlisten()).catch(() => {});
  }, [loadAccounts]);

  return {
    accounts,
    loading,
    error,
    loadAccounts,
    refreshUsage,
    refreshSingleUsage,
    warmupAccount,
    warmupAllAccounts,
    switchAccount,
    deleteAccount,
    renameAccount,
    importFromFile,
    exportAccountsSlimText,
    importAccountsSlimText,
    exportAccountsFullEncryptedFile,
    importAccountsFullEncryptedFile,
    startOAuthLogin,
    completeOAuthLogin,
    cancelOAuthLogin,
    loadMaskedAccountIds,
    saveMaskedAccountIds,
  };
}
