"use strict";

const table = document.getElementById("results");

function row(name) {
  const tr = table.insertRow();
  tr.insertCell().textContent = name;
  const cell = tr.insertCell();
  const set = (status, detail) => {
    cell.className = status;
    cell.textContent = detail ? `${status} — ${detail}` : status;
  };
  set("RUN");
  return set;
}

function check(name, fn) {
  const set = row(name);
  Promise.resolve()
    .then(fn)
    .then((detail) => set("PASS", detail))
    .catch((e) => set("FAIL", e && e.message ? e.message : String(e)));
}

function assert(cond, msg) {
  if (!cond) throw new Error(msg);
}

// Smallest module using a v128 instruction; FreeRDP is built with --with-simd.
const SIMD_MODULE = new Uint8Array([
  0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 123, 3, 2, 1, 0, 10, 10, 1, 8, 0, 65, 0, 253, 15, 253, 98, 11,
]);

row("User agent")("PASS", navigator.userAgent);

check("crossOriginIsolated", () => {
  assert(window.crossOriginIsolated === true, "false: COOP/COEP headers missing");
});

check("SharedArrayBuffer", () => {
  assert(typeof SharedArrayBuffer === "function", "not available");
  new SharedArrayBuffer(16);
});

check("WebAssembly SIMD", () => {
  assert(typeof WebAssembly === "object", "WebAssembly disabled");
  assert(WebAssembly.validate(SIMD_MODULE), "SIMD not supported");
});

check("WebCodecs H.264", async () => {
  assert(typeof VideoDecoder === "function", "VideoDecoder missing");
  const r = await VideoDecoder.isConfigSupported({ codec: "avc1.42E01F" });
  assert(r.supported, "avc1.42E01F not supported");
  return "avc1.42E01F";
});

function openSocket() {
  const scheme = location.protocol === "https:" ? "wss://" : "ws://";
  const ws = new WebSocket(scheme + location.host + "/selftest/echo", "binary");
  ws.binaryType = "arraybuffer";
  return new Promise((resolve, reject) => {
    ws.onopen = () => resolve(ws);
    ws.onerror = () => reject(new Error("WebSocket could not connect"));
  });
}

function nextMessage(ws, timeoutMs) {
  return new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error(`no reply within ${timeoutMs} ms`)), timeoutMs);
    ws.onmessage = (ev) => {
      clearTimeout(t);
      resolve(new Uint8Array(ev.data));
    };
    ws.onclose = (ev) => {
      clearTimeout(t);
      reject(new Error(`closed (code ${ev.code})`));
    };
  });
}

async function webSocketChecks() {
  const setEcho = row("WebSocket echo 1 MiB");
  const setRtt = row("RTT (20 × 64 B)");
  const setIdle = row("Giữ kết nối 120 s");
  let ws;
  try {
    ws = await openSocket();
    const total = 1024 * 1024;
    const chunk = 16 * 1024;
    const data = new Uint8Array(total);
    for (let i = 0; i < total; i++) data[i] = (i * 31 + 7) & 0xff;
    const started = performance.now();
    let received = 0;
    let mismatch = false;
    const done = new Promise((resolve, reject) => {
      ws.onmessage = (ev) => {
        const got = new Uint8Array(ev.data);
        for (let i = 0; i < got.length; i++) {
          if (got[i] !== data[received + i]) mismatch = true;
        }
        received += got.length;
        if (received >= total) resolve();
      };
      ws.onclose = (ev) => reject(new Error(`closed (code ${ev.code})`));
      setTimeout(() => reject(new Error(`only ${received} bytes echoed in 30 s`)), 30000);
    });
    for (let off = 0; off < total; off += chunk) ws.send(data.subarray(off, off + chunk));
    await done;
    assert(!mismatch, "echoed bytes differ");
    const secs = (performance.now() - started) / 1000;
    setEcho("PASS", `${((total * 2 * 8) / secs / 1e6).toFixed(1)} Mbit/s round trip`);
  } catch (e) {
    setEcho("FAIL", e.message);
    setRtt("FAIL", "skipped");
    setIdle("FAIL", "skipped");
    return;
  }

  try {
    const times = [];
    for (let i = 0; i < 20; i++) {
      const t0 = performance.now();
      ws.send(new Uint8Array(64));
      await nextMessage(ws, 5000);
      times.push(performance.now() - t0);
    }
    times.sort((a, b) => a - b);
    setRtt("PASS", `median ${times[10].toFixed(0)} ms, max ${times[19].toFixed(0)} ms`);
  } catch (e) {
    setRtt("FAIL", e.message);
  }

  try {
    for (let s = 10; s <= 120; s += 10) {
      await new Promise((r) => setTimeout(r, 10000));
      ws.send(new Uint8Array([s]));
      await nextMessage(ws, 5000);
      setIdle("RUN", `${s} s`);
    }
    setIdle("PASS", "connection stayed open");
    ws.close();
  } catch (e) {
    setIdle("FAIL", e.message);
  }
}

webSocketChecks();
