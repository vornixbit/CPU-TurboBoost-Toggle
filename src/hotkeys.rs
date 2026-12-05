pub const MOD_ALT: u32 = 0x1;
pub const MOD_CONTROL: u32 = 0x2;
pub const MOD_SHIFT: u32 = 0x4;
pub const MOD_WIN: u32 = 0x8;
pub const MOD_ALL: u32 = MOD_ALT | MOD_CONTROL | MOD_SHIFT | MOD_WIN;

pub const VK_F23: u32 = 0x86;

pub const PRESETS: &[(&str, u32, u32)] = &[
    ("Ctrl+Alt+B", MOD_CONTROL | MOD_ALT, 0x42),
    ("Ctrl+Alt+T", MOD_CONTROL | MOD_ALT, 0x54),
    ("Ctrl+Shift+B", MOD_CONTROL | MOD_SHIFT, 0x42),
    ("Ctrl+Shift+T", MOD_CONTROL | MOD_SHIFT, 0x54),
    ("F9", 0, 0x78),
    ("Copilot key", MOD_SHIFT | MOD_WIN, 0x86),
];

pub fn key_name(vk: u32) -> String {
    if (0x30..=0x39).contains(&vk) {
        return char::from_u32(vk).unwrap_or('?').to_string();
    }
    if (0x41..=0x5A).contains(&vk) {
        return char::from_u32(vk).unwrap_or('?').to_string();
    }
    if (0x70..=0x87).contains(&vk) {
        return format!("F{}", vk - 0x70 + 1);
    }
    if (0x60..=0x69).contains(&vk) {
        return format!("Num{}", vk - 0x60);
    }
    let name = match vk {
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0D => "Enter",
        0x1B => "Esc",
        0x20 => "Space",
        0x21 => "PgUp",
        0x22 => "PgDn",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x2D => "Insert",
        0x2E => "Delete",
        0x13 => "Pause",
        0x14 => "CapsLock",
        0x5B => "LWin",
        0x5C => "RWin",
        0x5D => "Apps",
        0x90 => "NumLock",
        0x91 => "Scroll",
        0x6A => "Num*",
        0x6B => "Num+",
        0x6D => "Num-",
        0x6E => "Num.",
        0x6F => "Num/",
        0xBA => ";",
        0xBB => "=",
        0xBC => ",",
        0xBD => "-",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "`",
        0xDB => "[",
        0xDC => "\\",
        0xDD => "]",
        0xDE => "'",
        _ => return format!("0x{vk:X}"),
    };
    name.to_owned()
}

pub fn mods_to_string(mods: u32) -> String {
    let parts = [
        (MOD_CONTROL, "Ctrl"),
        (MOD_ALT, "Alt"),
        (MOD_SHIFT, "Shift"),
        (MOD_WIN, "Win"),
    ];
    let mut out = String::new();
    for (bit, name) in parts {
        if mods & bit != 0 {
            if !out.is_empty() {
                out.push('+');
            }
            out.push_str(name);
        }
    }
    out
}

pub fn to_string(mods: u32, vk: u32) -> String {
    let mods = mods_to_string(mods & MOD_ALL);
    if mods.is_empty() {
        key_name(vk)
    } else {
        format!("{mods}+{}", key_name(vk))
    }
}

pub fn is_copilot(mods: u32, vk: u32) -> bool {
    vk == VK_F23 && (mods == (MOD_SHIFT | MOD_WIN) || mods == 0)
}

pub fn display_name(mods: u32, vk: u32) -> String {
    if is_copilot(mods, vk) {
        "Copilot key".to_owned()
    } else {
        to_string(mods, vk)
    }
}

pub fn is_supported_combo(mods: u32, vk: u32) -> bool {
    vk != 0
        && vk != 0x5D
        && vk <= 0xDE
        && (mods & !MOD_ALL) == 0
        && !(mods == MOD_WIN && vk == 0x42)
        && (mods != 0 || (0x70..=0x87).contains(&vk))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names() {
        assert_eq!(key_name(0x30), "0");
        assert_eq!(key_name(0x41), "A");
        assert_eq!(key_name(0x70), "F1");
        assert_eq!(key_name(0x87), "F24");
        assert_eq!(key_name(0x60), "Num0");
        assert_eq!(mods_to_string(0), "");
        assert_eq!(mods_to_string(MOD_CONTROL | MOD_ALT), "Ctrl+Alt");
    }

    #[test]
    fn supported_combinations() {
        assert!(is_supported_combo(MOD_CONTROL | MOD_ALT, 0x42));
        assert!(is_supported_combo(0, 0x70));
        assert!(is_copilot(MOD_SHIFT | MOD_WIN, 0x86));
        assert!(is_copilot(0, 0x86));
        assert!(!is_supported_combo(MOD_CONTROL | MOD_ALT, 0x5D));
        assert!(!is_supported_combo(MOD_CONTROL | MOD_ALT, 0xDF));
        assert!(!is_supported_combo(0, 0x42));
        assert!(!is_supported_combo(MOD_WIN, 0x42));
        assert!(!is_supported_combo(0x40, 0x42));
    }
}
