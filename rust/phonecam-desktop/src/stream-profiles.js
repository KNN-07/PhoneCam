export const DEFAULT_SELECTION = Object.freeze({
  resolution: "1280x720",
  fps: "30",
  codec: "h264"
});

const RESOLUTION_NAMES = {
  "640x480": "480p",
  "1280x720": "720p",
  "1920x1080": "1080p",
  "2560x1440": "1440p",
  "3840x2160": "4K"
};
const FRAME_RATES = ["15", "30", "60"];
const CODEC_ORDER = { h264: ["h264"], hevc: ["hevc"], auto: ["hevc", "h264"] };
const STORAGE_KEY = "phonecam_settings";

const resolutionOf = (profile) => `${profile.width}x${profile.height}`;

export const codecName = (codec) =>
  ({ h264: "H.264", hevc: "HEVC", auto: "Auto" })[codec] ?? String(codec);

export const resolutionName = (resolution) => RESOLUTION_NAMES[resolution] ?? resolution;

export function sameProfile(a, b) {
  return Boolean(a && b) &&
    a.codec === b.codec && a.width === b.width && a.height === b.height && a.fps === b.fps;
}

export function selectionFromProfile(profile, codec = profile.codec) {
  return { resolution: resolutionOf(profile), fps: String(profile.fps), codec };
}

export function streamArguments({ resolution, fps, codec }) {
  const [width, height] = resolution.split("x").map(Number);
  return { width, height, fps: Number(fps), codec };
}

// Mirrors the receiver: Auto prefers HEVC, then H.264, at the exact same size and rate.
export function resolveProfile(profiles, selection) {
  for (const codec of CODEC_ORDER[selection.codec]) {
    const match = profiles.find((profile) =>
      profile.codec === codec &&
      resolutionOf(profile) === selection.resolution &&
      String(profile.fps) === selection.fps
    );
    if (match) return match;
  }
  return null;
}

export function availableOptions(profiles, selection) {
  const atResolution = profiles.filter((p) => resolutionOf(p) === selection.resolution);
  const atRate = atResolution.filter((p) => String(p.fps) === selection.fps);
  return {
    resolution: new Set(profiles.map(resolutionOf)),
    fps: new Set(atResolution.map((p) => String(p.fps))),
    codec: new Set(
      Object.keys(CODEC_ORDER).filter((codec) =>
        atRate.some((p) => CODEC_ORDER[codec].includes(p.codec))
      )
    )
  };
}

// Keeps the resolution the user picked and moves the dependent choices to the nearest offered ones.
export function fitSelection(profiles, selection) {
  const fitted = { ...selection };
  const notes = [];

  const rates = [...availableOptions(profiles, fitted).fps].map(Number);
  if (rates.length > 0 && !rates.includes(Number(fitted.fps))) {
    const wanted = Number(fitted.fps);
    const nearest = rates.sort((a, b) =>
      Math.abs(a - wanted) - Math.abs(b - wanted) || a - b
    )[0];
    notes.push(`Frame rate moved to ${nearest} fps, the closest at ${resolutionName(fitted.resolution)}.`);
    fitted.fps = String(nearest);
  }

  if (!availableOptions(profiles, fitted).codec.has(fitted.codec)) {
    notes.push(`${codecName(fitted.codec)} isn't available at this size and rate, so codec is now Auto.`);
    fitted.codec = "auto";
  }

  return { selection: fitted, note: notes.join(" ") };
}

export function loadSelection() {
  let stored = null;
  try {
    stored = JSON.parse(localStorage.getItem(STORAGE_KEY));
  } catch (error) {
    console.warn("Ignoring unreadable stream settings:", error);
  }
  const pick = (key, valid) =>
    valid.includes(String(stored?.[key])) ? String(stored[key]) : DEFAULT_SELECTION[key];
  return {
    resolution: pick("resolution", Object.keys(RESOLUTION_NAMES)),
    fps: pick("fps", FRAME_RATES),
    codec: pick("codec", Object.keys(CODEC_ORDER))
  };
}

export function saveSelection(selection) {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(selection));
  } catch (error) {
    console.warn("Could not save stream settings:", error);
  }
}
