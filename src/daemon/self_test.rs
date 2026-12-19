use std::time::Duration;

use windows::core::w;
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_LITE, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;

use crate::desktop::host::probe_desktop_anchor;
use crate::desktop::primary_monitor;
use crate::player::gpu::GpuContext;
use crate::player::{current_working_set_mb, set_eco_qos, set_low_memory_priority};
use crate::{config, i18n, player};

/// Non-invasive hardware pipeline verification (prints GPU, D3D11VA decode, MPO/VPBlt path & RAM).
pub fn run_self_test(video_path: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
            eprintln!("MFStartup failed");
            CoUninitialize();
            return;
        }
    }

    let eco_ok = set_eco_qos(true);
    let mem_prio_ok = set_low_memory_priority();
    let anchor = probe_desktop_anchor();
    let primary = primary_monitor();
    println!("=== TinyFlow Self-Test ===");
    println!("System Lang    : {:?}", i18n::detect_system_language());
    println!("EcoQoS / LowMem: eco={eco_ok}, low_mem_prio={mem_prio_ok}");
    println!("Desktop topo   : {}", anchor.topology.label());
    if let Some(ref m) = primary {
        println!(
            "Primary display: {} {}x{} dpi={}",
            m.device_name,
            m.width(),
            m.height(),
            m.dpi
        );
    }

    let gpu = match GpuContext::new_for_display(true, primary.as_ref().map(|m| m.rect)) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("GpuContext::new failed: {e}");
            unsafe {
                let _ = MFShutdown();
                CoUninitialize();
            }
            return;
        }
    };
    println!(
        "GPU Adapter    : {} (low_power={}, d3d11va={}, hdr_display={})",
        gpu.adapter_name,
        gpu.is_low_power_gpu,
        gpu.has_video_support,
        gpu.is_hdr_display()
    );
    println!(
        "Idle Memory    : RAM {:.1} MB | VRAM {:.1} MB",
        current_working_set_mb(),
        gpu.current_vram_mb()
    );

    if !video_path.is_empty() {
        match player::decoder::VideoDecoder::open_for_playback(video_path, &gpu) {
            Ok(mut dec) => {
                println!(
                    "Video opened   : {}x{} @ {:.2} fps ({:?})",
                    dec.width, dec.height, dec.frame_rate.fps(), dec.color_space
                );
                unsafe {
                    let hinst = GetModuleHandleW(None).unwrap_or_default();
                    let hwnd = CreateWindowExW(
                        WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW,
                        w!("STATIC"),
                        w!("TinyFlow SelfTest"),
                        WS_POPUP,
                        -2000,
                        -2000,
                        320,
                        180,
                        None,
                        None,
                        hinst,
                        None,
                    );
                    if let Ok(hwnd) = hwnd {
                        if let Ok(mut pres) = player::presenter::DirectCompPresenter::new(
                            &gpu,
                            hwnd,
                            320,
                            180,
                            config::ScaleMode::Cover,
                        ) {
                            pres.set_dim_percent(&gpu, 20);
                            let mut hw_frames = 0u32;
                            let mut sw_frames = 0u32;
                            let mut dpb_slices = 0u32;
                            let mut dpb_bind = 0u32;
                            let mut presented = 0;
                            let mut backend = dec.backend_name();
                            println!("Decoder backend: {backend}");
                            for i in 0..75 {
                                let frame = match dec.read_next_frame(&gpu) {
                                    Ok(Some(frame)) => frame,
                                    Ok(None) => {
                                        eprintln!("No frame available at sample {i}");
                                        break;
                                    }
                                    Err(e) => {
                                        eprintln!("Decode failed at sample {i}: {e}");
                                        break;
                                    }
                                };
                                if backend != dec.backend_name() {
                                    backend = dec.backend_name();
                                    println!("Decoder changed: {backend} at frame {i}");
                                    dpb_slices = 0;
                                }
                                if dpb_slices != frame.texture_desc.ArraySize {
                                    dpb_slices = frame.texture_desc.ArraySize;
                                    dpb_bind = frame.texture_desc.BindFlags;
                                    if let Some(bytes) = player::decoder::decoder_array_bytes(&frame.texture_desc) {
                                        println!(
                                            "Decoder array  : {}x{} x {} slices, {:.1} MiB payload",
                                            frame.texture_desc.Width,
                                            frame.texture_desc.Height,
                                            dpb_slices,
                                            bytes as f64 / 1_048_576.0,
                                        );
                                    }
                                }
                                if frame.is_hw_decode {
                                    hw_frames += 1;
                                } else {
                                    sw_frames += 1;
                                }
                                let result = pres.stage_frame(&gpu, frame)
                                    .and_then(|staged| pres.commit_staged(&gpu, staged));
                                if let Err(e) = result {
                                    eprintln!("Presentation failed at sample {i}: {e}");
                                    break;
                                }
                                presented += 1;
                                if i == 14 {
                                    println!(
                                        "Cold-Open Peak : RAM {:.1} MB | VRAM {:.1} MB (DPB ArraySize={}, bind=0x{:X})",
                                        current_working_set_mb(),
                                        gpu.current_vram_mb(),
                                        dpb_slices,
                                        dpb_bind
                                    );
                                    player::trim_working_set();
                                }
                            }
                            println!("Presented      : {presented}/75");
                            println!("Decoded frames : hw={hw_frames}, sw={sw_frames}");
                            println!("Render path    : {}", pres.active_path().label());
                            if let Some(ref reason) = pres.last_mpo_fallback_reason {
                                println!("MPO fallback   : {reason}");
                            }
                            println!(
                                "Steady Active  : RAM {:.1} MB | VRAM {:.1} MB",
                                current_working_set_mb(),
                                gpu.current_vram_mb()
                            );
                            // Simulate Pause Freeze-Frame Decoder Eviction (screen holds frame, decoder dropped)
                            let last_sample = if pres.is_holding_dpb() {
                                dec.read_next_frame(&gpu).ok().flatten()
                            } else {
                                None
                            };
                            pres.detach_dpb_for_pause_freeze(&gpu, last_sample.as_ref());
                            drop(last_sample);
                            drop(dec);
                            // Wait briefly for the tight-loop's async GPU CopySubresourceRegion fence
                            // to retire (in live playback this happens 1.2s after the last frame).
                            gpu.trim_vram();
                            std::thread::sleep(Duration::from_millis(60));
                            gpu.trim_vram();
                            println!(
                                "Paused (Frozen): RAM {:.1} MB | VRAM {:.1} MB",
                                current_working_set_mb(),
                                gpu.current_vram_mb()
                            );
                            // Simulate Full Hibernate (all surfaces released, GpuContext kept alive)
                            pres.release_surfaces(&gpu);
                            gpu.trim_vram();
                            println!(
                                "Hibernated     : RAM {:.1} MB | VRAM {:.1} MB",
                                current_working_set_mb(),
                                gpu.current_vram_mb()
                            );
                            // Simulate Zero-VRAM Deep Sleep (destroy DComp + D3D11Device + MFShutdown)
                            drop(pres);
                        }
                        let _ = DestroyWindow(hwnd);
                    }
                }
            }
            Err(e) => eprintln!("VideoDecoder::open_for_playback failed: {e}"),
        }
    }

    drop(gpu);
    unsafe {
        let _ = MFShutdown();
    }
    player::trim_working_set();
    println!(
        "Deep Sleep (0V): RAM {:.1} MB | VRAM {:.1} MB",
        current_working_set_mb(),
        player::gpu::query_process_vram_without_device_mb()
    );

    unsafe {
        CoUninitialize();
    }
}

