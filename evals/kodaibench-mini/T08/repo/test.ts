import assert from "node:assert/strict";
import test from "node:test";
import { createUser } from "./users.ts";

test("rejects blank name", () => {
  const res = createUser("   ", "a@b.com");
  assert.equal(res.ok, false);
});

test("rejects invalid email", () => {
  const res = createUser("Ada", "not-an-email");
  assert.equal(res.ok, false);
});

test("accepts valid user", () => {
  const res = createUser("Ada", "ada@example.com");
  assert.equal(res.ok, true);
  if (res.ok) {
    assert.equal(res.user.name, "Ada");
  }
});
