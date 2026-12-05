use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;

use windows::Win32::Foundation::{COLORREF, HWND, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, CLIP_DEFAULT_PRECIS, CreateBitmap, CreateCompatibleDC,
    CreateDIBSection, CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DIB_RGB_COLORS,
    DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FillRect,
    GdiFlush, GetTextExtentPoint32W, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, HPEN,
    OUT_DEFAULT_PRECIS, PS_SOLID, RoundRect, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, GetSystemMetrics, HICON, ICONINFO, SM_CXSMICON,
};
use windows::core::BOOL;

use crate::temperature::Severity;
use crate::win;

const OUTLINE_SMALL: [(i32, i32); 4] = [(-1, 0), (1, 0), (0, -1), (0, 1)];
const OUTLINE_LARGE: [(i32, i32); 8] = [
    (-1, -1),
    (0, -1),
    (1, -1),
    (-1, 0),
    (1, 0),
    (-1, 1),
    (0, 1),
    (1, 1),
];

pub struct IconHandle(HICON);

impl IconHandle {
    pub fn raw(&self) -> HICON {
        self.0
    }
}

impl Drop for IconHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { DestroyIcon(self.0) };
        }
    }
}

pub fn icon_size(hwnd: HWND) -> i32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let dpi = if dpi == 0 { 96 } else { dpi };
    let mut size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) };
    if size <= 0 {
        size = unsafe { GetSystemMetrics(SM_CXSMICON) };
    }
    size.clamp(16, 48)
}

pub fn label(value: i32) -> String {
    value.to_string()
}

pub fn render(value: i32, severity: Severity, size: i32) -> Option<IconHandle> {
    render_text(&label(value), severity, size)
}

pub fn render_unavailable(size: i32) -> Option<IconHandle> {
    render_text("--", Severity::Unavailable, size)
}

fn render_text(text: &str, severity: Severity, size: i32) -> Option<IconHandle> {
    let size = size.clamp(16, 48);
    let mut resources = Resources::default();
    let mut bits = null_mut();

    unsafe {
        resources.dc = CreateCompatibleDC(None);
        if resources.dc.0.is_null() {
            return None;
        }

        let mut bitmap = BITMAPINFO::default();
        bitmap.bmiHeader.biSize =
            size_of::<windows::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
        bitmap.bmiHeader.biWidth = size;
        bitmap.bmiHeader.biHeight = -size;
        bitmap.bmiHeader.biPlanes = 1;
        bitmap.bmiHeader.biBitCount = 32;
        bitmap.bmiHeader.biCompression = BI_RGB.0;
        resources.color = CreateDIBSection(
            Some(resources.dc),
            &bitmap,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        )
        .ok()?;
        if bits.is_null() {
            return None;
        }
        resources.old_bitmap = SelectObject(resources.dc, resources.color.into());

        let radius = (size / 4).max(2);
        let stride = (size as usize).div_ceil(16) * 2;
        let mut mask = vec![0u8; stride * size as usize];
        for y in 0..size {
            for x in 0..size {
                if !inside_rounded_rect(x, y, size, radius) {
                    let row = (size - 1 - y) as usize;
                    mask[row * stride + x as usize / 8] |= 1 << (7 - (x % 8));
                }
            }
        }
        resources.mask = CreateBitmap(size, size, 1, 1, Some(mask.as_ptr() as *const c_void));
        if resources.mask.0.is_null() {
            return None;
        }

        resources.brush = CreateSolidBrush(background(severity));
        resources.pen = CreatePen(PS_SOLID, 1, border());
        if resources.brush.0.is_null() || resources.pen.0.is_null() {
            return None;
        }
        resources.old_brush = SelectObject(resources.dc, resources.brush.into());
        resources.old_pen = SelectObject(resources.dc, resources.pen.into());
        let fill = RECT {
            left: 0,
            top: 0,
            right: size,
            bottom: size,
        };
        let _ = FillRect(resources.dc, &fill, resources.brush);
        let _ = RoundRect(resources.dc, 0, 0, size, size, radius * 2, radius * 2);

        let face = win::wide("Segoe UI");
        let units: Vec<u16> = text.encode_utf16().collect();
        let max_width = size - 1;
        let max_height = size - 1;
        let min_font_height = 6;
        let mut font_height = ((size * 10 / 16) - 1).max(6);
        loop {
            let font = CreateFontW(
                -font_height,
                0,
                0,
                0,
                700,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                win::pcwstr(&face),
            );
            if font.0.is_null() {
                return None;
            }
            let old_font = SelectObject(resources.dc, font.into());

            let mut measured = SIZE::default();
            let _ = GetTextExtentPoint32W(resources.dc, &units, &mut measured);
            if (measured.cx <= max_width && measured.cy <= max_height)
                || font_height <= min_font_height
            {
                resources.font = font;
                resources.old_font = old_font;
                break;
            }

            let _ = SelectObject(resources.dc, old_font);
            let _ = DeleteObject(font.into());
            font_height -= 1;
        }

        let _ = SetBkMode(resources.dc, TRANSPARENT);
        let mut draw_units: Vec<u16> = units.clone();
        let outline = if size < 24 {
            OUTLINE_SMALL.as_slice()
        } else {
            OUTLINE_LARGE.as_slice()
        };
        for &(dx, dy) in outline {
            let _ = SetTextColor(resources.dc, COLORREF(0x00101010));
            let mut rect = RECT {
                left: dx,
                top: dy,
                right: size + dx,
                bottom: size + dy,
            };
            let _ = DrawTextW(
                resources.dc,
                &mut draw_units,
                &mut rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
        let _ = SetTextColor(resources.dc, COLORREF(0x00FFFFFF));
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: size,
            bottom: size,
        };
        let _ = DrawTextW(
            resources.dc,
            &mut draw_units,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );

        let _ = GdiFlush();
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, (size * size * 4) as usize);
        for y in 0..size {
            for x in 0..size {
                let index = ((y * size + x) * 4) as usize;
                if inside_rounded_rect(x, y, size, radius) {
                    pixels[index + 3] = 255;
                } else {
                    pixels[index] = 0;
                    pixels[index + 1] = 0;
                    pixels[index + 2] = 0;
                    pixels[index + 3] = 0;
                }
            }
        }

        let _ = SelectObject(resources.dc, resources.old_bitmap);
        resources.old_bitmap = HGDIOBJ::default();

        let info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: resources.mask,
            hbmColor: resources.color,
        };
        CreateIconIndirect(&info).ok().map(IconHandle)
    }
}

pub fn inside_rounded_rect(x: i32, y: i32, size: i32, radius: i32) -> bool {
    let left = radius;
    let right = size - 1 - radius;
    let top = radius;
    let bottom = size - 1 - radius;
    if x >= left && x <= right {
        return true;
    }
    if y >= top && y <= bottom {
        return true;
    }
    let center_x = if x < left { left } else { right };
    let center_y = if y < top { top } else { bottom };
    let dx = x - center_x;
    let dy = y - center_y;
    dx * dx + dy * dy <= radius * radius
}

fn background(severity: Severity) -> COLORREF {
    let (red, green, blue) = match severity {
        Severity::Normal => (29, 78, 216),
        Severity::Warm => (24, 122, 51),
        Severity::Hot => (194, 65, 12),
        Severity::Critical => (185, 28, 28),
        Severity::Unavailable => (107, 114, 128),
    };
    rgb(red, green, blue)
}

fn border() -> COLORREF {
    rgb(20, 20, 20)
}

fn rgb(red: u8, green: u8, blue: u8) -> COLORREF {
    COLORREF(red as u32 | ((green as u32) << 8) | ((blue as u32) << 16))
}

#[derive(Default)]
struct Resources {
    dc: HDC,
    color: HBITMAP,
    mask: HBITMAP,
    font: HFONT,
    brush: HBRUSH,
    pen: HPEN,
    old_bitmap: HGDIOBJ,
    old_font: HGDIOBJ,
    old_brush: HGDIOBJ,
    old_pen: HGDIOBJ,
}

impl Drop for Resources {
    fn drop(&mut self) {
        unsafe {
            if !self.dc.0.is_null() {
                if !self.font.0.is_null() {
                    let _ = SelectObject(self.dc, self.old_font);
                }
                if !self.brush.0.is_null() {
                    let _ = SelectObject(self.dc, self.old_brush);
                }
                if !self.pen.0.is_null() {
                    let _ = SelectObject(self.dc, self.old_pen);
                }
                if !self.color.0.is_null() && !self.old_bitmap.0.is_null() {
                    let _ = SelectObject(self.dc, self.old_bitmap);
                }
            }
            if !self.font.0.is_null() {
                let _ = DeleteObject(self.font.into());
            }
            if !self.brush.0.is_null() {
                let _ = DeleteObject(self.brush.into());
            }
            if !self.pen.0.is_null() {
                let _ = DeleteObject(self.pen.into());
            }
            if !self.color.0.is_null() {
                let _ = DeleteObject(self.color.into());
            }
            if !self.mask.0.is_null() {
                let _ = DeleteObject(self.mask.into());
            }
            if !self.dc.0.is_null() {
                let _ = DeleteDC(self.dc);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_digits_only() {
        assert_eq!(label(59), "59");
        assert_eq!(label(-9), "-9");
        assert_eq!(label(-40), "-40");
        assert_eq!(label(-100), "-100");
        assert_eq!(label(100), "100");
        assert_eq!(label(138), "138");
        assert_eq!(label(999), "999");
        assert_eq!(label(1000), "1000");
    }

    #[test]
    fn rounded_rect_keeps_the_center_and_cuts_the_corners() {
        assert!(inside_rounded_rect(8, 8, 16, 3));
        assert!(!inside_rounded_rect(0, 0, 16, 3));
        assert!(inside_rounded_rect(3, 3, 16, 3));
    }

    #[test]
    fn renders_icons_without_panicking() {
        for (value, severity) in [
            (59, Severity::Normal),
            (100, Severity::Hot),
            (-9, Severity::Warm),
        ] {
            let icon = render(value, severity, 16).expect("failed to render an icon");
            assert!(!icon.raw().is_invalid());
        }
        let icon = render_unavailable(16).expect("failed to render the unavailable icon");
        assert!(!icon.raw().is_invalid());

        for size in [24, 32, 48] {
            let icon = render(59, Severity::Normal, size).expect("failed to render a large icon");
            assert!(!icon.raw().is_invalid());
            let icon = render_unavailable(size).expect("failed to render a large unavailable icon");
            assert!(!icon.raw().is_invalid());
        }
    }

    #[test]
    fn severity_colors_are_distinct() {
        assert_ne!(background(Severity::Normal), background(Severity::Warm));
        assert_ne!(background(Severity::Warm), background(Severity::Hot));
        assert_ne!(background(Severity::Hot), background(Severity::Critical));
        assert_ne!(
            background(Severity::Critical),
            background(Severity::Unavailable)
        );
    }
}
