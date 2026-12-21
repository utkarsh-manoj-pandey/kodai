import assert from "node:assert/strict";
import test from "node:test";
import { loadGreeting } from "./app.ts";

test("loadGreeting awaits fetchName", async () => {
  const msg = await loadGreeting(1);
  assert.equal(msg, "Hello, Kodai!");
});
