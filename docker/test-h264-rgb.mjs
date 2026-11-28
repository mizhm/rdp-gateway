// Runs the patched h264_wc_copy on fake BGRX frames and checks the I420 output.
import { readFileSync } from "node:fs";
import assert from "node:assert/strict";

const src = readFileSync(process.argv[2], "utf8");
globalThis.HEAPU8 = new Uint8Array(1 << 16);
globalThis.addToLibrary = () => {};
globalThis.UTF8ToString = () => "";
const h264_wc_copy = new Function(src + "\nreturn h264_wc_copy;")();

function bgrxFrame(w, h, pixel) {
  const stride = w * 4 + 8; // padded rows like real frames
  const buf = new Uint8Array(stride * h + 16);
  for (let r = 0; r < h; r++)
    for (let x = 0; x < w; x++) {
      const [R, G, B] = pixel(x, r);
      const s = 16 + r * stride + 4 * x;
      buf[s] = B; buf[s + 1] = G; buf[s + 2] = R; buf[s + 3] = 255;
    }
  return {
    format: "BGRX",
    visibleRect: { width: w, height: h },
    allocationSize: () => buf.length,
    copyTo: (dst) => { dst.set(buf); return Promise.resolve([{ offset: 16, stride }]); },
  };
}

async function convert(w, h, pixel) {
  HEAPU8.fill(0);
  const t = { y: 0, u: 4096, v: 8192, ys: 64, cs: 32 };
  const rc = await h264_wc_copy(bgrxFrame(w, h, pixel), t);
  assert.equal(rc, 1);
  return { Y: (x, r) => HEAPU8[t.y + r * t.ys + x], U: (x, r) => HEAPU8[t.u + r * t.cs + x], V: (x, r) => HEAPU8[t.v + r * t.cs + x] };
}

// Inverse used by FreeRDP 3.33.1 (prim_internal.h): R = Y + 403/256 V', B = Y + 475/256 U', G = Y - 48/256 U' - 120/256 V'
function back(Y, U, V) {
  const c = (n) => Math.max(0, Math.min(255, Math.round(n)));
  const u = U - 128, v = V - 128;
  return [c(Y + (403 * v) / 256), c(Y - (48 * u + 120 * v) / 256), c(Y + (475 * u) / 256)];
}

for (const [name, rgb] of [["gray", [128, 128, 128]], ["white", [255, 255, 255]], ["black", [0, 0, 0]], ["red", [200, 30, 40]], ["teal", [20, 160, 150]]]) {
  const o = await convert(4, 4, () => rgb);
  const got = back(o.Y(1, 1), o.U(0, 0), o.V(0, 0));
  for (let i = 0; i < 3; i++) assert.ok(Math.abs(got[i] - rgb[i]) <= 2, `${name}: ${rgb} -> ${got}`);
  console.log(`${name}: ${rgb} -> Y${o.Y(1, 1)} U${o.U(0, 0)} V${o.V(0, 0)} -> ${got}`);
}

// Odd size: last chroma sample covers a single column/row, must not read out of bounds.
const odd = await convert(5, 3, (x) => (x < 4 ? [0, 0, 0] : [255, 255, 255]));
assert.equal(odd.Y(4, 2), 255);
assert.equal(odd.U(2, 1), 128);
console.log("odd size ok");

// Unsupported formats still report -4.
const bad = bgrxFrame(2, 2, () => [0, 0, 0]);
bad.format = "I422";
assert.equal(await h264_wc_copy(bad, { y: 0, u: 0, v: 0, ys: 2, cs: 1 }), -4);
console.log("all ok");

// Runs on the browser main thread once per frame: a 1080p frame must convert well within a frame
// budget (an allocating inner loop took ~250 ms in Firefox).
{
  const w = 1920, h = 1080;
  globalThis.HEAPU8 = new Uint8Array(w * h * 2 + 64);
  const frame = bgrxFrame(w, h, (x, r) => [x & 255, r & 255, (x ^ r) & 255]);
  const t = { y: 0, u: w * h, v: w * h + (w * h) / 4, ys: w, cs: w / 2 };
  for (let i = 0; i < 3; i++) await h264_wc_copy(frame, t);
  const n = 5, t0 = performance.now();
  for (let i = 0; i < n; i++) await h264_wc_copy(frame, t);
  const ms = (performance.now() - t0) / n;
  console.log(`1080p BGRX -> I420: ${ms.toFixed(1)} ms`);
  assert.ok(ms < 80, `1080p conversion too slow: ${ms.toFixed(1)} ms`);
}
