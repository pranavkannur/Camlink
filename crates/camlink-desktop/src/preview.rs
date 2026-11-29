pub struct PreviewFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Downscales YUYV directly to a small BGRA preview buffer (skips full-res RGB entirely).
pub fn yuyv_to_downscaled_bgra(
    yuyv: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> PreviewFrame {
    let mut bgra = Vec::with_capacity((dst_w * dst_h * 4) as usize);

    for dy in 0..dst_h {
        let sy = (dy * src_h) / dst_h;
        let row_offset = (sy * src_w * 2) as usize;

        for dx in 0..dst_w {
            let sx = (dx * src_w) / dst_w;
            let pair_offset = row_offset + ((sx & !1) * 2) as usize;

            let y = if sx % 2 == 0 {
                yuyv[pair_offset] as i32
            } else {
                yuyv[pair_offset + 2] as i32
            };
            let u = yuyv[pair_offset + 1] as i32 - 128;
            let v = yuyv[pair_offset + 3] as i32 - 128;

            let c = y - 16;
            let r = ((298 * c + 409 * v + 128) >> 8).clamp(0, 255) as u8;
            let g = ((298 * c - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u8;
            let b = ((298 * c + 516 * u + 128) >> 8).clamp(0, 255) as u8;

            bgra.extend_from_slice(&[b, g, r, 255]);
        }
    }

    PreviewFrame {
        width: dst_w,
        height: dst_h,
        bgra,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscales_yuyv_to_expected_bgra_bytes() {
        let src_w = 16;
        let src_h = 8;
        let yuyv = vec![128u8; (src_w * src_h * 2) as usize];
        let frame = yuyv_to_downscaled_bgra(&yuyv, src_w, src_h, 8, 4);
        assert_eq!(frame.width, 8);
        assert_eq!(frame.height, 4);
        assert_eq!(frame.bgra.len(), 8 * 4 * 4);
        assert_eq!(frame.bgra[3], 255);
    }
}