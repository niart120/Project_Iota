//! 汎用映像を走査線順の BGR24 に変換する。
use std::io;
use yuv::{YuvRange, YuvStandardMatrix};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pixel {
    Yuyv,
    Nv12,
    Mjpeg,
    Rgb24,
    Bgr24,
}

impl Pixel {
    // 非圧縮形式の最小行バイト数と、色差面を含む行数。
    pub(super) fn plane_layout(self, width: u32, height: u32) -> Option<(usize, usize)> {
        Some(match self {
            Pixel::Rgb24 | Pixel::Bgr24 => (width as usize * 3, height as usize),
            Pixel::Yuyv => (width.div_ceil(2) as usize * 4, height as usize),
            Pixel::Nv12 => (
                width.next_multiple_of(2) as usize,
                (height + height.div_ceil(2)) as usize,
            ),
            Pixel::Mjpeg => return None,
        })
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Yuyv => "YUYV",
            Self::Nv12 => "NV12",
            Self::Mjpeg => "MJPEG",
            Self::Rgb24 => "RGB24",
            Self::Bgr24 => "BGR24",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Color {
    pub matrix: YuvStandardMatrix,
    pub range: YuvRange,
}

impl Default for Color {
    fn default() -> Self {
        Self {
            matrix: YuvStandardMatrix::Bt709,
            range: YuvRange::Limited,
        }
    }
}

fn invalid(reason: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_string())
}

pub(super) fn decode(
    pixel: Pixel,
    width: u32,
    height: u32,
    stride: u32,
    src: &[u8],
    color: Color,
) -> io::Result<Vec<u8>> {
    if width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .unwrap_or(0)
        == 0
    {
        return Err(invalid("映像の寸法が不正です"));
    }
    let row = width as usize * 3;
    let len = row * height as usize;
    let pitch = stride as usize;
    let Color { matrix, range } = color;
    if let Some((min_row, rows)) = pixel.plane_layout(width, height)
        && (pitch < min_row || src.len() < pitch * (rows - 1) + min_row)
    {
        return Err(invalid("映像バッファが短すぎます"));
    }
    match pixel {
        Pixel::Mjpeg => decode_jpeg(width, height, src, len),
        Pixel::Rgb24 | Pixel::Bgr24 => {
            let mut out = Vec::with_capacity(len);
            for line in src.chunks(pitch).take(height as usize) {
                out.extend_from_slice(&line[..row]);
            }
            if pixel == Pixel::Rgb24 {
                super::swap_rb(&mut out)
            }
            Ok(out)
        }
        Pixel::Yuyv => {
            let mut out = vec![0; len];
            let image = yuv::YuvPackedImage {
                width,
                height,
                yuy: src,
                yuy_stride: stride,
            };
            yuv::yuyv422_to_bgr(&image, &mut out, width * 3, range, matrix).map_err(invalid)?;
            Ok(out)
        }
        Pixel::Nv12 => {
            let (y_plane, uv_plane) = src
                .split_at_checked(pitch * height as usize)
                .ok_or_else(|| invalid("NV12 の輝度面が短すぎます"))?;
            let mut out = vec![0; len];
            let image = yuv::YuvBiPlanarImage {
                width,
                height,
                y_plane,
                uv_plane,
                y_stride: stride,
                uv_stride: stride,
            };
            yuv::yuv_nv12_to_bgr(
                &image,
                &mut out,
                width * 3,
                range,
                matrix,
                yuv::YuvConversionMode::Balanced,
            )
            .map_err(invalid)?;
            Ok(out)
        }
    }
}

fn decode_jpeg(width: u32, height: u32, src: &[u8], len: usize) -> io::Result<Vec<u8>> {
    use zune_jpeg::{
        JpegDecoder,
        zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
    };
    let options = DecoderOptions::default()
        .set_max_width(width as usize)
        .set_max_height(height as usize)
        .jpeg_set_out_colorspace(ColorSpace::BGR);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(src), options);
    decoder.decode_headers().map_err(invalid)?;
    let info = decoder
        .info()
        .ok_or_else(|| invalid("JPEG ヘッダーがありません"))?;
    if u32::from(info.width) != width || u32::from(info.height) != height {
        return Err(invalid("MJPEG の寸法が一致しません"));
    }
    let frame = decoder.decode().map_err(invalid)?;
    if frame.len() != len {
        return Err(invalid("MJPEG の出力サイズが一致しません"));
    }
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(pixel: Pixel, w: u32, h: u32, stride: u32, data: &[u8]) -> io::Result<Vec<u8>> {
        super::decode(pixel, w, h, stride, data, Color::default())
    }

    #[test]
    fn yuv_uses_selected_matrix_and_range() {
        for (pixel, src) in [
            (Pixel::Yuyv, &[63, 102, 63, 240, 63, 102, 63, 240][..]),
            (Pixel::Nv12, &[63, 63, 63, 63, 102, 240][..]),
        ] {
            let convert = |color| {
                super::decode(
                    pixel,
                    2,
                    2,
                    if pixel == Pixel::Yuyv { 4 } else { 2 },
                    src,
                    color,
                )
                .unwrap()
            };
            let red = convert(Color::default());
            assert!(red[0] < 4 && red[1] < 4 && red[2] > 251);
            assert!(
                convert(Color {
                    matrix: YuvStandardMatrix::Bt601,
                    ..Color::default()
                })[2]
                    < 240
            );
            assert!(
                convert(Color {
                    range: YuvRange::Full,
                    ..Color::default()
                })[2]
                    < 248
            );
        }
    }

    #[test]
    fn packed_rgb_and_yuv_frames_drop_row_padding() {
        let bgr = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        for (pixel, expected) in [
            (Pixel::Bgr24, bgr),
            (Pixel::Rgb24, [3, 2, 1, 6, 5, 4, 9, 8, 7, 12, 11, 10]),
        ] {
            let data = [1, 2, 3, 4, 5, 6, 99, 99, 7, 8, 9, 10, 11, 12, 42, 42];
            assert_eq!(decode(pixel, 2, 2, 8, &data).unwrap(), expected);
        }
        for (pixel, data) in [
            (
                Pixel::Yuyv,
                &[16, 128, 235, 128, 0, 0, 16, 128, 235, 128, 0, 0][..],
            ),
            (
                Pixel::Nv12,
                &[
                    16, 235, 0, 0, 0, 0, 16, 235, 0, 0, 0, 0, 128, 128, 0, 0, 0, 0,
                ][..],
            ),
        ] {
            let frame = decode(pixel, 2, 2, 6, data).unwrap();
            assert_eq!(frame.len(), 12);
            for row in frame.as_chunks::<6>().0 {
                assert!(row[..3].iter().all(|&v| v < 3));
                assert!(row[3..].iter().all(|&v| v > 252));
            }
            assert!(decode(pixel, 2, 2, 6, &data[..5]).is_err());
        }
    }

    #[test]
    fn jpeg_must_match_negotiated_dimensions() {
        let mut jpeg = vec![];
        jpeg_encoder::Encoder::new(&mut jpeg, 95)
            .encode(&[255, 0, 0].repeat(64), 8, 8, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        let data = decode(Pixel::Mjpeg, 8, 8, 0, &jpeg).unwrap();
        assert_eq!(data.len(), 8 * 8 * 3);
        assert!(data[0] < 10 && data[2] > 240);
        assert!(decode(Pixel::Mjpeg, 8, 9, 0, &jpeg).is_err());
        assert!(decode(Pixel::Mjpeg, 8, 8, 0, &jpeg[..10]).is_err());
    }
}
