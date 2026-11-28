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

// One 64x64 baseline keyframe (Annex B, generated with ffmpeg/libx264). FreeRDP copies decoded
// frames only as I420 or NV12, so the frame format matters as much as decoding itself.
const H264_KEYFRAME = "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";

function decodeOnce(hardwareAcceleration) {
  const data = Uint8Array.from(atob(H264_KEYFRAME), (c) => c.charCodeAt(0));
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("no frame within 3 s")), 3000);
    const dec = new VideoDecoder({
      output: (frame) => {
        clearTimeout(timer);
        const format = frame.format;
        frame.close();
        dec.close();
        resolve(format);
      },
      error: (e) => {
        clearTimeout(timer);
        reject(e);
      },
    });
    dec.configure({ codec: "avc1.42c01f", optimizeForLatency: true, hardwareAcceleration });
    dec.decode(new EncodedVideoChunk({ type: "key", timestamp: 0, data }));
    dec.flush().catch(() => {});
  });
}

for (const mode of ["no-preference", "prefer-software", "prefer-hardware"]) {
  check(`H.264 decode (${mode})`, async () => {
    assert(typeof VideoDecoder === "function", "VideoDecoder missing");
    const format = await decodeOnce(mode);
    assert(format === "I420" || format === "NV12", `frame.format = ${format} (FreeRDP needs I420/NV12)`);
    return `frame.format = ${format}`;
  });
}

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
