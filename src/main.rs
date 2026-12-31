#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod aec;
mod audio;
mod bootstrap;
mod config;
mod debug_log;
mod earcon;
mod engine;
mod format;
mod handsfree;
mod helper_client;
mod hotkey;
mod json;
mod launcher;
mod llm;
mod math;
mod output;
mod palette;
mod phonetic;
mod ui;
mod win_util;

use std::process::ExitCode;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MessageBoxW,
};

fn show_msg(title: &str, body: &str, icon: u32) {
    let t = win_util::wide(title);
    let b = win_util::wide(body);
    unsafe {
        MessageBoxW(ptr::null_mut(), b.as_ptr(), t.as_ptr(), MB_OK | icon);
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some((mode, rest)) = args.split_first()
        && let Some(code) = palette::try_dispatch_subcommand(mode, rest)
    {
        return code;
    }

    let mutex_name = win_util::wide("Local\\TinyAsrDictateMutex");
    let mutex = unsafe { CreateMutexW(ptr::null(), 1, mutex_name.as_ptr()) };
    if mutex.is_null() {
        return ExitCode::FAILURE;
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        show_msg(
            "TinyASR Dictate",
            "TinyASR Dictate is already running in the system tray.",
            MB_ICONINFORMATION,
        );
        unsafe {
            CloseHandle(mutex);
        }
        return ExitCode::SUCCESS;
    }

    let models_dir = bootstrap::ensure_models_dir();
    if let Err(err) = bootstrap::bootstrap_models(&models_dir) {
        show_msg(
            "TinyASR Dictate — Model Setup Failed",
            &format!("{err}\n\nModels folder: {}", models_dir.display()),
            MB_ICONERROR,
        );
        unsafe {
            CloseHandle(mutex);
        }
        return ExitCode::FAILURE;
    }

    let registry = match engine::ModelRegistry::scan(&models_dir) {
        Ok(r) => r,
        Err(err) => {
            show_msg("TinyASR Dictate", &err, MB_ICONERROR);
            unsafe {
                CloseHandle(mutex);
            }
            return ExitCode::FAILURE;
        }
    };
    let available_langs = registry.available_langs();
    let has_lid = models_dir.join("tinylid.bin").is_file();

    let mut cfg = config::Config::load();
    if cfg.lang_mode == "auto" && !has_lid {
        cfg.lang_mode = registry.default_lang();
    } else if cfg.lang_mode != "auto" && registry.path_for_lang(&cfg.lang_mode).is_none() {
        cfg.lang_mode = registry.default_lang();
    }

    let notify_hwnd = Arc::new(AtomicIsize::new(0));
    let debug_logger = Arc::new(debug_log::DebugLogger::new(cfg.debug_log));
    let pending_hf_jobs = Arc::new(AtomicUsize::new(0));
    let chatter_strikes = Arc::new(AtomicUsize::new(0));
    let tts = Arc::new(helper_client::TtsController::new());
    let (worker_tx, worker_handle) = engine::spawn_worker(
        models_dir.clone(),
        cfg.threads,
        Arc::clone(&notify_hwnd),
        Arc::clone(&debug_logger),
        Arc::clone(&pending_hf_jobs),
        Arc::clone(&chatter_strikes),
        Arc::clone(&tts),
    );

    let mut hwnd_raw: isize = 0;
    let main_hwnd = match ui::run(
        cfg.clone(),
        models_dir,
        available_langs,
        has_lid,
        worker_tx.clone(),
        Arc::clone(&notify_hwnd),
        Arc::clone(&debug_logger),
        Arc::clone(&pending_hf_jobs),
        Arc::clone(&chatter_strikes),
        Arc::clone(&tts),
        &mut hwnd_raw,
    ) {
        Ok(h) => h,
        Err(err) => {
            show_msg("TinyASR Dictate", &err, MB_ICONERROR);
            let _ = worker_tx.send(engine::EngineCmd::Shutdown);
            let _ = worker_handle.join();
            unsafe {
                CloseHandle(mutex);
            }
            return ExitCode::FAILURE;
        }
    };

    notify_hwnd.store(hwnd_raw, Ordering::Release);

    let hook = match hotkey::HotkeyHook::install(main_hwnd, cfg.hotkey_vk) {
        Ok(h) => h,
        Err(err) => {
            show_msg("TinyASR Dictate", &err, MB_ICONERROR);
            let _ = worker_tx.send(engine::EngineCmd::Shutdown);
            let _ = worker_handle.join();
            unsafe {
                CloseHandle(mutex);
            }
            return ExitCode::FAILURE;
        }
    };

    ui::message_loop();

    drop(hook);
    tts.stop();
    let _ = worker_tx.send(engine::EngineCmd::Shutdown);
    let _ = worker_handle.join();
    unsafe {
        CloseHandle(mutex);
    }
    ExitCode::SUCCESS
}
