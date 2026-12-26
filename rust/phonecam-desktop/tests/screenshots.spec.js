// Captures product screenshots for the README:
//   PHONECAM_SCREENSHOTS=/absolute/output/dir npm test -- screenshots
import path from "node:path";
import { readFileSync } from "node:fs";
import { expect, test } from "@playwright/test";
import {
  connected,
  h264_1080p30,
  h264_4k60,
  h264_720p30,
  hevc_4k60,
  idle,
  installReceiver,
  usbStatus
} from "./support/receiver.js";

const output = process.env.PHONECAM_SCREENSHOTS;
const hevc1080p60 = { codec: "hevc", width: 1920, height: 1080, fps: 60 };
const profiles = [h264_720p30, h264_1080p30, h264_4k60, hevc_4k60, hevc1080p60];

test.skip(!output, "Set PHONECAM_SCREENSHOTS to an output directory");
test.use({ viewport: { width: 980, height: 700 }, deviceScaleFactor: 2 });

const shots = {
  pairing: [idle(), "Waiting for phone"],
  connected: [connected(profiles, hevc1080p60), "Connected"],
  "usb-android": [usbStatus("android"), "Waiting for phone"],
  "usb-iphone": [usbStatus("ios"), "Waiting for phone"],
  "preview-only": [
    idle("listening", { output_error: "v4l2loopback is unavailable: no V4L2 output device was found" }),
    "Waiting for phone"
  ],
  stopped: [idle("disconnected"), "Receiver off"],
  error: [
    idle("error", { last_error: "could not listen on 0.0.0.0:7878: Address already in use (os error 98)" }),
    "Receiver error"
  ]
};

for (const [name, [status, label]] of Object.entries(shots)) {
  test(name, async ({ page }) => {
    await page.emulateMedia({ reducedMotion: "reduce" });
    const sample = status.connected
      ? readFileSync(new URL("./fixtures/preview-sample.jpg", import.meta.url)).toString("base64")
      : undefined;
    await installReceiver(page, status, sample);
    if (status.connected) {
      // Hold the first frame so the next poll can't revoke its URL during decode.
      await page.clock.install({ time: 0 });
      await page.clock.pauseAt(60_000);
      await page.addInitScript(() => {
        localStorage.setItem("phonecam_settings", JSON.stringify({
          resolution: "1920x1080", fps: "60", codec: "hevc"
        }));
      });
    }
    await page.goto("/");
    if (status.connected) await page.clock.runFor(1);
    await expect(page.locator("#status-indicator .status-text")).toHaveText(label, { timeout: 10_000 });
    if (["pairing", "preview-only"].includes(name)) await expect(page.locator("#qr-code-image")).toBeVisible();
    if (status.connected) {
      const preview = page.locator("#preview-image");
      await expect(preview).toBeVisible();
      await preview.evaluate((image) => image.decode());
    }
    if (name.startsWith("usb")) await expect(page.locator("#usb-steps")).toBeVisible();
    await page.screenshot({ path: path.join(output, `desktop-${name}.png`) });
  });
}
