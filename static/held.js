"use strict";

// Keys and mouse buttons currently pressed on the remote. When the page loses focus (Alt+Tab,
// switching tabs) the matching key-up never arrives, so everything still held must be released
// explicitly or the remote keeps e.g. Alt pressed and every later key becomes a shortcut.
// Left/right Ctrl, Shift, Alt, Meta as set-1 scancodes.
const MODIFIER_SCANCODES = [0x1d, 0xe01d, 0x2a, 0x36, 0x38, 0xe038, 0xe05b, 0xe05c];
// KeyboardEvent/PointerEvent getModifierState() names for each modifier's scancodes.
const MODIFIER_STATES = {
  Control: [0x1d, 0xe01d],
  Shift: [0x2a, 0x36],
  Alt: [0x38, 0xe038],
  Meta: [0xe05b, 0xe05c],
};

// After the window regains focus, Windows replays the modifier the user is still holding from
// the Alt+Tab / Win gesture as a key-down, but delivers the key-up to itself. Forwarding it
// leaves the remote with Alt (or Meta) stuck, and Firefox then reports altKey=true too.
const FOCUS_RESIDUE_MS = 400;

class HeldInputs {
  constructor() {
    this.keys = new Set();
    this.buttons = new Set();
    this.focusedAt = -Infinity;
  }

  noteFocus(now) {
    this.focusedAt = now;
  }

  shouldForward(scancode, down, repeat, now) {
    const residue = down && !repeat && MODIFIER_SCANCODES.includes(scancode) && now - this.focusedAt < FOCUS_RESIDUE_MS;
    return !residue;
  }

  key(scancode, down) {
    if (down) this.keys.add(scancode);
    else this.keys.delete(scancode);
  }

  button(button, down) {
    if (down) this.buttons.add(button);
    else this.buttons.delete(button);
  }

  // Modifiers we hold that the browser reports as not pressed (`isPressed(name)` is e.g.
  // ev.getModifierState). Every input event carries the real modifier state, so this catches
  // key-ups the OS swallowed (Alt+Tab) at the next mouse move or key press.
  staleModifiers(isPressed) {
    const stale = [];
    for (const [name, codes] of Object.entries(MODIFIER_STATES)) {
      if (isPressed(name)) continue;
      for (const code of codes) {
        if (this.keys.delete(code)) stale.push(code);
      }
    }
    return stale;
  }

  // `modifiers: true` also releases every modifier we did not see pressed: after Alt+Tab the page
  // cannot know which key-ups the OS swallowed, and an extra key-up on the remote is harmless.
  releaseAll({ modifiers = false } = {}) {
    const keys = new Set(this.keys);
    if (modifiers) MODIFIER_SCANCODES.forEach((m) => keys.add(m));
    const released = { keys: [...keys], buttons: [...this.buttons] };
    this.keys.clear();
    this.buttons.clear();
    return released;
  }
}
