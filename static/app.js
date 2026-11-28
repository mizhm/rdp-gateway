"use strict";

const $ = (id) => document.getElementById(id);
const form = $("login");
const message = $("message");
const connectBtn = $("connect");
let config = null;

function showError(text) {
  message.textContent = text;
}

async function loadConfig() {
  let res;
  try {
    res = await fetch("/config.json", { credentials: "same-origin" });
  } catch {
    return showError("Không kết nối được tới gateway.");
  }
  if (res.status === 401 || res.status === 403) {
    return showError("Phiên Cloudflare Access đã hết hạn. Hãy tải lại trang để đăng nhập lại.");
  }
  if (!res.ok) return showError(`Gateway lỗi (HTTP ${res.status}).`);
  config = await res.json();
  if (!config.certFingerprint) {
    // Never fall back to /cert:ignore: that would make the inner TLS meaningless.
    return showError("Gateway chưa cấu hình fingerprint chứng chỉ KRDP, không thể kết nối an toàn.");
  }
  connectBtn.disabled = false;
  $("user").focus();
}

// KRDP scales the desktop to the size the client asks for, so asking for exactly the canvas
// size in device pixels means one server-side scale and a 1:1 canvas (sharp text).
function sessionSize() {
  const scale = window.devicePixelRatio || 1;
  return [Math.round(window.innerWidth * scale), Math.round(window.innerHeight * scale)];
}

function rdpArgs(user, pass) {
  const [w, h] = sessionSize();
  return [
    // The host is only a label: the gateway always connects to its configured RDP_TARGET.
    "/v:rdp:3389",
    `/u:${user}`,
    `/p:${pass}`,
    // deny: a mismatch aborts instead of offering an "accept anyway" dialog that would defeat pinning.
    `/cert:deny,fingerprint:sha256:${config.certFingerprint}`,
    "/gfx:AVC420",
    // No /dynamic-resolution: it left the canvas smaller than its CSS box, so the browser
    // upscaled an already downscaled picture.
    `/size:${w}x${h}`,
    "+clipboard",
    "/sound",
  ];
}

function startSession(user, pass) {
  const errors = [];
  const scheme = location.protocol === "https:" ? "wss://" : "ws://";
  const canvas = $("canvas");

  window.Module = {
    canvas,
    websocket: { url: scheme + location.host + config.wsPath, subprotocol: "binary" },
    print: (t) => console.log(t),
    printErr: (t) => {
      console.warn(t);
      errors.push(t);
      if (errors.length > 50) errors.shift();
    },
    onRuntimeInitialized() {
      form.style.display = "none";
      $("session").style.display = "block";
      canvas.focus();
      window.Module.callMain(rdpArgs(user, pass));
      pass = null;
    },
    onExit(code) {
      $("session").style.display = "none";
      form.style.display = "block";
      connectBtn.disabled = true;
      const detail = errors.filter((e) => /ERRCONNECT|ERRINFO|failed/i.test(e)).slice(-3).join("\n");
      // EXIT_RUNTIME=1: the wasm runtime cannot be restarted, so reconnecting needs a reload.
      const tlsFailed = errors.some((e) => e.includes("ERRCONNECT_TLS_CONNECT_FAILED"));
      const headline = tlsFailed
        ? "Chứng chỉ KRDP không khớp fingerprint đã ghim: đã huỷ kết nối."
        : detail
          ? "Kết nối thất bại hoặc bị server ngắt (sai mật khẩu?)."
          : code === 0
            ? "Đã ngắt kết nối."
            : `Kết nối kết thúc (mã ${code}).`;
      showError(
        headline +
          (detail ? `\n${detail}` : "") +
          "\nTải lại trang để kết nối lại.",
      );
    },
  };

  const script = document.createElement("script");
  script.src = "sdl-freerdp.js";
  script.onerror = () => showError("Không tải được sdl-freerdp.js.");
  document.body.appendChild(script);
}

// Resolves once the page is fullscreen (or after a short wait if the browser refuses), so the
// session size is taken from the final viewport.
function enterFullscreen() {
  if (!document.documentElement.requestFullscreen) return Promise.resolve();
  return new Promise((resolve) => {
    const done = () => {
      document.removeEventListener("fullscreenchange", done);
      clearTimeout(timer);
      requestAnimationFrame(() => resolve());
    };
    const timer = setTimeout(done, 1000);
    document.addEventListener("fullscreenchange", done);
    document.documentElement.requestFullscreen().catch(done);
  });
}

form.addEventListener("submit", async (ev) => {
  ev.preventDefault();
  if (!config) return;
  const user = $("user").value.trim();
  const passInput = $("pass");
  const pass = passInput.value;
  passInput.value = "";
  connectBtn.disabled = true;
  showError("");
  if ($("fs").checked) await enterFullscreen();
  startSession(user, pass);
});

$("fullscreen").addEventListener("click", () => {
  document.documentElement.requestFullscreen?.();
  $("canvas").focus();
});

$("disconnect").addEventListener("click", () => location.reload());

loadConfig();
