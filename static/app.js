"use strict";

const $ = (id) => document.getElementById(id);
const canvas = $("canvas");
const ctx = canvas.getContext("2d");
const DEBUG = new URLSearchParams(location.search).has("debug");
// Sent at login and logged by the gateway, to tell a stale cached page from a real bug.
const BUILD = "2026-11-29.focus-diag";

const ERRORS = {
  auth_failed: "Đăng nhập thất bại hoặc phiên bị ngắt.",
  session_ended: "Đăng nhập thất bại hoặc phiên bị ngắt.",
  cert_mismatch: "Chứng chỉ KRDP không khớp fingerprint đã ghim — đã huỷ kết nối.",
  target_unreachable: "Không kết nối được tới KRDP trên máy nhà.",
};

// KeyboardEvent.code -> PC set-1 scancode; 0xE0xx marks extended keys.
const SCANCODES = {
  Escape: 0x01, Digit1: 0x02, Digit2: 0x03, Digit3: 0x04, Digit4: 0x05, Digit5: 0x06, Digit6: 0x07,
  Digit7: 0x08, Digit8: 0x09, Digit9: 0x0a, Digit0: 0x0b, Minus: 0x0c, Equal: 0x0d, Backspace: 0x0e,
  Tab: 0x0f, KeyQ: 0x10, KeyW: 0x11, KeyE: 0x12, KeyR: 0x13, KeyT: 0x14, KeyY: 0x15, KeyU: 0x16,
  KeyI: 0x17, KeyO: 0x18, KeyP: 0x19, BracketLeft: 0x1a, BracketRight: 0x1b, Enter: 0x1c,
  ControlLeft: 0x1d, KeyA: 0x1e, KeyS: 0x1f, KeyD: 0x20, KeyF: 0x21, KeyG: 0x22, KeyH: 0x23,
  KeyJ: 0x24, KeyK: 0x25, KeyL: 0x26, Semicolon: 0x27, Quote: 0x28, Backquote: 0x29, ShiftLeft: 0x2a,
  Backslash: 0x2b, KeyZ: 0x2c, KeyX: 0x2d, KeyC: 0x2e, KeyV: 0x2f, KeyB: 0x30, KeyN: 0x31, KeyM: 0x32,
  Comma: 0x33, Period: 0x34, Slash: 0x35, ShiftRight: 0x36, NumpadMultiply: 0x37, AltLeft: 0x38,
  Space: 0x39, CapsLock: 0x3a, F1: 0x3b, F2: 0x3c, F3: 0x3d, F4: 0x3e, F5: 0x3f, F6: 0x40, F7: 0x41,
  F8: 0x42, F9: 0x43, F10: 0x44, NumLock: 0x45, ScrollLock: 0x46, Numpad7: 0x47, Numpad8: 0x48,
  Numpad9: 0x49, NumpadSubtract: 0x4a, Numpad4: 0x4b, Numpad5: 0x4c, Numpad6: 0x4d, NumpadAdd: 0x4e,
  Numpad1: 0x4f, Numpad2: 0x50, Numpad3: 0x51, Numpad0: 0x52, NumpadDecimal: 0x53, IntlBackslash: 0x56,
  F11: 0x57, F12: 0x58,
  NumpadEnter: 0xe01c, ControlRight: 0xe01d, NumpadDivide: 0xe035, PrintScreen: 0xe037, AltRight: 0xe038,
  Home: 0xe047, ArrowUp: 0xe048, PageUp: 0xe049, ArrowLeft: 0xe04b, ArrowRight: 0xe04d, End: 0xe04f,
  ArrowDown: 0xe050, PageDown: 0xe051, Insert: 0xe052, Delete: 0xe053, MetaLeft: 0xe05b,
  MetaRight: 0xe05c, ContextMenu: 0xe05d,
};

let ws = null;
let decoder = null;
const stats = { frames: 0, bytes: 0 };

function showError(text) {
  $("message").textContent = text;
}

function endSession(text) {
  if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
  $("session").style.display = "none";
  $("login").style.display = "block";
  $("connect").disabled = true;
  // The decoder and socket are spent; a fresh page is the simplest clean state.
  showError(`${text}\nTải lại trang để kết nối lại.`);
}

function send(bytes) {
  if (ws && ws.readyState === WebSocket.OPEN) ws.send(new Uint8Array(bytes));
}

const le16 = (v) => [v & 0xff, (v >> 8) & 0xff];
const le32 = (v) => [v & 0xff, (v >> 8) & 0xff, (v >> 16) & 0xff, (v >>> 24) & 0xff];

// Offset of the first byte after an Annex B start code whose NAL type matches, or -1.
function findNal(data, type) {
  for (let i = 0; i + 3 < data.length; i++) {
    if (data[i] === 0 && data[i + 1] === 0 && data[i + 2] === 1 && (data[i + 3] & 0x1f) === type) return i + 3;
  }
  return -1;
}

function createDecoder(sps, data) {
  const hex = (b) => b.toString(16).padStart(2, "0");
  // avc1.PPCCLL from profile_idc, constraint flags and level_idc of the SPS
  const codec = `avc1.${hex(data[sps + 1])}${hex(data[sps + 2])}${hex(data[sps + 3])}`;
  decoder = new VideoDecoder({
    output(frame) {
      ctx.drawImage(frame, 0, 0);
      stats.frames++;
      // Each chunk carries its frame_id as timestamp, so the ack names exactly the frame shown.
      send([6, ...le32(frame.timestamp)]);
      frame.close();
    },
    error(e) {
      endSession(`Lỗi giải mã video: ${e.message || e}`);
      ws?.close();
    },
  });
  decoder.configure({ codec, optimizeForLatency: true });
}

function onVideo(view) {
  const frameId = view.getUint32(1, true);
  const data = new Uint8Array(view.buffer, view.byteOffset + 5);
  stats.bytes += data.length;
  if (!decoder) {
    const sps = findNal(data, 7);
    if (sps < 0) {
      // Cannot start without SPS; ack so KRDP keeps going until the next keyframe.
      send([6, ...le32(frameId)]);
      return;
    }
    createDecoder(sps, data);
  }
  try {
    decoder.decode(new EncodedVideoChunk({ type: findNal(data, 5) >= 0 ? "key" : "delta", timestamp: frameId, data }));
  } catch (e) {
    // A chunk the decoder refuses (e.g. a delta before the first keyframe) still releases KRDP.
    console.warn("decode rejected frame", frameId, e);
    send([6, ...le32(frameId)]);
  }
}

async function onCursor(view) {
  const w = view.getUint16(1, true), h = view.getUint16(3, true);
  const hx = view.getUint16(5, true), hy = view.getUint16(7, true);
  if (!w || !h) return;
  const rgba = new Uint8ClampedArray(view.buffer, view.byteOffset + 9, w * h * 4);
  const off = new OffscreenCanvas(w, h);
  off.getContext("2d").putImageData(new ImageData(rgba.slice(), w, h), 0, 0);
  const url = URL.createObjectURL(await off.convertToBlob({ type: "image/png" }));
  const previous = canvas.dataset.cursorUrl;
  canvas.style.cursor = `url(${url}) ${hx} ${hy}, auto`;
  canvas.dataset.cursorUrl = url;
  if (previous) URL.revokeObjectURL(previous);
}

function onMessage(ev) {
  if (typeof ev.data === "string") {
    let code = "session_ended";
    try {
      code = JSON.parse(ev.data).error || code;
    } catch {}
    endSession(ERRORS[code] || ERRORS.session_ended);
    return;
  }
  const view = new DataView(ev.data);
  switch (view.getUint8(0)) {
    case 1:
      onVideo(view);
      break;
    case 2:
      canvas.width = view.getUint16(1, true);
      canvas.height = view.getUint16(3, true);
      break;
    case 3:
      onCursor(view);
      break;
    case 4:
      canvas.style.cursor = "default";
      break;
    case 5:
      canvas.style.cursor = "none";
      break;
  }
}

// Canvas pixel under the pointer, accounting for object-fit: contain letterboxing.
function toDesktop(ev) {
  const r = canvas.getBoundingClientRect();
  const scale = Math.min(r.width / canvas.width, r.height / canvas.height);
  const ox = (r.width - canvas.width * scale) / 2, oy = (r.height - canvas.height * scale) / 2;
  const clamp = (v, max) => Math.max(0, Math.min(max - 1, Math.round(v)));
  return [clamp((ev.clientX - r.left - ox) / scale, canvas.width), clamp((ev.clientY - r.top - oy) / scale, canvas.height)];
}

// Release modifiers the remote thinks are down but this event says are not (see HeldInputs).
function syncModifiers(ev) {
  for (const code of held.staleModifiers((m) => ev.getModifierState(m))) send([4, ...le16(code), 0]);
}

function sendMove(ev) {
  syncModifiers(ev);
  const [x, y] = toDesktop(ev);
  send([1, ...le16(x), ...le16(y)]);
}

// ev.button: 0 left, 1 middle, 2 right, 3 back (X1), 4 forward (X2) — same numbering as the protocol.
canvas.addEventListener("pointermove", sendMove);
canvas.addEventListener("pointerdown", (ev) => {
  canvas.focus();
  canvas.setPointerCapture(ev.pointerId);
  sendMove(ev);
  if (ev.button <= 4) {
    held.button(ev.button, true);
    send([2, ev.button, 1]);
  }
  ev.preventDefault();
});
canvas.addEventListener("pointerup", (ev) => {
  if (ev.button <= 4) {
    held.button(ev.button, false);
    send([2, ev.button, 0]);
  }
  ev.preventDefault();
});
canvas.addEventListener("contextmenu", (ev) => ev.preventDefault());
canvas.addEventListener(
  "wheel",
  (ev) => {
    // RDP: 120 units per notch, positive = away from the user / to the right
    const scale = ev.deltaMode === 1 ? 40 : ev.deltaMode === 2 ? 800 : 1;
    const units = (d) => Math.max(-255, Math.min(255, Math.round(d * scale)));
    const v = units(-ev.deltaY), h = units(ev.deltaX);
    if (v) send([3, 1, ...le16(v & 0xffff)]);
    if (h) send([3, 0, ...le16(h & 0xffff)]);
    ev.preventDefault();
  },
  { passive: false },
);
const inSession = () => $("session").style.display === "block";
const recentKeys = []; // ?debug: what was sent, to tell "keys not reaching us" from "remote stuck"

// Keys are captured for the whole page, not only the focused canvas: after Alt+Tab Firefox may
// return focus to <body>. Keys typed in the address bar never reach the page, so they stay local.
const onKey = (down) => (ev) => {
  if (!inSession()) return;
  const code = SCANCODES[ev.code];
  if (code === undefined) return;
  if (!held.shouldForward(code, down, ev.repeat, performance.now())) {
    ev.preventDefault();
    return;
  }
  syncModifiers(ev);
  held.key(code, down);
  send([4, ...le16(code), down ? 1 : 0]);
  if (DEBUG) {
    recentKeys.push(`${ev.code}${down ? "↓" : "↑"}`);
    if (recentKeys.length > 5) recentKeys.shift();
  }
  // Also stops Firefox on Windows from focusing its menu bar when Alt is released.
  ev.preventDefault();
};
window.addEventListener("keydown", onKey(true), true);
window.addEventListener("keyup", onKey(false), true);

const held = new HeldInputs();
// The OS swallows key-ups around Alt+Tab, so on every focus change release what we know is held
// plus all modifiers: otherwise the remote keeps Alt down and typing turns into shortcuts.
function resync() {
  if (!inSession()) return;
  const { keys, buttons } = held.releaseAll({ modifiers: true });
  for (const code of keys) send([4, ...le16(code), 0]);
  for (const b of buttons) send([2, b, 0]);
}
window.addEventListener("blur", () => {
  send([7, 0]);
  resync();
});
window.addEventListener("focus", () => {
  send([7, 1]);
  held.noteFocus(performance.now());
  resync();
  if (inSession()) canvas.focus();
});
document.addEventListener("visibilitychange", () => {
  if (document.hidden) resync();
});

function enterFullscreen() {
  if (!document.documentElement.requestFullscreen) return Promise.resolve();
  return document.documentElement.requestFullscreen().catch(() => {});
}

function connect(user, pass) {
  const scheme = location.protocol === "https:" ? "wss://" : "ws://";
  ws = new WebSocket(`${scheme}${location.host}/ws`, "rdpgw.v1");
  ws.binaryType = "arraybuffer";
  ws.onopen = () => {
    ws.send(JSON.stringify({ user, pass, build: BUILD }));
    $("login").style.display = "none";
    $("session").style.display = "block";
    canvas.focus();
  };
  ws.onmessage = onMessage;
  ws.onclose = () => {
    if ($("session").style.display === "block") endSession("Phiên đã kết thúc.");
  };
  ws.onerror = () => showError("Không mở được kết nối tới gateway (phiên Cloudflare Access có thể đã hết hạn — tải lại trang).");
}

$("login").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const user = $("user").value.trim();
  const pass = $("pass").value;
  $("pass").value = "";
  $("connect").disabled = true;
  showError("");
  if ($("fs").checked) await enterFullscreen();
  connect(user, pass);
});

$("fullscreen").addEventListener("click", () => {
  enterFullscreen();
  canvas.focus();
});
$("disconnect").addEventListener("click", () => location.reload());

if (DEBUG) {
  $("stats").style.display = "block";
  let last = { frames: 0, bytes: 0 };
  setInterval(() => {
    $("stats").textContent =
      `${stats.frames - last.frames} fps  ${(((stats.bytes - last.bytes) * 8) / 1e6).toFixed(1)} Mbit/s  ` +
      `queue ${decoder ? decoder.decodeQueueSize : 0}  ` +
      `focus ${document.hasFocus() ? document.activeElement?.id || document.activeElement?.tagName : "outside"}  ` +
      `keys ${recentKeys.join(" ")}`;
    last = { ...stats };
  }, 1000);
}

fetch("/config.json")
  .then((r) => (r.ok ? r.json() : null))
  .then((c) => {
    if (c && c.defaultUser) $("user").value = c.defaultUser;
  })
  .catch(() => {});
$("user").focus();
