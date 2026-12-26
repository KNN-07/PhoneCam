import { version } from "../package.json";
import { createPreview } from "./preview.js";
import {
  availableOptions,
  codecName,
  fitSelection,
  loadSelection,
  resolutionName,
  resolveProfile,
  sameProfile,
  saveSelection,
  selectionFromProfile,
  streamArguments
} from "./stream-profiles.js";

const POLL_MS = 1000;
const FAST_POLL_MS = 250;
const START_GRACE_MS = 5000;
const DEFAULT_PORT = 7878;
const PREVIEW_KEY = "phonecam_preview";

const MODES = {
  wifi: { label: "Wi-Fi", target: "wifi", usesPort: true },
  android: {
    label: "Android USB",
    target: "usb",
    title: "Connect your Android phone",
    steps: [
      "Unlock the phone and select File Transfer or PTP if prompted.",
      "In PhoneCam on the phone, tap Connect via USB.",
      "Allow USB access when Android asks."
    ]
  },
  ios: {
    label: "iPhone USB",
    target: "ios",
    title: "Connect your iPhone",
    detail: "This keeps trying for up to 30 seconds.",
    steps: [
      "Plug the iPhone into this computer and unlock it.",
      "If it asks, tap Trust and enter the passcode.",
      "In PhoneCam on the iPhone, tap Connect via USB."
    ]
  },
  adb: {
    label: "Android ADB",
    target: "adb",
    usesPort: true,
    title: "Connect over Android ADB",
    steps: [
      "Plug in the phone with USB debugging turned on.",
      "Allow debugging from this computer, then tap Connect via USB on the phone.",
      "Choose Use Android ADB when the phone offers it."
    ]
  }
};

const PREVIEW_MESSAGES = {
  waiting: "Waiting for the first frame…",
  live: "",
  stalled: "No new frames from the phone.",
  unavailable: "Preview isn't available right now."
};

const invoke = (command, args) => window.__TAURI__.core.invoke(command, args);
const el = (id) => document.getElementById(id);
const ui = {
  statusText: document.querySelector("#status-indicator .status-text"),
  stageTitle: el("stage-title"),
  stageDetail: el("stage-detail"),
  receiverError: el("receiver-error"),
  receiverTarget: el("receiver-target"),
  receiverBtn: el("receiver-btn"),
  viewfinder: document.querySelector(".viewfinder"),
  viewMark: el("view-mark"),
  previewImage: el("preview-image"),
  previewMessage: el("preview-message"),
  previewBtn: el("preview-btn"),
  outputBtn: el("output-btn"),
  outputProblem: el("output-problem"),
  outputSummary: el("output-summary"),
  outputError: el("output-error"),
  viewQr: el("view-qr"),
  viewUsb: el("view-usb"),
  activeProfile: el("active-profile"),
  qrImage: el("qr-code-image"),
  pairingDetails: el("pairing-details"),
  qrAddress: el("qr-code-address"),
  otherAddresses: el("other-addresses"),
  addressList: el("qr-code-address-list"),
  refreshQrBtn: el("refresh-qr-btn"),
  streamForm: el("stream-form"),
  streamHint: el("stream-hint"),
  streamError: el("stream-error"),
  cameraBackBtn: el("camera-back-btn"),
  cameraFrontBtn: el("camera-front-btn"),
  cameraHint: el("camera-hint"),
  cameraError: el("camera-error"),
  usbSteps: el("usb-steps"),
  connectionForm: el("connection-form"),
  connectionAdvanced: el("connection-advanced"),
  portInput: el("port-input"),
  deviceInput: el("device-input"),
  modeBtns: {
    wifi: el("wifi-btn"),
    android: el("android-btn"),
    ios: el("ios-btn"),
    adb: el("adb-btn")
  },
  connectionHint: el("connection-hint"),
  connectionError: el("connection-error")
};

const state = {
  status: null,
  statusFailures: 0,
  revision: 0,
  connectionId: 0,
  startingUntil: performance.now() + START_GRACE_MS,
  receiverBusy: null,
  receiver: { mode: "wifi", port: DEFAULT_PORT, device: "" },
  dropped: false,
  receiverError: "",
  connectionError: "",
  portInvalid: false,
  streamApplying: false,
  streamApplyAgain: false,
  codecPreference: null,
  streamNote: "",
  streamError: "",
  camera: null,
  cameraBusy: false,
  cameraError: "",
  previewShown: loadPreviewShown(),
  outputOpen: false,
  qr: emptyQr()
};
const preview = createPreview({
  image: ui.previewImage,
  fetchFrame: () => invoke("get_preview_frame"),
  onChange: render,
  // Missing frames are the first sign that the phone has gone, so check without waiting a second.
  onGap: () => schedulePoll(0)
});
let pollTimer = null;
let polling = false;
let qrRequest = 0;

function emptyQr() {
  return { src: "", addresses: [], error: "", loading: false };
}

function loadPreviewShown() {
  try {
    return localStorage.getItem(PREVIEW_KEY) !== "hidden";
  } catch {
    return true;
  }
}

function togglePreview() {
  state.previewShown = !state.previewShown;
  try {
    localStorage.setItem(PREVIEW_KEY, state.previewShown ? "shown" : "hidden");
  } catch (error) {
    console.warn("Could not save the preview choice:", error);
  }
  render();
}

function parsePort(value) {
  const text = value.trim();
  const port = Number(text);
  return /^\d{1,5}$/.test(text) && port >= 1 && port <= 65535 ? port : null;
}

function describeError(error) {
  const text = typeof error === "string" ? error : error?.message;
  return text || "Unknown error";
}

function phase() {
  if (state.statusFailures >= 3) return "unavailable";
  if (!state.status) return "checking";
  if (state.status.connected) return "connected";
  if (state.status.state === "listening") return "waiting";
  if (state.status.state === "error") return "error";
  if (state.receiverBusy === "starting" || performance.now() < state.startingUntil) return "starting";
  return "stopped";
}

function setText(node, text) {
  if (node.textContent !== text) node.textContent = text;
}

function setError(node, text) {
  node.hidden = !text;
  setText(node, text);
}

/* Stream controls */

function readSelection() {
  const data = new FormData(ui.streamForm);
  return { resolution: data.get("resolution"), fps: data.get("fps"), codec: data.get("codec") };
}

function writeSelection(selection) {
  // Enable everything first: FormData leaves out checked radios that are disabled.
  for (const input of ui.streamForm.querySelectorAll("input")) {
    input.disabled = false;
    input.checked = selection[input.name] === input.value;
  }
}

function renderStreamOptions() {
  const profiles = state.status?.connected ? state.status.supported_profiles ?? [] : [];
  const inputs = [...ui.streamForm.querySelectorAll("input")];
  for (const input of inputs) input.disabled = false;
  if (profiles.length === 0) return;
  const available = availableOptions(profiles, readSelection());
  for (const input of inputs) {
    input.disabled = !available[input.name].has(input.value) && !input.checked;
  }
}

function followActiveProfile(codec) {
  const active = state.status?.active_profile;
  if (!active) return;
  state.codecPreference = codec === "auto" ? "auto" : active.codec;
  writeSelection(selectionFromProfile(active, state.codecPreference));
}

async function applySelection({ remember }) {
  if (state.streamApplying) {
    state.streamApplyAgain = true;
    render();
    return;
  }
  const connectionId = state.connectionId;
  const stillConnected = () => state.status?.connected && state.connectionId === connectionId;
  let requested;
  let failure = null;
  state.streamApplying = true;
  state.streamError = "";
  render();

  do {
    state.streamApplyAgain = false;
    failure = null;
    requested = readSelection();
    try {
      const applied = await invoke("configure_stream", streamArguments(requested));
      if (stillConnected()) state.status = { ...state.status, active_profile: applied };
    } catch (error) {
      failure = describeError(error);
    }
  } while (state.streamApplyAgain && stillConnected());

  state.streamApplying = false;
  state.streamApplyAgain = false;
  state.revision += 1;

  if (stillConnected()) {
    if (failure) {
      state.streamNote = "";
      state.streamError = `The stream didn't change. ${failure}`;
      followActiveProfile(remember ? state.codecPreference : null);
    } else {
      const applied = state.status.active_profile;
      if (requested.codec !== "auto" && applied.codec !== requested.codec) {
        state.streamNote = `The phone used ${codecName(applied.codec)} instead of ${codecName(requested.codec)}.`;
      }
      followActiveProfile(requested.codec);
      if (remember) saveSelection(readSelection());
    }
  } else if (state.status?.connected) {
    adoptConnection();
  }
  render();
}

function handleStreamChange() {
  state.streamNote = "";
  state.streamError = "";
  if (!state.status?.connected) {
    saveSelection(readSelection());
    render();
    return;
  }
  const profiles = state.status.supported_profiles ?? [];
  if (profiles.length > 0) {
    const fitted = fitSelection(profiles, readSelection());
    writeSelection(fitted.selection);
    state.streamNote = fitted.note;
  }
  applySelection({ remember: true });
}

function adoptConnection() {
  const saved = loadSelection();
  const { supported_profiles: profiles = [], active_profile: active } = state.status;
  state.streamNote = "";
  state.streamError = "";
  writeSelection(saved);
  state.codecPreference = saved.codec;
  if (profiles.length === 0) return;

  const target = resolveProfile(profiles, saved);
  if (!target) {
    followActiveProfile(null);
    state.streamNote =
      `Your saved ${resolutionName(saved.resolution)} at ${saved.fps} fps in ${codecName(saved.codec)} ` +
      "isn't available here, so this shows the phone's current stream.";
  } else if (!sameProfile(target, active)) {
    applySelection({ remember: false });
  }
}

/* Camera */

async function switchCamera(front) {
  if (!state.status?.connected || state.cameraBusy) return;
  const connectionId = state.connectionId;
  state.cameraBusy = true;
  state.cameraError = "";
  render();
  try {
    await invoke("switch_camera", { front });
    if (connectionId === state.connectionId) state.camera = front ? "front" : "back";
  } catch (error) {
    if (connectionId === state.connectionId && state.status?.connected) {
      state.cameraError = `The camera didn't switch. ${describeError(error)}`;
    }
  }
  state.cameraBusy = false;
  render();
}

/* Receiver */

async function startReceiver(receiver) {
  if (state.receiverBusy || state.status?.connected) return;
  state.receiverBusy = "starting";
  state.connectionError = "";
  state.receiverError = "";
  state.dropped = false;
  render();
  try {
    const { target } = MODES[receiver.mode];
    const ip = receiver.device ? `${target}:${receiver.device}` : target;
    await invoke("connect", { ip, port: receiver.port });
    state.receiver = receiver;
    state.startingUntil = performance.now() + START_GRACE_MS;
  } catch (error) {
    state.connectionError = `Couldn't start ${MODES[receiver.mode].label}. ${describeError(error)}`;
    state.startingUntil = 0;
  }
  finishReceiverAction();
}

async function stopReceiver() {
  if (state.receiverBusy) return;
  state.receiverBusy = "stopping";
  state.receiverError = "";
  render();
  try {
    await invoke("disconnect");
    state.dropped = false;
  } catch (error) {
    state.receiverError = `Couldn't stop the receiver. ${describeError(error)}`;
  }
  state.startingUntil = 0;
  finishReceiverAction();
}

function finishReceiverAction() {
  // The receiver was torn down, so the last status and QR code no longer describe it.
  state.revision += 1;
  state.receiverBusy = null;
  resetQr();
  if (state.status && !state.receiverError) {
    acceptStatus({ connected: false, state: "disconnected", supported_profiles: [], active_profile: null }, true);
  }
  render();
  schedulePoll(0);
}

function requestReceiver(mode) {
  const port = MODES[mode].usesPort ? parsePort(ui.portInput.value) : DEFAULT_PORT;
  state.portInvalid = port === null;
  if (port === null) {
    state.connectionError = "Enter a port from 1 to 65535.";
    render();
    ui.connectionAdvanced.open = true;
    ui.portInput.focus();
    return;
  }
  startReceiver({ mode, port, device: mode === "wifi" ? "" : ui.deviceInput.value.trim() });
}

/* Pairing code */

function resetQr() {
  qrRequest += 1;
  state.qr = emptyQr();
}

function addressFromUri(uri) {
  return uri.replace(/^phonecam:\/\//, "").split("?")[0];
}

async function loadQr() {
  const request = ++qrRequest;
  state.qr = { ...state.qr, error: "", loading: true };
  render();
  let next;
  try {
    const [svg, uris] = await Promise.all([
      invoke("generate_qr_code"),
      invoke("get_qr_connection_uris")
    ]);
    next = {
      src: `data:image/svg+xml,${encodeURIComponent(svg)}`,
      addresses: uris.map(addressFromUri),
      error: "",
      loading: false
    };
  } catch (error) {
    next = { ...emptyQr(), error: describeError(error) };
  }
  if (request !== qrRequest) return;
  state.qr = next;
  render();
}

/* Status */

function acceptStatus(status, expected = false) {
  const previous = state.status;
  state.status = status;
  state.statusFailures = 0;
  followReceiver(status);

  if (status.connected && !previous?.connected) {
    state.connectionId += 1;
    state.dropped = false;
    state.camera = null;
    state.cameraError = "";
    state.connectionError = "";
    state.receiverError = "";
    state.portInvalid = false;
    if (!state.streamApplying) adoptConnection();
  } else if (!status.connected && previous?.connected) {
    state.dropped = !expected;
    state.startingUntil = 0;
    state.camera = null;
    state.cameraError = "";
    state.streamNote = "";
    state.streamError = "";
    writeSelection(loadSelection());
  } else if (
    status.connected && !state.streamApplying &&
    !sameProfile(previous.active_profile, status.active_profile)
  ) {
    followActiveProfile(state.codecPreference);
  }

  if (phase() === "waiting") {
    state.dropped = false;
    const { src, error, loading } = state.qr;
    if (state.receiver.mode === "wifi" && !src && !error && !loading) loadQr();
  } else if (state.qr.src || state.qr.error || state.qr.loading) {
    resetQr();
  }
}

function followReceiver({ listen_port: listenPort, usb_mode: usbMode }) {
  // Android and iPhone USB report a mode without a port; an idle receiver reports neither.
  if (!usbMode && !listenPort) return;
  const mode = usbMode ?? "wifi";
  const port = listenPort ?? DEFAULT_PORT;
  const current = state.receiver;
  if (current.port === port && current.mode === mode) return;
  if (listenPort && ui.portInput.value === String(current.port)) ui.portInput.value = String(port);
  state.receiver = { mode, port, device: current.mode === mode ? current.device : "" };
  resetQr();
}

async function pollStatus() {
  if (polling) return;
  polling = true;
  const revision = state.revision;
  try {
    const status = await invoke("get_status");
    if (revision === state.revision && !state.receiverBusy) {
      const active = state.streamApplying && status.connected && state.status.connected
        ? state.status.active_profile
        : status.active_profile;
      acceptStatus({ ...status, active_profile: active });
    }
  } catch (error) {
    state.statusFailures += 1;
    if (state.statusFailures === 1) console.error("Failed to read receiver status:", error);
  }
  polling = false;
  render();
  const settling = ["checking", "starting"].includes(phase());
  schedulePoll(revision !== state.revision ? 0 : settling ? FAST_POLL_MS : POLL_MS);
}

function schedulePoll(delay) {
  clearTimeout(pollTimer);
  pollTimer = setTimeout(pollStatus, delay);
}

/* Rendering */

function stageCopy(current) {
  const mode = MODES[state.receiver.mode];
  const usb = state.receiver.mode !== "wifi";
  switch (current) {
    case "checking":
      return ["Checking receiver", "Checking receiver", "Asking the PhoneCam service for its status."];
    case "starting":
      return ["Starting", "Starting receiver", "This usually takes a moment."];
    case "waiting":
      if (usb) {
        return ["Waiting for phone", mode.title, mode.detail ?? ""];
      }
      if (state.qr.error) {
        return ["Waiting for phone", "Pick this computer on your phone", `The pairing code couldn't be made. ${state.qr.error}`];
      }
      return ["Waiting for phone", "Scan to pair", "Open PhoneCam on your phone and scan this code, or pick this computer from its list. Both need to be on the same network."];
    case "connected":
      return ["Connected", "Phone connected", state.status.output_error
        ? "Other apps can't use the video until camera output is set up."
        : "Choose PhoneCam as the camera in your video app."];
    case "error":
      return ["Receiver error", state.dropped ? "The stream stopped" : usb ? "Couldn't connect over USB" : "The receiver couldn't start", "Fix the problem below, then try again."];
    case "unavailable":
      return ["Not responding", "PhoneCam isn't responding", "Still retrying. If this doesn't clear, quit PhoneCam and open it again."];
    default:
      return state.dropped
        ? ["Receiver off", "Phone disconnected", usb
          ? state.receiver.mode === "android"
            ? "Reconnect the cable and start Android USB, then tap Connect via USB on the phone again."
            : "Start the receiver, then tap Connect via USB on the phone again."
          : "Start the receiver so the phone can connect again."]
        : ["Receiver off", "Receiver is off", "Phones can't connect to this computer until you start it."];
  }
}

function receiverAction(current) {
  if (state.receiverBusy === "starting" || current === "starting") return ["Starting…", false];
  if (state.receiverBusy === "stopping") return ["Stopping…", false];
  if (current === "connected") return ["Disconnect phone", true];
  if (current === "waiting") return [state.receiver.mode === "wifi" ? "Stop receiver" : "Cancel", true];
  if (current === "error") return ["Try again", true];
  return ["Start receiver", current === "stopped"];
}

function receiverTarget(current) {
  const { label, usesPort } = MODES[state.receiver.mode];
  const via = usesPort ? `${label}, port ${state.receiver.port}` : label;
  if (current === "waiting") return `Listening on ${via}`;
  if (current === "connected") {
    const output = state.status.output_format;
    return output
      ? `Camera output ${output.width}×${output.height}, ${output.fps} fps, ${String(output.pixel_format).toUpperCase()}`
      : `Connected on ${via}`;
  }
  if (current === "stopped" || current === "error") return `Starts on ${via}`;
  return "";
}

function renderPreview(current) {
  const active = current === "connected" && state.receiverBusy !== "stopping";
  const shown = active && state.previewShown;
  preview.setRunning(shown && document.visibilityState === "visible");
  const live = shown && preview.phase === "live";

  const { width = 16, height = 9 } = state.status?.active_profile ?? {};
  ui.viewfinder.classList.toggle("viewfinder-preview", shown);
  ui.viewfinder.style.setProperty("--ratio", String(width / height));
  ui.previewImage.hidden = !live;
  setText(ui.previewMessage, shown ? PREVIEW_MESSAGES[preview.phase] : "");
  ui.previewBtn.hidden = !active;
  setText(ui.previewBtn, state.previewShown ? "Hide preview" : "Show preview");
  return live;
}

function renderOutput(current) {
  const problem = ["waiting", "connected"].includes(current) ? state.status.output_error : null;
  if (!problem) state.outputOpen = false;
  ui.outputBtn.hidden = !problem;
  ui.outputBtn.setAttribute("aria-expanded", String(state.outputOpen));
  ui.outputProblem.hidden = !state.outputOpen;
  // Once connected, the stage copy already says this.
  ui.outputSummary.hidden = current === "connected";
  setText(ui.outputError, problem ?? "");
}

function renderStage(current) {
  const [status, title, detail] = stageCopy(current);
  const wifiWaiting = current === "waiting" && state.receiver.mode === "wifi";
  const showQr = wifiWaiting && Boolean(state.qr.src);
  const showUsb = current === "waiting" && !wifiWaiting;
  const active = current === "connected" ? state.status.active_profile : null;

  setText(ui.statusText, status);
  setText(ui.stageTitle, title);
  setText(ui.stageDetail, detail);
  ui.stageDetail.hidden = !detail;
  setError(ui.receiverError, state.receiverError || (current === "error" ? state.status.last_error || "No details were reported." : ""));

  ui.viewQr.hidden = !showQr;
  ui.viewUsb.hidden = !showUsb;
  ui.usbSteps.hidden = !showUsb;
  if (showUsb && ui.usbSteps.dataset.mode !== state.receiver.mode) {
    ui.usbSteps.dataset.mode = state.receiver.mode;
    ui.usbSteps.replaceChildren(...MODES[state.receiver.mode].steps.map((step) => {
      const item = document.createElement("li");
      item.textContent = step;
      return item;
    }));
  }
  const live = renderPreview(current);
  renderOutput(current);
  ui.viewMark.hidden = showQr || showUsb || live;
  ui.activeProfile.hidden = !active;
  setText(ui.activeProfile, active
    ? `${active.width}×${active.height} · ${active.fps} fps · ${codecName(active.codec)}`
    : "");

  const [primary, ...others] = state.qr.addresses;
  if (showQr && ui.qrImage.getAttribute("src") !== state.qr.src) {
    ui.qrImage.src = state.qr.src;
    ui.qrImage.alt = `Pairing QR code for ${primary}`;
  }
  ui.pairingDetails.hidden = !showQr || !primary;
  setText(ui.qrAddress, primary ?? "");
  ui.otherAddresses.hidden = others.length === 0;
  if (ui.addressList.dataset.addresses !== others.join(" ")) {
    ui.addressList.dataset.addresses = others.join(" ");
    ui.addressList.replaceChildren(...others.map((address) => {
      const item = document.createElement("li");
      item.textContent = address;
      return item;
    }));
  }
  ui.refreshQrBtn.hidden = !(showQr || (wifiWaiting && state.qr.error));

  const [label, enabled] = receiverAction(current);
  setText(ui.receiverBtn, label);
  ui.receiverBtn.setAttribute("aria-disabled", String(!enabled));
  ui.receiverBtn.classList.toggle("btn-primary", ["stopped", "error"].includes(current) && enabled);
  setText(ui.receiverTarget, receiverTarget(current));
}

function renderControls(current) {
  const connected = current === "connected";

  renderStreamOptions();
  const limited = connected && Boolean(ui.streamForm.querySelector("input:disabled"));
  setText(ui.streamHint, state.streamApplying
    ? "Applying to the phone…"
    : state.streamNote || (connected
      ? limited ? "Dimmed options aren't available in this combination." : "Changes apply to the live stream."
      : "Used when a phone connects."));
  ui.streamHint.hidden = Boolean(state.streamError);
  setError(ui.streamError, state.streamError);

  for (const [button, name] of [[ui.cameraBackBtn, "back"], [ui.cameraFrontBtn, "front"]]) {
    button.disabled = !connected;
    button.setAttribute("aria-disabled", String(!connected || state.cameraBusy));
    button.setAttribute("aria-pressed", String(connected && state.camera === name));
  }
  setText(ui.cameraHint, !connected
    ? "Available when a phone is connected."
    : state.camera
      ? `Asked the phone to use its ${state.camera} camera.`
      : "The phone keeps its camera until you pick one.");
  ui.cameraHint.hidden = Boolean(state.cameraError);
  setError(ui.cameraError, state.cameraError);

  const locked = connected || ["checking", "unavailable"].includes(current);
  for (const input of [ui.portInput, ui.deviceInput]) input.readOnly = locked;
  ui.portInput.setAttribute("aria-invalid", String(state.portInvalid));
  for (const [mode, button] of Object.entries(ui.modeBtns)) {
    button.setAttribute("aria-disabled", String(locked || Boolean(state.receiverBusy)));
    button.setAttribute("aria-pressed", String(
      ["waiting", "connected"].includes(current) && state.receiver.mode === mode
    ));
  }
  setText(ui.connectionHint, connected
    ? "Disconnect the phone to change how it connects."
    : "USB works without developer mode on the phone.");
  ui.connectionHint.hidden = Boolean(state.connectionError);
  setError(ui.connectionError, state.connectionError);
}

function render() {
  const current = phase();
  document.body.dataset.phase = current;
  renderStage(current);
  renderControls(current);
}

/* Events */

const onClick = (button, action) => button.addEventListener("click", () => {
  if (button.getAttribute("aria-disabled") !== "true") action();
});

onClick(ui.receiverBtn, () => {
  if (["connected", "waiting"].includes(phase())) stopReceiver();
  else startReceiver(state.receiver);
});
onClick(ui.refreshQrBtn, loadQr);
onClick(ui.previewBtn, togglePreview);
onClick(ui.outputBtn, () => {
  state.outputOpen = !state.outputOpen;
  render();
  if (state.outputOpen) ui.outputProblem.scrollIntoView({ block: "nearest" });
});
document.addEventListener("visibilitychange", render);
onClick(ui.cameraBackBtn, () => switchCamera(false));
onClick(ui.cameraFrontBtn, () => switchCamera(true));
for (const [mode, button] of Object.entries(ui.modeBtns)) {
  onClick(button, () => requestReceiver(mode));
}
ui.connectionForm.addEventListener("submit", (event) => event.preventDefault());
ui.streamForm.addEventListener("submit", (event) => event.preventDefault());
ui.streamForm.addEventListener("change", handleStreamChange);
ui.portInput.addEventListener("input", () => {
  if (!state.portInvalid) return;
  state.portInvalid = false;
  state.connectionError = "";
  render();
});
window.addEventListener("focus", () => {
  // The computer may have changed networks while the window was in the background.
  if (phase() === "waiting" && state.receiver.mode === "wifi" && !state.qr.loading) loadQr();
});

setText(el("app-version"), version);
ui.portInput.value = String(state.receiver.port);
writeSelection(loadSelection());
render();
schedulePoll(0);
