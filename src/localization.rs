use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Globalization::GetUserDefaultUILanguage;

pub const LANGS: [&str; 4] = ["en", "ru", "uk", "zh"];

pub const LANG_NAMES: [(&str, &str); 4] = [
    ("en", "English"),
    ("ru", "Русский"),
    ("uk", "Українська"),
    ("zh", "简体中文"),
];

static CURRENT: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    StatusOn,
    StatusOff,
    Enable,
    Disable,
    Exit,
    Settings,
    RestoreOnExit,
    Notifications,
    CheckUpdates,
    AutoUpdateCheck,
    UpdateAvailable,
    UpToDate,
    NoReleases,
    UpdateCheckFailed,
    OpenReleasesPage,
    Language,
    Hotkey,
    Custom,
    PressKeys,
    CancelHint,
    HotkeySet,
    HotkeyFailed,
    HotkeyBusy,
    CannotScheme,
    CannotConfirm,
    NotApplied,
    TurboEnabled,
    TurboDisabled,
    AlreadyRunning,
    Autostart,
    AutostartOn,
    AutostartOff,
    AutostartError,
    CaptureNone,
    PowerModeOverride,
    Disabled,
    HotkeyUnsupported,
    HotkeyDisabled,
    StartupFailed,
    ShowTemperature,
    TemperatureUnit,
    Celsius,
    Fahrenheit,
    TemperatureUnavailable,
}

pub fn translations(key: Key) -> [&'static str; 4] {
    match key {
        Key::StatusOn => [
            "Turbo Boost: On",
            "Turbo Boost: Включен",
            "Turbo Boost: Увімкнено",
            "Turbo Boost: 已启用",
        ],
        Key::StatusOff => [
            "Turbo Boost: Off",
            "Turbo Boost: Выключен",
            "Turbo Boost: Вимкнено",
            "Turbo Boost: 已禁用",
        ],
        Key::Enable => ["Enable", "Включить", "Увімкнути", "启用"],
        Key::Disable => ["Disable", "Выключить", "Вимкнути", "禁用"],
        Key::Exit => ["Exit", "Выход", "Вихід", "退出"],
        Key::Settings => ["Settings", "Настройки", "Налаштування", "设置"],
        Key::RestoreOnExit => [
            "Enable Turbo Boost on exit",
            "Включать Turbo Boost при выходе",
            "Вмикати Turbo Boost під час виходу",
            "退出时启用 Turbo Boost",
        ],
        Key::Notifications => [
            "Push notifications on mode change",
            "Пуш-уведомления при смене режима",
            "Пуш-сповіщення при зміні режиму",
            "模式切换时推送通知",
        ],
        Key::CheckUpdates => [
            "Check for updates",
            "Проверить обновления",
            "Перевірити оновлення",
            "检查更新",
        ],
        Key::AutoUpdateCheck => [
            "Check for updates automatically",
            "Проверять обновления автоматически",
            "Перевіряти оновлення автоматично",
            "自动检查更新",
        ],
        Key::UpdateAvailable => [
            "Update available:",
            "Доступно обновление:",
            "Доступне оновлення:",
            "有可用更新：",
        ],
        Key::UpToDate => [
            "You have the latest version.",
            "У вас последняя версия.",
            "У вас остання версія.",
            "已是最新版本。",
        ],
        Key::NoReleases => [
            "No releases published yet.",
            "Релизы ещё не опубликованы.",
            "Релізи ще не опубліковані.",
            "还没有发布版本。",
        ],
        Key::UpdateCheckFailed => [
            "Update check failed (no connection?).",
            "Не удалось проверить обновления (нет сети?).",
            "Не вдалося перевірити оновлення (немає мережі?).",
            "检查更新失败（无网络连接？）",
        ],
        Key::OpenReleasesPage => [
            "Open the releases page?",
            "Открыть страницу релизов?",
            "Відкрити сторінку релізів?",
            "打开发布页面？",
        ],
        Key::Language => ["Language", "Язык", "Мова", "语言"],
        Key::Hotkey => ["Hotkey", "Горячая клавиша", "Гаряча клавіша", "快捷键"],
        Key::Custom => ["Custom...", "Своя...", "Власна...", "自定义..."],
        Key::PressKeys => [
            "Press the new hotkey combination...",
            "Нажмите новое сочетание клавиш...",
            "Натисніть нову комбінацію клавіш...",
            "请按下新的快捷键组合...",
        ],
        Key::CancelHint => [
            "Esc to cancel",
            "Esc — отмена",
            "Esc — скасувати",
            "按 Esc 取消",
        ],
        Key::HotkeySet => [
            "Hotkey set:",
            "Сочетание задано:",
            "Комбінацію встановлено:",
            "快捷键已设置：",
        ],
        Key::HotkeyFailed => [
            "Failed to register hotkey (combination busy). Use the tray menu instead.",
            "Не удалось зарегистрировать горячую клавишу (сочетание занято). Управление через меню трея.",
            "Не вдалося зареєструвати гарячу клавішу (комбінація зайнята). Керуйте через меню трею.",
            "注册快捷键失败（组合键被占用）。请改用托盘菜单。",
        ],
        Key::HotkeyBusy => [
            "Combination is already in use by another program.",
            "Сочетание уже занято другой программой.",
            "Комбінація вже зайнята іншою програмою.",
            "该组合键已被其他程序占用。",
        ],
        Key::CannotScheme => [
            "Failed to get the active power scheme.",
            "Не удалось получить активную схему питания.",
            "Не вдалося отримати активну схему живлення.",
            "无法获取当前电源方案。",
        ],
        Key::CannotConfirm => [
            "Failed to confirm the state.",
            "Не удалось подтвердить состояние.",
            "Не вдалося підтвердити стан.",
            "无法确认状态。",
        ],
        Key::NotApplied => [
            "Value was not applied (firmware/OEM or XTU overriding).",
            "Значение не применилось (прошивка/OEM или XTU переопределяет).",
            "Значення не застосувалося (прошивка/OEM або XTU перевизначає).",
            "设置未生效（固件/OEM 或 XTU 覆盖）。",
        ],
        Key::TurboEnabled => [
            "Turbo Boost: enabled",
            "Turbo Boost: включен",
            "Turbo Boost: увімкнено",
            "Turbo Boost: 已启用",
        ],
        Key::TurboDisabled => [
            "Turbo Boost: disabled",
            "Turbo Boost: выключен",
            "Turbo Boost: вимкнено",
            "Turbo Boost: 已禁用",
        ],
        Key::AlreadyRunning => [
            "Turbo Toggle is already running.",
            "Turbo Toggle уже запущен.",
            "Turbo Toggle вже запущено.",
            "Turbo Toggle 已在运行。",
        ],
        Key::Autostart => ["Run at startup", "Автозапуск", "Автозапуск", "开机自启动"],
        Key::AutostartOn => [
            "Autostart enabled",
            "Автозапуск включен",
            "Автозапуск увімкнено",
            "开机自启动已启用",
        ],
        Key::AutostartOff => [
            "Autostart disabled",
            "Автозапуск выключен",
            "Автозапуск вимкнено",
            "开机自启动已禁用",
        ],
        Key::AutostartError => [
            "Failed to change autostart",
            "Не удалось изменить автозапуск",
            "Не вдалося змінити автозапуск",
            "更改自启动设置失败",
        ],
        Key::CaptureNone => [
            "No hotkey captured.",
            "Сочетание не захвачено.",
            "Комбінацію не захоплено.",
            "未捕获到快捷键。",
        ],
        Key::PowerModeOverride => [
            "Power mode overrides the boost setting.",
            "Режим электропитания перекрывает настройку boost.",
            "Режим живлення перевизначає налаштування boost.",
            "电源模式覆盖了 Turbo Boost 设置。",
        ],
        Key::Disabled => ["Disabled", "Отключена", "Вимкнена", "已禁用"],
        Key::HotkeyUnsupported => [
            "— not supported",
            "— не поддерживается",
            "— не підтримується",
            "— 不支持",
        ],
        Key::HotkeyDisabled => [
            "Hotkey disabled.",
            "Горячая клавиша отключена.",
            "Гарячу клавішу вимкнено.",
            "快捷键已禁用。",
        ],
        Key::StartupFailed => [
            "Failed to start Turbo Toggle. See the log in %LOCALAPPDATA%\\TurboToggle.",
            "Не удалось запустить Turbo Toggle. Подробности в журнале %LOCALAPPDATA%\\TurboToggle.",
            "Не вдалося запустити Turbo Toggle. Подробиці в журналі %LOCALAPPDATA%\\TurboToggle.",
            "Turbo Toggle 启动失败。详见 %LOCALAPPDATA%\\TurboToggle 中的日志。",
        ],
        Key::ShowTemperature => [
            "Show CPU temperature",
            "Показывать температуру CPU",
            "Показувати температуру CPU",
            "显示 CPU 温度",
        ],
        Key::TemperatureUnit => [
            "Temperature unit",
            "Единица температуры",
            "Одиниця температури",
            "温度单位",
        ],
        Key::Celsius => [
            "Celsius (°C)",
            "Цельсий (°C)",
            "Цельсій (°C)",
            "摄氏度 (°C)",
        ],
        Key::Fahrenheit => [
            "Fahrenheit (°F)",
            "Фаренгейт (°F)",
            "Фаренгейт (°F)",
            "华氏度 (°F)",
        ],
        Key::TemperatureUnavailable => [
            "CPU temperature unavailable",
            "Температура CPU недоступна",
            "Температура CPU недоступна",
            "CPU 温度不可用",
        ],
    }
}

pub fn tr(key: Key) -> &'static str {
    let index = CURRENT.load(Ordering::Relaxed).min(LANGS.len() - 1);
    translations(key)[index]
}

pub fn language() -> &'static str {
    LANGS[CURRENT.load(Ordering::Relaxed).min(LANGS.len() - 1)]
}

pub fn set_language(code: &str) {
    if let Some(index) = LANGS.iter().position(|lang| *lang == code) {
        CURRENT.store(index, Ordering::Relaxed);
    }
}

pub fn is_supported(code: &str) -> bool {
    LANGS.contains(&code)
}

pub fn lang_name(code: &str) -> &'static str {
    LANG_NAMES
        .iter()
        .find(|(lang, _)| *lang == code)
        .map(|(_, name)| *name)
        .unwrap_or("English")
}

pub fn detect() -> &'static str {
    let lang = unsafe { GetUserDefaultUILanguage() } & 0x3FF;
    match lang {
        0x19 => "ru",
        0x22 => "uk",
        0x04 => "zh",
        _ => "en",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: &[Key] = &[
        Key::StatusOn,
        Key::StatusOff,
        Key::Enable,
        Key::Disable,
        Key::Exit,
        Key::Settings,
        Key::RestoreOnExit,
        Key::Notifications,
        Key::CheckUpdates,
        Key::AutoUpdateCheck,
        Key::UpdateAvailable,
        Key::UpToDate,
        Key::NoReleases,
        Key::UpdateCheckFailed,
        Key::OpenReleasesPage,
        Key::Language,
        Key::Hotkey,
        Key::Custom,
        Key::PressKeys,
        Key::CancelHint,
        Key::HotkeySet,
        Key::HotkeyFailed,
        Key::HotkeyBusy,
        Key::CannotScheme,
        Key::CannotConfirm,
        Key::NotApplied,
        Key::TurboEnabled,
        Key::TurboDisabled,
        Key::AlreadyRunning,
        Key::Autostart,
        Key::AutostartOn,
        Key::AutostartOff,
        Key::AutostartError,
        Key::CaptureNone,
        Key::PowerModeOverride,
        Key::Disabled,
        Key::HotkeyUnsupported,
        Key::HotkeyDisabled,
        Key::StartupFailed,
        Key::ShowTemperature,
        Key::TemperatureUnit,
        Key::Celsius,
        Key::Fahrenheit,
        Key::TemperatureUnavailable,
    ];

    #[test]
    fn every_key_has_four_non_empty_translations() {
        for key in ALL {
            let values = translations(*key);
            for value in values {
                assert!(!value.trim().is_empty(), "{key:?} has an empty translation");
            }
        }
    }
}
