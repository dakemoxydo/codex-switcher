import assert from "node:assert/strict";
import test from "node:test";
import { getTauriWindow } from "../src/lib/tauriWindow.ts";
import { invokeBackend } from "../src/lib/platform.ts";

test("LAN quota requests can wait behind other accounts for more than a minute", async t => {
  const deadlines = new Map<AbortSignal, number>();
  t.mock.method(AbortSignal, "timeout", (ms: number) => {
    const { signal } = new AbortController();
    deadlines.set(signal, ms);
    return signal;
  });
  let elapsed = 0;
  t.mock.method(globalThis, "fetch", async (_url: string, init: RequestInit) => {
    elapsed += 7100;
    if (init.signal && elapsed > (deadlines.get(init.signal) ?? Infinity)) {
      throw new DOMException("Queue timed out", "TimeoutError");
    }
    return Response.json({ ok: true });
  });
  const rows = await Promise.all(Array.from({ length: 10 }, (_, id) =>
    invokeBackend<{ ok: boolean }>("get_usage", { accountId: String(id) })
  ));
  assert.equal(elapsed, 71_000);
  assert.equal(rows.filter(row => row.ok).length, 10);
});

test("browser runtime does not resolve a Tauri window", () => {
  assert.equal(getTauriWindow(), null);
});

test("a plain browser-like window without Tauri internals remains safe", () => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: {},
  });
  try {
    assert.equal(getTauriWindow(), null);
  } finally {
    if (previous) Object.defineProperty(globalThis, "window", previous);
    else delete (globalThis as { window?: unknown }).window;
  }
});
