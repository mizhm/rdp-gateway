"use strict";

// Keys and mouse buttons currently pressed on the remote. When the page loses focus (Alt+Tab,
// switching tabs) the matching key-up never arrives, so everything still held must be released
// explicitly or the remote keeps e.g. Alt pressed and every later key becomes a shortcut.
class HeldInputs {
  constructor() {
    this.keys = new Set();
    this.buttons = new Set();
  }

  key(scancode, down) {
    if (down) this.keys.add(scancode);
    else this.keys.delete(scancode);
  }

  button(button, down) {
    if (down) this.buttons.add(button);
    else this.buttons.delete(button);
  }

  releaseAll() {
    const released = { keys: [...this.keys], buttons: [...this.buttons] };
    this.keys.clear();
    this.buttons.clear();
    return released;
  }
}
