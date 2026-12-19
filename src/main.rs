#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod daemon;
mod desktop;
mod i18n;
mod icon;
mod install;
mod ipc;
mod monitor;
mod player;
mod tray;
mod ui;

use config::AppConfig;

fn main() {
    daemon::crash::install();
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let args: Vec<String> = std::env::args().collect();

    if let Some(pos) = args.iter().position(|a| a == "--video") {
        if let Some(path) = args.get(pos + 1) {
            let p = path.clone();
            let _ = AppConfig::update_on_disk(|cfg| {
                cfg.video_path = p.clone();
                cfg.add_to_library(&p);
            });
            if ipc::send_command("RELOAD").is_some() {
                return;
            }
        }
    }

    if args.iter().any(|a| a == "--install") {
        let autostart = args.iter().any(|a| a == "--autostart");
        let launch = !args.iter().any(|a| a == "--no-launch");
        let _ = install::install_self(autostart, launch);
        return;
    }

    if args.iter().any(|a| a == "--uninstall") {
        let silent = args.iter().any(|a| a == "--silent");
        let keep_cfg = args.iter().any(|a| a == "--keep-config");
        let _ = install::uninstall_self(!keep_cfg, !silent);
        return;
    }

    if let Some(pos) = args.iter().position(|a| a == "--optimize") {
        if let Some(path) = args.get(pos + 1) {
            let cfg = AppConfig::load();
            if args.get(pos + 2).is_some_and(|s| s.eq_ignore_ascii_case("auto")) {
                match player::transcode::optimize_adaptive(
                    path, cfg.playback_mode, cfg.prefer_igpu, None,
                ) {
                    Ok(out) => println!("OPTIMIZED: {}", out.display()),
                    Err(e) => eprintln!("OPTIMIZE_ERR: {e}"),
                }
                return;
            }
            let preset = args
                .get(pos + 2)
                .map(|s| config::ImportResolution::from_str(s))
                .unwrap_or(cfg.import_resolution);
            let crop = if cfg.transcode_crop_to_cover && cfg.scale_mode == config::ScaleMode::Cover
            {
                desktop::primary_monitor().map(|m| player::transcode::TranscodeCropSpec {
                    monitor_w: m.width().max(2) as u32,
                    monitor_h: m.height().max(2) as u32,
                    cover_offset_x: cfg.cover_offset_for(path),
                    cover_offset_y: cfg.cover_offset_y_for(path),
                })
            } else {
                None
            };
            let opts = player::transcode::TranscodeOptions {
                crop,
                bitrate_percent: cfg.transcode_bitrate_percent,
            };
            match player::transcode::transcode_to_mp4_with_options(path, preset, opts, None, 0) {
                Ok(out) => println!("OPTIMIZED: {}", out.display()),
                Err(e) => eprintln!("OPTIMIZE_ERR: {e}"),
            }
        }
        return;
    }

    if args.iter().any(|a| a == "--settings") {
        let auto_start_daemon = !args.iter().any(|a| a == "--from-daemon" || a == "--no-daemon");
        ui::run_settings_window(auto_start_daemon);
        return;
    }

    if let Some(pos) = args.iter().position(|a| a == "--pack-trailer") {
        let Some(mp4) = args.get(pos + 1) else {
            eprintln!("Usage: tinyflow --pack-trailer <default_2k.mp4> <out.exe>");
            std::process::exit(2);
        };
        let Some(out) = args.get(pos + 2) else {
            eprintln!("Usage: tinyflow --pack-trailer <default_2k.mp4> <out.exe>");
            std::process::exit(2);
        };
        let exe = std::env::current_exe().expect("current_exe");
        match config::pack_exe_with_trailer(&exe, std::path::Path::new(mp4), std::path::Path::new(out)) {
            Ok(bytes) => println!("PACKED_TRAILER: {} ({} bytes)", out, bytes),
            Err(e) => {
                eprintln!("PACK_TRAILER_ERR: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if let Some(pos) = args.iter().position(|a| a == "--self-test") {
        let video = args.get(pos + 1).map(|s| s.as_str()).unwrap_or("");
        daemon::self_test::run_self_test(video);
        return;
    }

    let silent = args.iter().any(|a| a == "--silent" || a == "--background");
    daemon::run_daemon(silent);
}

