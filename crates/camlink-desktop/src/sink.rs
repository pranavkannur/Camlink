use anyhow::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Yuyv,
    #[allow(dead_code)]
    Nv12,
}

impl PixelFormat {
    pub fn frame_byte_len(self, width: u32, height: u32) -> usize {
        let pixels = (width as usize) * (height as usize);
        match self {
            Self::Yuyv => pixels * 2,     // 2 bytes per pixel
            Self::Nv12 => pixels * 3 / 2, // 1.5 bytes per pixel
        }
    }
}

pub struct VideoFrame<'a> {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub data: &'a [u8],
}

pub trait VirtualCameraSink: Send {
    fn current_size(&self) -> (u32, u32);
    fn configure(&mut self, width: u32, height: u32, format: PixelFormat) -> Result<()>;
    fn write_frame(&mut self, frame: &VideoFrame<'_>) -> Result<()>;
}

impl VirtualCameraSink for Box<dyn VirtualCameraSink> {
    fn current_size(&self) -> (u32, u32) {
        (**self).current_size()
    }

    fn configure(&mut self, width: u32, height: u32, format: PixelFormat) -> Result<()> {
        (**self).configure(width, height, format)
    }

    fn write_frame(&mut self, frame: &VideoFrame<'_>) -> Result<()> {
        (**self).write_frame(frame)
    }
}

/// Fallback sink used when `/dev/video10` (`v4l2loopback`) is not loaded yet.
pub struct NullSink {
    width: u32,
    height: u32,
}

impl NullSink {
    pub fn new() -> Self {
        Self { width: 0, height: 0 }
    }
}

impl VirtualCameraSink for NullSink {
    fn current_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn configure(&mut self, width: u32, height: u32, _format: PixelFormat) -> Result<()> {
        self.width = width;
        self.height = height;
        Ok(())
    }

    fn write_frame(&mut self, _frame: &VideoFrame<'_>) -> Result<()> {
        Ok(())
    }
}