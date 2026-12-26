import { expect, test } from "@playwright/test";
import {
  calls,
  connected,
  connectPhone,
  expectStatus,
  h264_1080p30,
  h264_4k60,
  h264_720p30,
  hevc_4k60,
  idle,
  installReceiver,
  PREVIEW_FRAMES,
  setReceiver,
  usbStatus
} from "./support/receiver.js";

const radio = (page, name) => page.getByRole("radio", { name, exact: true });
const pick = (page, name) => radio(page, name).click();
const modeButton = (page, name) => page.getByRole("button", { name, exact: true });
const openAdvanced = (page) => page.getByText("Advanced", { exact: true }).click();
const receiverButton = (page) => page.locator("#receiver-btn");

test.describe("pairing", () => {
  test.beforeEach(async ({ page }) => {
    await installReceiver(page);
    await page.goto("/");
    await expectStatus(page, "Waiting for phone");
  });

  test("shows the pairing code without being asked", async ({ page }) => {
    await expect(page).toHaveTitle("PhoneCam");
    await expect(page.getByRole("heading", { name: "Scan to pair" })).toBeVisible();
    const code = page.getByRole("img", { name: "Pairing QR code for 192.168.1.24:7878" });
    await expect(code).toBeVisible();
    expect(await code.evaluate((image) => image.naturalWidth)).toBeGreaterThan(0);
    await expect(page.locator("#qr-code-address")).toHaveText("192.168.1.24:7878");
    await expect(page.locator("#other-addresses")).toBeHidden();
    await expect(page.getByRole("button", { name: "Refresh code" })).toBeInViewport({ ratio: 1 });
    await expect(page.locator("#receiver-target")).toHaveText("Listening on Wi-Fi, port 7878");
  });

  test("refreshes the code by hand and when the window regains focus", async ({ page }) => {
    await expect(page.locator("#qr-code-image")).toBeVisible();
    await setReceiver(page, {
      uris: ["phonecam://192.0.2.50:7878?name=Desk", "phonecam://10.0.0.4:7878?name=Desk"]
    });
    await page.getByRole("button", { name: "Refresh code" }).click();
    await expect(page.locator("#qr-code-address")).toHaveText("192.0.2.50:7878");
    await page.getByText("Other addresses on this computer").click();
    await expect(page.locator("#qr-code-address-list li")).toHaveText(["10.0.0.4:7878"]);

    await setReceiver(page, { uris: ["phonecam://192.0.2.51:7878?name=Desk"] });
    await page.evaluate(() => window.dispatchEvent(new Event("focus")));
    await expect(page.locator("#qr-code-address")).toHaveText("192.0.2.51:7878");
    await expect(page.locator("#other-addresses")).toBeHidden();
  });

  test("explains a missing code and recovers", async ({ page }) => {
    await setReceiver(page, { failures: { generate_qr_code: "no local IPv4 network interface detected" } });
    await page.getByRole("button", { name: "Refresh code" }).click();
    await expect(page.locator("#stage-detail")).toContainText("no local IPv4 network interface detected");
    await expect(page.locator("#qr-code-image")).toBeHidden();

    await setReceiver(page, { failures: {} });
    await page.getByRole("button", { name: "Refresh code" }).click();
    await expect(page.locator("#qr-code-image")).toBeVisible();
  });

  test("stops while waiting and starts again on the same port", async ({ page }) => {
    await page.getByRole("button", { name: "Stop receiver" }).click();
    await expectStatus(page, "Receiver off");
    await expect(page.locator("#qr-code-image")).toBeHidden();
    await expect(receiverButton(page)).toBeFocused();

    await page.getByRole("button", { name: "Start receiver" }).click();
    await expectStatus(page, "Waiting for phone");
    await expect(page.locator("#qr-code-image")).toBeVisible();
    expect(await calls(page, "connect")).toEqual([{ ip: "wifi", port: 7878 }]);
  });
});

test.describe("connection options", () => {
  test("listens on another Wi-Fi port and reloads the code for it", async ({ page }) => {
    await installReceiver(page);
    await page.goto("/");
    await expect(page.locator("#qr-code-image")).toBeVisible();
    await setReceiver(page, { uris: ["phonecam://192.0.2.10:7900?name=Desk"] });
    await openAdvanced(page);
    await page.getByLabel("Port", { exact: true }).fill("7900");
    await modeButton(page, "Wi-Fi").click();
    await expect(page.locator("#qr-code-address")).toHaveText("192.0.2.10:7900");
    await expect(page.locator("#receiver-target")).toHaveText("Listening on Wi-Fi, port 7900");
    expect(await calls(page, "connect")).toEqual([{ ip: "wifi", port: 7900 }]);
  });

  test("rejects invalid ports without touching the receiver", async ({ page }) => {
    await installReceiver(page);
    await page.goto("/");
    await expectStatus(page, "Waiting for phone");
    await openAdvanced(page);
    const port = page.getByLabel("Port", { exact: true });
    for (const value of ["", "0", "65536", "78a", "7.5"]) {
      await port.fill(value);
      await modeButton(page, "Wi-Fi").click();
      await expect(page.locator("#connection-error")).toHaveText("Enter a port from 1 to 65535.");
      await expect(port).toHaveAttribute("aria-invalid", "true");
      await expect(port).toBeFocused();
    }
    expect(await calls(page, "connect")).toEqual([]);
    await openAdvanced(page);
    await expect(port).toBeHidden();
    await modeButton(page, "Wi-Fi").click();
    await expect(port).toBeFocused();
    await port.fill("7900");
    await expect(page.locator("#connection-error")).toBeHidden();
  });

  const usbModes = [
    { mode: "android", button: "Android USB", ip: "usb", title: "Connect your Android phone", step: "Allow USB access when Android asks." },
    { mode: "ios", button: "iPhone USB", ip: "ios", title: "Connect your iPhone", step: "If it asks, tap Trust and enter the passcode." }
  ];
  for (const { mode, button, ip, title, step } of usbModes) {
    test(`walks through ${button} with fixed settings and can be cancelled`, async ({ page }) => {
      await installReceiver(page);
      await page.goto("/");
      await expect(page.locator("#qr-code-image")).toBeVisible();
      await expect(modeButton(page, "Wi-Fi")).toHaveAttribute("aria-pressed", "true");
      await openAdvanced(page);
      await page.getByLabel("Port", { exact: true }).fill("not a port");

      await modeButton(page, button).click();
      await expect(page.getByRole("heading", { name: title })).toBeVisible();
      await expect(page.locator("#usb-steps li")).toHaveCount(3);
      await expect(page.locator("#usb-steps")).toContainText(step);
      await expect(page.locator("#usb-steps")).toContainText("tap Connect via USB");
      await expect(page.locator("#receiver-target")).toHaveText(`Listening on ${button}`);
      await expect(modeButton(page, button)).toHaveAttribute("aria-pressed", "true");
      await expect(modeButton(page, "Wi-Fi")).toHaveAttribute("aria-pressed", "false");
      await expect(page.locator("#qr-code-image")).toBeHidden();
      await expect(page.locator("#refresh-qr-btn")).toBeHidden();
      expect(await calls(page, "connect")).toEqual([{ ip, port: 7878 }]);

      await page.getByRole("button", { name: "Cancel" }).click();
      await expectStatus(page, "Receiver off");
      await expect(page.locator("#usb-steps")).toBeHidden();
      await expect(page.locator("#receiver-target")).toHaveText(`Starts on ${button}`);
      expect(await calls(page, "disconnect")).toHaveLength(1);
    });

    test(`connects and recovers from a drop on ${button}`, async ({ page }) => {
      await installReceiver(page, usbStatus(mode));
      await page.goto("/");
      await connectPhone(page, usbStatus(mode, connected()));
      await expect(modeButton(page, button)).toHaveAttribute("aria-pressed", "true");
      await expect(modeButton(page, button)).toHaveAttribute("aria-disabled", "true");
      await setReceiver(page, { status: idle("disconnected") });
      await expect(page.locator("#stage-detail")).toContainText("tap Connect via USB on the phone again");
      await receiverButton(page).click();
      await expect(page.getByRole("heading", { name: title })).toBeVisible();
      expect(await calls(page, "connect")).toEqual([{ ip, port: 7878 }]);
      expect(await calls(page, "generate_qr_code")).toEqual([]);
    });
  }

  test("targets one phone by its device ID, and never on Wi-Fi", async ({ page }) => {
    await installReceiver(page);
    await page.goto("/");
    await expectStatus(page, "Waiting for phone");
    await openAdvanced(page);
    await page.getByLabel(/USB device ID/).fill("  R5CT1  ");
    for (const name of ["Android USB", "iPhone USB", "Use Android ADB", "Wi-Fi"]) {
      await modeButton(page, name).click();
      await expect(modeButton(page, name)).toHaveAttribute("aria-pressed", "true");
    }
    expect((await calls(page, "connect")).map(({ ip }) => ip))
      .toEqual(["usb:R5CT1", "ios:R5CT1", "adb:R5CT1", "wifi"]);
    await expect(page.locator("#qr-code-image")).toBeVisible();
  });

  test("keeps ADB as an advanced fallback on the chosen port", async ({ page }) => {
    await installReceiver(page);
    await page.goto("/");
    await expectStatus(page, "Waiting for phone");
    await expect(modeButton(page, "Use Android ADB")).toBeHidden();
    await openAdvanced(page);
    await page.getByLabel("Port", { exact: true }).fill("7900");
    await modeButton(page, "Use Android ADB").click();
    await expect(page.locator("#receiver-target")).toHaveText("Listening on Android ADB, port 7900");
    await expect(page.locator("#usb-steps")).toContainText("USB debugging");
    expect(await calls(page, "connect")).toEqual([{ ip: "adb", port: 7900 }]);
  });

  test("shows an iPhone timeout and tries the iPhone again", async ({ page }) => {
    await installReceiver(page, usbStatus("ios"));
    await page.goto("/");
    await expect(page.locator("#stage-detail")).toHaveText("This keeps trying for up to 30 seconds.");
    await setReceiver(page, {
      status: { ...usbStatus("ios", idle("error")), last_error: "no trusted iPhone found over USB" }
    });
    await expect(page.getByRole("heading", { name: "Couldn't connect over USB" })).toBeVisible();
    await expect(page.locator("#receiver-error")).toHaveText("no trusted iPhone found over USB");
    await page.getByRole("button", { name: "Try again" }).click();
    await expect(page.getByRole("heading", { name: "Connect your iPhone" })).toBeVisible();
    expect(await calls(page, "connect")).toEqual([{ ip: "ios", port: 7878 }]);
  });

  test("reports a USB failure and leaves Wi-Fi one click away", async ({ page }) => {
    await installReceiver(page);
    await page.goto("/");
    await expectStatus(page, "Waiting for phone");
    await setReceiver(page, {
      status: idle("disconnected"),
      failures: { connect: "no Android phone found over USB" }
    });
    await modeButton(page, "Android USB").click();
    await expect(page.locator("#connection-error")).toContainText("Couldn't start Android USB. no Android phone found over USB");
    await expectStatus(page, "Receiver off");
    await expect(page.locator("#receiver-target")).toHaveText("Starts on Wi-Fi, port 7878");
    await setReceiver(page, { failures: {} });
    await receiverButton(page).click();
    await expectStatus(page, "Waiting for phone");
    await expect(page.locator("#connection-error")).toBeHidden();
  });

  test("shows the receiver's real mode and port after a reload", async ({ page }) => {
    const cases = [
      [usbStatus("android"), "Listening on Android USB", "7878"],
      [usbStatus("ios"), "Listening on iPhone USB", "7878"],
      [{ ...usbStatus("adb"), listen_port: 7901 }, "Listening on Android ADB, port 7901", "7901"]
    ];
    await installReceiver(page);
    for (const [status, target, port] of cases) {
      await page.addInitScript((next) => { window.__receiver.status = next; }, status);
      await page.goto("/");
      await expect(page.locator("#receiver-target")).toHaveText(target);
      await expect(page.locator("#port-input")).toHaveValue(port);
      expect(await calls(page, "generate_qr_code")).toEqual([]);
    }
  });

  test("ignores repeat clicks while a start is in progress", async ({ page }) => {
    await installReceiver(page);
    await page.goto("/");
    await expectStatus(page, "Waiting for phone");
    await setReceiver(page, { delays: { connect: 400 } });
    await modeButton(page, "Android USB").click();
    await expect(receiverButton(page)).toHaveText("Starting…");
    await page.locator("#ios-btn").click({ force: true });
    await page.locator("#wifi-btn").click({ force: true });
    await receiverButton(page).click({ force: true });
    await expect(page.locator("#receiver-target")).toHaveText("Listening on Android USB");
    expect(await calls(page, "connect")).toHaveLength(1);
    expect(await calls(page, "disconnect")).toHaveLength(0);
  });
});

test.describe("receiver problems", () => {
  test("shows the receiver error and retries", async ({ page }) => {
    await installReceiver(page, idle("error", { last_error: "v4l2loopback is unavailable: no device" }));
    await page.goto("/");
    await expectStatus(page, "Receiver error");
    await expect(page.locator("#receiver-error")).toHaveText("v4l2loopback is unavailable: no device");
    await expect(page.locator("#qr-code-image")).toBeHidden();
    await page.getByRole("button", { name: "Try again" }).click();
    await expectStatus(page, "Waiting for phone");
    await expect(page.locator("#receiver-error")).toBeHidden();
  });

  test("says when the phone drops and offers a restart", async ({ page }) => {
    await installReceiver(page);
    await page.goto("/");
    await connectPhone(page);
    await setReceiver(page, { status: idle("disconnected") });
    await expect(page.getByRole("heading", { name: "Phone disconnected" })).toBeVisible();
    await expect(page.locator("#camera-front-btn")).toBeDisabled();
    await page.getByRole("button", { name: "Start receiver" }).click();
    await expect(page.getByRole("heading", { name: "Scan to pair" })).toBeVisible();
  });

  test("treats a requested disconnect as intentional", async ({ page }) => {
    await installReceiver(page);
    await page.goto("/");
    await connectPhone(page);
    await page.getByRole("button", { name: "Disconnect phone" }).click();
    await expect(page.getByRole("heading", { name: "Receiver is off" })).toBeVisible();
    expect(await calls(page, "disconnect")).toHaveLength(1);
  });

  test("admits when the backend stops answering, then recovers", async ({ page }) => {
    await installReceiver(page);
    await page.goto("/");
    await expectStatus(page, "Waiting for phone");
    await setReceiver(page, { failures: { get_status: "gone" } });
    await expectStatus(page, "Not responding");
    await expect(receiverButton(page)).toHaveAttribute("aria-disabled", "true");
    await setReceiver(page, { failures: {} });
    await expectStatus(page, "Waiting for phone");
  });
});

test.describe("stream settings", () => {
  test.beforeEach(async ({ page }) => {
    await installReceiver(page);
    await page.goto("/");
  });

  test("offers every preset before a phone connects and saves the choice", async ({ page }) => {
    await expect(page.locator('input[name="resolution"]')).toHaveCount(5);
    await expect(page.locator('input[name="fps"]')).toHaveCount(3);
    await expect(page.locator('input[name="codec"]')).toHaveCount(3);
    await expect(page.locator("#stream-form input:disabled")).toHaveCount(0);
    await pick(page, "1080p");
    await pick(page, "Auto");
    await page.reload();
    await expect(radio(page, "1080p")).toBeChecked();
    await expect(radio(page, "Auto")).toBeChecked();
    expect(await calls(page, "configure_stream")).toEqual([]);
  });

  test("falls back to defaults when stored settings are unusable", async ({ page }) => {
    for (const stored of ["null", "{", '{"resolution":"1x1","fps":24,"codec":"vp9"}']) {
      await page.evaluate((value) => localStorage.setItem("phonecam_settings", value), stored);
      await page.reload();
      await expect(radio(page, "720p")).toBeChecked();
      await expect(radio(page, "30 fps")).toBeChecked();
      await expect(radio(page, "H.264")).toBeChecked();
    }
  });

  test("applies and persists an advertised 4K60 HEVC profile", async ({ page }) => {
    await connectPhone(page);
    await pick(page, "4K");
    await expect(radio(page, "60 fps")).toBeChecked();
    await expect(page.locator("#stream-hint")).toContainText("Frame rate moved to 60 fps");
    await pick(page, "HEVC");
    await expect(page.locator("#active-profile")).toHaveText("3840×2160 · 60 fps · HEVC");
    await expect(page.locator("#receiver-target")).toHaveText("Camera output 3840×2160, 60 fps, NV12");
    expect((await calls(page, "configure_stream")).at(-1))
      .toEqual({ width: 3840, height: 2160, fps: 60, codec: "hevc" });

    await page.reload();
    await expect(radio(page, "4K")).toBeChecked();
    await expect(radio(page, "60 fps")).toBeChecked();
    await expect(radio(page, "HEVC")).toBeChecked();
  });

  test("keeps Auto selected while reporting the codec in use", async ({ page }) => {
    await connectPhone(page, connected([h264_720p30, h264_4k60]));
    await pick(page, "Auto");
    await pick(page, "4K");
    await expect(page.locator("#active-profile")).toHaveText("3840×2160 · 60 fps · H.264");
    await expect(radio(page, "Auto")).toBeChecked();
    expect((await calls(page, "configure_stream")).at(-1).codec).toBe("auto");
  });

  test("disables unsupported options and rolls back a rejected change once", async ({ page }) => {
    await connectPhone(page, connected([h264_720p30, h264_1080p30]));
    await expect(radio(page, "4K")).toBeDisabled();
    await expect(radio(page, "60 fps")).toBeDisabled();
    await expect(radio(page, "HEVC")).toBeDisabled();

    await setReceiver(page, { failures: { configure_stream: "stream configuration timed out" } });
    await pick(page, "1080p");
    await expect(page.locator("#stream-error")).toContainText("stream configuration timed out");
    await expect(radio(page, "720p")).toBeChecked();
    await expect(page.locator("#active-profile")).toHaveText("1280×720 · 30 fps · H.264");
    const polls = (await calls(page, "get_status")).length;
    await expect.poll(async () => (await calls(page, "get_status")).length).toBeGreaterThan(polls + 1);
    expect(await calls(page, "configure_stream")).toHaveLength(1);
    await page.reload();
    await expect(radio(page, "720p")).toBeChecked();
  });

  test("applies saved settings on connect, once, and keeps the camera usable if that fails", async ({ page }) => {
    await pick(page, "1080p");
    await setReceiver(page, { failures: { configure_stream: "stream configuration timed out" } });
    await connectPhone(page, connected([h264_720p30, h264_1080p30]));
    await expect(page.locator("#stream-error")).toBeVisible();
    await expect(radio(page, "720p")).toBeChecked();
    await expect(page.locator("#camera-front-btn")).toBeEnabled();
    const polls = (await calls(page, "get_status")).length;
    await expect.poll(async () => (await calls(page, "get_status")).length).toBeGreaterThan(polls + 1);
    expect(await calls(page, "configure_stream")).toHaveLength(1);
  });

  test("shows the live stream when saved settings aren't supported, without losing them", async ({ page }) => {
    await pick(page, "1440p");
    await connectPhone(page, connected([h264_720p30]));
    await expect(radio(page, "720p")).toBeChecked();
    await expect(page.locator("#stream-hint")).toContainText("Your saved 1440p at 30 fps");
    expect(await calls(page, "configure_stream")).toEqual([]);
    await setReceiver(page, { status: idle("disconnected") });
    await expectStatus(page, "Receiver off");
    await expect(radio(page, "1440p")).toBeChecked();
  });

  test("sends only the latest choice after a slow change", async ({ page }) => {
    const profiles = [h264_720p30, h264_1080p30, h264_4k60, hevc_4k60];
    await connectPhone(page, connected(profiles));
    await setReceiver(page, { delays: { configure_stream: 500 } });
    await pick(page, "1080p");
    await expect(page.locator("#stream-hint")).toHaveText("Applying to the phone…");
    await pick(page, "4K");
    await pick(page, "HEVC");
    await expect(page.locator("#active-profile")).toHaveText("3840×2160 · 60 fps · HEVC");
    await expect(radio(page, "HEVC")).toBeChecked();
    expect((await calls(page, "configure_stream")).map((args) => `${args.height}${args.codec}`))
      .toEqual(["1080h264", "2160hevc"]);
  });

  test("follows a profile change made by the phone", async ({ page }) => {
    await connectPhone(page, connected([h264_720p30, h264_1080p30]));
    await setReceiver(page, { status: connected([h264_720p30, h264_1080p30], h264_1080p30) });
    await expect(radio(page, "1080p")).toBeChecked();
    await expect(page.locator("#active-profile")).toHaveText("1920×1080 · 30 fps · H.264");
    expect(await calls(page, "configure_stream")).toEqual([]);
  });

  test("ignores a change that finishes after the phone has gone", async ({ page }) => {
    await connectPhone(page, connected([h264_720p30, h264_1080p30]));
    await setReceiver(page, {
      delays: { configure_stream: 1500 },
      failures: { configure_stream: "stream configuration actor stopped" }
    });
    await pick(page, "1080p");
    await setReceiver(page, { status: idle("disconnected") });
    await expect(page.getByRole("heading", { name: "Phone disconnected" })).toBeVisible();
    await expect(page.locator("#stream-hint")).toHaveText("Used when a phone connects.");
    await expect(page.locator("#stream-error")).toBeHidden();
  });
});

test.describe("camera", () => {
  test.beforeEach(async ({ page }) => {
    await installReceiver(page);
    await page.goto("/");
  });

  test("claims no camera until one is requested and resets per connection", async ({ page }) => {
    const front = page.getByRole("button", { name: "Front", exact: true });
    const back = page.getByRole("button", { name: "Back", exact: true });
    await expect(front).toBeDisabled();
    await connectPhone(page);
    await expect(front).toHaveAttribute("aria-pressed", "false");
    await expect(back).toHaveAttribute("aria-pressed", "false");

    await front.click();
    await expect(front).toHaveAttribute("aria-pressed", "true");
    expect(await calls(page, "switch_camera")).toEqual([{ front: true }]);

    await setReceiver(page, { status: idle() });
    await expectStatus(page, "Waiting for phone");
    await connectPhone(page);
    await expect(front).toHaveAttribute("aria-pressed", "false");
  });

  test("reports a failed switch in place", async ({ page }) => {
    await connectPhone(page);
    await setReceiver(page, { failures: { switch_camera: "connection closed" } });
    await page.getByRole("button", { name: "Front", exact: true }).click();
    await expect(page.locator("#camera-error")).toContainText("connection closed");
    await expect(page.locator("#camera-front-btn")).toHaveAttribute("aria-pressed", "false");
    await expect(page.locator("#camera-front-btn")).toBeEnabled();
  });
});

test.describe("live preview", () => {
  const image = (page) => page.getByRole("img", { name: "Live preview from the phone camera" });
  const frameCalls = async (page) => (await calls(page, "get_preview_frame")).length;

  test.beforeEach(async ({ page }) => {
    // Counts blob URLs that are still alive, and requests that are in flight together.
    await page.addInitScript(() => {
      window.__urls = new Set();
      const { createObjectURL, revokeObjectURL } = URL;
      URL.createObjectURL = (blob) => {
        const url = createObjectURL.call(URL, blob);
        window.__urls.add(url);
        return url;
      };
      URL.revokeObjectURL = (url) => {
        window.__urls.delete(url);
        revokeObjectURL.call(URL, url);
      };
    });
    await installReceiver(page);
    await page.addInitScript(() => {
      const { core } = window.__TAURI__;
      const { invoke } = core;
      let inFlight = 0;
      window.__maxInFlight = 0;
      core.invoke = async (command, args) => {
        if (command !== "get_preview_frame") return invoke(command, args);
        inFlight += 1;
        window.__maxInFlight = Math.max(window.__maxInFlight, inFlight);
        try {
          return await invoke(command, args);
        } finally {
          inFlight -= 1;
        }
      };
    });
    await page.goto("/");
    await expectStatus(page, "Waiting for phone");
  });

  test("shows new frames by default without leaking them", async ({ page }) => {
    expect(await frameCalls(page)).toBe(0);
    await connectPhone(page);
    await expect(image(page)).toBeVisible();
    expect(await image(page).evaluate((node) => [node.naturalWidth, node.naturalHeight])).toEqual([480, 270]);
    await expect(page.locator("#active-profile")).toHaveText("1280×720 · 30 fps · H.264");

    const pixel = () => image(page).evaluate(async (node) => {
      await node.decode();
      const canvas = document.createElement("canvas");
      canvas.width = node.naturalWidth;
      canvas.height = node.naturalHeight;
      const context = canvas.getContext("2d");
      context.drawImage(node, 0, 0);
      return context.getImageData(0, 0, canvas.width, canvas.height).data.reduce((sum, value) => sum + value, 0);
    }).catch(() => null);
    const before = await pixel();
    await setReceiver(page, { frame: PREVIEW_FRAMES[1] });
    await expect.poll(async () => {
      const now = await pixel();
      return now !== null && now !== before;
    }).toBe(true);
    await page.waitForTimeout(500);
    expect(await page.evaluate(() => window.__urls.size)).toBeLessThanOrEqual(2);
  });

  test("polls at about 10 fps and never overlaps requests", async ({ page }) => {
    await connectPhone(page);
    await expect(image(page)).toBeVisible();
    const start = await frameCalls(page);
    await page.waitForTimeout(1000);
    const rate = await frameCalls(page) - start;
    expect(rate).toBeGreaterThan(3);
    expect(rate).toBeLessThanOrEqual(12);

    await setReceiver(page, { delays: { get_preview_frame: 400 } });
    await page.waitForTimeout(300);
    for (let i = 0; i < 4; i += 1) await page.locator("#preview-btn").click();
    await page.waitForTimeout(900);
    expect(await page.evaluate(() => window.__maxInFlight)).toBe(1);
  });

  test("hides, stops fetching, and remembers the choice", async ({ page }) => {
    await connectPhone(page);
    await expect(image(page)).toBeVisible();
    await page.getByRole("button", { name: "Hide preview" }).click();
    await expect(image(page)).toBeHidden();
    await expect(page.locator("#preview-image")).not.toHaveAttribute("src");
    await expect(page.getByRole("button", { name: "Show preview" })).toBeFocused();
    await expect(page.locator("#active-profile")).toBeVisible();
    await page.waitForTimeout(150);
    const stopped = await frameCalls(page);
    await page.waitForTimeout(500);
    expect(await frameCalls(page)).toBe(stopped);
    expect(await page.evaluate(() => window.__urls.size)).toBe(0);

    await page.reload();
    await connectPhone(page);
    await expect(page.getByRole("button", { name: "Show preview" })).toBeVisible();
    expect(await frameCalls(page)).toBe(0);
    await page.getByRole("button", { name: "Show preview" }).click();
    await expect(image(page)).toBeVisible();
  });

  test("pauses while the window is hidden", async ({ page }) => {
    await connectPhone(page);
    await expect(image(page)).toBeVisible();
    const setVisibility = (value) => page.evaluate((next) => {
      Object.defineProperty(document, "visibilityState", { value: next, configurable: true });
      document.dispatchEvent(new Event("visibilitychange"));
    }, value);
    await setVisibility("hidden");
    await page.waitForTimeout(150);
    const stopped = await frameCalls(page);
    await page.waitForTimeout(400);
    expect(await frameCalls(page)).toBe(stopped);
    expect(await page.evaluate(() => window.__urls.size)).toBe(0);
    await setVisibility("visible");
    await expect(image(page)).toBeVisible();
  });

  test("clears the picture as soon as Disconnect is pressed", async ({ page }) => {
    await connectPhone(page);
    await expect(image(page)).toBeVisible();
    // Slow both calls: the picture must not wait for either of them.
    await setReceiver(page, { delays: { disconnect: 1000, get_preview_frame: 300 } });
    await page.waitForTimeout(150);
    const cleared = await page.evaluate(() => {
      document.getElementById("receiver-btn").click();
      const node = document.getElementById("preview-image");
      return node.hidden && !node.hasAttribute("src") && window.__urls.size === 0;
    });
    expect(cleared).toBe(true);
    await expect(page.locator("#preview-btn")).toBeHidden();
    await expectStatus(page, "Receiver off");
    await expect(image(page)).toBeHidden();
    expect(await page.evaluate(() => window.__urls.size)).toBe(0);
  });

  test("clears the picture when the phone drops", async ({ page }) => {
    await connectPhone(page);
    await expect(image(page)).toBeVisible();
    // Start right after a regular poll, so only the early check can beat the timeout below.
    const polls = (await calls(page, "get_status")).length;
    await page.waitForFunction((count) =>
      window.__receiver.calls.filter(({ command }) => command === "get_status").length > count, polls);
    await setReceiver(page, { status: idle("disconnected"), frame: "" });
    // Like the receiver, a dropped phone yields empty frames. They trigger an early status check.
    await expect(page.getByRole("heading", { name: "Phone disconnected" })).toBeVisible({ timeout: 800 });
    await expect(page.locator("#preview-image")).not.toHaveAttribute("src");
    expect(await page.evaluate(() => window.__urls.size)).toBe(0);
  });

  test("waits for a first frame and drops a stalled one", async ({ page }) => {
    await setReceiver(page, { frame: "" });
    await connectPhone(page);
    await expect(page.locator("#preview-message")).toHaveText("Waiting for the first frame…");
    await expect(image(page)).toBeHidden();
    await setReceiver(page, { frame: PREVIEW_FRAMES[0] });
    await expect(image(page)).toBeVisible();
    await expect(page.locator("#preview-message")).toBeHidden();

    await setReceiver(page, { frame: "" });
    await page.waitForTimeout(1000);
    await expect(image(page)).toBeVisible();
    await expect(page.locator("#preview-message")).toHaveText("No new frames from the phone.", { timeout: 2500 });
    await expect(image(page)).toBeHidden();
    await setReceiver(page, { frame: PREVIEW_FRAMES[1] });
    await expect(image(page)).toBeVisible();
  });

  test("falls back when frames fail or can't be decoded, then recovers", async ({ page }) => {
    await setReceiver(page, { failures: { get_preview_frame: "preview encoder failed" } });
    await connectPhone(page);
    await expect(page.locator("#preview-message")).toHaveText("Preview isn't available right now.");
    await expect(page.locator("#camera-front-btn")).toBeEnabled();
    await setReceiver(page, { failures: {}, frame: "bm90IGEganBlZw==" });
    await page.waitForTimeout(1200);
    await expect(page.locator("#preview-message")).toHaveText("Preview isn't available right now.");
    expect(await page.evaluate(() => window.__urls.size)).toBe(0);
    await setReceiver(page, { frame: PREVIEW_FRAMES[0] });
    await expect(image(page)).toBeVisible();
  });
});

test.describe("preview only", () => {
  const problem = "v4l2loopback is unavailable: no V4L2 output device was found";
  const toggle = (page) => page.getByRole("button", { name: "Preview only" });

  test("still pairs and previews without camera output, and explains why", async ({ page }) => {
    await installReceiver(page, idle("listening", { output_error: problem }));
    await page.goto("/");
    await expect(page.locator("#qr-code-image")).toBeVisible();
    await expect(toggle(page)).toHaveAttribute("aria-expanded", "false");
    await expect(page.getByText(problem)).toBeHidden();
    await toggle(page).click();
    await expect(toggle(page)).toHaveAttribute("aria-expanded", "true");
    await expect(page.getByText(problem)).toBeInViewport({ ratio: 1 });

    await connectPhone(page, { ...connected(), output_format: null, output_error: problem });
    await expect(page.locator("#preview-image")).toBeVisible();
    await expect(page.getByText(problem)).toBeVisible();
    await expect(page.locator("#stage-detail")).toContainText("until camera output is set up");
    await expect(page.locator("body")).not.toContainText("Choose PhoneCam as the camera");
    await expect(page.locator("#receiver-target")).toHaveText("Connected on Wi-Fi, port 7878");
  });

  test("stays out of the way when camera output works", async ({ page }) => {
    await installReceiver(page);
    await page.goto("/");
    await connectPhone(page);
    await expect(page.locator("#output-btn")).toBeHidden();
    await expect(page.locator("#stage-detail")).toHaveText("Choose PhoneCam as the camera in your video app.");
  });
});

test.describe("layout and access", () => {
  const sizes = [
    { width: 980, height: 700 },
    { width: 760, height: 600 },
    { width: 1440, height: 900 },
    { width: 375, height: 700 },
    { width: 320, height: 640 }
  ];
  for (const viewport of sizes) {
    test(`fits ${viewport.width}×${viewport.height} without sideways scrolling`, async ({ page }) => {
      await page.setViewportSize(viewport);
      await installReceiver(page);
      await page.goto("/");
      await expect(page.locator("#qr-code-image")).toBeVisible();
      if (viewport.width >= 760) await expect(page.locator("#refresh-qr-btn")).toBeInViewport({ ratio: 1 });
      for (const status of [idle(), usbStatus("ios"), connected(), { ...connected(), output_format: null, output_error: "x".repeat(200) }, idle("error", { last_error: `/dev/${"x".repeat(160)}` })]) {
        await setReceiver(page, { status });
        await expectStatus(page, status.connected ? "Connected" : status.last_error ? "Receiver error" : "Waiting for phone");
        const overflow = await page.evaluate(() =>
          [document.documentElement, ...document.querySelectorAll(".stage-body, .controls")]
            .filter((node) => node.scrollWidth > node.clientWidth).map((node) => node.className || "page"));
        expect(overflow).toEqual([]);
      }
      await openAdvanced(page);
      expect(await page.evaluate(() => {
        const panel = document.querySelector(".controls");
        return panel.scrollWidth - panel.clientWidth;
      })).toBe(0);
      if (viewport.width >= 760) await expect(receiverButton(page)).toBeInViewport({ ratio: 1 });
    });
  }

  test("reaches every control from the keyboard", async ({ page }) => {
    await installReceiver(page);
    await page.goto("/");
    await connectPhone(page);
    const visited = [];
    for (let i = 0; i < 12; i += 1) {
      await page.keyboard.press("Tab");
      visited.push(await page.evaluate(() => document.activeElement.id || document.activeElement.name));
    }
    expect(visited.slice(0, 10)).toEqual([
      "preview-btn", "receiver-btn", "resolution", "fps", "codec", "camera-back-btn", "camera-front-btn",
      "wifi-btn", "android-btn", "ios-btn"
    ]);
    await radio(page, "720p").focus();
    await page.keyboard.press("ArrowRight");
    await expect(radio(page, "4K")).toBeChecked();
  });

  test("drops motion when asked to", async ({ page }) => {
    await page.emulateMedia({ reducedMotion: "reduce" });
    await installReceiver(page, connected());
    await page.goto("/");
    await expectStatus(page, "Connected");
    await expect(page.locator(".aperture")).toHaveCSS("animation-name", "none");
  });
});
