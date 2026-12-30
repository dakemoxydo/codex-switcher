import type { UsageInfo } from "../types";

// One early snapshot for the dashboard, then a final update for the remaining
// rows. Reporting to the tray rebuilds its menu, so keep that to one call.
export function createUsageBatch(
  ids: Set<string>,
  owners: Map<string, symbol>,
  publish: (results: ReadonlyMap<string, UsageInfo>) => void,
  signal?: AbortSignal,
) {
  const owner = Symbol();
  for (const id of ids) owners.set(id, owner);
  const results = new Map<string, UsageInfo>();
  const published = new Set<string>();
  let timer: ReturnType<typeof setTimeout> | undefined;

  const owns = (id: string) => owners.get(id) === owner;
  const cancelPreview = () => clearTimeout(timer);
  signal?.addEventListener("abort", cancelPreview, { once: true });

  function flush() {
    // React may run the updater later, after more responses arrive.
    const snapshot = new Map<string, UsageInfo>();
    for (const [id, usage] of results) {
      if (owners.get(id) === owner && !published.has(id)) {
        snapshot.set(id, usage);
        published.add(id);
      }
    }
    if (snapshot.size) publish(snapshot);
  }

  return {
    owns,
    add(id: string, usage: UsageInfo) {
      if (!owns(id)) return;
      results.set(id, usage);
      // Let fast peers finish together and skip the preview for fast batches.
      if (timer === undefined && !usage.error && results.size < ids.size) {
        timer = setTimeout(flush, 24);
      }
    },
    finish() {
      signal?.removeEventListener("abort", cancelPreview);
      cancelPreview();
      flush();
      const tray: UsageInfo[] = [];
      for (const id of ids) {
        if (owners.get(id) !== owner) continue;
        owners.delete(id);
        const usage = results.get(id);
        if (usage) tray.push(usage);
      }
      return tray;
    },
  };
}
