#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::{
    __m128i, _mm_loadu_si128, _mm_setr_epi8, _mm_shuffle_epi8, _mm_storeu_si128,
};

#[cfg(target_arch = "aarch64")]
use std::arch::aarch64::{uint8x16_t, vld1q_u8, vqtbl1q_u8, vst1q_u8};

use image::{ImageBuffer, RgbaImage};
use windows::Win32::{
    Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        GetDIBits, GetObjectW, HBITMAP, SelectObject,
    },
    UI::WindowsAndMessaging::{GetIconInfoExW, HICON, ICONINFOEXW},
};
use windows_core::Owned;

use crate::error::Result;

pub fn convert_hicon_to_rgba_image(hicon: &HICON) -> Result<RgbaImage> {
    unsafe {
        let mut icon_info = ICONINFOEXW {
            cbSize: std::mem::size_of::<ICONINFOEXW>() as u32,
            ..Default::default()
        };

        if !GetIconInfoExW(*hicon, &mut icon_info).as_bool() {
            return Err("Failed to get icon info".into());
        }

        let _hbm_mask = (!icon_info.hbmMask.is_invalid()).then(|| Owned::new(icon_info.hbmMask));
        let _hbm_color = (!icon_info.hbmColor.is_invalid()).then(|| Owned::new(icon_info.hbmColor));

        if !icon_info.hbmColor.is_invalid() {
            let (width, height, mut buffer) = read_hbitmap_bgra(icon_info.hbmColor)?;
            let has_non_zero_alpha = buffer.chunks_exact(4).any(|p| p[3] > 0);
            let mask_buffer = if !has_non_zero_alpha && !icon_info.hbmMask.is_invalid() {
                read_hbitmap_bgra(icon_info.hbmMask)
                    .ok()
                    .filter(|(mw, mh, _)| *mw == width && *mh == height)
                    .map(|(_, _, buf)| buf)
            } else {
                None
            };

            fix_alpha_channel(buffer.as_mut_slice(), mask_buffer.as_deref());
            bgra_to_rgba(buffer.as_mut_slice());

            return ImageBuffer::from_raw(width, height, buffer)
                .ok_or_else(|| "Failed to create image buffer".into());
        }

        if icon_info.hbmMask.is_invalid() {
            return Err("Icon has neither color nor mask bitmap".into());
        }

        let (width, total_height, mask_buf) = read_hbitmap_bgra(icon_info.hbmMask)?;
        if total_height >= 2 && total_height % 2 == 0 {
            let height = total_height / 2;
            let row_bytes = (width as usize) * 4;
            let half_bytes = (height as usize) * row_bytes;
            let mut rgba = vec![0u8; half_bytes];
            for i in 0..(width as usize) * (height as usize) {
                let and_masked = mask_buf[i * 4] != 0;
                let xor_b = mask_buf[half_bytes + i * 4];
                let xor_g = mask_buf[half_bytes + i * 4 + 1];
                let xor_r = mask_buf[half_bytes + i * 4 + 2];
                if !(and_masked && xor_b == 0 && xor_g == 0 && xor_r == 0) {
                    rgba[i * 4] = xor_r;
                    rgba[i * 4 + 1] = xor_g;
                    rgba[i * 4 + 2] = xor_b;
                    rgba[i * 4 + 3] = 255;
                }
            }
            ImageBuffer::from_raw(width, height, rgba)
                .ok_or_else(|| "Failed to create image buffer".into())
        } else if total_height == 1 {
            let mut rgba = vec![0u8; (width as usize) * 4];
            for i in 0..(width as usize) {
                if mask_buf[i * 4] == 0 {
                    rgba[i * 4 + 3] = 255;
                }
            }
            ImageBuffer::from_raw(width, 1, rgba)
                .ok_or_else(|| "Failed to create image buffer".into())
        } else {
            Err("Invalid monochrome icon mask height".into())
        }
    }
}

#[allow(dead_code)]
pub fn convert_hbitmap_to_rgba_image(hbitmap: HBITMAP) -> Result<RgbaImage> {
    let (width, height, mut buffer) = read_hbitmap_bgra(hbitmap)?;
    fix_alpha_channel(buffer.as_mut_slice(), None);
    bgra_to_rgba(buffer.as_mut_slice());
    ImageBuffer::from_raw(width, height, buffer)
        .ok_or_else(|| "Failed to create image buffer".into())
}

fn read_hbitmap_bgra(hbitmap: HBITMAP) -> Result<(u32, u32, Vec<u8>)> {
    unsafe {
        let mut bitmap = BITMAP::default();
        if GetObjectW(
            hbitmap.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bitmap as *mut _ as *mut _),
        ) == 0
        {
            return Err("Failed to get bitmap info".into());
        }

        let width = bitmap.bmWidth;
        let height = bitmap.bmHeight.abs();
        if width <= 0 || height <= 0 {
            return Err("Invalid bitmap dimensions".into());
        }

        let hdc_screen = CreateCompatibleDC(None);
        let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
        let hbm_old = SelectObject(hdc_mem, hbitmap.into());

        let mut bmp_info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // Negative for top-down bitmap
                biPlanes: 1,
                biBitCount: 32, // 4 bytes per pixel
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut buffer = vec![0u8; (width as usize) * (height as usize) * 4];

        let dibits_result = GetDIBits(
            hdc_mem,
            hbitmap,
            0,
            height as u32,
            Some(buffer.as_mut_ptr() as *mut _),
            &mut bmp_info,
            DIB_RGB_COLORS,
        );

        // Cleanup GDI always, even on error
        SelectObject(hdc_mem, hbm_old);
        let _ = DeleteDC(hdc_mem);
        let _ = DeleteDC(hdc_screen);

        if dibits_result == 0 {
            return Err("Failed to get dibits".into());
        }

        Ok((width as u32, height as u32, buffer))
    }
}

fn fix_alpha_channel(buffer: &mut [u8], and_mask: Option<&[u8]>) {
    let pixels = buffer.len() / 4;
    let mut has_non_zero_alpha = false;
    let mut has_varying_alpha = false;

    // Verify the alpha channel
    for i in 0..pixels {
        let alpha = buffer[i * 4 + 3];
        if alpha > 0 {
            has_non_zero_alpha = true;
        }
        if alpha > 0 && alpha < 255 {
            has_varying_alpha = true;
            break;
        }
    }

    // if all alpha values are 0, apply Win32 AND mask when available, otherwise force opaque
    if !has_non_zero_alpha {
        if let Some(mask) = and_mask.filter(|m| m.len() == buffer.len()) {
            for i in 0..pixels {
                let b = buffer[i * 4];
                let g = buffer[i * 4 + 1];
                let r = buffer[i * 4 + 2];
                let masked = mask[i * 4] != 0;
                // Win32 icon blit rule: (screen & mask) ^ color
                buffer[i * 4 + 3] = if masked && b == 0 && g == 0 && r == 0 {
                    0
                } else {
                    255
                };
            }
        } else {
            for i in 0..pixels {
                buffer[i * 4 + 3] = 255;
            }
        }
    }
    // if there is premultiplied alpha
    else if has_varying_alpha {
        for i in 0..pixels {
            let alpha = buffer[i * 4 + 3];
            if alpha > 0 && alpha < 255 {
                let alpha_f = alpha as f32 / 255.0;
                let b = ((buffer[i * 4] as f32 / alpha_f).min(255.0)) as u8;
                let g = ((buffer[i * 4 + 1] as f32 / alpha_f).min(255.0)) as u8;
                let r = ((buffer[i * 4 + 2] as f32 / alpha_f).min(255.0)) as u8;
                buffer[i * 4] = b;
                buffer[i * 4 + 1] = g;
                buffer[i * 4 + 2] = r;
            }
        }
    }
}

/// Convert BGRA to RGBA
///
/// Uses SIMD to go fast
#[cfg(target_arch = "x86_64")]
fn bgra_to_rgba(data: &mut [u8]) {
    // The shuffle mask for converting BGRA -> RGBA
    let mask: __m128i = unsafe {
        _mm_setr_epi8(
            2, 1, 0, 3, // First pixel
            6, 5, 4, 7, // Second pixel
            10, 9, 8, 11, // Third pixel
            14, 13, 12, 15, // Fourth pixel
        )
    };
    // For each 16-byte chunk in your data
    for chunk in data.chunks_exact_mut(16) {
        let mut vector = unsafe { _mm_loadu_si128(chunk.as_ptr() as *const __m128i) };
        vector = unsafe { _mm_shuffle_epi8(vector, mask) };
        unsafe { _mm_storeu_si128(chunk.as_mut_ptr() as *mut __m128i, vector) };
    }
}

// Uses NEON intrinsics to go fast
#[cfg(target_arch = "aarch64")]
fn bgra_to_rgba(data: &mut [u8]) {
    // The shuffle mask for converting BGRA -> RGBA
    let maskplain: [u8; 16] = [
        2, 1, 0, 3, // First pixel
        6, 5, 4, 7, // Second pixel
        10, 9, 8, 11, // Third pixel
        14, 13, 12, 15, // Fourth pixel
    ];
    // The shuffle mask for the conversion in NEON intrinsics
    let mask: uint8x16_t = unsafe { vld1q_u8(maskplain.as_ptr()) };
    // For each 16-byte chunk in your data
    for chunk in data.chunks_exact_mut(16) {
        let mut vector: uint8x16_t = unsafe { vld1q_u8(chunk.as_ptr()) };
        vector = unsafe { vqtbl1q_u8(vector, mask) };
        unsafe { vst1q_u8(chunk.as_mut_ptr(), vector) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use windows::Win32::{
        Graphics::Gdi::{CreateBitmap, DeleteObject},
        UI::WindowsAndMessaging::{CreateIcon, CreateIconIndirect, DestroyIcon, ICONINFO},
    };

    #[test]
    fn transparent_masked_color_hicon_decodes_with_zero_alpha() {
        let width = 28;
        let height = 28;
        let color = vec![0u8; (width * height * 4) as usize];
        // 1bpp WORD-aligned stride for 28px width is 4 bytes/row.
        let mask = vec![0xFFu8; (4 * height) as usize];

        unsafe {
            let hbm_color =
                CreateBitmap(width, height, 1, 32, Some(color.as_ptr() as *const c_void));
            let hbm_mask = CreateBitmap(width, height, 1, 1, Some(mask.as_ptr() as *const c_void));
            assert!(!hbm_color.is_invalid());
            assert!(!hbm_mask.is_invalid());

            let info = ICONINFO {
                fIcon: true.into(),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: hbm_mask,
                hbmColor: hbm_color,
            };
            let hicon = CreateIconIndirect(&info).unwrap();
            let _ = DeleteObject(hbm_color.into());
            let _ = DeleteObject(hbm_mask.into());

            let image = convert_hicon_to_rgba_image(&hicon).unwrap();
            let _ = DestroyIcon(hicon);

            assert_eq!(image.dimensions(), (28, 28));
            assert!(image.pixels().all(|p| p[3] == 0));
        }
    }

    #[test]
    fn legacy_rgb_hicon_applies_and_mask_transparency() {
        let width = 16;
        let height = 16;
        let mut color = vec![0u8; (width * height * 4) as usize];
        // Top half: opaque solid blue in BGRA with A=0 (legacy RGB icon)
        for y in 0..8 {
            for x in 0..16 {
                let idx = ((y * 16 + x) * 4) as usize;
                color[idx] = 255; // B
                color[idx + 1] = 0; // G
                color[idx + 2] = 0; // R
                color[idx + 3] = 0; // A
            }
        }
        // Bottom half: black color + AND mask = 0xFF => transparent
        // 1bpp WORD-aligned stride for 16px width is 2 bytes/row.
        let mut mask = vec![0x00u8; (2 * height) as usize];
        for row in 8..16 {
            let idx = (row * 2) as usize;
            mask[idx] = 0xFF;
            mask[idx + 1] = 0xFF;
        }

        unsafe {
            let hbm_color =
                CreateBitmap(width, height, 1, 32, Some(color.as_ptr() as *const c_void));
            let hbm_mask = CreateBitmap(width, height, 1, 1, Some(mask.as_ptr() as *const c_void));
            assert!(!hbm_color.is_invalid());
            assert!(!hbm_mask.is_invalid());

            let info = ICONINFO {
                fIcon: true.into(),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: hbm_mask,
                hbmColor: hbm_color,
            };
            let hicon = CreateIconIndirect(&info).unwrap();
            let _ = DeleteObject(hbm_color.into());
            let _ = DeleteObject(hbm_mask.into());

            let image = convert_hicon_to_rgba_image(&hicon).unwrap();
            let _ = DestroyIcon(hicon);

            assert_eq!(image.dimensions(), (16, 16));
            assert_eq!(image.get_pixel(0, 0).0, [0, 0, 255, 255]);
            assert_eq!(image.get_pixel(15, 7).0, [0, 0, 255, 255]);
            assert_eq!(image.get_pixel(0, 8).0, [0, 0, 0, 0]);
            assert_eq!(image.get_pixel(15, 15).0, [0, 0, 0, 0]);
        }
    }

    #[test]
    fn monochrome_blank_hicon_decodes_with_zero_alpha() {
        let and_ff = [0xFFu8; 32]; // 16x16 1bpp (2 bytes/row * 16 rows)
        let xor_00 = [0x00u8; 32];

        unsafe {
            let hicon = CreateIcon(None, 16, 16, 1, 1, and_ff.as_ptr(), xor_00.as_ptr()).unwrap();
            let image = convert_hicon_to_rgba_image(&hicon).unwrap();
            let _ = DestroyIcon(hicon);

            assert_eq!(image.dimensions(), (16, 16));
            assert!(image.pixels().all(|p| p[3] == 0));
        }
    }

    #[test]
    fn argb_hicon_preserves_per_pixel_alpha() {
        let width = 16;
        let height = 16;
        let mut color = vec![0u8; (width * height * 4) as usize];
        // Pixel (0,0): opaque [R=200, G=150, B=100, A=255]
        color[0] = 100;
        color[1] = 150;
        color[2] = 200;
        color[3] = 255;
        let mask = vec![0x00u8; (2 * height) as usize];

        unsafe {
            let hbm_color =
                CreateBitmap(width, height, 1, 32, Some(color.as_ptr() as *const c_void));
            let hbm_mask = CreateBitmap(width, height, 1, 1, Some(mask.as_ptr() as *const c_void));
            assert!(!hbm_color.is_invalid());
            assert!(!hbm_mask.is_invalid());

            let info = ICONINFO {
                fIcon: true.into(),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: hbm_mask,
                hbmColor: hbm_color,
            };
            let hicon = CreateIconIndirect(&info).unwrap();
            let _ = DeleteObject(hbm_color.into());
            let _ = DeleteObject(hbm_mask.into());

            let image = convert_hicon_to_rgba_image(&hicon).unwrap();
            let _ = DestroyIcon(hicon);

            assert_eq!(image.dimensions(), (16, 16));
            assert_eq!(image.get_pixel(0, 0).0, [200, 150, 100, 255]);
            assert_eq!(image.get_pixel(1, 0).0, [0, 0, 0, 0]);
        }
    }
}
