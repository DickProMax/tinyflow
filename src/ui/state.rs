use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Instant;

use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;

use crate::config::ImportResolution;
use crate::ipc::DaemonTelemetry;

use super::metrics::{DEFAULT_H_DIP, H_STATUS, H_TITLEBAR};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CustomColorField {
    #[default]
    Accent,
    Surface,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardMenuCmd {
    Compress(ImportResolution),
    ApplyVariant(usize),
    Apply,
    Reveal,
    CleanDerivedCopies,
    RemoveFromLibrary,
    DeleteFile,
    ClearGroup,
    DeleteGroup,
}

#[derive(Clone)]
pub(super) struct CardMenuItem {
    pub label: String,
    pub cmd: Option<CardMenuCmd>,
    pub disabled: bool,
    pub danger: bool,
}

#[derive(Clone)]
pub(super) struct CardContextMenu {
    pub path: String,
    pub apply_path: String,
    pub variant_paths: Vec<String>,
    pub family_members: Vec<String>,
    pub cleanable_copies: Vec<String>,
    pub surviving_fallback: Option<String>,
    pub anchor_x: f32,
    pub anchor_y: f32,
    pub rect: D2D_RECT_F,
    pub items: Vec<CardMenuItem>,
    pub confirm_cmd: Option<CardMenuCmd>,
}

#[derive(Clone)]
pub(super) struct OversizePrompt {
    pub path: String,
    pub info: crate::player::transcode::OversizeInfo,
}

pub(super) struct TranscodeJobResult {
    pub converted: Vec<PathBuf>,
    pub errors: Vec<String>,
    pub apply_first: bool,
    pub was_import: bool,
}

#[derive(Clone, Copy)]
pub(super) struct ScrollbarGeom {
    pub track_rect: D2D_RECT_F,
    pub thumb_top: f32,
    pub thumb_h: f32,
}

#[derive(Clone, Copy)]
pub(super) struct CoverPreviewGeom {
    pub vid_rect: D2D_RECT_F,
    pub crop_rect: D2D_RECT_F,
    pub has_horiz_crop: bool,
    pub has_vert_crop: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SliderGeom {
    pub hit_rect: D2D_RECT_F,
    pub track_left: f32,
    pub track_right: f32,
    pub min: u32,
    pub max: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SliderId {
    ScreensaverIdle,
    TranscodeBitrate,
    CustomColorR,
    CustomColorG,
    CustomColorB,
}

#[derive(Clone)]
pub(super) struct LibraryItemGeom {
    pub index: usize,
    pub path: String,
    pub rect: D2D_RECT_F,
}

#[derive(Clone)]
pub(super) struct LibraryDragState {
    pub source_idx: usize,
    pub path: String,
    pub start_x: f32,
    pub start_y: f32,
    pub grab_dx: f32,
    pub grab_dy: f32,
    pub item_w: f32,
    pub item_h: f32,
    pub active: bool,
    pub target_idx: usize,
}

/// Interactive Cover-mode X/Y viewfinder preview, drag pan, and numeric coordinate editor state.
#[derive(Default)]
pub(super) struct CoverFramingState {
    pub preview: Option<CoverPreviewGeom>,
    pub input_rect: Option<D2D_RECT_F>,
    pub input_focused: bool,
    pub input_buf: String,
    pub input_replace_on_type: bool,
    pub dragging: bool,
    pub drag_grab: f32,
    pub last_push: Option<Instant>,
    pub active_video_dims: Option<(String, u32, u32)>,
}

/// Custom theme RGB sliders & Hex color text editor state.
#[derive(Default)]
pub(super) struct CustomThemeEditorState {
    pub accent_rect: Option<D2D_RECT_F>,
    pub surface_rect: Option<D2D_RECT_F>,
    pub edit_target: CustomColorField,
    pub input_focused: Option<CustomColorField>,
    pub input_buf: String,
    pub input_replace_on_type: bool,
    pub input_prev_rgb: u32,
}

/// Continuous-tracking Fluent 2 slider hitboxes & drag tracking state.
#[derive(Default)]
pub(super) struct SliderInteractionState {
    pub screensaver: Option<SliderGeom>,
    pub bitrate: Option<SliderGeom>,
    pub rgb: [Option<SliderGeom>; 3],
    pub hovered: Option<SliderId>,
    pub active: Option<SliderId>,
    pub drag_start_val: u32,
    pub drag_frac: Option<f32>,
    pub drag_grab_dx: f32,
}

/// Floating popovers, context menus, banners, toast, and GitHub Star modal state.
#[derive(Default)]
pub(super) struct OverlayState {
    pub toast: Option<String>,
    pub oversize_prompt: Option<OversizePrompt>,
    pub active_info: Option<(String, f32, f32)>,
    pub card_menu: Option<CardContextMenu>,
    pub star_prompt_open: bool,
    pub star_prompt_checked_live: bool,
    pub star_modal_rect: Option<D2D_RECT_F>,
}

/// Non-blocking background worker channels (telemetry, transcode, install, recycle-bin delete).
#[derive(Default)]
pub(super) struct AsyncJobsState {
    pub optimizing: bool,
    pub optimize_rx: Option<Receiver<TranscodeJobResult>>,
    pub optimize_progress: Option<Arc<crate::player::transcode::TranscodeProgress>>,
    pub optimize_label: String,
    pub wave_phase: f32,
    pub telemetry_rx: Option<Receiver<Option<DaemonTelemetry>>>,
    pub telemetry_in_flight: bool,
    pub installing: bool,
    pub install_rx: Option<Receiver<Result<PathBuf, String>>>,
    pub delete_rx: Option<Receiver<Result<String, String>>>,
}

/// Short-lived UI micro-interaction spring/tween timers (0% CPU when idle).
#[derive(Default)]
pub(super) struct UiAnimState {
    pub nav_pill: Option<(f32, f32, Instant)>,
    pub toggles: HashMap<u8, (f32, f32, Instant)>,
    pub timer_active: bool,
}

/// Body scroll viewport, custom scrollbar drag, and wallpaper card drag-to-reorder state.
pub(super) struct ScrollDragState {
    pub scroll_y: f32,
    pub max_scroll: f32,
    pub body_bounds: (f32, f32),
    pub scrollbar: Option<ScrollbarGeom>,
    pub dragging_scrollbar: bool,
    pub drag_grab_offset: f32,
    pub scrollbar_hovered: bool,
    pub library_items: Vec<LibraryItemGeom>,
    pub drag_wallpaper: Option<LibraryDragState>,
}

impl Default for ScrollDragState {
    fn default() -> Self {
        Self {
            scroll_y: 0.0,
            max_scroll: 0.0,
            body_bounds: (H_TITLEBAR, DEFAULT_H_DIP as f32 - H_STATUS),
            scrollbar: None,
            dragging_scrollbar: false,
            drag_grab_offset: 0.0,
            scrollbar_hovered: false,
            library_items: Vec::new(),
            drag_wallpaper: None,
        }
    }
}
