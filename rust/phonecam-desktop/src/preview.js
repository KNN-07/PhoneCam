const FRAME_MS = 100;
const RETRY_MS = 1000;
const STALE_MS = 2000;
const GAP_FRAMES = 3;

/**
 * Shows the receiver's newest JPEG in `image` while running. `fetchFrame` resolves to the
 * JPEG bytes, or to no bytes when there is no new frame. `onChange` receives "waiting",
 * "live", "stalled" or "unavailable"; the image only has a source while "live". `onGap` is
 * called once when a live picture stops getting frames, before it counts as stalled.
 */
export function createPreview({ image, fetchFrame, onChange, onGap }) {
  let running = false;
  let session = 0;
  let busy = false;
  let url = "";
  let phase = "waiting";
  let emptyReplies = 0;
  let frameTimer = null;
  let staleTimer = null;

  function setPhase(next) {
    if (phase === next) return;
    phase = next;
    onChange(next);
  }

  function clearImage() {
    clearTimeout(staleTimer);
    image.removeAttribute("src");
    if (url) URL.revokeObjectURL(url);
    url = "";
  }

  async function showFrame(bytes, current) {
    const next = URL.createObjectURL(new Blob([bytes], { type: "image/jpeg" }));
    const loaded = new Image();
    loaded.src = next;
    try {
      await loaded.decode();
    } catch (error) {
      URL.revokeObjectURL(next);
      throw error;
    }
    if (current !== session) {
      URL.revokeObjectURL(next);
      return;
    }
    const previous = url;
    url = next;
    image.src = next;
    if (previous) URL.revokeObjectURL(previous);
    clearTimeout(staleTimer);
    staleTimer = setTimeout(() => {
      clearImage();
      setPhase("stalled");
    }, STALE_MS);
    setPhase("live");
  }

  async function tick() {
    if (busy) return;
    busy = true;
    const current = session;
    const startedAt = performance.now();
    let interval = FRAME_MS;
    try {
      // Tauri's fallback transport delivers the same bytes as a plain number array.
      const bytes = new Uint8Array(await fetchFrame());
      if (current === session) {
        emptyReplies = bytes.length > 0 ? 0 : emptyReplies + 1;
        if (bytes.length > 0) await showFrame(bytes, current);
        else if (phase === "unavailable") setPhase("waiting");
        else if (phase === "live" && emptyReplies === GAP_FRAMES) onGap();
      }
    } catch (error) {
      if (current === session) {
        if (phase !== "unavailable") console.warn("Preview frame failed:", error);
        clearImage();
        setPhase("unavailable");
        interval = RETRY_MS;
      }
    }
    busy = false;
    if (!running) return;
    clearTimeout(frameTimer);
    frameTimer = setTimeout(tick, Math.max(0, interval - (performance.now() - startedAt)));
  }

  return {
    get phase() {
      return phase;
    },
    setRunning(next) {
      if (next === running) return;
      running = next;
      session += 1;
      clearTimeout(frameTimer);
      clearImage();
      phase = "waiting";
      emptyReplies = 0;
      if (running) tick();
    }
  };
}
