use crate::errors::{DriverError, Result};
use crate::format::PixelFormat;
use std::fs::File;
use std::io::Write;
use std::os::fd::BorrowedFd;
use std::path::{Path, PathBuf};
use v4l::capability::Flags;
use v4l::context;
use v4l::frameinterval::FrameIntervalEnum;
use v4l::video::output::Parameters;
use v4l::video::Output;
use v4l::{Device, Format};

pub struct V4l2Device {
    path: PathBuf,
    device: Device,
    writer: File,
    frame_size: Option<FrameSize>,
}

impl V4l2Device {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let device = Device::with_path(&path)?;
        // V4L2 output ownership and negotiated format belong to the open file
        // description. A second open can be treated as a competing producer.
        let handle = device.handle();
        // SAFETY: handle keeps the descriptor open through the duplication.
        let fd = unsafe { BorrowedFd::borrow_raw(handle.fd()) };
        let writer = File::from(fd.try_clone_to_owned()?);
        Ok(Self {
            path,
            device,
            writer,
            frame_size: None,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn supports_format(
        &self,
        width: u32,
        height: u32,
        pixel_format: PixelFormat,
        fps: u32,
    ) -> Result<bool> {
        if fps == 0 || packed_layout(width, height, pixel_format).is_none() {
            return Ok(false);
        }
        let requested = Format::new(width, height, pixel_format.to_fourcc());
        let mut raw_format = v4l::v4l_sys::v4l2_format {
            type_: v4l::buffer::Type::VideoOutput as u32,
            fmt: v4l::v4l_sys::v4l2_format__bindgen_ty_1 {
                pix: requested.into(),
            },
        };
        unsafe {
            v4l::v4l2::ioctl(
                self.device.handle().fd(),
                v4l::v4l2::vidioc::VIDIOC_TRY_FMT,
                &mut raw_format as *mut _ as *mut std::os::raw::c_void,
            )?;
        }
        let actual = unsafe { Format::from(raw_format.fmt.pix) };
        if frame_size(&requested, &actual, pixel_format).is_none() {
            return Ok(false);
        }

        let intervals = self
            .device
            .enum_frameintervals(pixel_format.to_fourcc(), width, height)
            .unwrap_or_default();
        if intervals.is_empty() {
            return Ok(true);
        }
        Ok(intervals.into_iter().any(|entry| match entry.interval {
            FrameIntervalEnum::Discrete(value) => {
                value.numerator != 0
                    && u64::from(value.numerator) * u64::from(fps) == u64::from(value.denominator)
            }
            FrameIntervalEnum::Stepwise(value) => {
                let requested = 1.0 / f64::from(fps);
                let minimum = f64::from(value.min.numerator) / f64::from(value.min.denominator);
                let maximum = f64::from(value.max.numerator) / f64::from(value.max.denominator);
                minimum <= requested && requested <= maximum
            }
        }))
    }

    pub fn set_format(
        &mut self,
        width: u32,
        height: u32,
        pixel_format: PixelFormat,
        fps: u32,
    ) -> Result<()> {
        if fps == 0 || packed_layout(width, height, pixel_format).is_none() {
            return Err(DriverError::InvalidFormat(format!(
                "invalid {width}x{height} {pixel_format:?} at {fps} fps"
            )));
        }
        let requested = Format::new(width, height, pixel_format.to_fourcc());
        // S_FMT may change the device even when verification or S_PARM fails.
        self.frame_size = None;
        let actual = self.device.set_format(&requested)?;
        let size = frame_size(&requested, &actual, pixel_format).ok_or_else(|| {
            DriverError::InvalidFormat(format!(
                "driver returned {}x{} {} stride {} size {}, requested packed {width}x{height} {pixel_format:?}",
                actual.width, actual.height, actual.fourcc, actual.stride, actual.size
            ))
        })?;
        let parameters = self.device.set_params(&Parameters::with_fps(fps))?;
        if parameters.interval.numerator == 0
            || u64::from(parameters.interval.numerator) * u64::from(fps)
                != u64::from(parameters.interval.denominator)
        {
            return Err(DriverError::InvalidFormat(format!(
                "driver returned interval {}, requested 1/{fps}",
                parameters.interval,
            )));
        }
        self.frame_size = Some(size);
        Ok(())
    }

    pub fn write_frame(&mut self, data: &[u8]) -> Result<()> {
        let size = self.frame_size.ok_or_else(|| {
            DriverError::InvalidFormat("output format has not been committed".to_owned())
        })?;
        write_packed_frame(&mut self.writer, size, data)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum FrameSize {
    Fixed(u32),
    Compressed { maximum: u32 },
}

fn packed_layout(width: u32, height: u32, format: PixelFormat) -> Option<(u32, u32)> {
    if width == 0 || height == 0 {
        return None;
    }
    let stride = match format {
        PixelFormat::YUYV if width.is_multiple_of(2) => width.checked_mul(2)?,
        PixelFormat::RGB24 => width.checked_mul(3)?,
        PixelFormat::NV12 if width.is_multiple_of(2) && height.is_multiple_of(2) => width,
        PixelFormat::MJPEG => return Some((0, 0)),
        _ => return None,
    };
    let rows = if format == PixelFormat::NV12 {
        height.checked_add(height / 2)?
    } else {
        height
    };
    Some((stride, stride.checked_mul(rows)?))
}

fn frame_size(requested: &Format, actual: &Format, format: PixelFormat) -> Option<FrameSize> {
    if actual.width != requested.width
        || actual.height != requested.height
        || actual.fourcc != requested.fourcc
        || actual.size == 0
    {
        return None;
    }
    if format == PixelFormat::MJPEG {
        return Some(FrameSize::Compressed {
            maximum: actual.size,
        });
    }
    let (stride, bytes) = packed_layout(requested.width, requested.height, format)?;
    (actual.stride == stride && actual.size >= bytes).then_some(FrameSize::Fixed(bytes))
}

fn write_packed_frame(writer: &mut impl Write, size: FrameSize, data: &[u8]) -> Result<()> {
    let valid = match size {
        FrameSize::Fixed(bytes) => data.len() == bytes as usize,
        FrameSize::Compressed { maximum } => !data.is_empty() && data.len() <= maximum as usize,
    };
    if !valid {
        return Err(DriverError::InvalidFormat(format!(
            "{} bytes do not match {size:?}",
            data.len()
        )));
    }
    // Each V4L2 write submits a frame. Never submit the tail as another frame.
    let written = loop {
        match writer.write(data) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            result => break result?,
        }
    };
    if written != data.len() {
        return Err(DriverError::OperationFailed(format!(
            "short V4L2 frame write: {written}/{} bytes",
            data.len()
        )));
    }
    Ok(())
}

pub fn list_devices() -> Vec<PathBuf> {
    let mut devices: Vec<_> = context::enum_devices()
        .into_iter()
        .filter_map(|node| {
            let device = Device::with_path(node.path()).ok()?;
            let caps = device.query_caps().ok()?;
            (caps
                .capabilities
                .contains(Flags::VIDEO_OUTPUT | Flags::READ_WRITE)
                && matches!(caps.driver.as_str(), "v4l2 loopback" | "v4l2loopback"))
            .then(|| node.path().to_path_buf())
        })
        .collect();
    devices.sort();
    devices
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_layout_is_format_specific_and_checked() {
        assert_eq!(
            packed_layout(640, 480, PixelFormat::NV12),
            Some((640, 460800))
        );
        assert_eq!(
            packed_layout(640, 480, PixelFormat::RGB24),
            Some((1920, 921600))
        );
        assert_eq!(
            packed_layout(640, 480, PixelFormat::YUYV),
            Some((1280, 614400))
        );
        assert_eq!(packed_layout(641, 480, PixelFormat::YUYV), None);
        assert_eq!(packed_layout(640, 481, PixelFormat::NV12), None);
        assert_eq!(packed_layout(65536, 65536, PixelFormat::YUYV), None);
    }

    #[test]
    fn rejects_stride_and_size_changes_during_negotiation() {
        let requested = Format::new(640, 480, PixelFormat::YUYV.to_fourcc());
        let mut actual = requested;
        actual.stride = 1280;
        actual.size = 614400;
        assert_eq!(
            frame_size(&requested, &actual, PixelFormat::YUYV),
            Some(FrameSize::Fixed(614400))
        );
        actual.size -= 1;
        assert_eq!(frame_size(&requested, &actual, PixelFormat::YUYV), None);
        actual.stride += 32;
        actual.size = actual.stride * 480;
        assert_eq!(frame_size(&requested, &actual, PixelFormat::YUYV), None);
    }

    #[test]
    fn mismatched_lengths_are_rejected_before_writing() {
        let mut destination = Vec::new();
        let fixed = FrameSize::Fixed(4);
        assert!(write_packed_frame(&mut destination, fixed, &[1, 2]).is_err());
        assert!(write_packed_frame(&mut destination, fixed, &[1; 5]).is_err());
        assert!(destination.is_empty());
        write_packed_frame(
            &mut destination,
            FrameSize::Compressed { maximum: 4 },
            &[1, 2],
        )
        .unwrap();
        assert_eq!(destination, [1, 2]);
    }

    #[test]
    fn short_write_is_not_retried() {
        let mut writer = std::io::Cursor::new([0u8; 2]);
        let result = write_packed_frame(&mut writer, FrameSize::Fixed(4), &[1; 4]);
        assert!(matches!(result, Err(DriverError::OperationFailed(_))));
    }
}
