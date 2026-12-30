import assert from "node:assert/strict";
import test from "node:test";
import { createUsageBatch, readDesktopUsage } from "../src/lib/usageBatch.ts";
import type { UsageInfo } from "../src/types/index.ts";

const reading = (account_id: string, error: string | null = null) =>
  ({ account_id, error }) as UsageInfo;

test("publish once before a dropped connection settles, then only the remaining rows", (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const updates: ReadonlyMap<string, UsageInfo>[] = [];
  const owners = new Map<string, symbol>();
  const batch = createUsageBatch(new Set(["a", "b", "c", "d"]), owners, (rows) => updates.push(rows));
  batch.add("a", reading("a"));
  batch.add("b", reading("b"));
  t.mock.timers.tick(100);
  assert.equal(updates.length, 1);
  batch.add("c", reading("c"));
  t.mock.timers.tick(1000);
  assert.equal(updates.length, 1);
  batch.add("d", reading("d", "disconnected"));
  batch.finish();
  assert.deepEqual(updates.map(rows => [...rows.keys()]), [["a", "b"], ["c", "d"]]);
  assert.equal(updates[1].get("d")?.error, "disconnected");
  assert.equal(owners.size, 0);
});

test("fast batches cancel the early update", (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const updates: number[] = [];
  const batch = createUsageBatch(new Set(["a", "b"]), new Map(), rows => updates.push(rows.size));
  batch.add("a", reading("a"));
  batch.add("b", reading("b"));
  batch.finish();
  t.mock.timers.tick(1000);
  assert.deepEqual(updates, [2]);
});

test("superseded reads cannot overwrite the dashboard", (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const owners = new Map<string, symbol>();
  const batch = createUsageBatch(new Set(["a", "b"]), owners, () => assert.fail("stale update"));
  batch.add("a", reading("a"));
  const updates: UsageInfo[] = [];
  const newer = createUsageBatch(new Set(["a"]), owners, rows => updates.push(...rows.values()));
  owners.delete("b");
  t.mock.timers.tick(100);
  batch.add("b", reading("b"));
  batch.finish();
  assert.deepEqual(updates, []);
  const fresh = reading("a");
  newer.add("a", fresh);
  newer.finish();
  assert.deepEqual(updates, [fresh]);
  assert.equal(owners.size, 0);
});

test("desktop preview and complete reply resolve only requested accounts once", async () => {
  const rows: UsageInfo[] = [];
  let late!: (usage: UsageInfo) => void;
  await readDesktopUsage(
    [{ id: "a" }, { id: "b", plan_type: "plus" }, { id: "a" }],
    (_, usage) => rows.push(usage),
    reading,
    async (ids, preview) => {
      assert.deepEqual(ids, ["a", "b"]);
      late = preview;
      preview(reading("other"));
      preview(reading("a"));
      return [reading("b", "offline"), reading("a")];
    },
  );
  late(reading("b"));
  assert.deepEqual(rows, [reading("a"), { ...reading("b", "offline"), plan_type: "plus" }]);
});

test("dropped desktop command keeps healthy previews and finishes missing accounts", async () => {
  const rows: UsageInfo[] = [];
  let late!: (usage: UsageInfo) => void;
  await readDesktopUsage(
    [{ id: "a" }, { id: "b" }],
    (_, usage) => rows.push(usage),
    reading,
    async (_, preview) => {
      late = preview;
      preview(reading("b"));
      throw new Error("disconnected");
    },
  );
  late(reading("a"));
  assert.deepEqual(rows, [reading("b"), reading("a", "disconnected")]);
});
