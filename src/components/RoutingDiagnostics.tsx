import { useRef, useState } from "react";
import { invokeBackend } from "../lib/platform";
import type { AccountInfo } from "../types";

type Match = { model: string; probability: number };
type Result = { time: string; match?: Match; error?: string };

const errors: Record<string, string> = {
  auth: "Sign in again",
  limit: "Rate limit reached",
  network: "Request failed",
  unsupported: "Request rejected or model unavailable",
  setup: "Requires Node.js 22+ and the local Dubias detector",
  busy: "Another check is running",
  inconclusive: "Inconclusive",
};

export function useRoutingDiagnostics(accounts: AccountInfo[], masked: Set<string>) {
  const targets = accounts.filter((account) => account.auth_mode === "chat_g_p_t");
  const [model, setModel] = useState("gpt-6.3-astra");
  const [results, setResults] = useState<Record<string, Result>>({});
  const [progress, setProgress] = useState("");
  const stop = useRef(false);

  async function run() {
    if (progress) return;
    stop.current = false;
    setResults({});
    try {
      for (const [index, account] of targets.entries()) {
        if (stop.current) break;
        setProgress(`Checking ${index + 1} of ${targets.length}`);
        const result: Result = { time: "" };
        try {
          result.match = await invokeBackend<Match>("check_routing", { accountId: account.id, model });
        } catch (error) {
          const code = String(error);
          result.error = errors[code] ?? "Check failed";
          if (code === "setup" || code === "busy") stop.current = true;
        }
        result.time = new Date().toLocaleTimeString();
        setResults((previous) => ({ ...previous, [account.id]: result }));
      }
    } finally {
      setProgress("");
    }
  }

  return (
    <section className="space-y-2 border-t border-gray-200 pt-4 text-sm dark:border-gray-700">
      <h3 className="font-medium text-gray-900 dark:text-gray-100">Model routing diagnostics</h3>
      <p className="text-gray-500 dark:text-gray-400">
        Dubias compares three replies locally. A 99% or higher match suggests a model, but cannot prove which model answered.
      </p>
      <p className="text-amber-700 dark:text-amber-300">
        Uses subscription quota. Up to 3 requests per ChatGPT account ({targets.length * 3} total). API keys are skipped.
      </p>
      <div className="flex flex-wrap items-center gap-2">
        <select aria-label="Model to check" value={model} disabled={!!progress}
          onChange={(event) => { setModel(event.target.value); setResults({}); }}
          className="rounded-lg border border-gray-300 bg-white p-2 dark:border-gray-600 dark:bg-gray-800 dark:text-white">
          <option value="gpt-6.3-astra">GPT-6.3 Astra</option>
          <option value="gpt-6.2-sol">GPT-6.2 Sol</option>
        </select>
        <button type="button" disabled={!targets.length || progress === "Stopping…"}
          onClick={() => {
            if (!progress) void run();
            else { stop.current = true; setProgress("Stopping…"); }
          }}
          className="rounded-lg bg-orange-600 px-3 py-2 font-medium text-white hover:bg-orange-700 disabled:opacity-50">
          {progress ? "Stop after this account" : "Check all accounts"}
        </button>
      </div>
      <div role="status" className="text-gray-600 dark:text-gray-300">{progress}</div>
      {targets.map(({ id, name }, index) => {
        const result = results[id];
        if (!result) return null;
        const { match } = result;
        const mismatch = match && match.model !== model;
        return (
          <div key={id} className="border-t border-gray-100 pt-2 text-gray-600 dark:border-gray-800 dark:text-gray-300">
            <div className="flex justify-between gap-2">
              <span className="truncate">{masked.has(id) ? `Account ${index + 1}` : name}</span>
              <time className="shrink-0 text-xs">{result.time}</time>
            </div>
            <span className={mismatch ? "text-amber-700 dark:text-amber-300" : ""}>
              {match ? `${mismatch ? "Possible rerouting" : "Consistent"} · ${match.model} · ${(match.probability * 100).toFixed(2)}%` : result.error}
            </span>
          </div>
        );
      })}
    </section>
  );
}
