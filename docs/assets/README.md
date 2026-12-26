# PhoneCam artwork

- [PhoneCam mark](phonecam.svg) is the vector source for the desktop and iOS icons. The native app and desktop header use the same five blades and connection dot.
- [Connected desktop](desktop-connected.png) is a Playwright capture of the application with sample receiver data. Run the [screenshot tests](../../rust/phonecam-desktop/tests/screenshots.spec.js) with `PHONECAM_SCREENSHOTS` set to an output directory to refresh it.
- [Pairing](pairing.png) places the desktop pairing capture beside the Android emulator screen. The checkerboard is the emulator camera input.

## Sample camera frame

The [JPEG sample](../../rust/phonecam-desktop/tests/fixtures/preview-sample.jpg) is a test fixture. The built-in image generation tool produced the portrait for the following prompt.

> Wide 16:9 sample webcam frame for a camera app screenshot. A fictional adult woman with short dark curly hair and a rust-colored crewneck smiles naturally at the lens from a sunlit home studio. Eye-level medium close-up with headroom, warm daylight, a sage-green wall, oak shelves and a trailing plant, realistic skin and gentle background blur. Just the camera view, without text, graphics, devices or borders.

The desktop bundle never uses this fixture. A connected desktop displays frames from the phone.
