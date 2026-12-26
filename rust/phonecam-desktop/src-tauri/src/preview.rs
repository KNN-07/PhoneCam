//! One latest frame per session. The UI pulls a thumbnail on demand. No
//! copying or JPEG work is done by the decoder or native camera writer.
use jpeg_encoder::{ColorType, Encoder};
use std::sync::Mutex;

use crate::decode::Nv12Frame;

const MAX_WIDTH: usize = 640;

#[derive(Default)]
pub(crate) struct Preview(Mutex<Option<Nv12Frame>>);

impl Preview {
    pub fn publish(&self, frame: Nv12Frame) {
        *self.0.lock().unwrap() = Some(frame);
    }

    pub fn clear(&self) {
        *self.0.lock().unwrap() = None;
    }

    pub async fn take_jpeg(&self) -> Result<Vec<u8>, String> {
        let Some(frame) = self.0.lock().unwrap().take() else {
            return Ok(Vec::new());
        };
        tokio::task::spawn_blocking(move || encode(frame))
            .await
            .map_err(|error| format!("preview worker failed: {error}"))?
    }
}

fn encode(frame: Nv12Frame) -> Result<Vec<u8>, String> {
    let (width, height) = (frame.width as usize, frame.height as usize);
    if width == 0
        || height == 0
        || width % 2 != 0
        || height % 2 != 0
        || frame.y_stride < width
        || frame.uv_stride < width
        || frame.y_plane.len() / frame.y_stride < height
        || frame.uv_plane.len() / frame.uv_stride < height / 2
    {
        return Err("invalid preview plane layout".into());
    }
    let w = width.min(MAX_WIDTH);
    let h = (height * w / width).max(1);
    let mut pixels = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        let y = row * height / h;
        let luma = &frame.y_plane[y * frame.y_stride..];
        let chroma = &frame.uv_plane[y / 2 * frame.uv_stride..];
        for col in 0..w {
            let x = col * width / w;
            let uv = x & !1;
            pixels.extend_from_slice(&[luma[x], chroma[uv], chroma[uv + 1]]);
        }
    }
    let mut bytes = Vec::new();
    Encoder::new(&mut bytes, 80)
        .encode(&pixels, w as u16, h as u16, ColorType::Ycbcr)
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(width: usize, height: usize) -> Nv12Frame {
        Nv12Frame {
            width: width as u32,
            height: height as u32,
            pts_us: 0,
            y_stride: width + 4,
            uv_stride: width + 2,
            y_plane: vec![128; (width + 4) * height],
            uv_plane: vec![128; (width + 2) * height / 2],
        }
    }

    #[tokio::test]
    async fn publishes_only_the_latest_frame_and_clears_on_teardown() {
        let preview = Preview::default();
        preview.publish(sample(640, 480));
        preview.publish(sample(1280, 720));
        let bytes = preview.take_jpeg().await.unwrap();
        assert!(bytes.starts_with(&[0xff, 0xd8]) && bytes.ends_with(&[0xff, 0xd9]));
        // Baseline JPEG SOF0 contains the scaled dimensions, big-endian.
        let sof = bytes.windows(2).position(|b| b == [0xff, 0xc0]).unwrap();
        assert_eq!(&bytes[sof + 5..sof + 9], &[1, 104, 2, 128]); // 360 high, 640 wide
        assert!(preview.take_jpeg().await.unwrap().is_empty());
        preview.publish(sample(4, 2));
        preview.clear();
        assert!(preview.take_jpeg().await.unwrap().is_empty());
    }

    #[test]
    fn truncated_chroma_is_not_indexed() {
        let mut frame = sample(64, 48);
        frame.uv_plane.pop();
        assert!(encode(frame).is_err());
    }
}
