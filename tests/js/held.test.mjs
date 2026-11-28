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

test("resync releases all eight modifiers even if not tracked", () => {
  const h = new HeldInputs();
  h.key(0x1e, true);
  const { keys } = plain(h.releaseAll({ modifiers: true }));
  // Ctrl/Shift/Alt/Meta, left and right: the remote may think one is down after Alt+Tab
  for (const m of [0x1d, 0xe01d, 0x2a, 0x36, 0x38, 0xe038, 0xe05b, 0xe05c]) assert.ok(keys.includes(m), m.toString(16));
  assert.ok(keys.includes(0x1e));
  assert.equal(new Set(keys).size, keys.length, "no duplicates");
});

test("stale modifiers: held on our side but the browser says not pressed", () => {
  const h = new HeldInputs();
  h.key(0x38, true); // Alt↓ delivered while Alt+Tab-ing back; its key-up went to Windows
  h.key(0x1d, true); // Ctrl genuinely held
  const none = { Alt: false, Control: true, Shift: false, Meta: false };
  assert.deepEqual(plain(h.staleModifiers((m) => none[m])), [0x38]);
  assert.deepEqual(plain(h.staleModifiers((m) => none[m])), [], "released once");
  assert.deepEqual(plain(h.releaseAll().keys), [0x1d], "Ctrl still tracked");
});

test("modifier key-down right after focus is the OS gesture's residue, not the user", () => {
  const h = new HeldInputs();
  h.noteFocus(1000);
  // Alt+Tab back: Firefox delivers Alt↓ as it regains focus; the matching Alt↑ goes to Windows.
  assert.equal(h.shouldForward(0x38, true, false, 1050), false);
  assert.equal(h.shouldForward(0xe05b, true, false, 1100), false, "Windows key too");
  assert.equal(h.shouldForward(0x1e, true, false, 1050), true, "ordinary keys always pass");
  assert.equal(h.shouldForward(0x38, false, false, 1060), true, "key-ups always pass");
  assert.equal(h.shouldForward(0x38, true, true, 1300), true, "auto-repeat = really held");
  assert.equal(h.shouldForward(0x38, true, false, 1500), true, "later presses are real");
});
