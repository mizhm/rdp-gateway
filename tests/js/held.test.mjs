// node --test tests/js/held.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const ctx = {};
// Classic scripts share one global lexical scope in the browser; expose the class the same way here.
const src = readFileSync(new URL("../../static/held.js", import.meta.url), "utf8");
vm.runInNewContext(`${src}\nglobalThis.HeldInputs = HeldInputs;`, ctx);
const { HeldInputs } = ctx;
// Values from the vm realm have foreign prototypes; compare them as plain data.
const plain = (v) => JSON.parse(JSON.stringify(v));

test("releases every held key and button once", () => {
  const h = new HeldInputs();
  h.key(0x38, true); // Alt down (Alt+Tab: the keyup never reaches the page)
  h.key(0x1e, true);
  h.key(0x1e, false);
  h.button(0, true);
  assert.deepEqual(plain(h.releaseAll()), { keys: [0x38], buttons: [0] });
  assert.deepEqual(plain(h.releaseAll()), { keys: [], buttons: [] });
});

test("auto-repeat keydown does not duplicate", () => {
  const h = new HeldInputs();
  h.key(0xe04b, true);
  h.key(0xe04b, true);
  assert.deepEqual(plain(h.releaseAll().keys), [0xe04b]);
});
