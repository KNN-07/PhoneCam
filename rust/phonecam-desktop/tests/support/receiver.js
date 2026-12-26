import { readFileSync } from "node:fs";
import { expect } from "@playwright/test";

// Real JPEGs, so tests exercise the browser's decoder.
export const PREVIEW_FRAMES = [1, 2].map((frame) => readFileSync(
  new URL(`../fixtures/preview-frame-${frame}.jpg`, import.meta.url)
).toString("base64"));

// Rendered by the same qrcode crate and settings as the receiver, for PAIRING_URI.
export const PAIRING_URI = "phonecam://192.168.1.24:7878?name=PhoneCam Desktop";
const pairingQr = readFileSync(new URL("../fixtures/pairing-qr.svg", import.meta.url), "utf8");

export const h264_720p30 = { codec: "h264", width: 1280, height: 720, fps: 30 };
export const h264_1080p30 = { codec: "h264", width: 1920, height: 1080, fps: 30 };
export const h264_4k60 = { codec: "h264", width: 3840, height: 2160, fps: 60 };
export const hevc_4k60 = { codec: "hevc", width: 3840, height: 2160, fps: 60 };

export const idle = (state = "listening", extra = {}) => ({
  connected: false,
  state,
  last_error: null,
  supported_profiles: [],
  active_profile: null,
  output_format: null,
  output_error: null,
  listen_port: state === "listening" ? 7878 : null,
  usb: false,
  usb_mode: null,
  ...extra
});

export const usbStatus = (mode, status = idle()) => ({
  ...status,
  usb: true,
  usb_mode: mode,
  listen_port: mode === "adb" ? 7878 : null
});

export const connected = (
  profiles = [h264_720p30, h264_4k60, hevc_4k60],
  active = h264_720p30
) => ({
  connected: true,
  state: "connected",
  last_error: null,
  supported_profiles: profiles,
  active_profile: active,
  output_format: { width: active.width, height: active.height, fps: active.fps, pixel_format: "nv12" },
  output_error: null,
  listen_port: 7878,
  usb: false,
  usb_mode: null
});

/** Replaces the Tauri bridge with an in-page receiver. Call before page.goto. */
export async function installReceiver(page, status = idle(), frame = PREVIEW_FRAMES[0]) {
  await page.addInitScript(({ status, qr, uri, frame }) => {
    const receiver = {
      calls: [],
      status,
      failures: {},
      delays: {},
      qr,
      uris: [uri],
      frame
    };
    window.__receiver = receiver;

    const offline = (state, extra = {}) => ({
      connected: false,
      state,
      last_error: null,
      supported_profiles: [],
      active_profile: null,
      output_format: null,
      output_error: receiver.status.output_error,
      listen_port: null,
      usb: false,
      usb_mode: null,
      ...extra
    });
    const commands = {
      get_status: () => structuredClone(receiver.status),
      generate_qr_code: () => receiver.qr,
      get_qr_connection_uris: () => [...receiver.uris],
      connect: ({ ip, port }) => {
        const mode = { usb: "android", ios: "ios", adb: "adb" }[ip.split(":")[0]] ?? null;
        receiver.status = offline("listening", {
          usb: mode !== null,
          usb_mode: mode,
          listen_port: mode === null || mode === "adb" ? port : null
        });
      },
      // The frame stands in for a live source; an empty string means no new frame.
      get_preview_frame: () => Uint8Array.from(atob(receiver.frame), (c) => c.charCodeAt(0)).buffer,
      disconnect: () => { receiver.status = offline("disconnected"); },
      switch_camera: () => null,
      configure_stream: ({ width, height, fps, codec }) => {
        const order = codec === "auto" ? ["hevc", "h264"] : [codec];
        const applied = order
          .map((name) => receiver.status.supported_profiles.find((profile) =>
            profile.codec === name && profile.width === width &&
            profile.height === height && profile.fps === fps))
          .find(Boolean);
        if (!applied) throw "failed to configure phone stream: unsupported";
        receiver.status.active_profile = applied;
        if (!receiver.status.output_error) receiver.status.output_format = { width, height, fps, pixel_format: "nv12" };
        return applied;
      }
    };
    window.__TAURI__ = {
      core: {
        invoke: async (command, args = {}) => {
          receiver.calls.push({ command, args });
          const failure = receiver.failures[command];
          if (receiver.delays[command]) {
            await new Promise((resolve) => setTimeout(resolve, receiver.delays[command]));
          }
          // Tauri rejects with the command's error string, not an Error.
          if (failure) throw failure;
          return commands[command](args);
        }
      }
    };
  }, { status, qr: pairingQr, uri: PAIRING_URI, frame });
}

export const setReceiver = (page, changes) =>
  page.evaluate((next) => Object.assign(window.__receiver, next), changes);

export const calls = (page, command) =>
  page.evaluate((name) => window.__receiver.calls
    .filter((call) => call.command === name)
    .map((call) => call.args), command);

export const expectStatus = (page, text) =>
  expect(page.locator("#status-indicator .status-text")).toHaveText(text);

export async function connectPhone(page, status = connected()) {
  await setReceiver(page, { status });
  await expectStatus(page, "Connected");
}
