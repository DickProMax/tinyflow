use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const UNIVERSAL_YUV_HLSL: &[u8] = br#"
cbuffer Params : register(b0) {
    float2 uv_offset;
    float2 uv_scale;
    uint cs_mode;
    uint full_range;
    uint2 _pad;
};
Texture2D<float> tex_y : register(t0);
Texture2D<float2> tex_uv : register(t1);
SamplerState samp : register(s0);

struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VSOut vs_main(uint id : SV_VertexID) {
    VSOut o;
    float2 grid = float2((id << 1) & 2, id & 2);
    o.pos = float4(grid * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    o.uv = uv_offset + grid * uv_scale;
    return o;
}

float3 pq_to_linear(float3 n) {
    float3 p = pow(max(n, 0.0), 1.0 / 78.84375);
    float3 num = max(p - 0.8359375, 0.0);
    float3 den = max(18.8515625 - 18.6875 * p, 1e-6);
    return pow(num / den, 1.0 / 0.1593017578);
}

float3 aces_tonemap(float3 x) {
    return saturate((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14));
}

float4 ps_main(VSOut i) : SV_Target {
    float y_raw = tex_y.Sample(samp, i.uv);
    float2 uv_raw = tex_uv.Sample(samp, i.uv);
    float y, u, v;
    if (full_range != 0) {
        y = y_raw;
        u = uv_raw.x - 0.5;
        v = uv_raw.y - 0.5;
    } else {
        y = (y_raw - (16.0 / 255.0)) * (255.0 / 219.0);
        u = (uv_raw.x - 0.5) * (255.0 / 224.0);
        v = (uv_raw.y - 0.5) * (255.0 / 224.0);
    }
    float3 rgb;
    if (cs_mode == 1) {
        rgb = float3(y + 1.402 * v, y - 0.344136 * u - 0.714136 * v, y + 1.772 * u);
    } else if (cs_mode >= 2) {
        rgb = float3(y + 1.4746 * v, y - 0.164553 * u - 0.571353 * v, y + 1.8814 * u);
    } else {
        rgb = float3(y + 1.5748 * v, y - 0.187324 * u - 0.468124 * v, y + 1.8556 * u);
    }
    rgb = max(rgb, 0.0);
    if (cs_mode == 3) {
        // HDR10 ST.2084 PQ (10000 nits) -> Rec.709 SDR (100 nits) ACES tone map
        float3 lin2020 = pq_to_linear(saturate(rgb)) * 100.0;
        float3 lin709 = float3(
            1.6605 * lin2020.r - 0.5876 * lin2020.g - 0.0728 * lin2020.b,
           -0.1246 * lin2020.r + 1.1329 * lin2020.g - 0.0083 * lin2020.b,
           -0.0182 * lin2020.r - 0.1006 * lin2020.g + 1.1187 * lin2020.b
        );
        rgb = pow(aces_tonemap(max(lin709, 0.0)), 1.0 / 2.2);
    }
    return float4(saturate(rgb), 1.0);
}
"#;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=assets/tinyflow.ico");

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    // Precompile Tier 4 universal YUV->RGB + HDR10 ACES HLSL into native DXBC bytecode at build time
    // so runtime never loads `d3dcompiler_47.dll` (saves ~6 MB Working Set & 0 ms shader startup!).
    precompile_universal_yuv_dxbc(&out_dir)
        .expect("failed to precompile universal YUV DXBC shaders");

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
        let manifest_src = manifest_dir.join("app.manifest");
        let manifest_out = out_dir.join("tinyflow.manifest");
        let pkg_ver = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "1.0.0".to_string());
        let quad_ver = normalize_win32_quad_version(&pkg_ver);
        let raw_manifest = fs::read_to_string(&manifest_src).expect("failed to read app.manifest");
        let synced_manifest = sync_manifest_version(&raw_manifest, &quad_ver);
        fs::write(&manifest_out, synced_manifest).expect("failed to write synced manifest");

        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest_out.display()
        );

        let ico_path = manifest_dir.join("assets").join("tinyflow.ico");
        if ico_path.exists() {
            let res_path = out_dir.join("tinyflow_icon.res");
            compile_ico_to_res(&ico_path, &res_path)
                .expect("failed to compile assets/tinyflow.ico into Win32 .res");
            println!("cargo:rustc-link-arg-bins={}", res_path.display());
        }
    }
}

fn normalize_win32_quad_version(semver: &str) -> String {
    let base = semver.split('-').next().unwrap_or("1.0.0");
    let mut parts: Vec<u16> = base
        .split('.')
        .take(4)
        .map(|p| p.parse::<u16>().unwrap_or(0))
        .collect();
    while parts.len() < 4 {
        parts.push(0);
    }
    format!("{}.{}.{}.{}", parts[0], parts[1], parts[2], parts[3])
}

fn sync_manifest_version(raw: &str, quad_ver: &str) -> String {
    if let Some(id_pos) = raw.find("<assemblyIdentity") {
        if let Some(ver_rel) = raw[id_pos..].find("version=\"") {
            let val_start = id_pos + ver_rel + "version=\"".len();
            if let Some(end_rel) = raw[val_start..].find('"') {
                let mut out = String::with_capacity(raw.len() + 8);
                out.push_str(&raw[..val_start]);
                out.push_str(quad_ver);
                out.push_str(&raw[val_start + end_rel..]);
                return out;
            }
        }
    }
    raw.to_string()
}

#[cfg(windows)]
fn precompile_universal_yuv_dxbc(out_dir: &Path) -> Result<(), String> {
    use std::ffi::c_void;

    #[repr(C)]
    struct ID3DBlobVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        get_buffer_pointer: unsafe extern "system" fn(*mut c_void) -> *const c_void,
        get_buffer_size: unsafe extern "system" fn(*mut c_void) -> usize,
    }

    #[repr(C)]
    struct ID3DBlobRaw {
        vtbl: *const ID3DBlobVtbl,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryA(lpLibFileName: *const u8) -> *mut c_void;
        fn GetProcAddress(hModule: *mut c_void, lpProcName: *const u8) -> *const c_void;
    }

    type D3DCompileFn = unsafe extern "system" fn(
        *const c_void,
        usize,
        *const u8,
        *const c_void,
        *const c_void,
        *const u8,
        *const u8,
        u32,
        u32,
        *mut *mut ID3DBlobRaw,
        *mut *mut ID3DBlobRaw,
    ) -> i32;

    unsafe {
        let dll = LoadLibraryA(c"d3dcompiler_47.dll".as_ptr() as *const u8);
        if dll.is_null() {
            return Err("LoadLibraryA(d3dcompiler_47.dll) failed".into());
        }
        let proc = GetProcAddress(dll, c"D3DCompile".as_ptr() as *const u8);
        if proc.is_null() {
            return Err("GetProcAddress(D3DCompile) failed".into());
        }
        let d3d_compile: D3DCompileFn = std::mem::transmute(proc);

        let compile_one = |entry: &[u8], target: &[u8], out_name: &str| -> Result<(), String> {
            let mut blob: *mut ID3DBlobRaw = std::ptr::null_mut();
            let mut err_blob: *mut ID3DBlobRaw = std::ptr::null_mut();
            let hr = d3d_compile(
                UNIVERSAL_YUV_HLSL.as_ptr() as *const c_void,
                UNIVERSAL_YUV_HLSL.len(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                entry.as_ptr(),
                target.as_ptr(),
                1 << 15, // D3DCOMPILE_OPTIMIZATION_LEVEL3
                0,
                &mut blob,
                &mut err_blob,
            );
            if !err_blob.is_null() {
                let release = (*(*err_blob).vtbl).release;
                release(err_blob as *mut c_void);
            }
            if hr < 0 || blob.is_null() {
                return Err(format!("D3DCompile({out_name}) failed: hr=0x{:08X}", hr as u32));
            }
            let ptr = ((*(*blob).vtbl).get_buffer_pointer)(blob as *mut c_void) as *const u8;
            let len = ((*(*blob).vtbl).get_buffer_size)(blob as *mut c_void);
            let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
            ((*(*blob).vtbl).release)(blob as *mut c_void);

            fs::write(out_dir.join(out_name), &bytes)
                .map_err(|e| format!("write {out_name}: {e}"))?;
            Ok(())
        };

        compile_one(b"vs_main\0", b"vs_4_0\0", "universal_yuv_vs.dxbc")?;
        compile_one(b"ps_main\0", b"ps_4_0\0", "universal_yuv_ps.dxbc")?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn precompile_universal_yuv_dxbc(out_dir: &Path) -> Result<(), String> {
    fs::write(out_dir.join("universal_yuv_vs.dxbc"), &[]).map_err(|e| e.to_string())?;
    fs::write(out_dir.join("universal_yuv_ps.dxbc"), &[]).map_err(|e| e.to_string())?;
    Ok(())
}

/// Pure-Rust, zero-dependency Win32 32-bit `.res` compiler for `.ico` files.
/// Emits `RT_ICON` (type 3, IDs 1..=N) and `RT_GROUP_ICON` (type 14, ID 1) so MSVC `link.exe`
/// embeds the multi-resolution icon directly into `tinyflow.exe`'s PE `.rsrc` section without
/// requiring external `rc.exe` discovery or third-party build crates.
fn compile_ico_to_res(ico_path: &Path, res_path: &Path) -> Result<(), String> {
    let ico = fs::read(ico_path).map_err(|e| format!("read ico: {e}"))?;
    if ico.len() < 6 {
        return Err("ico file too small".into());
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let res_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if reserved != 0 || res_type != 1 || count == 0 {
        return Err("invalid ICO header".into());
    }
    let dir_end = 6 + count * 16;
    if ico.len() < dir_end {
        return Err("truncated ICO directory".into());
    }

    let mut out = Vec::with_capacity(ico.len() + 512);

    // 32-byte Win32 32-bit .RES magic header (empty null resource)
    out.extend_from_slice(&0u32.to_le_bytes()); // DataSize = 0
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize = 32
    out.extend_from_slice(&[0xFF, 0xFF, 0x00, 0x00]); // TYPE = 0
    out.extend_from_slice(&[0xFF, 0xFF, 0x00, 0x00]); // NAME = 0
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&0u16.to_le_bytes()); // MemoryFlags
    out.extend_from_slice(&0u16.to_le_bytes()); // LanguageId
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics

    // Build RT_GROUP_ICON payload (6-byte header + N * 14-byte GRPICONDIRENTRY)
    let mut group_data = Vec::with_capacity(6 + count * 14);
    group_data.extend_from_slice(&ico[0..6]);

    for i in 0..count {
        let off = 6 + i * 16;
        let bytes_in_res = u32::from_le_bytes([
            ico[off + 8],
            ico[off + 9],
            ico[off + 10],
            ico[off + 11],
        ]) as usize;
        let img_offset = u32::from_le_bytes([
            ico[off + 12],
            ico[off + 13],
            ico[off + 14],
            ico[off + 15],
        ]) as usize;
        let img_end = img_offset
            .checked_add(bytes_in_res)
            .ok_or_else(|| "ICO image offset overflow".to_string())?;
        if img_end > ico.len() {
            return Err(format!("ICO entry {i} out of bounds"));
        }

        let icon_id = (i + 1) as u16;
        // RT_ICON = 3
        push_res_entry(&mut out, 3, icon_id, &ico[img_offset..img_end]);

        // GRPICONDIRENTRY = first 12 bytes of ICONDIRENTRY + 2-byte resource ID
        group_data.extend_from_slice(&ico[off..off + 12]);
        group_data.extend_from_slice(&icon_id.to_le_bytes());
    }

    // RT_GROUP_ICON = 14, resource ID = 1 (Explorer / Start Menu / Taskbar primary exe icon)
    push_res_entry(&mut out, 14, 1, &group_data);

    fs::write(res_path, out).map_err(|e| format!("write res: {e}"))
}

fn push_res_entry(out: &mut Vec<u8>, type_id: u16, name_id: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize (32 bytes for numeric TYPE+NAME)
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&type_id.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&name_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&0x1030u16.to_le_bytes()); // MOVEABLE | PURE | DISCARDABLE
    out.extend_from_slice(&0x0409u16.to_le_bytes()); // LANG_ENGLISH / SUBLANG_ENGLISH_US
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    // Align next RESOURCEHEADER on a 4-byte boundary
    let pad = (4 - (data.len() % 4)) % 4;
    for _ in 0..pad {
        out.push(0);
    }
}
