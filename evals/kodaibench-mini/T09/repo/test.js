import assert from "node:assert/strict";
import test from "node:test";
import { readValue } from "./store.js";
import { fetchUpper } from "./caller.js";

test("readValue returns a Promise", async () => {
  const val = await readValue("abc");
  assert.equal(val, "val:abc");
});

test("fetchUpper works with promise API", async () => {
  const val = await fetchUpper("abc");
  assert.equal(val, "VAL:ABC");
});

test("readValue rejects empty key", async () => {
  await assert.rejects(() => readValue(""));
});
