use windows::Win32::Foundation::{GetLastError, HINSTANCE};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    HICON, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, LoadImageW, MB_ICONERROR, MB_ICONINFORMATION,
    MB_OK, MB_YESNO, MESSAGEBOX_RESULT, MESSAGEBOX_STYLE, MessageBoxW,
};
use windows::core::PCWSTR;

pub const TOOLTIP_MAX_UNITS: usize = 127;

pub fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn wide_raw(value: &str) -> Vec<u16> {
    value.encode_utf16().collect()
}

pub fn pcwstr(value: &[u16]) -> PCWSTR {
    PCWSTR(value.as_ptr())
}

pub fn pcwstr_id(id: u16) -> PCWSTR {
    PCWSTR(id as usize as *const u16)
}

pub unsafe fn hinstance() -> HINSTANCE {
    match unsafe { GetModuleHandleW(None) } {
        Ok(module) => HINSTANCE(module.0),
        Err(_) => HINSTANCE(std::ptr::null_mut()),
    }
}

pub unsafe fn load_icon(id: u16) -> HICON {
    let handle = unsafe {
        LoadImageW(
            Some(hinstance()),
            pcwstr_id(id),
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        )
    }
    .unwrap_or_default();
    HICON(handle.0)
}

pub fn last_error() -> u32 {
    unsafe { GetLastError().0 }
}

pub fn scale(value: i32, dpi: u32) -> i32 {
    ((value as i64 * dpi as i64) / 96) as i32
}

pub fn message_box(text: &str, caption: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let text = wide(text);
    let caption = wide(caption);
    unsafe { MessageBoxW(None, pcwstr(&text), pcwstr(&caption), style) }
}

pub fn message_box_ok(text: &str, caption: &str) {
    message_box(text, caption, MB_OK | MB_ICONINFORMATION);
}

pub fn message_box_error(text: &str, caption: &str) {
    message_box(text, caption, MB_OK | MB_ICONERROR);
}

pub fn message_box_yes_no(text: &str, caption: &str) -> bool {
    message_box(text, caption, MB_YESNO | MB_ICONINFORMATION)
        == windows::Win32::UI::WindowsAndMessaging::IDYES
}

fn is_combining(unit: u16) -> bool {
    matches!(
        unit,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x0900..=0x0903
            | 0x093A..=0x094F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
    )
}

pub fn truncate_tooltip(text: &str) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= TOOLTIP_MAX_UNITS {
        return text.to_owned();
    }
    let mut cut = TOOLTIP_MAX_UNITS - 1;
    if cut > 0
        && (0xD800..=0xDBFF).contains(&units[cut - 1])
        && cut < units.len()
        && (0xDC00..=0xDFFF).contains(&units[cut])
    {
        cut -= 1;
    }
    while cut > 0 && is_combining(units[cut - 1]) {
        cut -= 1;
    }
    if cut == 0 {
        cut = TOOLTIP_MAX_UNITS - 1;
    }
    let mut result = String::from_utf16_lossy(&units[..cut]);
    result.push('\u{2026}');
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_is_nul_terminated() {
        let value = wide("GET");
        assert_eq!(value.last(), Some(&0));
        assert_eq!(wide_raw("GET"), vec![b'G' as u16, b'E' as u16, b'T' as u16]);
    }

    #[test]
    fn tooltip_short_text_is_unchanged() {
        assert_eq!(truncate_tooltip("short"), "short");
    }

    #[test]
    fn tooltip_does_not_leave_a_dangling_combining_mark() {
        let text = "a\u{0301}".repeat(200);
        let cut = truncate_tooltip(&text);
        let units = cut.encode_utf16().collect::<Vec<_>>();
        assert_eq!(units.last(), Some(&(0x2026u16)));
        let before = units[units.len() - 2];
        assert!(!is_combining(before));
    }

    #[test]
    fn tooltip_is_capped_and_keeps_surrogates() {
        let text = "🚀".repeat(80);
        let cut = truncate_tooltip(&text);
        assert_eq!(cut.encode_utf16().count(), TOOLTIP_MAX_UNITS);
        assert!(cut.ends_with('…'));
        assert!(!cut.chars().any(|c| c == '\u{FFFD}'));
    }
}
