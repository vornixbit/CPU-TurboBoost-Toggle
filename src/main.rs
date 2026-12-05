#![windows_subsystem = "windows"]

mod app;
mod autostart;
mod capture;
mod config;
mod copilot;
mod hotkeys;
mod http;
mod json;
mod localization;
mod log;
mod power;
mod safe_file;
mod single_instance;
mod temp_icon;
mod temperature;
mod updater;
mod win;

use std::cell::RefCell;

use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, TranslateMessage,
};

fn main() {
    log::init();
    std::panic::set_hook(Box::new(|info| {
        log::error(format!("panic: {info}"));
        app::restore_on_panic();
    }));

    let mut config = config::load();
    let detected_language = !localization::is_supported(&config.lang);
    if detected_language {
        config.lang = localization::detect().to_owned();
    }
    localization::set_language(&config.lang);

    let Some(_instance) = single_instance::SingleInstance::acquire() else {
        win::message_box_ok(
            localization::tr(localization::Key::AlreadyRunning),
            app::APP_NAME,
        );
        log::shutdown();
        return;
    };
    if detected_language {
        let _ = config::save(&config);
    }

    let application = RefCell::new(app::App::new(config));
    let application_pointer = &application as *const RefCell<app::App>;
    if !application.borrow_mut().init(application_pointer) {
        win::message_box_error(
            localization::tr(localization::Key::StartupFailed),
            app::APP_NAME,
        );
        log::shutdown();
        return;
    }

    let mut message = MSG::default();
    loop {
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        if app::take_session_end() {
            application.borrow_mut().session_end();
            break;
        }
        if app::take_exit_request() {
            application.borrow_mut().exit_app();
            break;
        }
        application.borrow_mut().drain_deferred();
    }

    application.borrow_mut().shutdown();
    log::shutdown();
}
