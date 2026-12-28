use super::*;

#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub at_us: i64,
    pub bgr: Bytes,
}

#[derive(serde::Deserialize, Default, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    #[default]
    Png,
    Raw,
}

#[derive(Clone)]
pub enum Image {
    Raw(Frame),
    Png(Bytes),
}

impl Image {
    pub fn content_type(&self) -> &'static str {
        match self {
            Self::Raw(_) => "application/octet-stream",
            Self::Png(_) => "image/png",
        }
    }

    pub fn into_bytes(self) -> Bytes {
        match self {
            Self::Raw(frame) => frame.bgr,
            Self::Png(data) => data,
        }
    }
}

pub(super) fn fit(
    width: u32,
    height: u32,
    max_width: Option<u32>,
    max_height: Option<u32>,
) -> (u32, u32) {
    let w = max_width.unwrap_or(width).min(width).max(1);
    let h = max_height.unwrap_or(height).min(height).max(1);
    // 切り捨て前にどちらの辺が制約になるか判定する。
    let numerator = height as u64 * w as u64;
    if numerator <= h as u64 * width as u64 {
        let scaled_height = numerator / width as u64;
        (w, scaled_height.max(1) as u32)
    } else {
        (((width as u64 * h as u64 / height as u64) as u32).max(1), h)
    }
}

pub(super) fn swap_rb(data: &mut [u8]) {
    let (pixels, _) = data.as_chunks_mut::<3>();
    for pixel in pixels {
        pixel.swap(0, 2)
    }
}

impl Frame {
    pub fn resize(self, max_width: Option<u32>, max_height: Option<u32>) -> Self {
        let (width, height) = fit(self.width, self.height, max_width, max_height);
        if (width, height) == (self.width, self.height) {
            return self;
        }
        let (source, _) = self.bgr.as_chunks::<3>();
        let mut pixels = Vec::with_capacity(width as usize * height as usize);
        let indices: Vec<_> = (0..width as usize)
            .map(|x| x * self.width as usize / width as usize)
            .collect();
        for y in 0..height as usize {
            let start = (y * self.height as usize / height as usize) * self.width as usize;
            let row = &source[start..start + self.width as usize];
            pixels.extend(indices.iter().map(|&x| row[x]));
        }
        Self {
            width,
            height,
            at_us: self.at_us,
            bgr: pixels.into_flattened().into(),
        }
    }

    pub fn encode(self, format: ImageFormat) -> Result<Image> {
        match format {
            ImageFormat::Raw => Ok(Image::Raw(self)),
            ImageFormat::Png => {
                let mut data = Vec::new();
                self.write_png(&mut data, png::Compression::Fast)
                    .map_err(|e| Error::new(crate::Code::Internal, e))?;
                Ok(Image::Png(data.into()))
            }
        }
    }

    pub fn write_png(
        self,
        output: impl std::io::Write,
        compression: png::Compression,
    ) -> std::io::Result<()> {
        // 共有中の画素はコピーし、単独所有できる縮小バッファは再利用する。
        let mut rgb = Vec::from(self.bgr);
        swap_rb(&mut rgb);
        let mut encoder = png::Encoder::new(output, self.width, self.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(compression);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&rgb)?;
        writer.finish()?;
        Ok(())
    }
}
