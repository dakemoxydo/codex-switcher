import { strict as assert } from "node:assert";
import { readFileSync } from "node:fs";
import test from "node:test";
import ts from "typescript";
import * as usageBatch from "../src/lib/usageBatch.ts";

// Exercise the hook's real worker queue and polling effect without mounting a
// webview. Only transport, state sinks, React lifecycle, and time are simulated.
const source = readFileSync(new URL("../src/hooks/useAccounts.ts", import.meta.url), "utf8");
const { outputText } = ts.transpileModule(source, {
  compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS },
});
const settle = () => new Promise(resolve => setImmediate(resolve));

function mount(t, count = 2, desktop = false) {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
  const accounts = Array.from({ length: count }, (_, index) => ({ id: String(index) }));
  const rows = { current: accounts };
  const cleanups = [];
  const requests = [];
  const reports = [];
  let mounted = false;
  let metadataGate;
  const react = {
    useCallback: fn => fn,
    useEffect(effect) {
      const cleanup = effect();
      if (cleanup) cleanups.push(cleanup);
    },
    useRef: current => Array.isArray(current) ? rows : { current },
    useState(initial) {
      if (!Array.isArray(initial)) return [initial, () => {}];
      return [accounts, update => {
        rows.current = typeof update === "function" ? update(rows.current) : update;
      }];
    },
  };
  const platform = {
    isTauriRuntime: () => mounted && desktop,
    async invokeBackend(command, args) {
      if (command === "list_accounts") return accounts;
      if (command === "refresh_account_metadata") return metadataGate ?? {};
      if (command === "report_usage") return reports.push(args.usages);
      if (command === "get_usage_batch") {
        return new Promise((resolve, reject) => requests.push({
          preview: args.preview.onmessage, succeed: resolve, fail: () => reject(Error("dropped")),
        }));
      }
      if (command !== "get_usage" || !args.dashboard) throw Error(command);
      return new Promise((resolve, reject) => requests.push({
        id: args.accountId,
        succeed: value => resolve({ account_id: args.accountId, value }),
        fail: () => reject(Error("dropped")),
      }));
    },
  };
  const modules = { "@tauri-apps/api/core": { Channel: class { constructor(cb) { this.onmessage = cb; } } }, react, "../lib/platform": platform, "../lib/usageBatch.ts": usageBatch };
  const hooks = {};
  new Function("exports", "require", "console", "window", outputText)(
    hooks, name => modules[name], { error() {}, warn() {} }, {},
  );
  const hook = hooks.useAccounts();
  mounted = true;
  return { hook, requests, reports, rows, accounts, holdMetadata: gate => { metadataGate = gate; }, unmount: () => cleanups.forEach(fn => fn()) };
}

test("single refresh supersedes a bulk preview and survives a delayed failure and poll", async t => {
  const { hook, requests, reports, rows } = mount(t);
  await settle();
  requests[0].succeed("preview");
  await settle();
  t.mock.timers.tick(100);
  assert.equal(rows.current[0].usage.value, "preview");
  const single = hook.refreshSingleUsage("0");
  t.mock.timers.tick(60_000);
  assert.equal(requests.length, 3);
  requests[2].succeed("fresh");
  await single;
  requests[1].fail();
  await settle();
  assert.equal(rows.current[0].usage.value, "fresh");
  assert.equal(rows.current[1].usage.error, "dropped");
  assert.ok(rows.current.every(row => !row.usageLoading));
  assert.equal(reports.length, 0);
  t.mock.timers.tick(60_000);
  assert.equal(requests.length, 5);
  requests[3].succeed("retry");
  requests[4].succeed("retry");
  await settle();
  assert.equal(rows.current[1].usage.value, "retry");
});

test("bulk supersedes single reads, including late success and failure", async t => {
  const { hook, requests, reports, rows, accounts } = mount(t);
  await settle();
  const first = hook.refreshSingleUsage("0");
  const second = hook.refreshSingleUsage("1");
  const bulk = hook.refreshUsage(accounts);
  requests[4].succeed("current");
  requests[5].succeed("current");
  await bulk;
  requests[0].succeed("old");
  requests[1].fail();
  requests[2].succeed("old");
  requests[3].fail();
  await assert.rejects(second, /dropped/);
  assert.match((await first).error, /superseded/);
  assert.ok(rows.current.every(row => row.usage.value === "current" && !row.usageLoading));
  assert.equal(reports.length, 0);
});

test("unmount cancels preview, queued reads and polling without reporting late results", async t => {
  const { requests, reports, rows, unmount } = mount(t, 30);
  await settle();
  assert.equal(requests.length, 10);
  requests[0].succeed("preview");
  await settle();
  assert.equal(requests.length, 11);
  unmount();
  requests.slice(1).forEach(request => request.succeed("late"));
  await settle();
  t.mock.timers.tick(120_000);
  assert.equal(requests.length, 11);
  assert.equal(reports.length, 0);
  assert.ok(rows.current.every(row => !row.usage));
});

test("unmount before the initial list resolves starts no usage work", async t => {
  const { requests, unmount } = mount(t);
  unmount();
  await settle();
  t.mock.timers.tick(60_000);
  assert.equal(requests.length, 0);
});

test("desktop never replays delayed readings back into the native cache", async t => {
  const { requests, reports, hook, accounts, rows } = mount(t, 1, true);
  await settle();
  const single = hook.refreshSingleUsage("0");
  requests[1].succeed("fresh");
  await single;
  requests[0].succeed("old");
  await settle();
  const stale = hook.refreshSingleUsage("0");
  const latest = hook.refreshUsage(accounts);
  requests[3].succeed("newest");
  await latest;
  requests[2].succeed("late");
  await stale;
  assert.equal(rows.current[0].usage.value, "newest");
  assert.deepEqual(reports, []);
});

test("a failed single read clears loading and allows polling to recover", async t => {
  const { requests, rows, hook } = mount(t, 1);
  await settle();
  const failed = hook.refreshSingleUsage("0");
  requests[1].fail();
  await assert.rejects(failed, /dropped/);
  requests[0].succeed("obsolete");
  await settle();
  assert.equal(rows.current[0].usage.error, "dropped");
  assert.equal(rows.current[0].usageLoading, false);
  t.mock.timers.tick(60_000);
  requests[2].succeed("recovered");
  await settle();
  assert.equal(rows.current[0].usage.value, "recovered");
});

test("late metadata cannot return a superseded quota to warmup", async t => {
  const { requests, hook, holdMetadata, rows } = mount(t, 1, true);
  await settle();
  const gate = Promise.withResolvers();
  holdMetadata(gate.promise);
  const old = hook.refreshSingleUsage("0", { refreshMetadata: true });
  requests[1].succeed("old");
  await settle();
  const latest = hook.refreshSingleUsage("0");
  requests[2].succeed("current");
  await latest;
  gate.resolve({});
  assert.match((await old).error, /superseded/);
  assert.equal(rows.current[0].usage.value, "current");
});

test("late desktop batch cannot replace a newer single reading or report it to the tray", async t => {
  const { requests, reports, rows, hook } = mount(t, 2, true);
  await settle();
  const bulk = requests[0];
  const old = { account_id: "0", value: "obsolete" };
  bulk.preview(old);
  const single = hook.refreshSingleUsage("0");
  requests[1].succeed("current");
  await single;
  t.mock.timers.tick(100);
  bulk.succeed([old, { account_id: "1", value: "other" }]);
  await settle();
  bulk.preview(old);
  assert.equal(rows.current[0].usage.value, "current");
  assert.equal(rows.current[1].usage.value, "other");
  assert.deepEqual(reports, []);
});
