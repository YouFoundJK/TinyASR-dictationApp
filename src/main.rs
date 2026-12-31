#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod aec;
mod audio;
mod bootstrap;
mod config;
mod debug_log;
mod engine;
mod format;
mod handsfree;
mod hotkey;
mod launcher;
mod output;
mod phonetic;
mod ui;

use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MessageBoxW,
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn show_msg(title: &str, body: &str, icon: u32) {
    let t = wide(title);
    let b = wide(body);
    unsafe {
        MessageBoxW(ptr::null_mut(), b.as_ptr(), t.as_ptr(), MB_OK | icon);
    }
}

fn main() {
    let mutex_name = wide("Local\\TinyAsrDictateMutex");
    let mutex = unsafe { CreateMutexW(ptr::null(), 1, mutex_name.as_ptr()) };
    if mutex.is_null() {
        return;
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
        return;
    }

    let models_dir = bootstrap::ensure_models_dir();
    if let Err(err) = bootstrap::bootstrap_models(&models_dir) {
        show_msg(
            "TinyASR Dictate — Model Setup Failed",
            &format!(
                "{err}\n\nModels folder: {}",
                models_dir.display()
            ),
            MB_ICONERROR,
        );
        unsafe {
            CloseHandle(mutex);
        }
        return;
    }

    let registry = match engine::ModelRegistry::scan(&models_dir) {
        Ok(r) => r,
        Err(err) => {
            show_msg("TinyASR Dictate", &err, MB_ICONERROR);
            unsafe {
                CloseHandle(mutex);
            }
            return;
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
    let (worker_tx, worker_handle) = engine::spawn_worker(
        models_dir.clone(),
        cfg.threads,
        Arc::clone(&notify_hwnd),
        Arc::clone(&debug_logger),
        Arc::clone(&pending_hf_jobs),
        Arc::clone(&chatter_strikes),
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
            return;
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
            return;
        }
    };

    ui::message_loop();

    drop(hook);
    let _ = worker_tx.send(engine::EngineCmd::Shutdown);
    let _ = worker_handle.join();
    unsafe {
        CloseHandle(mutex);
    }
}
