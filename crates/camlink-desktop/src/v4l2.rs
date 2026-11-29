use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::io::AsRawFd;
use anyhow::{Context, Result, bail};
use crate::sink::{PixelFormat, VideoFrame, VirtualCameraSink};

const V4L2_BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
const V4L2_FIELD_NONE: u32 = 1;
const V4L2_PIX_FMT_YUYV: u32 = u32::from_le_bytes(*b"YUYV");
const V4L2_PIX_FMT_NV12: u32 = u32::from_le_bytes(*b"NV12");

// Linux _IOWR('V', 5, struct v4l2_format)
const VIDIOC_S_FMT: usize =
    (3 << 30) | (std::mem::size_of::<V4l2Format>() << 16) | ((b'V' as usize) << 8) | 5;

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
union V4l2FormatUnion {
    pix: V4l2PixFormat,
    raw_data: [u8; 200],
    _align: *const std::ffi::c_void,
}

#[repr(C)]
struct V4l2Format {
    type_: u32,
    fmt: V4l2FormatUnion,
}

pub struct V4l2Sink {
    file: File,
    width: u32,
    height: u32,
    format: PixelFormat,
}

impl V4l2Sink {
    pub fn open(device_path: &str) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(device_path)
            .with_context(|| format!("failed to open {device_path} (is v4l2loopback loaded?)"))?;

        Ok(Self {
            file,
            width: 0,
            height: 0,
            format: PixelFormat::Yuyv,
        })
    }
}

impl VirtualCameraSink for V4l2Sink {
    fn configure(&mut self, width: u32, height: u32, format: PixelFormat) -> Result<()> {
        let fourcc = match format {
            PixelFormat::Yuyv => V4L2_PIX_FMT_YUYV,
            PixelFormat::Nv12 => V4L2_PIX_FMT_NV12,
        };
        let bytesperline = match format {
            PixelFormat::Yuyv => width * 2,
            PixelFormat::Nv12 => width,
        };
        let sizeimage = format.frame_byte_len(width, height) as u32;

        let mut fmt = V4l2Format {
            type_: V4L2_BUF_TYPE_VIDEO_OUTPUT,
            fmt: V4l2FormatUnion {
                raw_data: [0u8; 200],
            },
        };

        fmt.fmt.pix = V4l2PixFormat {
            width,
            height,
            pixelformat: fourcc,
            field: V4L2_FIELD_NONE,
            bytesperline,
            sizeimage,
            colorspace: 0,
            priv_: 0,
            flags: 0,
            ycbcr_enc: 0,
            quantization: 0,
            xfer_func: 0,
        };

        let res = unsafe { libc::ioctl(self.file.as_raw_fd(), VIDIOC_S_FMT as _, &mut fmt) };
        if res < 0 {
            return Err(io::Error::last_os_error())
                .context("VIDIOC_S_FMT failed on v4l2loopback device");
        }

        self.width = width;
        self.height = height;
        self.format = format;
        Ok(())
    }

    fn write_frame(&mut self, frame: &VideoFrame<'_>) -> Result<()> {
        if frame.width != self.width || frame.height != self.height || frame.format != self.format {
            self.configure(frame.width, frame.height, frame.format)?;
        }

        let expected = self.format.frame_byte_len(self.width, self.height);
        if frame.data.len() != expected {
            bail!(
                "frame byte length mismatch: got {}, expected {expected}",
                frame.data.len()
            );
        }

        self.file.write_all(frame.data)?;
        Ok(())
    }
    fn current_size(&self) -> (u32, u32) {
            (self.width, self.height)
        }
}