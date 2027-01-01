use crate::gdi::*;
use crate::image_doc::{IMAGE_EXTENSIONS, ImageDoc, is_image_file};
use crate::player::{MpvPlayer, PlayerState, WakeupSignal};
use crate::trimmer::{
    TrimController, TrimMode, TrimRequest, TrimStatus, reveal_in_explorer,
    suggested_trim_output_path,
};
use crate::updater::{
    CURRENT_VERSION, ReleaseInfo, UpdateController, UpdateState, effective_current_version,
    launch_msi_installer, open_url_in_browser, releases_page_url,
};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Instant;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, RegCloseKey, RegCreateKeyW,
    RegDeleteTreeW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, HDROP, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
    SHChangeNotify, ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[link(name = "winmm")]
unsafe extern "system" {
    fn timeBeginPeriod(uPeriod: u32) -> u32;
    fn timeEndPeriod(uPeriod: u32) -> u32;
}

#[path = "ui_image.rs"]
mod ui_image;
#[path = "ui_fx.rs"]
mod ui_fx;

const WM_APP_MPV_WAKEUP: u32 = WM_APP + 1;
const WM_APP_TRIM_WAKEUP: u32 = WM_APP + 2;
const WM_APP_UPDATE_WAKEUP: u32 = WM_APP + 3;
const WM_APP_OPEN_INITIAL: u32 = WM_APP + 4;
const WM_APP_PREVIEW_WAKEUP: u32 = WM_APP + 5;
const WM_APP_THUMB_WAKEUP: u32 = WM_APP + 6;
const WM_APP_MEDIA: u32 = WM_APP + 7;
const WM_APP_COVER_WAKEUP: u32 = WM_APP + 8;
const PREVIEW_W: i32 = 192;
const PREVIEW_H: i32 = 108;
const PREVIEW_MAX_INFLIGHT: usize = 3;
const THUMB_W: i32 = 160;
const THUMB_H: i32 = 90;
const FILM_MAX_INFLIGHT: usize = 16;
/// Background prefetch ring around the visible thumbnails (kept below the
/// visible budget so scrolling never waits behind speculative work).
const FILM_PREFETCH_INFLIGHT: usize = 6;
const FILM_PREFETCH_RING: usize = 10;
/// DIB shared with the borderless preview popup window (single UI thread).
static PREVIEW_DIB: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// Main window handle + global media-key hook (low-level keyboard hook).
static MAIN_HWND: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static KEYBOARD_HOOK: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static LAST_MEDIA_VK: AtomicU32 = AtomicU32::new(0);
static LAST_MEDIA_TICK: AtomicU64 = AtomicU64::new(0);

const TIMER_HUD: usize = 1;
/// Fast (~60 fps) timer that only runs while the filmstrip or the nav-button
/// glow is animating. It kills itself once everything has settled.
const TIMER_ANIM: usize = 2;
/// Short-interval timer that waits for the hover dwell delay before showing
/// a tooltip and hides it again on state changes.
const TIMER_TIP: usize = 3;

/// Logical (96-dpi) metrics of the Photos-style bottom filmstrip drawer.
/// It is hidden by default and only slides open when the user toggles it.
const FILM_FULL_H: i32 = 150;
const FILM_TOP_PAD: i32 = 8;
const FILM_SBAR_H: i32 = 14;
/// Bottom toolbar row inside the open filmstrip (holds the pinned toggle,
/// exactly like the Photos filmstrip's bottom bar).
const FILM_TOOLBAR_H: i32 = 44;
const FILM_SBAR_GAP: i32 = 6;
/// Logical padding around a nav button for its soft shadow / glow canvas.
const NAV_GLOW_PAD: i32 = 22;

const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;


const MEDIA_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "webm", "flv", "wmv", "m4v", "ts", "m2ts", "mts", "mpg", "mpeg",
    "3gp", "gif", "ogv", "vob", "asf", "rmvb", "divx", "f4v", "mp3", "flac", "wav", "ogg", "opus", "aac",
    "m4a", "wma", "alac", "aiff",
];
const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "wav", "ogg", "opus", "aac", "m4a", "wma", "alac", "aiff",
];
const VIDEO_THUMB_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "webm", "flv", "wmv", "m4v", "ts", "m2ts", "mts", "mpg", "mpeg",
    "3gp", "ogv", "vob", "asf", "rmvb", "divx", "f4v",
];
const THUMB_PROVIDER_CLSID: &str = "{69148D85-333A-416B-9D32-274028C3630A}";
const THUMB_HANDLER_IID: &str = "{e357fccd-a995-4576-b01f-234630154e96}";
const SUBTITLE_EXTENSIONS: &[&str] = &["srt", "ass", "ssa", "vtt", "sub", "idx", "sup", "lrc"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragMode {
    None,
    Playhead,
    WorkAreaStart,
    WorkAreaEnd,
    WorkAreaSlide { grab_offset_ms: i64, span_ms: i64 },
    Volume,
    FilmScroll { grab_offset: i32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RightTab {
    List,
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitId {
    None,
    MenuFile,
    MenuVideo,
    MenuHelp,
    UpdateBtn,
    ListBtn,
    InfoBtn,
    LibraryBtn,
    FavBtn,
    AlbumAddBtn,
    CopyBtn,
    MoreBtn,
    // Library view
    LibTabFavorites,
    LibTabAlbum(usize),
    LibNewAlbum,
    LibExport,
    LibViewTiles,
    LibViewDetails,
    LibItem(usize),
    LibClose,
    // Right dock
    TabList,
    TabInfo,
    CloseDock,
    ListAdd,
    ListClear,
    ListRow(usize),
    ListDel(usize),
    // Bottom timeline & transport
    Timeline,
    Prev,
    FrameBack,
    SeekBack,
    PlayPause,
    SeekFwd,
    FrameFwd,
    Next,
    Loop,
    Mute,
    VolumeTrack,
    SpeedMenu,
    AudioMenu,
    SubMenu,
    StopPlayback,
    Shuffle,
    TrimToggle,
    // Trim bar
    TrimIn,
    TrimInJump,
    TrimOut,
    TrimOutJump,
    TrimLoop,
    TrimReset,
    TrimModeMenu,
    TrimSubCheck,
    TrimExport,
    TrimStop,
    TrimPlayOut,
    TrimOpenFolder,
    TrimDismiss,
    // Image toolbar
    Image(ui_image::ImgBtn),
    // Bottom filmstrip (folder media thumbnails, Photos-style drawer)
    FilmToggle,
    FilmItem(usize),
    FilmScrollPrev,
    FilmScrollNext,
    FilmScrollTrack,
    FilmScrollThumb,
    // Bottom-right fullscreen icon button (single fullscreen control)
    FsCorner,
    // Photos-style navigation arrows over the media area
    NavPrev,
    NavNext,
    // Video surface
    VideoArea,
}

#[derive(Clone, PartialEq, Eq)]
enum LibTab {
    Favorites,
    Album(String),
}

#[derive(Default)]
struct LayoutCache {
    win_w: i32,
    win_h: i32,
    top_bar: IRect,
    bottom_dock: IRect,
    right_dock: IRect,
    video_rect: IRect,
    timeline: IRect,
    ruler: IRect,
    workarea: Option<IRect>,
    track: IRect,
    tl_inner_left: i32,
    tl_inner_right: i32,
    vol_track: IRect,
    list_area: IRect,
    filmstrip: IRect,
    film_x0: i32,
    film_y: i32,
    film_tw: i32,
    film_th: i32,
    film_gap: i32,
    film_margin: i32,
    film_has: bool,
    film_progress: f32,
    film_sbar: IRect,
    film_track: IRect,
    film_thumb: IRect,
    nav_prev: Option<IRect>,
    nav_next: Option<IRect>,
    nav_prev_zone: Option<IRect>,
    nav_next_zone: Option<IRect>,
    transport_pill: IRect,
    transport_time: IRect,
    /// Leftmost x of the right-aligned top-bar button group (for the title).
    top_right_bound: i32,
    /// Library view geometry.
    lib_sidebar: IRect,
    lib_content: IRect,
    lib_grid: IRect,
    lib_item_rects: Vec<IRect>,
    lib_scroll_max: i32,
    hits: Vec<(IRect, HitId)>,
}

impl LayoutCache {
    fn hit_test(&self, x: i32, y: i32) -> HitId {
        for &(r, id) in self.hits.iter().rev() {
            if r.contains(x, y) {
                return id;
            }
        }
        if self.video_rect.contains(x, y) {
            return HitId::VideoArea;
        }
        HitId::None
    }

    fn rect_of(&self, target: HitId) -> Option<IRect> {
        self.hits
            .iter()
            .find(|(_, id)| *id == target)
            .map(|(r, _)| *r)
    }
}

struct Toast {
    text: String,
    until: Instant,
    w: i32,
}

struct PreviewMsg {
    key: (PathBuf, i64),
    bgra: Vec<u8>,
    w: i32,
    h: i32,
}

struct ThumbMsg {
    path: PathBuf,
    bgra: Vec<u8>,
    w: i32,
    h: i32,
    ok: bool,
}

#[derive(Clone, Copy)]
struct FsAnim {
    from: RECT,
    to: RECT,
    start: Instant,
    dur: f32,
    entering: bool,
}

/// Snapshot of the outer chrome layout rects used to invalidate only what an
/// animation (chrome slide / filmstrip reveal) actually moved or resized.
struct LayoutSnapshot {
    top_bar: IRect,
    bottom_dock: IRect,
    right_dock: IRect,
    filmstrip: IRect,
    extras: Vec<IRect>,
}

impl LayoutSnapshot {
    fn capture(app: &App) -> Self {
        let l = &app.layout;
        let mut extras = Vec::new();
        if let Some(r) = l.rect_of(HitId::FilmToggle) {
            extras.push(r);
        }
        if let Some(r) = l.rect_of(HitId::FsCorner) {
            extras.push(r);
        }
        if l.right_dock.w > 0 {
            let x = (l.right_dock.x - app.s(10)).max(0);
            extras.push(IRect::new(
                x,
                l.top_bar.bottom(),
                (l.win_w - x).max(0),
                (l.win_h - l.top_bar.bottom()).max(0),
            ));
        }
        Self {
            top_bar: l.top_bar,
            bottom_dock: l.bottom_dock,
            right_dock: l.right_dock,
            filmstrip: l.filmstrip,
            extras,
        }
    }

    fn invalidate_diff(&self, app: &App, new: &Self) {
        for r in [
            self.top_bar,
            new.top_bar,
            self.bottom_dock,
            new.bottom_dock,
            self.right_dock,
            new.right_dock,
            self.filmstrip,
            new.filmstrip,
        ] {
            app.invalidate_rect(r);
        }
        for r in self.extras.iter().chain(new.extras.iter()) {
            app.invalidate_rect(*r);
        }
    }
}



pub struct App {
    hwnd: HWND,
    video_hwnd: HWND,
    hinstance: HINSTANCE,
    fonts: FontPack,
    dpi: u32,

    // Lazy-initialized zero-copy Direct3D 11 libmpv player
    player: Option<MpvPlayer>,
    init_error: Option<String>,
    idle_state: PlayerState,

    // Engines & wakeups
    trimmer: TrimController,
    trim_wakeup: Arc<WakeupSignal>,
    updater: UpdateController,
    update_wakeup: Arc<WakeupSignal>,
    update_prompted_tag: Option<String>,
    update_feedback_handled: bool,
    update_install_launched: bool,

    // Image mode (None = video mode)
    image: Option<ui_image::ImageView>,

    // Playlist
    playlist: Vec<PathBuf>,
    playlist_index: Option<usize>,
    auto_advance: bool,
    eof_handled: bool,
    list_scroll: i32,

    // Timeline hover seek-preview
    preview_tx: Sender<PreviewMsg>,
    preview_rx: Receiver<PreviewMsg>,
    preview_pending: Option<(PathBuf, i64)>,
    preview_shown: Option<(PathBuf, i64)>,
    preview_dib: Option<(HBITMAP, i32, i32)>,
    preview_popup: HWND,
    preview_cache: HashMap<i64, Vec<u8>>,
    preview_inflight: HashSet<i64>,
    preview_request_at: Option<Instant>,
    cursor_hidden: bool,

    // Photos-style prev/next overlay buttons + invisible large click zones
    nav_left: HWND,
    nav_right: HWND,
    nav_hit_left: HWND,
    nav_hit_right: HWND,

    // End-of-video overlay ("Replay" / "Next")
    end_popup: HWND,
    end_has_next: bool,
    end_hover: u8,

    // Volume OSD popup (VLC-style percentage)
    osd_popup: HWND,
    osd_pct: i32,
    osd_until: Option<Instant>,
    /// Eased 0..1 opacity of the volume OSD popup (fade in / out).
    osd_anim: f32,

    // Center play / pause confirmation badge (appears, then fades out)
    play_ind_popup: HWND,
    play_ind_start: Option<Instant>,
    play_ind_playing: bool,
    play_ind_alpha: u8,

    // Bottom filmstrip thumbnail cache
    film_tx: Sender<ThumbMsg>,
    film_rx: Receiver<ThumbMsg>,
    film_inflight: HashSet<PathBuf>,
    film_failed: HashSet<PathBuf>,
    film_thumbs: HashMap<PathBuf, (HBITMAP, i32, i32)>,
    film_scroll: i32,
    film_scroll_target: i32,
    /// True when the user toggled the Photos-style filmstrip drawer open.
    film_open: bool,
    /// Eased 0..1 reveal of the drawer (0 = hidden, 1 = full thumbnail row).
    film_reveal: f32,

    // Eased hover glow of the prev/next navigation buttons.
    nav_glow_left: f32,
    nav_glow_right: f32,
    nav_target_left: f32,
    nav_target_right: f32,
    anim_timer_on: bool,
    last_anim_tick: Instant,

    // UI state
    show_right_dock: bool,
    right_tab: RightTab,
    show_trim: bool,
    fullscreen: bool,
    saved_placement: WINDOWPLACEMENT,
    saved_style: i32,
    always_on_top: bool,
    autohide_in_window: bool,
    chrome_visible: bool,
    /// Eased 0..1 reveal of the whole chrome (top bar, bottom dock, side
    /// docks, corner buttons) so OSD hiding/showing is a smooth slide.
    chrome_anim: f32,

    // Trim export: original-file replacement state while FFmpeg is finalizing
    trim_replace_target: Option<PathBuf>,
    trim_finalize_stopped: bool,

    // Smooth fullscreen transition (outer window rectangle tween).
    fs_anim: Option<FsAnim>,
    fs_return_rect: RECT,
    // Last screen placement of the volume OSD popup; avoids re-positioning and
    // re-showing the layered window on every mouse-wheel tick.
    osd_placed: Option<(i32, i32, i32, i32)>,
    // Float filmstrip scroll position for smooth sub-pixel easing.
    film_scroll_f: f32,
    // Throttled filmstrip thumbnail scheduling window.
    film_sched: Option<(usize, usize, Instant)>,
    // Cached client rects of the four nav popup windows.
    nav_synced: [Option<(i32, i32, i32, i32, u32)>; 4],

    // Library view (Favorites + albums)
    library_view: bool,
    library_tab: LibTab,
    library_tiles: bool,
    library_scroll: i32,
    library_items: Vec<PathBuf>,
    library_selected: Option<usize>,
    library_albums: Vec<String>,
    lib_fav_count: usize,
    lib_album_counts: Vec<usize>,
    lib_resume_play: bool,

    // Work Area / Trim
    trim_start: f64,
    trim_end: f64,
    trim_mode: TrimMode,
    trim_include_subs: bool,
    trim_loop_preview: bool,
    loop_video: bool,

    // Input & hover
    drag_mode: DragMode,
    hover_id: HitId,
    mouse_pos: (i32, i32),
    mouse_in_window: bool,
    last_interaction: Instant,
    last_time_paint: Instant,
    /// Delayed single-click pause so a double-click (fullscreen) never
    /// pauses playback even for a moment.
    pending_video_pause_at: Option<Instant>,

    toast: Option<Toast>,
    /// Layered popup pill that shows transient status/action messages above
    /// the video (the parent-window toast was hidden behind the video child).
    toast_popup: HWND,
    toast_alpha: f32,
    // Hover tooltip for icon-only controls (layered click-through popup).
    tooltip_popup: HWND,
    tip_text: String,
    tip_hit: HitId,
    tip_anchor: IRect,
    tip_w: i32,
    tip_since: Option<Instant>,
    tip_visible: bool,
    pending_initial: Option<PathBuf>,
    last_title: String,
    layout: LayoutCache,

    // Music mode: album cover (extracted from tags or downloaded online)
    cover_tx: Sender<CoverMsg>,
    cover_rx: Receiver<CoverMsg>,
    cover_gen: u64,
    cover_target: Option<PathBuf>,
    cover_inflight: Option<(PathBuf, u64)>,
    cover_dib: Option<(HBITMAP, i32, i32)>,
    cover_failed: bool,
    cover_epoch: Arc<AtomicU64>,
    // Music mode: shuffle + smooth fade between tracks
    shuffle: bool,
    shuffle_bag: Vec<usize>,
    shuffle_history: Vec<usize>,
    music_fade_in: Option<Instant>,
    music_fade_scale: f32,
}

struct CoverMsg {
    path: PathBuf,
    req_id: u64,
    w: i32,
    h: i32,
    bgra: Vec<u8>,
    ok: bool,
}

/// Calm Mica-like window backdrop: deep neutral vertical gradient with two
/// faint ambient blooms (mauve top-left, cool blue top-right), painted only
/// over the dirty region.
fn paint_backdrop(hdc: HDC, win_w: i32, win_h: i32, dirty: IRect) {
    let x0 = dirty.x.max(0);
    let x1 = (dirty.x + dirty.w).min(win_w);
    let y0 = dirty.y.max(0);
    let y1 = (dirty.y + dirty.h).min(win_h);
    if x1 <= x0 || y1 <= y0 || win_w <= 0 || win_h <= 0 {
        return;
    }
    let bw = x1 - x0;
    let bh = y1 - y0;
    let top = [29.0f32, 29.0, 36.0];
    let mid = [19.0f32, 19.0, 25.0];
    let bot = [12.0f32, 12.0, 16.0];
    let ac = accent();
    let mauve = [(ac & 0xFF) as f32, ((ac >> 8) & 0xFF) as f32, ((ac >> 16) & 0xFF) as f32];
    let cool = [104.0f32, 136.0, 192.0];
    let glow = backdrop_glow();
    // Bloom centres / radii in units of window height so they stay round.
    let aspect = win_w as f32 / win_h as f32;
    let (ax, ay, ar, aa) = (0.10 * aspect, 0.0, 0.95, if glow { 0.16 } else { 0.0 });
    let (bx, by, br, ba) = (aspect - 0.08, 0.0, 0.80, if glow { 0.10 } else { 0.0 });
    let inv_h = 1.0 / win_h as f32;
    let mut xs = Vec::with_capacity(bw as usize);
    for ix in 0..bw {
        xs.push((x0 + ix) as f32 * inv_h);
    }
    let mut px = vec![0u32; (bw * bh) as usize];
    let inv_y = 1.0 / (win_h - 1).max(1) as f32;
    for iy in 0..bh {
        let y = y0 + iy;
        let t = (y as f32 * inv_y).clamp(0.0, 1.0);
        let base = if t < 0.5 {
            let u = t / 0.5;
            [
                top[0] + (mid[0] - top[0]) * u,
                top[1] + (mid[1] - top[1]) * u,
                top[2] + (mid[2] - top[2]) * u,
            ]
        } else {
            let u = (t - 0.5) / 0.5;
            [
                mid[0] + (bot[0] - mid[0]) * u,
                mid[1] + (bot[1] - mid[1]) * u,
                mid[2] + (bot[2] - mid[2]) * u,
            ]
        };
        let fy = y as f32 * inv_h;
        let day = fy - ay;
        let dby = fy - by;
        let row_off = (iy * bw) as usize;
        for ix in 0..bw {
            let fx = xs[ix as usize];
            let dax = fx - ax;
            let ta = ((dax * dax + day * day).sqrt() / ar).min(1.0);
            let fa = 1.0 - ta;
            let wa = fa * fa * (3.0 - 2.0 * fa) * aa;
            let dbx = fx - bx;
            let tb = ((dbx * dbx + dby * dby).sqrt() / br).min(1.0);
            let fb = 1.0 - tb;
            let wb = fb * fb * (3.0 - 2.0 * fb) * ba;
            let r = base[0] + (mauve[0] - base[0]) * wa + (cool[0] - base[0]) * wb;
            let g = base[1] + (mauve[1] - base[1]) * wa + (cool[1] - base[1]) * wb;
            let b = base[2] + (mauve[2] - base[2]) * wa + (cool[2] - base[2]) * wb;
            px[row_off + ix as usize] = rgb(
                r.clamp(0.0, 255.0) as u8,
                g.clamp(0.0, 255.0) as u8,
                b.clamp(0.0, 255.0) as u8,
            );
        }
    }
    blit_bgra_pixels(hdc, x0, y0, bw, bh, &px);
}

impl App {
    fn s(&self, px: i32) -> i32 {
        (px * self.dpi as i32 + 48) / 96
    }

    fn full_top_bar_h(&self) -> i32 {
        self.s(48)
    }

    fn full_bottom_dock_h(&self) -> i32 {
        if self.image.is_some() {
            self.s(46)
        } else if !self.show_trim {
            self.s(76)
        } else if !matches!(self.trimmer.current_status(), TrimStatus::Idle) {
            self.s(168)
        } else {
            self.s(144)
        }
    }

    /// Target for the chrome slide animation: hidden only when media (video
    /// or photo) is loaded and the user has dismissed the chrome.
    fn chrome_anim_target(&self) -> f32 {
        // Photos use the image viewer, not the mpv player, so `is_loaded` is
        // false there; include the image so their chrome can hide too.
        if self.chrome_visible || !(self.state().is_loaded || self.image.is_some()) {
            1.0
        } else {
            0.0
        }
    }

    fn state(&self) -> &PlayerState {
        self.player
            .as_ref()
            .map(|p| &p.state)
            .unwrap_or(&self.idle_state)
    }

    /// True while an audio file is the current media (music screen mode).
    fn is_music_mode(&self) -> bool {
        self.image.is_none()
            && self
                .current_path()
                .is_some_and(|p| is_audio_file(&p))
    }

    /// True while an animated GIF is the current media.
    fn is_gif_mode(&self) -> bool {
        self.image.is_none()
            && self.current_path().is_some_and(|p| is_gif_file(&p))
    }

    fn trim_allowed(&self) -> bool {
        !self.is_music_mode() && !self.is_gif_mode()
    }

    /// True while the filmstrip drawer is sliding open / closed.
    fn film_panel_anim(&self) -> bool {
        if !self.layout.film_has {
            return false;
        }
        let target = if self.film_open { 1.0 } else { 0.0 };
        (self.film_reveal - target).abs() > 0.002
    }

    /// True while the chrome (top bar / dock / side docks) is sliding.
    fn chrome_animating(&self) -> bool {
        (self.chrome_anim - self.chrome_anim_target()).abs() > 0.002
    }

    /// Floating glass card: exact anti-aliased cached card when the layout is
    /// settled, cheap native-GDI variant while a panel is resized every frame.
    fn draw_panel(&self, hdc: HDC, r: IRect, radius: i32) {
        self.draw_panel_alpha(hdc, r, radius, panel_opacity());
    }

    fn draw_panel_alpha(&self, hdc: HDC, r: IRect, radius: i32, alpha: f32) {
        let fast = self.fs_anim.is_some()
            || self.film_panel_anim()
            || (self.chrome_animating() && (self.show_right_dock || self.layout.film_has));
        if fast {
            draw_win11_panel_fast(hdc, r, radius);
        } else {
            draw_win11_panel_alpha(hdc, r, radius, alpha);
        }
    }

    fn ensure_player(&mut self) -> bool {
        if self.player.is_some() {
            return true;
        }
        match MpvPlayer::new(self.video_hwnd, self.hwnd, WM_APP_MPV_WAKEUP) {
            Ok(p) => {
                self.player = Some(p);
                self.init_error = None;
                true
            }
            Err(e) => {
                self.init_error = Some(e);
                self.invalidate_all();
                false
            }
        }
    }

    fn invalidate_all(&self) {
        unsafe {
            InvalidateRect(self.hwnd, std::ptr::null(), 0);
        }
    }

    fn invalidate_rect(&self, r: IRect) {
        if r.w > 0 && r.h > 0 {
            let wr = r.to_win();
            unsafe {
                InvalidateRect(self.hwnd, &wr, 0);
            }
        }
    }

    /// Repaint only the chrome bands around the video surface (top bar, dock,
    /// filmstrip, side dock and the pinned corner buttons).
    fn invalidate_chrome_bands(&self) {
        self.invalidate_rect(self.layout.top_bar);
        self.invalidate_rect(self.layout.bottom_dock);
        self.invalidate_rect(self.layout.filmstrip);
        self.invalidate_rect(self.layout.right_dock);
        if let Some(r) = self.layout.rect_of(HitId::FilmToggle) {
            self.invalidate_rect(r);
        }
        if let Some(r) = self.layout.rect_of(HitId::FsCorner) {
            self.invalidate_rect(r);
        }
    }

    /// Repaint only the volume slider (used on every wheel tick / key press).
    fn invalidate_volume_area(&self) {
        let vr = self.layout.vol_track;
        if vr.w > 0 && vr.h > 0 {
            self.invalidate_rect(IRect::new(
                vr.x - self.s(8),
                vr.y,
                vr.w + self.s(16),
                vr.h,
            ));
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        let text = msg.into();
        let tw = unsafe {
            let hdc = GetDC(self.hwnd);
            if hdc.is_null() {
                self.s(120)
            } else {
                let w = measure_text_width(hdc, &text, self.fonts.ui_small);
                ReleaseDC(self.hwnd, hdc);
                w
            }
        };
        let w = (tw + self.s(30)).max(self.s(54));
        self.toast = Some(Toast {
            text,
            until: Instant::now() + std::time::Duration::from_millis(1500),
            w,
        });
        self.position_toast_popup();
        self.sync_timer();
        self.ensure_anim_timer();
    }

    fn position_toast_popup(&mut self) {
        if self.toast_popup.is_null() {
            return;
        }
        let Some((w, h)) = self.toast.as_ref().map(|t| (t.w, self.s(32))) else {
            unsafe {
                ShowWindow(self.toast_popup, SW_HIDE);
            }
            return;
        };
        let area = self.layout.video_rect;
        let x = (area.cx() - w / 2).max(area.x + self.s(8));
        let y = area.y + self.s(18);
        let mut pt = POINT { x, y };
        unsafe {
            ClientToScreen(self.hwnd, &mut pt);
            SetWindowPos(
                self.toast_popup,
                std::ptr::null_mut(),
                pt.x,
                pt.y,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOREDRAW,
            );
            InvalidateRect(self.toast_popup, std::ptr::null(), 0);
        }
    }

    fn paint_toast_layered(&self, hwnd: HWND) {
        if hwnd.is_null() {
            return;
        }
        let Some(ref toast) = self.toast else {
            return;
        };
        let w = toast.w;
        let h = self.s(32);
        let radius = (h / 2) as f32;
        let alpha = (self.toast_alpha.clamp(0.0, 1.0) * 240.0).round().clamp(0.0, 255.0) as u8;
        ui_fx::update_layered_from_gdi(hwnd, w, h, radius, alpha, |hdc| {
            fill_rect(hdc, IRect::new(0, 0, w, h), rgb(24, 27, 34));
            fill_round_rect_alpha(
                hdc,
                IRect::new(self.s(16), 1, (w - self.s(32)).max(0), 1),
                0,
                rgb(92, 100, 118),
                0.75,
            );
            stroke_round_rect(
                hdc,
                IRect::new(0, 0, w, h),
                radius as i32,
                rgb(76, 84, 102),
                1,
            );
            draw_text(
                hdc,
                IRect::new(0, 0, w, h),
                &toast.text,
                self.fonts.ui_small,
                CS6_TEXT_BRIGHT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        });
    }

    /// Short label + shortcut for a hovered control. `None` = no tooltip.
    fn tooltip_for(&self, id: HitId) -> Option<String> {
        use ui_image::ImgBtn;
        let text: &str = match id {
            HitId::MenuFile => "File",
            HitId::MenuVideo => "Video",
            HitId::MenuHelp => "Help",
            HitId::ListBtn => "Playlist (Ctrl+L)",
            HitId::InfoBtn => "File info (Tab)",
            HitId::LibraryBtn => "Library",
            HitId::FavBtn => {
                let is_fav = self
                    .media_action_path()
                    .is_some_and(|p| crate::library::is_favorite(&p));
                if is_fav {
                    "Remove from Favorites"
                } else {
                    "Add to Favorites"
                }
            }
            HitId::AlbumAddBtn => "Add to album",
            HitId::CopyBtn => "Copy (Ctrl+C)",
            HitId::MoreBtn => "More actions",
            HitId::UpdateBtn => "Update available",
            HitId::LibClose => "Back to viewer (Esc)",
            HitId::LibViewTiles => "Grid view",
            HitId::LibViewDetails => "List view",
            HitId::LibExport => "Export as folder",
            HitId::LibNewAlbum => "Create a new album",
            HitId::LibTabFavorites => "Favorites",
            HitId::LibTabAlbum(_) => "Album",
            HitId::TabList => "Playlist",
            HitId::TabInfo => "File info",
            HitId::CloseDock => "Close panel",
            HitId::ListAdd => "Add files to playlist",
            HitId::ListClear => "Clear playlist",
                HitId::PlayPause => "Play / Pause (Space)",
            HitId::Prev => "Previous",
            HitId::Next => "Next",
            HitId::StopPlayback => "Stop",
            HitId::Shuffle => "Shuffle music",
            HitId::SeekBack => "Back 10 seconds",
            HitId::SeekFwd => "Forward 10 seconds",
            HitId::Mute => "Mute (M)",
            HitId::VolumeTrack => "Volume (mouse wheel)",
            HitId::SpeedMenu => "Playback speed",
            HitId::AudioMenu => "Audio track (B)",
            HitId::SubMenu => "Subtitles (V)",
            HitId::TrimToggle => {
                if self.show_trim {
                    "Hide trim panel (T)"
                } else {
                    "Trim video (T)"
                }
            }
            HitId::TrimIn => "Set trim start (I)",
            HitId::TrimInJump => "Jump to trim start",
            HitId::TrimOut => "Set trim end (O)",
            HitId::TrimOutJump => "Jump to trim end",
            HitId::TrimLoop => "Loop trim range (L)",
            HitId::TrimReset => "Reset trim range",
            HitId::TrimModeMenu => "Trim mode",
            HitId::TrimSubCheck => "Include subtitles",
            HitId::TrimExport => "Save trimmed video (Ctrl+E)",
            HitId::TrimStop => "Stop export",
            HitId::TrimPlayOut => "Play output",
            HitId::TrimOpenFolder => "Open output folder",
            HitId::TrimDismiss => "Dismiss",
            HitId::FilmToggle => {
                if self.film_open {
                    "Hide filmstrip"
                } else {
                    "Show filmstrip"
                }
            }
            HitId::FsCorner => {
                if self.fullscreen {
                    "Exit fullscreen (Esc)"
                } else {
                    "Fullscreen (F11)"
                }
            }
            HitId::NavPrev => "Previous (Left)",
            HitId::NavNext => "Next (Right)",
            HitId::Image(ImgBtn::Crop) => "Crop (C)",
            HitId::Image(ImgBtn::Ratio) => "Aspect ratio",
            HitId::Image(ImgBtn::Apply) => "Apply crop (Enter)",
            HitId::Image(ImgBtn::Cancel) => "Cancel crop (Esc)",
            HitId::Image(ImgBtn::RotateL) => "Rotate left (Shift+R)",
            HitId::Image(ImgBtn::RotateR) => "Rotate right (R)",
            HitId::Image(ImgBtn::FlipH) => "Flip horizontally (H)",
            HitId::Image(ImgBtn::FlipV) => "Flip vertically (V)",
            HitId::Image(ImgBtn::Gray) => "Black & white",
            HitId::Image(ImgBtn::Half) => "Halve image resolution (undoable)",
            HitId::Image(ImgBtn::Undo) => "Undo (Ctrl+Z)",
            HitId::Image(ImgBtn::Fit) => "Fit to window (0)",
            HitId::Image(ImgBtn::Actual) => "Actual size (1)",
            HitId::Image(ImgBtn::Save) => "Save image (Ctrl+S)",
            HitId::Image(ImgBtn::Prev) => "Previous (Left)",
            HitId::Image(ImgBtn::Next) => "Next (Right)",
            _ => return None,
        };
        Some(text.to_string())
    }

    fn refresh_tooltip(&mut self, hit: HitId) {
        if hit == self.tip_hit {
            return;
        }
        self.hide_tooltip();
        self.tip_hit = hit;
        let Some(text) = self.tooltip_for(hit) else {
            return;
        };
        let anchor = self
            .layout
            .rect_of(hit)
            .unwrap_or(IRect::new(self.mouse_pos.0, self.mouse_pos.1, 1, 1));
        let tw = unsafe {
            let hdc = GetDC(self.hwnd);
            if hdc.is_null() {
                0
            } else {
                let w = measure_text_width(hdc, &text, self.fonts.ui_small);
                ReleaseDC(self.hwnd, hdc);
                w
            }
        };
        self.tip_text = text;
        self.tip_anchor = anchor;
        self.tip_w = (tw + self.s(18)).max(self.s(34));
        self.tip_since = Some(Instant::now());
        unsafe {
            SetTimer(self.hwnd, TIMER_TIP, 40, None);
        }
    }

    fn hide_tooltip(&mut self) {
        self.tip_since = None;
        self.tip_anchor = IRect::new(0, 0, 0, 0);
        if self.tip_visible {
            self.tip_visible = false;
            if !self.tooltip_popup.is_null() {
                unsafe {
                    ShowWindow(self.tooltip_popup, SW_HIDE);
                }
            }
        }
        unsafe {
            KillTimer(self.hwnd, TIMER_TIP);
        }
        self.tip_hit = HitId::None;
        self.tip_text.clear();
    }

    fn on_tip_timer(&mut self) {
        if self.tip_visible {
            return;
        }
        let Some(since) = self.tip_since else {
            unsafe {
                KillTimer(self.hwnd, TIMER_TIP);
            }
            return;
        };
        if since.elapsed().as_millis() < 450 {
            return;
        }
        if !self.mouse_in_window
            || self.hover_id != self.tip_hit
            || self.tip_text.is_empty()
            || self.tooltip_popup.is_null()
            || self.drag_mode != DragMode::None
        {
            self.hide_tooltip();
            return;
        }
        let w = self.tip_w.max(self.s(34));
        let h = self.s(26);
        let a = self.tip_anchor;
        let mut x = a.cx() - w / 2;
        let mut y = a.bottom() + self.s(6);
        if y + h > self.layout.win_h - self.s(4) {
            y = a.y - h - self.s(6);
        }
        y = y.clamp(self.s(4), (self.layout.win_h - h - self.s(4)).max(self.s(4)));
        x = x.clamp(self.s(4), (self.layout.win_w - w - self.s(4)).max(self.s(4)));
        let mut pt = POINT { x, y };
        unsafe {
            ClientToScreen(self.hwnd, &mut pt);
            SetWindowPos(
                self.tooltip_popup,
                std::ptr::null_mut(),
                pt.x,
                pt.y,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOREDRAW,
            );
            InvalidateRect(self.tooltip_popup, std::ptr::null(), 0);
        }
        self.tip_visible = true;
        unsafe {
            KillTimer(self.hwnd, TIMER_TIP);
        }
    }

    fn paint_tooltip_layered(&self, hwnd: HWND) {
        if hwnd.is_null() || !self.tip_visible {
            return;
        }
        let w = self.tip_w.max(self.s(34));
        let h = self.s(26);
        let radius = self.s(7) as f32;
        ui_fx::update_layered_from_gdi(hwnd, w, h, radius, 242, |hdc| {
            fill_rect(hdc, IRect::new(0, 0, w, h), rgb(31, 34, 41));
            stroke_round_rect(
                hdc,
                IRect::new(0, 0, w, h),
                radius as i32,
                rgb(86, 93, 108),
                1,
            );
            draw_text(
                hdc,
                IRect::new(0, 0, w, h),
                &self.tip_text,
                self.fonts.ui_small,
                CS6_TEXT_BRIGHT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        });
    }

    /// The file on screen (image or local media).
    fn current_path(&self) -> Option<PathBuf> {
        match self.image.as_ref() {
            Some(v) => Some(v.doc.path.clone()),
            None => self.state().source_path.clone(),
        }
    }

    fn sync_window_title(&mut self) {
        let title = if self.library_view {
            match &self.library_tab {
                LibTab::Favorites => "Library \u{2014} ViewItAll".to_string(),
                LibTab::Album(name) => format!("{} \u{2014} ViewItAll", name),
            }
        } else if let Some(v) = self.image.as_ref() {
            let name = v.doc.path.file_name().unwrap_or_default().to_string_lossy();
            let mark = if v.doc.is_dirty() { "* " } else { "" };
            format!("{}{} — ViewItAll", mark, name)
        } else {
            let st = self.state();
            if st.is_loaded && !st.title.is_empty() {
                format!("{} — ViewItAll", st.title)
            } else {
                "ViewItAll".to_string()
            }
        };
        if title != self.last_title {
            self.last_title = title.clone();
            let wide = to_wide(&title);
            unsafe {
                SetWindowTextW(self.hwnd, wide.as_ptr());
            }
        }
    }

    fn sync_timer(&self) {
        let hide_managed = (self.fullscreen || (self.autohide_in_window && self.state().is_loaded))
            && (self.state().is_loaded || self.image.is_some());
        let need_timer = self.toast.is_some()
            || self.trimmer.is_running()
            || self.updater.is_busy()
            || self.osd_until.is_some()
            || (hide_managed
                && (self.chrome_visible || (self.fullscreen && !self.cursor_hidden)));
        unsafe {
            if need_timer {
                SetTimer(self.hwnd, TIMER_HUD, 200, None);
            } else {
                KillTimer(self.hwnd, TIMER_HUD);
            }
        }
    }

    fn update_video_hwnd_bounds(&self) {
        // The music screen is painted by the main window; libmpv's child
        // window stays hidden so it never covers the album cover.
        let loaded = self.state().is_loaded && !self.library_view && !self.is_music_mode();
        unsafe {
            if loaded && self.layout.video_rect.w > 0 && self.layout.video_rect.h > 0 {
                let r = self.layout.video_rect;
                SetWindowPos(
                    self.video_hwnd,
                    std::ptr::null_mut(),
                    r.x,
                    r.y,
                    r.w,
                    r.h,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            } else {
                ShowWindow(self.video_hwnd, SW_HIDE);
            }
        }
    }

    fn open_file_dialog(&mut self) {
        self.show_os_cursor();
        let mut dialog = media_dialog("Open Video / Audio / Image");
        if let Some(cur) = self.current_path().as_deref().and_then(|p| p.parent()) {
            dialog = dialog.set_directory(cur);
        }
        if let Some(files) = dialog.pick_files() {
            if files.len() == 1 {
                self.open_media_file(files[0].clone(), true);
            } else if files.len() > 1 {
                self.clear_filmstrip_cache();
                self.playlist = files;
                self.reset_shuffle_queue();
                self.playlist_index = Some(0);
                if let Some(first) = self.playlist.first().cloned() {
                    self.play_path_only(first);
                }
            }
        }
    }

    fn add_files_dialog(&mut self) {
        self.show_os_cursor();
        let dialog = media_dialog("Add to Playlist");
        if let Some(files) = dialog.pick_files() {
            let was_empty = self.playlist.is_empty();
            for f in files {
                if !self.playlist.contains(&f) {
                    self.playlist.push(f);
                }
            }
            if was_empty && !self.playlist.is_empty() {
                self.playlist_index = Some(0);
                if let Some(first) = self.playlist.first().cloned() {
                    self.play_path_only(first);
                }
            }
            self.recompute_layout();
            self.update_video_hwnd_bounds();
            self.invalidate_all();
        }
    }

    fn open_subtitle_dialog(&mut self) {
        self.show_os_cursor();
        let mut dialog = rfd::FileDialog::new()
            .set_title("Load Subtitle File")
            .add_filter("Subtitle", SUBTITLE_EXTENSIONS)
            .add_filter("All Files", &["*"]);
        if let Some(cur) = self
            .state()
            .source_path
            .as_deref()
            .and_then(|p| p.parent())
        {
            dialog = dialog.set_directory(cur);
        }
        if let Some(sub_path) = dialog.pick_file() {
            if let Some(p) = self.player.as_mut() {
                match p.add_external_sub(&sub_path) {
                    Ok(()) => self.show_toast("Subtitle loaded"),
                    Err(e) => self.show_toast(format!("Failed: {}", e)),
                }
            }
        }
    }

    fn open_media_file(&mut self, path: PathBuf, populate_siblings: bool) {
        if is_subtitle_file(&path) {
            if let Some(p) = self.player.as_mut() {
                if p.state.is_loaded {
                    match p.add_external_sub(&path) {
                        Ok(()) => self.show_toast("Subtitle loaded"),
                        Err(e) => self.show_toast(format!("Failed: {}", e)),
                    }
                    return;
                }
            }
        }

        if populate_siblings {
            self.populate_playlist_from_folder(&path);
        } else if let Some(idx) = self.playlist.iter().position(|p| p == &path) {
            self.playlist_index = Some(idx);
        } else {
            self.playlist.push(path.clone());
            self.playlist_index = Some(self.playlist.len() - 1);
        }

        self.play_path_only(path);
    }

    fn play_path_only(&mut self, path: PathBuf) {
        if !self.confirm_discard_image() {
            // Stay on the image being edited
            self.playlist_index = self
                .image
                .as_ref()
                .and_then(|v| self.playlist.iter().position(|p| p == &v.doc.path));
            return;
        }
        if self.library_view {
            self.set_library_view(false);
        }
        self.hide_end_overlay();
        if is_image_file(&path) {
            self.open_image(path);
            return;
        }
        self.image = None;
        if let Some(i) = self.playlist_index {
            self.shuffle_bag.retain(|&x| x != i);
        }
        if !self.ensure_player() {
            return;
        }
        self.cancel_cover();
        self.eof_handled = false;
        self.trim_loop_preview = false;
        self.trim_start = 0.0;
        self.trim_end = 0.0;
        let music_file = is_audio_file(&path);
        if music_file || is_gif_file(&path) {
            self.show_trim = false;
        }
        self.music_fade_in = None;
        if let Some(p) = self.player.as_mut() {
            if music_file {
                // Start silent; fade in once the track is actually loaded.
                p.set_fade_scale(0.0);
                self.music_fade_scale = 0.0;
            } else {
                p.reset_fade();
                self.music_fade_scale = 1.0;
            }
            p.load_file(&path);
        }
        self.sync_loop();
        self.last_interaction = Instant::now();
        self.recompute_layout();
        self.update_video_hwnd_bounds();
        self.sync_window_title();
        self.sync_timer();
        self.invalidate_all();
    }

    fn open_url(&mut self, url: &str) {
        let trimmed = url.trim();
        if trimmed.is_empty() || !self.confirm_discard_image() {
            return;
        }
        if self.library_view {
            self.set_library_view(false);
        }
        self.image = None;
        if !self.ensure_player() {
            return;
        }
        self.cancel_cover();
        self.show_trim = false;
        self.music_fade_in = None;
        self.eof_handled = false;
        self.trim_loop_preview = false;
        self.trim_start = 0.0;
        self.trim_end = 0.0;
        if let Some(p) = self.player.as_mut() {
            p.reset_fade();
            self.music_fade_scale = 1.0;
            p.load_url(trimmed);
        }
        self.sync_loop();
        self.last_interaction = Instant::now();
        self.recompute_layout();
        self.update_video_hwnd_bounds();
        self.sync_window_title();
        self.sync_timer();
        self.invalidate_all();
    }

    fn populate_playlist_from_folder(&mut self, target: &Path) {
        // Browse everything playable in the folder together: photos, videos
        // and audio are one continuous list, sorted by name, so you can step
        // from any item to any other (photo -> video -> photo ...).
        let mut items = Vec::new();
        if let Some(parent) = target.parent() {
            if let Ok(entries) = std::fs::read_dir(parent) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_file() && (is_media_file(&p) || is_image_file(&p)) {
                        items.push(p);
                    }
                }
            }
        }
        items.sort_by(|a, b| {
            let an = a
                .file_name()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let bn = b
                .file_name()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            an.cmp(&bn)
        });
        if !items.iter().any(|p| p == target) {
            items.push(target.to_path_buf());
        }
        let idx = items.iter().position(|p| p == target);
        self.clear_filmstrip_cache();
        self.playlist = items;
        self.reset_shuffle_queue();
        self.playlist_index = idx;
    }

    fn play_next(&mut self) {
        if self.is_music_mode() {
            self.advance_music(true, false);
            return;
        }
        if let Some(i) = self.playlist_index {
            if i + 1 < self.playlist.len() {
                self.playlist_index = Some(i + 1);
                let next = self.playlist[i + 1].clone();
                self.play_path_only(next);
                self.sync_filmstrip_scroll();
            }
        }
    }

    fn play_prev(&mut self) {
        if self.is_music_mode() {
            self.advance_music(false, false);
            return;
        }
        if let Some(i) = self.playlist_index {
            if i > 0 {
                self.playlist_index = Some(i - 1);
                let prev = self.playlist[i - 1].clone();
                self.play_path_only(prev);
                self.sync_filmstrip_scroll();
            }
        }
    }

    fn seek_relative(&mut self, secs: f64) {
        if let Some(p) = self.player.as_mut() {
            p.seek_relative(secs);
        }
    }

    fn can_step_item(&self, forward: bool) -> bool {
        match self.playlist_index {
            Some(i) => {
                if forward {
                    i + 1 < self.playlist.len()
                } else {
                    i > 0
                }
            }
            None => false,
        }
    }

    // ========================================================================
    // Library view (Favorites + albums), Photos-style
    // ========================================================================
    fn library_current_items(&self) -> Vec<PathBuf> {
        let raw = match &self.library_tab {
            LibTab::Favorites => crate::library::favorite_paths(),
            LibTab::Album(name) => crate::library::album_paths(name),
        };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for p in raw {
            if p.is_file() {
                let key = p.to_string_lossy().to_lowercase();
                if seen.insert(key) {
                    out.push(p);
                }
            }
        }
        out
    }

    fn library_selected_path(&self) -> Option<PathBuf> {
        self.library_selected
            .and_then(|i| self.library_items.get(i).cloned())
    }

    /// Path the top-bar heart / + / copy / ... actions refer to: the current
    /// photo/video in the viewer, or the selected tile in the Library view.
    fn media_action_path(&self) -> Option<PathBuf> {
        if self.library_view {
            self.library_selected_path()
        } else {
            self.current_path()
        }
    }

    fn set_library_view(&mut self, on: bool) {
        if self.library_view == on {
            return;
        }
        self.library_view = on;
        if on {
            self.chrome_visible = true;
            if self.chrome_anim < 0.999 {
                self.chrome_anim = 1.0;
            }
            self.library_tab = LibTab::Favorites;
            self.library_tiles = true;
            self.library_scroll = 0;
            self.library_selected = None;
            self.library_albums = crate::library::album_names();
            self.library_items = self.library_current_items();
            self.hide_timeline_preview();
            self.hide_end_overlay();
            self.lib_resume_play = false;
            if let Some(p) = self.player.as_mut() {
                if p.state.is_loaded {
                    self.lib_resume_play = !p.state.paused;
                    p.set_pause(true);
                }
            }
        } else {
            if self.lib_resume_play {
                if let Some(p) = self.player.as_mut() {
                    if p.state.is_loaded {
                        p.set_pause(false);
                    }
                }
            }
            self.lib_resume_play = false;
            self.last_interaction = Instant::now();
        }
        self.recompute_layout();
        self.update_video_hwnd_bounds();
        self.sync_timer();
        self.invalidate_all();
    }

    fn build_library_layout(&mut self, l: &mut LayoutCache, w: i32, h: i32, top_h: i32) {
        let data = crate::library::load();
        self.library_albums = data.albums.iter().map(|a| a.name.clone()).collect();
        self.lib_fav_count = data
            .favorites
            .iter()
            .filter(|p| Path::new(p).is_file())
            .count();
        self.lib_album_counts = data
            .albums
            .iter()
            .map(|a| a.items.iter().filter(|p| Path::new(p).is_file()).count())
            .collect();
        let tab_missing = matches!(&self.library_tab, LibTab::Album(n) if !self.library_albums.iter().any(|a| a == n));
        if tab_missing {
            self.library_tab = LibTab::Favorites;
        }
        self.sync_window_title();
        self.library_items = self.library_current_items();
        if let Some(sel) = self.library_selected {
            if sel >= self.library_items.len() {
                self.library_selected = None;
            }
        }
        let area = IRect::new(0, top_h, w, (h - top_h).max(1));
        l.video_rect = area;
        let side = IRect::new(
            area.x + self.s(14),
            area.y + self.s(14),
            self.s(196),
            (area.h - self.s(28)).max(0),
        );
        let content_x = side.right() + self.s(14);
        let content = IRect::new(
            content_x,
            area.y + self.s(14),
            (area.right() - self.s(14) - content_x).max(self.s(120)),
            (area.h - self.s(28)).max(0),
        );
        l.lib_sidebar = side;
        l.lib_content = content;

        // Sidebar: Favorites + album tabs + New Album + close.
        let row_h = self.s(34);
        let mut y = side.y + self.s(42);
        l.hits.push((
            IRect::new(side.x + self.s(8), y, (side.w - self.s(16)).max(0), row_h),
            HitId::LibTabFavorites,
        ));
        y += row_h + self.s(8);
        let album_limit = side.bottom() - self.s(48);
        for (i, _name) in self.library_albums.iter().enumerate() {
            if y + self.s(32) > album_limit {
                break;
            }
            let r = IRect::new(side.x + self.s(8), y, (side.w - self.s(16)).max(0), self.s(32));
            l.hits.push((r, HitId::LibTabAlbum(i)));
            y += self.s(32) + self.s(2);
        }
        l.hits.push((
            IRect::new(
                side.x + self.s(8),
                side.bottom() - self.s(40),
                (side.w - self.s(16)).max(0),
                self.s(32),
            ),
            HitId::LibNewAlbum,
        ));
        l.hits.push((
            IRect::new(side.right() - self.s(30), side.y + self.s(6), self.s(24), self.s(24)),
            HitId::LibClose,
        ));

        // Content header buttons.
        let bh = self.s(30);
        let by = content.y + self.s(6);
        let mut rx = content.right() - self.s(8);
        let exp_w = self.s(96);
        rx -= exp_w;
        l.hits.push((IRect::new(rx, by, exp_w, bh), HitId::LibExport));
        rx -= self.s(12);
        let det_w = self.s(64);
        rx -= det_w;
        l.hits.push((IRect::new(rx, by, det_w, bh), HitId::LibViewDetails));
        rx -= self.s(4);
        let til_w = self.s(56);
        rx -= til_w;
        l.hits.push((IRect::new(rx, by, til_w, bh), HitId::LibViewTiles));

        // Items (tiles or details rows).
        let grid = IRect::new(
            content.x + self.s(6),
            content.y + self.s(50),
            (content.w - self.s(20)).max(10),
            (content.h - self.s(56)).max(10),
        );
        l.lib_grid = grid;
        l.lib_item_rects.clear();
        let n = self.library_items.len() as i32;
        if self.library_tiles {
            let tw = self.s(208);
            let th = self.s(117);
            let total_h = th + self.s(28);
            let gap = self.s(12);
            let cols = ((grid.w + gap) / (tw + gap)).max(1);
            let rows = if n > 0 { (n + cols - 1) / cols } else { 0 };
            let content_h = rows * (total_h + gap) - gap;
            let max_scroll = (content_h - grid.h).max(0);
            l.lib_scroll_max = max_scroll;
            self.library_scroll = self.library_scroll.clamp(0, max_scroll);
            for i in 0..n {
                let col = i % cols;
                let row = i / cols;
                let r = IRect::new(
                    grid.x + col * (tw + gap),
                    grid.y + row * (total_h + gap) - self.library_scroll,
                    tw,
                    total_h,
                );
                l.lib_item_rects.push(r);
                if r.bottom() > grid.y && r.y < grid.bottom() {
                    l.hits
                        .push((intersect_rect(r, grid), HitId::LibItem(i as usize)));
                }
            }
        } else {
            let row_h = self.s(44);
            let gap = self.s(4);
            let content_h = if n > 0 { n * (row_h + gap) - gap } else { 0 };
            let max_scroll = (content_h - grid.h).max(0);
            l.lib_scroll_max = max_scroll;
            self.library_scroll = self.library_scroll.clamp(0, max_scroll);
            for i in 0..n {
                let r = IRect::new(
                    grid.x,
                    grid.y + i * (row_h + gap) - self.library_scroll,
                    grid.w,
                    row_h,
                );
                l.lib_item_rects.push(r);
                if r.bottom() > grid.y && r.y < grid.bottom() {
                    l.hits
                        .push((intersect_rect(r, grid), HitId::LibItem(i as usize)));
                }
            }
        }
    }

    fn schedule_library_thumbs(&mut self) {
        if !self.library_view || self.layout.lib_grid.h <= 0 {
            return;
        }
        let grid = self.layout.lib_grid;
        let rects = self.layout.lib_item_rects.clone();
        let items = self.library_items.clone();
        for (i, r) in rects.iter().enumerate() {
            if self.film_inflight.len() >= FILM_MAX_INFLIGHT {
                break;
            }
            if r.bottom() <= grid.y || r.y >= grid.bottom() {
                continue;
            }
            let Some(path) = items.get(i).cloned() else {
                continue;
            };
            if self.film_thumbs.contains_key(&path)
                || self.film_inflight.contains(&path)
                || self.film_failed.contains(&path)
            {
                continue;
            }
            if !path.is_file() {
                self.film_failed.insert(path);
                continue;
            }
            self.film_inflight.insert(path.clone());
            spawn_film_thumb(self.hwnd as isize, self.film_tx.clone(), path, is_image_file(&items[i]));
        }
    }

    fn library_title(&self) -> String {
        match &self.library_tab {
            LibTab::Favorites => "Favorites".to_string(),
            LibTab::Album(name) => name.clone(),
        }
    }

    fn paint_library(&self, hdc: HDC) {
        let l = &self.layout;
        let side = l.lib_sidebar;
        let content = l.lib_content;
        if side.w <= 0 || content.w <= 0 {
            return;
        }
        // Sidebar card
        self.draw_panel_alpha(hdc, side, self.s(16), (panel_opacity() + 0.08).min(1.0));
        draw_text(
            hdc,
            IRect::new(side.x + self.s(16), side.y + self.s(8), (side.w - self.s(56)).max(0), self.s(26)),
            "Collections",
            self.fonts.ui_bold,
            CS6_TEXT_BRIGHT,
            DT_LEFT | DT_VCENTER,
        );
        if let Some(r) = l.rect_of(HitId::LibClose) {
            let hov = self.hover_id == HitId::LibClose;
            if hov {
                fill_round_rect_alpha(hdc, r, self.s(6), rgb(255, 255, 255), 0.08);
            }
            draw_text(
                hdc,
                r,
                "×",
                self.fonts.ui,
                if hov { AE_RED } else { CS6_TEXT_DIM },
                DT_CENTER | DT_VCENTER,
            );
        }
        // Favorites row
        if let Some(r) = l.rect_of(HitId::LibTabFavorites) {
            let active = matches!(self.library_tab, LibTab::Favorites);
            let hov = self.hover_id == HitId::LibTabFavorites;
            if active {
                fill_round_rect_alpha(hdc, r, self.s(9), rgb(255, 255, 255), 0.10);
                stroke_round_rect(hdc, r, self.s(9), rgb(92, 90, 100), 1);
            } else if hov {
                fill_round_rect_alpha(hdc, r, self.s(9), rgb(255, 255, 255), 0.05);
            }
            draw_heart_icon(
                hdc,
                r.x + self.s(17),
                r.cy(),
                self.s(14),
                if active { AE_RED } else { CS6_TEXT },
                active,
            );
            draw_text(
                hdc,
                IRect::new(r.x + self.s(32), r.y, (r.w - self.s(58)).max(0), r.h),
                "Favorites",
                self.fonts.ui_small,
                if active {
                    CS6_TEXT_BRIGHT
                } else if hov {
                    CS6_TEXT
                } else {
                    CS6_TEXT_DIM
                },
                DT_LEFT | DT_VCENTER,
            );
            let fav_n = self.lib_fav_count.to_string();
            draw_text(
                hdc,
                IRect::new(r.right() - self.s(38), r.y, self.s(30), r.h),
                &fav_n,
                self.fonts.ui_small,
                CS6_TEXT_DIM,
                DT_RIGHT | DT_VCENTER,
            );
        }
        // Album rows
        for (i, name) in self.library_albums.iter().enumerate() {
            let Some(r) = l.rect_of(HitId::LibTabAlbum(i)) else {
                continue;
            };
            let active = matches!(&self.library_tab, LibTab::Album(n) if n == name);
            let hov = self.hover_id == HitId::LibTabAlbum(i);
            if active {
                fill_round_rect_alpha(hdc, r, self.s(9), rgb(255, 255, 255), 0.10);
                stroke_round_rect(hdc, r, self.s(9), rgb(92, 90, 100), 1);
            } else if hov {
                fill_round_rect_alpha(hdc, r, self.s(9), rgb(255, 255, 255), 0.05);
            }
            draw_folder_icon(
                hdc,
                r.x + self.s(17),
                r.cy(),
                self.s(13),
                if active { accent() } else { CS6_TEXT_DIM },
            );
            draw_text(
                hdc,
                IRect::new(r.x + self.s(32), r.y, (r.w - self.s(56)).max(0), r.h),
                name,
                self.fonts.ui_small,
                if active {
                    CS6_TEXT_BRIGHT
                } else if hov {
                    CS6_TEXT
                } else {
                    CS6_TEXT_DIM
                },
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );
            let album_n = self
                .lib_album_counts
                .get(i)
                .copied()
                .unwrap_or(0)
                .to_string();
            draw_text(
                hdc,
                IRect::new(r.right() - self.s(38), r.y, self.s(30), r.h),
                &album_n,
                self.fonts.ui_small,
                CS6_TEXT_DIM,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
            );
        }
        // Hairline above the footer action, then a quiet ghost button.
        hline(
            hdc,
            side.x + self.s(14),
            side.right() - self.s(14),
            side.bottom() - self.s(46),
            rgb(54, 54, 60),
        );
        if let Some(r) = l.rect_of(HitId::LibNewAlbum) {
            let hov = self.hover_id == HitId::LibNewAlbum;
            if hov {
                fill_round_rect_alpha(hdc, r, self.s(9), rgb(255, 255, 255), 0.08);
            }
            draw_text(
                hdc,
                r,
                "+ New album",
                self.fonts.ui_small,
                if hov { CS6_TEXT_BRIGHT } else { CS6_TEXT_DIM },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }

        // Content card
        self.draw_panel_alpha(hdc, content, self.s(16), (panel_opacity() + 0.08).min(1.0));
        let title = self.library_title();
        let header_r = IRect::new(
            content.x + self.s(18),
            content.y + self.s(6),
            (content.w - self.s(260)).max(0),
            self.s(30),
        );
        draw_text(
            hdc,
            header_r,
            &title,
            self.fonts.ui_bold,
            CS6_TEXT_BRIGHT,
            DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
        );
        let title_w = measure_text_width(hdc, &title, self.fonts.ui_bold);
        let count = format!(
            "· {} item{}",
            self.library_items.len(),
            if self.library_items.len() == 1 { "" } else { "s" }
        );
        let count_x = header_r.x + title_w + self.s(8);
        if count_x < header_r.right() - self.s(40) {
            draw_text(
                hdc,
                IRect::new(count_x, header_r.y, (header_r.right() - count_x).max(0), header_r.h),
                &count,
                self.fonts.ui_small,
                CS6_TEXT_DIM,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
        }
        // Tiles | Details segmented control in one quiet container.
        if let (Some(tiles), Some(details)) = (
            l.rect_of(HitId::LibViewTiles),
            l.rect_of(HitId::LibViewDetails),
        ) {
            let gx0 = tiles.x.min(details.x) - self.s(2);
            let gx1 = tiles.right().max(details.right()) + self.s(2);
            let group = IRect::new(gx0, tiles.y - self.s(2), gx1 - gx0, tiles.h + self.s(4));
            fill_round_rect_alpha(hdc, group, self.s(10), rgb(255, 255, 255), 0.04);
            stroke_round_rect(hdc, group, self.s(10), rgb(56, 56, 62), 1);
            for (id, label, active) in [
                (HitId::LibViewTiles, "Tiles", self.library_tiles),
                (HitId::LibViewDetails, "Details", !self.library_tiles),
            ] {
                if let Some(r) = l.rect_of(id) {
                    let hov = self.hover_id == id;
                    if active {
                        fill_round_rect_alpha(hdc, r, self.s(8), rgb(255, 255, 255), 0.12);
                        stroke_round_rect(hdc, r, self.s(8), rgb(78, 76, 86), 1);
                    } else if hov {
                        fill_round_rect_alpha(hdc, r, self.s(8), rgb(255, 255, 255), 0.06);
                    }
                    draw_text(
                        hdc,
                        r,
                        label,
                        self.fonts.ui_small,
                        if active {
                            CS6_TEXT_BRIGHT
                        } else if hov {
                            CS6_TEXT
                        } else {
                            CS6_TEXT_DIM
                        },
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }
            }
            if let Some(exp) = l.rect_of(HitId::LibExport) {
                draw_cs6_vsep(
                    hdc,
                    (group.right() + exp.x) / 2,
                    exp.cy() - self.s(9),
                    self.s(18),
                );
            }
        }
        if let Some(r) = l.rect_of(HitId::LibExport) {
            let can = !self.library_items.is_empty();
            draw_cs6_button(
                hdc,
                r,
                "Export…",
                self.fonts.ui_small,
                false,
                self.hover_id == HitId::LibExport && can,
                can,
                accent(),
            );
        }

        let grid = l.lib_grid;
        if self.library_items.is_empty() {
            let hint = match &self.library_tab {
                LibTab::Favorites => {
                    "No favorites yet.\nOpen a photo or video and click the heart in the top bar."
                }
                LibTab::Album(_) => {
                    "This album is empty.\nUse the + button in the top bar to add photos and videos."
                }
            };
            draw_text(
                hdc,
                grid,
                hint,
                self.fonts.ui,
                CS6_TEXT_DIM,
                DT_CENTER | DT_VCENTER | DT_WORDBREAK,
            );
            return;
        }

        // Scrollbar (when the content is taller than the viewport)
        if l.lib_scroll_max > 0 {
            let track = IRect::new(content.right() - self.s(11), grid.y, self.s(4), grid.h);
            fill_round_rect_alpha(hdc, track, self.s(2), rgb(255, 255, 255), 0.06);
            let total = (grid.h + l.lib_scroll_max).max(1) as f32;
            let thumb_h = ((grid.h as f32 * grid.h as f32 / total).round() as i32)
                .clamp(self.s(28).min(grid.h), grid.h);
            let travel = (grid.h - thumb_h).max(0);
            let ty = grid.y
                + (travel as f32
                    * (self.library_scroll as f32 / l.lib_scroll_max as f32).clamp(0.0, 1.0))
                    .round() as i32;
            fill_round_rect(
                hdc,
                IRect::new(track.x, ty, track.w, thumb_h),
                self.s(2),
                rgb(118, 116, 128),
            );
        }

        let saved = unsafe { SaveDC(hdc) };
        unsafe {
            IntersectClipRect(hdc, grid.x, grid.y, grid.right(), grid.bottom());
        }
        for (i, path) in self.library_items.iter().enumerate() {
            let Some(r) = l.lib_item_rects.get(i).copied() else {
                continue;
            };
            if r.bottom() <= grid.y || r.y >= grid.bottom() {
                continue;
            }
            let selected = self.library_selected == Some(i);
            let hov = self.hover_id == HitId::LibItem(i);
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if self.library_tiles {
                let thumb = IRect::new(r.x, r.y, r.w, self.s(117));
                if selected {
                    fill_round_rect_alpha(
                        hdc,
                        IRect::new(r.x - self.s(3), r.y - self.s(3), r.w + self.s(6), r.h + self.s(6)),
                        self.s(13),
                        rgb(255, 255, 255),
                        0.10,
                    );
                } else if hov {
                    fill_round_rect_alpha(
                        hdc,
                        IRect::new(r.x - self.s(2), r.y - self.s(2), r.w + self.s(4), r.h + self.s(4)),
                        self.s(12),
                        rgb(255, 255, 255),
                        0.06,
                    );
                }
                fill_round_rect(hdc, thumb, self.s(9), rgb(22, 22, 27));
                if let Some((hbmp, bw, bh)) = self.film_thumbs.get(path) {
                    draw_round_image(hdc, *hbmp, *bw, *bh, thumb, self.s(9));
                } else {
                    draw_text(
                        hdc,
                        thumb,
                        "...",
                        self.fonts.ui_small,
                        CS6_TEXT_DISABLED,
                        DT_CENTER | DT_VCENTER,
                    );
                }
                if !is_image_file(path) {
                    let badge = IRect::new(
                        thumb.x + self.s(6),
                        thumb.bottom() - self.s(22),
                        self.s(44),
                        self.s(16),
                    );
                    fill_round_rect_alpha(hdc, badge, self.s(8), rgb(10, 12, 16), 0.72);
                    draw_text(
                        hdc,
                        badge,
                        "VIDEO",
                        self.fonts.mono_small,
                        CS6_TEXT_BRIGHT,
                        DT_CENTER | DT_VCENTER,
                    );
                }
                draw_text(
                    hdc,
                    IRect::new(r.x + self.s(4), thumb.bottom() + self.s(2), (r.w - self.s(8)).max(0), self.s(24)),
                    &name,
                    self.fonts.ui_small,
                    if selected { CS6_TEXT_BRIGHT } else { CS6_TEXT },
                    DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS,
                );
                if selected {
                    stroke_round_rect(hdc, thumb, self.s(9), accent(), self.s(2).max(2));
                }
            } else {
                if selected {
                    fill_round_rect_alpha(hdc, r, self.s(10), rgb(255, 255, 255), 0.10);
                    stroke_round_rect(hdc, r, self.s(10), rgb(92, 90, 100), 1);
                } else if hov {
                    fill_round_rect_alpha(hdc, r, self.s(10), rgb(255, 255, 255), 0.05);
                }
                let thumb = IRect::new(r.x + self.s(8), r.y + self.s(4), self.s(64), (r.h - self.s(8)).max(1));
                fill_round_rect(hdc, thumb, self.s(6), rgb(22, 22, 27));
                if let Some((hbmp, bw, bh)) = self.film_thumbs.get(path) {
                    draw_round_image(hdc, *hbmp, *bw, *bh, thumb, self.s(6));
                }
                draw_text(
                    hdc,
                    IRect::new(r.x + self.s(84), r.y, (r.w * 46 / 100).max(80), r.h),
                    &name,
                    self.fonts.ui_small,
                    CS6_TEXT_BRIGHT,
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
                let kind = if is_image_file(path) { "Photo" } else { "Video" };
                let size = std::fs::metadata(path)
                    .map(|m| format_bytes(m.len()))
                    .unwrap_or_default();
                draw_text(
                    hdc,
                    IRect::new(r.x + r.w * 54 / 100, r.y, r.w * 16 / 100, r.h),
                    kind,
                    self.fonts.ui_small,
                    CS6_TEXT_DIM,
                    DT_LEFT | DT_VCENTER,
                );
                draw_text(
                    hdc,
                    IRect::new(r.x + r.w * 72 / 100, r.y, r.w * 22 / 100, r.h),
                    &size,
                    self.fonts.mono,
                    CS6_TEXT_DIM,
                    DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                );
            }
        }
        if saved != 0 {
            unsafe {
                RestoreDC(hdc, saved);
            }
        }
    }

    fn on_library_click(&mut self, hit: HitId, _x: i32, _y: i32) {
        match hit {
            HitId::LibClose => self.set_library_view(false),
            HitId::LibraryBtn => self.set_library_view(!self.library_view),
            HitId::LibTabFavorites => {
                self.library_tab = LibTab::Favorites;
                self.library_scroll = 0;
                self.library_selected = None;
                self.recompute_layout();
                self.invalidate_all();
            }
            HitId::LibTabAlbum(i) => {
                if let Some(name) = self.library_albums.get(i).cloned() {
                    self.library_tab = LibTab::Album(name);
                    self.library_scroll = 0;
                    self.library_selected = None;
                    self.recompute_layout();
                    self.invalidate_all();
                }
            }
            HitId::LibNewAlbum => self.prompt_new_album(None),
            HitId::LibExport => self.export_current_library(),
            HitId::LibViewTiles => {
                self.library_tiles = true;
                crate::settings::modify(|p| p.library_tiles = true);
                self.library_scroll = 0;
                self.recompute_layout();
                self.invalidate_all();
            }
            HitId::LibViewDetails => {
                self.library_tiles = false;
                crate::settings::modify(|p| p.library_tiles = false);
                self.library_scroll = 0;
                self.recompute_layout();
                self.invalidate_all();
            }
            HitId::LibItem(i) => {
                self.library_selected = Some(i);
                self.invalidate_all();
            }
            HitId::FavBtn => self.toggle_favorite(),
            HitId::AlbumAddBtn => self.open_album_add_menu(),
            HitId::CopyBtn => self.copy_media_to_clipboard(),
            HitId::MoreBtn => self.open_more_menu(),
            HitId::ListBtn => {
                self.set_library_view(false);
                self.show_right_dock = true;
                self.right_tab = RightTab::List;
                self.recompute_layout();
                self.update_video_hwnd_bounds();
                self.invalidate_all();
            }
            HitId::InfoBtn => {
                self.set_library_view(false);
                self.show_right_dock = true;
                self.right_tab = RightTab::Info;
                self.recompute_layout();
                self.update_video_hwnd_bounds();
                self.invalidate_all();
            }
            HitId::MenuFile => self.open_file_menu(),
            HitId::MenuVideo => self.open_video_menu(),
            HitId::MenuHelp => self.open_help_menu(),
            _ => {}
        }
    }

    fn open_library_item(&mut self, idx: usize) {
        let Some(path) = self.library_items.get(idx).cloned() else {
            return;
        };
        let items = self.library_items.clone();
        self.set_library_view(false);
        self.clear_filmstrip_cache();
        self.playlist = items;
        self.reset_shuffle_queue();
        self.playlist_index = Some(idx);
        self.play_path_only(path);
        self.sync_filmstrip_scroll();
    }

    fn library_move_selection(&mut self, delta: i32) {
        let n = self.library_items.len();
        if n == 0 {
            return;
        }
        let cur = match self.library_selected {
            Some(i) => i as i32,
            None => {
                if delta > 0 {
                    -1
                } else {
                    n as i32
                }
            }
        };
        let next = (cur + delta).clamp(0, n as i32 - 1) as usize;
        self.library_selected = Some(next);
        if let Some(r) = self.layout.lib_item_rects.get(next).copied() {
            let grid = self.layout.lib_grid;
            if r.y < grid.y {
                self.library_scroll = (self.library_scroll - (grid.y - r.y)).max(0);
            } else if r.bottom() > grid.bottom() {
                self.library_scroll = (self.library_scroll + (r.bottom() - grid.bottom()))
                    .min(self.layout.lib_scroll_max);
            }
        }
        self.recompute_layout();
        self.invalidate_all();
    }

    fn prompt_new_album(&mut self, add_path: Option<PathBuf>) {
        let Some(name) = show_text_input_modal(
            self.hwnd,
            self.hinstance,
            "New album",
            "Album name",
            "",
            "Create",
        ) else {
            return;
        };
        match crate::library::create_album(&name) {
            Ok(()) => {
                let name = name.trim().to_string();
                let mut added = false;
                if let Some(p) = add_path {
                    if p.is_file() {
                        added = crate::library::toggle_in_album(&name, &p);
                    }
                }
                self.library_albums = crate::library::album_names();
                self.show_toast(if added {
                    format!("Album \"{}\" created with current item", name)
                } else {
                    format!("Album \"{}\" created", name)
                });
                if self.library_view {
                    self.library_tab = LibTab::Album(name);
                    self.library_scroll = 0;
                    self.library_selected = None;
                    self.recompute_layout();
                    self.invalidate_all();
                }
            }
            Err(e) => self.show_toast(e),
        }
    }

    fn export_current_library(&mut self) {
        if self.library_items.is_empty() {
            self.show_toast("Nothing to export");
            return;
        }
        let Some(dest_root) = rfd::FileDialog::new()
            .set_title("Choose Folder to Export Album")
            .pick_folder()
        else {
            return;
        };
        let name = match &self.library_tab {
            LibTab::Favorites => "Favorites".to_string(),
            LibTab::Album(n) => n.clone(),
        };
        match export_library_items(&self.library_items, &name, &dest_root) {
            Ok((copied, dest_dir)) => self.show_toast(format!(
                "Exported {} item(s) to {}",
                copied,
                dest_dir.display()
            )),
            Err(e) => self.show_toast(format!("Export failed: {}", e)),
        }
    }

    fn toggle_favorite(&mut self) {
        let Some(path) = self.media_action_path() else {
            self.show_toast("Select a photo or video first");
            return;
        };
        let now = crate::library::toggle_favorite(&path);
        self.show_toast(if now {
            "Added to Favorites"
        } else {
            "Removed from Favorites"
        });
        if self.library_view {
            if matches!(self.library_tab, LibTab::Favorites) {
                self.library_selected = None;
            }
            self.recompute_layout();
            self.invalidate_all();
        } else {
            self.invalidate_rect(self.layout.top_bar);
        }
    }

    fn open_album_add_menu(&mut self) {
        let Some(path) = self.media_action_path() else {
            self.show_toast("Select a photo or video first");
            return;
        };
        let albums = crate::library::album_names();
        let mut labels: Vec<String> = Vec::new();
        for name in &albums {
            labels.push(name.clone());
        }
        let new_id = (albums.len() + 1) as u32;
        let mut items: Vec<(u32, &str, bool, bool)> = Vec::new();
        for (i, name) in albums.iter().enumerate() {
            let checked = crate::library::album_contains(name, &path);
            items.push(((i + 1) as u32, labels[i].as_str(), true, checked));
        }
        if !items.is_empty() {
            items.push((0, "", true, false));
        }
        items.push((new_id, "+ New Album...", true, false));
        let cmd = self.show_popup_menu(HitId::AlbumAddBtn, &items);
        if cmd == 0 {
            return;
        }
        if cmd == new_id {
            self.prompt_new_album(Some(path));
            return;
        }
        if cmd >= 1 && (cmd as usize) <= albums.len() {
            let name = &albums[(cmd - 1) as usize];
            let added = crate::library::toggle_in_album(name, &path);
            self.show_toast(if added {
                format!("Added to album \"{}\"", name)
            } else {
                format!("Removed from album \"{}\"", name)
            });
            if self.library_view {
                self.library_selected = None;
                self.recompute_layout();
                self.invalidate_all();
            } else {
                self.invalidate_rect(self.layout.top_bar);
            }
        }
    }

    fn open_more_menu(&mut self) {
        let path = self.media_action_path();
        let is_img = path.as_ref().is_some_and(|p| is_image_file(p));
        let items: Vec<(u32, &str, bool, bool)> = vec![
            (1, "Set as Desktop Background", is_img, false),
            (
                2,
                if is_img {
                    "Copy Photo\tCtrl+C"
                } else {
                    "Copy File Path"
                },
                path.is_some(),
                false,
            ),
            (0, "", true, false),
            (3, "Open File Location", path.is_some(), false),
            (4, "File Info", path.is_some(), false),
        ];
        match self.show_popup_menu(HitId::MoreBtn, &items) {
            1 => self.set_desktop_wallpaper(),
            2 => self.copy_media_to_clipboard(),
            3 => {
                if let Some(p) = path {
                    reveal_in_explorer(&p);
                }
            }
            4 => {
                if self.library_view {
                    self.set_library_view(false);
                }
                self.show_right_dock = true;
                self.right_tab = RightTab::Info;
                self.recompute_layout();
                self.update_video_hwnd_bounds();
                self.invalidate_all();
            }
            _ => {}
        }
    }

    fn copy_media_to_clipboard(&mut self) {
        let Some(path) = self.media_action_path() else {
            self.show_toast("Select a photo or video first");
            return;
        };
        if is_image_file(&path) {
            let in_memory = if !self.library_view {
                self.image
                    .as_ref()
                    .filter(|v| v.doc.path == path)
                    .map(|v| v.doc.pixels().clone())
            } else {
                None
            };
            let img = match in_memory {
                Some(p) => p,
                None => match ImageDoc::load(&path) {
                    Ok(d) => d.pixels().clone(),
                    Err(e) => {
                        self.show_toast(format!("Copy failed: {}", e));
                        return;
                    }
                },
            };
            if copy_rgba_to_clipboard(self.hwnd, &img) {
                self.show_toast("Photo copied to clipboard");
            } else {
                self.show_toast("Copy to clipboard failed");
            }
        } else if copy_text_to_clipboard(self.hwnd, &path.to_string_lossy()) {
            self.show_toast("File path copied to clipboard");
        } else {
            self.show_toast("Copy to clipboard failed");
        }
    }

    fn set_desktop_wallpaper(&mut self) {
        let Some(path) = self.media_action_path() else {
            self.show_toast("Select a photo first");
            return;
        };
        if !is_image_file(&path) {
            self.show_toast("Desktop background can only be set from a photo");
            return;
        }
        let in_memory = if !self.library_view {
            self.image
                .as_ref()
                .filter(|v| v.doc.path == path)
                .map(|v| v.doc.pixels().clone())
        } else {
            None
        };
        let pixels = match in_memory {
            Some(p) => p,
            None => match ImageDoc::load(&path) {
                Ok(d) => d.pixels().clone(),
                Err(e) => {
                    self.show_toast(format!("Wallpaper failed: {}", e));
                    return;
                }
            },
        };
        let dir = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("ViewItAll");
        let _ = std::fs::create_dir_all(&dir);
        let out = dir.join("wallpaper.png");
        if let Err(e) = pixels.save(&out) {
            self.show_toast(format!("Wallpaper failed: {}", e));
            return;
        }
        let wide = to_wide(&out.to_string_lossy());
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_SETDESKWALLPAPER,
                0,
                wide.as_ptr() as *mut c_void,
                SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
            ) != 0
        };
        self.show_toast(if ok {
            "Desktop background updated"
        } else {
            "Could not set desktop background"
        });
    }

    // ========================================================================
    // Photos-style prev/next overlay buttons above the media surface
    // ========================================================================
    fn nav_canvas_size(&self) -> i32 {
        let d = self
            .layout
            .nav_prev
            .or(self.layout.nav_next)
            .map(|r| r.w)
            .unwrap_or_else(|| self.s(48));
        d + self.s(NAV_GLOW_PAD) * 2
    }

    fn sync_nav_windows(&mut self) {
        // Visual buttons are layered, per-pixel-alpha popups. Their window is the
        // button rect inflated by NAV_GLOW_PAD, leaving room for the soft shadow
        // and the blue hover glow around the circle. The invisible hit zones
        // stay on top of them. Each popup remembers its last screen placement
        // so layout refreshes that do not move it (filmstrip scrolling, hover
        // repaints) cost nothing.
        let pad = self.s(NAV_GLOW_PAD);
        let alpha_q = (self.chrome_anim.clamp(0.0, 1.0) * 255.0).round() as u32;
        let specs: [(HWND, Option<IRect>, i32, u32); 4] = [
            (self.nav_left, self.layout.nav_prev, pad, alpha_q),
            (self.nav_right, self.layout.nav_next, pad, alpha_q),
            (self.nav_hit_left, self.layout.nav_prev_zone, 0, 0),
            (self.nav_hit_right, self.layout.nav_next_zone, 0, 0),
        ];
        for (i, (hwnd, rect, inflate, paint_key)) in specs.into_iter().enumerate() {
            if hwnd.is_null() {
                continue;
            }
            match rect {
                Some(r) => {
                    let mut pt = POINT {
                        x: r.x - inflate,
                        y: r.y - inflate,
                    };
                    unsafe {
                        ClientToScreen(self.hwnd, &mut pt);
                    }
                    let w = r.w + inflate * 2;
                    let h = r.h + inflate * 2;
                    let key = (pt.x, pt.y, w, h, paint_key);
                    if self.nav_synced[i] == Some(key) {
                        continue;
                    }
                    let moved = match self.nav_synced[i] {
                        Some(k) => k.0 != pt.x || k.1 != pt.y || k.2 != w || k.3 != h,
                        None => true,
                    };
                    self.nav_synced[i] = Some(key);
                    let visual = inflate > 0;
                    unsafe {
                        if moved {
                            SetWindowPos(
                                hwnd,
                                std::ptr::null_mut(),
                                pt.x,
                                pt.y,
                                w,
                                h,
                                SWP_NOZORDER
                                    | SWP_NOACTIVATE
                                    | SWP_SHOWWINDOW
                                    | if visual { SWP_NOREDRAW } else { 0 },
                            );
                        }
                        if visual {
                            InvalidateRect(hwnd, std::ptr::null(), 0);
                        }
                    }
                }
                None => {
                    if self.nav_synced[i].is_some() {
                        self.nav_synced[i] = None;
                        unsafe {
                            ShowWindow(hwnd, SW_HIDE);
                        }
                    }
                }
            }
        }
        if !self.end_popup.is_null() && unsafe { IsWindowVisible(self.end_popup) } != 0 {
            self.position_end_overlay();
        }
        if !self.osd_popup.is_null() && unsafe { IsWindowVisible(self.osd_popup) } != 0 {
            self.position_volume_osd();
        }
        if !self.toast_popup.is_null() && unsafe { IsWindowVisible(self.toast_popup) } != 0 {
            self.position_toast_popup();
        }
    }

    fn paint_nav_button(&self, hwnd: HWND, is_left: bool) {
        let size = self.nav_canvas_size().max(16);
        let intensity = if is_left {
            self.nav_glow_left
        } else {
            self.nav_glow_right
        };
        let pixels = ui_fx::nav_button_pixels(size, self.dpi, intensity, is_left);
        // Fade with the surrounding chrome when the OSD slides away.
        let alpha = (self.chrome_anim.clamp(0.0, 1.0) * 255.0).round() as u8;
        ui_fx::update_layered_window_alpha(hwnd, &pixels, size, size, alpha);
    }

    // ========================================================================
    // Hover motion: filmstrip reveal + nav button glow
    // ========================================================================
    fn hide_os_cursor(&mut self) {
        if !self.cursor_hidden {
            unsafe {
                ShowCursor(0);
                // Clear the cursor handle as well so a later WM_SETCURSOR /
                // DefWindowProc pass cannot bring the pointer back.
                SetCursor(std::ptr::null_mut());
            }
            self.cursor_hidden = true;
        }
    }

    fn show_os_cursor(&mut self) {
        if self.cursor_hidden {
            unsafe {
                ShowCursor(1);
                SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW));
            }
            self.cursor_hidden = false;
        }
    }

    fn ensure_anim_timer(&mut self) {
        if !self.anim_timer_on {
            self.anim_timer_on = true;
            self.last_anim_tick = Instant::now();
            unsafe {
                // 1 ms scheduler resolution while an animation is running so
                // the 16 ms animation timer actually ticks every frame instead
                // of being rounded up to the 15.625 ms system tick (31 ms).
                timeBeginPeriod(1);
                // 10 ms interval: WM_TIMER is still checked on the scheduler
                // tick, so anything > 15 ms gets rounded up to 31 ms frames.
                SetTimer(self.hwnd, TIMER_ANIM, 10, None);
            }
        }
    }

    /// Photos-style drawer toggle: click the lower-left filmstrip button to
    /// slide the row of folder media up / down. No hover auto-reveal.
    fn toggle_filmstrip(&mut self) {
        if self.playlist.len() <= 1 {
            return;
        }
        self.film_open = !self.film_open;
        if self.film_open {
            self.sync_filmstrip_scroll();
        }
        self.recompute_layout();
        if let Some(tr) = self.layout.rect_of(HitId::FilmToggle) {
            self.invalidate_rect(tr);
        }
        self.ensure_anim_timer();
    }

    /// Jump immediately (scrollbar drag / track click).
    fn set_film_scroll(&mut self, new_scroll: i32) {
        let max_sc = self.film_max_scroll();
        let sc = new_scroll.clamp(0, max_sc);
        self.film_scroll_target = sc;
        self.film_scroll_f = sc as f32;
        if sc != self.film_scroll {
            self.film_scroll = sc;
            self.recompute_layout();
            self.invalidate_rect(self.layout.filmstrip);
        }
    }

    /// Animate smoothly toward a new scroll position (wheel / arrow buttons).
    fn scroll_film_by(&mut self, delta: i32) {
        let max_sc = self.film_max_scroll();
        let target = (self.film_scroll_target + delta).clamp(0, max_sc);
        if target != self.film_scroll_target {
            self.film_scroll_target = target;
            self.ensure_anim_timer();
        }
    }

    fn film_scroll_page(&self) -> i32 {
        let l = &self.layout;
        (l.filmstrip.w * 3 / 4).max(l.film_tw + l.film_gap).max(1)
    }

    /// Jump the scrollbar thumb so its centre lands under `x` (used when clicking
    /// the track outside the thumb, like the Photos scrollbar).
    fn film_scroll_to_thumb_center(&mut self, x: i32) {
        let max_sc = self.film_max_scroll();
        if max_sc <= 0 {
            return;
        }
        let (track, thumb_w) = (self.layout.film_track, self.layout.film_thumb.w);
        let travel = (track.w - thumb_w).max(0);
        if travel <= 0 {
            return;
        }
        let frac = ((x - track.x - thumb_w / 2) as f32 / travel as f32).clamp(0.0, 1.0);
        let sc = (frac * max_sc as f32).round() as i32;
        self.set_film_scroll(sc);
    }

    fn nav_strength(&self, is_left: bool, cx: i32, cy: i32) -> f32 {
        let r = if is_left {
            self.layout.nav_prev
        } else {
            self.layout.nav_next
        };
        let Some(r) = r else {
            return 0.0;
        };
        ui_fx::hover_proximity(
            cx as f32,
            cy as f32,
            r.x as f32,
            r.y as f32,
            r.w as f32,
            r.h as f32,
            self.s(34) as f32,
        )
    }

    fn set_nav_target(&mut self, is_left: bool, strength: f32) {
        let target = strength.clamp(0.0, 1.0);
        let changed = if is_left {
            if (self.nav_target_left - target).abs() > 0.002 {
                self.nav_target_left = target;
                true
            } else {
                false
            }
        } else if (self.nav_target_right - target).abs() > 0.002 {
            self.nav_target_right = target;
            true
        } else {
            false
        };
        if changed {
            self.ensure_anim_timer();
        }
    }

    fn on_anim_timer(&mut self) {
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_anim_tick)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        self.last_anim_tick = now;

        // --- music fade envelope (fade in + fade out near EOF)
        self.update_music_fade(now);

        // --- smooth fullscreen tween: interpolate the outer window rect
        let mut fs_busy = false;
        if let Some(fa) = self.fs_anim {
            let t = (now.duration_since(fa.start).as_secs_f32() / fa.dur).clamp(0.0, 1.0);
            // easeOutCubic: quick start, gentle landing
            let e = 1.0 - (1.0 - t).powi(3);
            let lerp = |a: i32, b: i32| -> i32 { (a as f32 + (b - a) as f32 * e).round() as i32 };
            let x = lerp(fa.from.left, fa.to.left);
            let y = lerp(fa.from.top, fa.to.top);
            let w = lerp(fa.from.right - fa.from.left, fa.to.right - fa.to.left).max(1);
            let h = lerp(fa.from.bottom - fa.from.top, fa.to.bottom - fa.to.top).max(1);
            if t >= 1.0 {
                // `finish_fs_anim` takes the animation out of `self.fs_anim`
                // and applies the exact final window placement/style.
                self.finish_fs_anim();
            } else {
                unsafe {
                    SetWindowPos(
                        self.hwnd,
                        std::ptr::null_mut(),
                        x,
                        y,
                        w,
                        h,
                        // No implicit full-window invalidate from SetWindowPos:
                        // WM_SIZE below repaints only the chrome bands in video
                        // mode (the video child covers the rest).
                        SWP_NOZORDER
                            | SWP_NOOWNERZORDER
                            | SWP_NOACTIVATE
                            | SWP_NOREDRAW,
                    );
                }
                fs_busy = true;
            }
        }

        // --- chrome slide ease (top bar / dock / side docks / corner buttons)
        let chrome_target = self.chrome_anim_target();
        let mut chrome_changed = false;
        if (self.chrome_anim - chrome_target).abs() > 0.0005 {
            let rate = if chrome_target > self.chrome_anim { 15.0 } else { 11.0 };
            let k = 1.0 - (-rate * dt).exp();
            self.chrome_anim += (chrome_target - self.chrome_anim) * k;
            if (self.chrome_anim - chrome_target).abs() < 0.0025 {
                self.chrome_anim = chrome_target;
            }
            self.chrome_anim = self.chrome_anim.clamp(0.0, 1.0);
            chrome_changed = true;
        }
        if chrome_changed {
            if chrome_target <= 0.0 && self.chrome_anim <= 0.001 {
                self.hover_id = HitId::None;
            }
            let before = LayoutSnapshot::capture(self);
            self.recompute_layout();
            self.update_video_hwnd_bounds();
            let after = LayoutSnapshot::capture(self);
            before.invalidate_diff(self, &after);
        }

        // --- volume OSD popup fade in / fade out
        if self.osd_until.is_some() || self.osd_anim > 0.0 {
            let target = if self.osd_until.is_some_and(|u| now < u) {
                1.0
            } else {
                0.0
            };
            let rate = if target > self.osd_anim { 18.0 } else { 12.0 };
            let k = 1.0 - (-rate * dt).exp();
            let before = self.osd_anim;
            self.osd_anim += (target - self.osd_anim) * k;
            if (self.osd_anim - target).abs() < 0.004 {
                self.osd_anim = target;
            }
            self.osd_anim = self.osd_anim.clamp(0.0, 1.0);
            if (self.osd_anim - before).abs() > 0.0005 && !self.osd_popup.is_null() {
                unsafe {
                    InvalidateRect(self.osd_popup, std::ptr::null(), 0);
                }
            }
            if target <= 0.0 && self.osd_anim <= 0.0 {
                if !self.osd_popup.is_null() {
                    unsafe {
                        ShowWindow(self.osd_popup, SW_HIDE);
                    }
                }
                self.osd_placed = None;
                if self.osd_until.is_some() {
                    self.osd_until = None;
                    self.last_interaction = Instant::now();
                    self.sync_timer();
                }
            }
        }

        // --- toast popup fade in / fade out
        if self.toast.is_some() || self.toast_alpha > 0.0 {
            let target = if self.toast.as_ref().is_some_and(|t| now < t.until) {
                1.0
            } else {
                0.0
            };
            let rate = if target > self.toast_alpha { 18.0 } else { 12.0 };
            let k = 1.0 - (-rate * dt).exp();
            let before = self.toast_alpha;
            self.toast_alpha += (target - self.toast_alpha) * k;
            if (self.toast_alpha - target).abs() < 0.004 {
                self.toast_alpha = target;
            }
            self.toast_alpha = self.toast_alpha.clamp(0.0, 1.0);
            if (self.toast_alpha - before).abs() > 0.0005 && !self.toast_popup.is_null() {
                unsafe {
                    InvalidateRect(self.toast_popup, std::ptr::null(), 0);
                }
            }
            if target <= 0.0 && self.toast_alpha <= 0.0 && self.toast.is_some() {
                self.toast = None;
                if !self.toast_popup.is_null() {
                    unsafe {
                        ShowWindow(self.toast_popup, SW_HIDE);
                    }
                }
                self.sync_timer();
            }
        }

        // --- filmstrip reveal (exponential ease; fast out, slightly softer in)
        let film_target = if self.film_open && self.layout.film_has {
            1.0
        } else {
            0.0
        };
        let mut film_changed = false;
        if (self.film_reveal - film_target).abs() > 0.0005 {
            let rate = if film_target > self.film_reveal {
                15.0
            } else {
                12.5
            };
            let k = 1.0 - (-rate * dt).exp();
            self.film_reveal += (film_target - self.film_reveal) * k;
            if (self.film_reveal - film_target).abs() < 0.0025 {
                self.film_reveal = film_target;
            }
            self.film_reveal = self.film_reveal.clamp(0.0, 1.0);
            film_changed = true;
        }
        if film_changed {
            let before = LayoutSnapshot::capture(self);
            self.recompute_layout();
            self.update_video_hwnd_bounds();
            let after = LayoutSnapshot::capture(self);
            before.invalidate_diff(self, &after);
        }

        // --- smooth horizontal filmstrip scroll (sub-pixel exponential ease)
        let mut scroll_changed = false;
        let scroll_target = self.film_scroll_target as f32;
        if (self.film_scroll_f - scroll_target).abs() > 0.0005 {
            let k = 1.0 - (-18.0 * dt).exp();
            self.film_scroll_f += (scroll_target - self.film_scroll_f) * k;
            if (scroll_target - self.film_scroll_f).abs() < 0.4 {
                self.film_scroll_f = scroll_target;
            }
            let rounded = self.film_scroll_f.round() as i32;
            if rounded != self.film_scroll {
                self.film_scroll = rounded;
                scroll_changed = true;
            }
        } else if self.film_scroll != self.film_scroll_target {
            self.film_scroll_f = scroll_target;
            self.film_scroll = self.film_scroll_target;
            scroll_changed = true;
        }
        if scroll_changed {
            let before = LayoutSnapshot::capture(self);
            self.recompute_layout();
            let after = LayoutSnapshot::capture(self);
            // Only the filmstrip itself moves while scrolling.
            self.invalidate_rect(before.filmstrip);
            self.invalidate_rect(after.filmstrip);
        }

        // --- delayed single click -> pause (unless a double-click cancels it)
        if let Some(at) = self.pending_video_pause_at {
            if now >= at {
                self.pending_video_pause_at = None;
                self.toggle_play();
            }
        }

        // --- timeline preview debounce (single request under the pointer)
        self.service_preview_debounce(now);

        // --- center play/pause badge: quick fade in, hold, fade out
        if let Some(start) = self.play_ind_start {
            let elapsed = start.elapsed().as_secs_f32();
            let total = 0.78f32;
            if elapsed >= total {
                self.play_ind_start = None;
                self.play_ind_alpha = 0;
                if !self.play_ind_popup.is_null() {
                    unsafe {
                        ShowWindow(self.play_ind_popup, SW_HIDE);
                    }
                }
            } else {
                let a = if elapsed < 0.06 {
                    elapsed / 0.06
                } else if elapsed < 0.28 {
                    1.0
                } else {
                    (1.0 - (elapsed - 0.28) / (total - 0.28)).clamp(0.0, 1.0)
                };
                let alpha = (a * 255.0).round().clamp(0.0, 255.0) as u8;
                if alpha != self.play_ind_alpha {
                    self.play_ind_alpha = alpha;
                    if !self.play_ind_popup.is_null() {
                        unsafe {
                            InvalidateRect(self.play_ind_popup, std::ptr::null(), 0);
                        }
                    }
                }
            }
        }

        // --- nav glow ease
        let mut nav_l_changed = false;
        let mut nav_r_changed = false;
        let nav_k = 1.0 - (-16.0 * dt).exp();
        if (self.nav_glow_left - self.nav_target_left).abs() > 0.0005 {
            self.nav_glow_left += (self.nav_target_left - self.nav_glow_left) * nav_k;
            if (self.nav_glow_left - self.nav_target_left).abs() < 0.002 {
                self.nav_glow_left = self.nav_target_left;
            }
            self.nav_glow_left = self.nav_glow_left.clamp(0.0, 1.0);
            nav_l_changed = true;
        }
        if (self.nav_glow_right - self.nav_target_right).abs() > 0.0005 {
            self.nav_glow_right += (self.nav_target_right - self.nav_glow_right) * nav_k;
            if (self.nav_glow_right - self.nav_target_right).abs() < 0.002 {
                self.nav_glow_right = self.nav_target_right;
            }
            self.nav_glow_right = self.nav_glow_right.clamp(0.0, 1.0);
            nav_r_changed = true;
        }
        if nav_l_changed && !self.nav_left.is_null() {
            unsafe {
                InvalidateRect(self.nav_left, std::ptr::null(), 0);
            }
        }
        if nav_r_changed && !self.nav_right.is_null() {
            unsafe {
                InvalidateRect(self.nav_right, std::ptr::null(), 0);
            }
        }

        let film_busy = (self.film_reveal - film_target).abs() > 0.001;
        let scroll_busy = (self.film_scroll_f - self.film_scroll_target as f32).abs() > 0.0005
            || self.film_scroll != self.film_scroll_target;
        let preview_busy = self.preview_request_at.is_some();
        let pause_busy = self.pending_video_pause_at.is_some();
        let badge_busy = self.play_ind_start.is_some();
        let chrome_busy = (self.chrome_anim - chrome_target).abs() > 0.001;
        let osd_busy = self.osd_until.is_some() || self.osd_anim > 0.001;
        let toast_target = if self.toast.is_some() { 1.0 } else { 0.0 };
        let toast_busy = (self.toast_alpha - toast_target).abs() > 0.001;
        let nav_busy = (self.nav_glow_left - self.nav_target_left).abs() > 0.001
            || (self.nav_glow_right - self.nav_target_right).abs() > 0.001;
        let music_busy = self.music_fade_busy();
        if !fs_busy
            && !film_busy
            && !scroll_busy
            && !preview_busy
            && !pause_busy
            && !badge_busy
            && !chrome_busy
            && !osd_busy
            && !toast_busy
            && !nav_busy
            && !music_busy
        {
            self.anim_timer_on = false;
            unsafe {
                KillTimer(self.hwnd, TIMER_ANIM);
                timeEndPeriod(1);
            }
        }
    }

    fn end_overlay_buttons(&self) -> (IRect, Option<IRect>) {
        let w = self.s(360);
        let h = self.s(72);
        let bw = self.s(150);
        let bh = self.s(42);
        let gap = self.s(12);
        let y = (h - bh) / 2;
        if self.end_has_next {
            let total = bw * 2 + gap;
            let x0 = (w - total) / 2;
            (
                IRect::new(x0, y, bw, bh),
                Some(IRect::new(x0 + bw + gap, y, bw, bh)),
            )
        } else {
            (IRect::new((w - bw) / 2, y, bw, bh), None)
        }
    }

    fn paint_end_overlay(&self, hdc: HDC) {
        let w = self.s(360);
        let h = self.s(72);
        fill_rect(hdc, IRect::new(0, 0, w, h), rgb(24, 25, 28));
        stroke_round_rect(hdc, IRect::new(1, 1, w - 2, h - 2), self.s(15), rgb(62, 64, 70), 1);
        let (replay, next) = self.end_overlay_buttons();
        let r_hov = self.end_hover == 1;
        fill_round_rect(
            hdc,
            replay,
            replay.h / 2,
            if r_hov { rgb(64, 67, 74) } else { rgb(40, 42, 46) },
        );
        if r_hov {
            stroke_round_rect(hdc, replay, replay.h / 2, accent(), 1);
        }
        draw_text(
            hdc,
            replay,
            "Replay",
            self.fonts.ui_bold,
            CS6_TEXT_BRIGHT,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        if let Some(nr) = next {
            let n_hov = self.end_hover == 2;
            fill_round_rect(
                hdc,
                nr,
                nr.h / 2,
                if n_hov {
                    blend_rgb(accent(), rgb(255, 255, 255), 0.14)
                } else {
                    accent()
                },
            );
            draw_text(
                hdc,
                nr,
                "Next video",
                self.fonts.ui_bold,
                rgb(14, 15, 18),
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
    }

    fn position_end_overlay(&mut self) {
        if self.end_popup.is_null() {
            return;
        }
        let w = self.s(360);
        let h = self.s(72);
        let area = self.layout.video_rect;
        let x = area.x + (area.w - w) / 2;
        let y = area.y + (area.h - h) / 2;
        let mut pt = POINT { x, y };
        unsafe {
            ClientToScreen(self.hwnd, &mut pt);
            SetWindowPos(
                self.end_popup,
                std::ptr::null_mut(),
                pt.x,
                pt.y,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            InvalidateRect(self.end_popup, std::ptr::null(), 0);
        }
    }

    fn paint_end_overlay_layered(&self, hwnd: HWND) {
        if hwnd.is_null() {
            return;
        }
        let w = self.s(360);
        let h = self.s(72);
        let radius = self.s(15) as f32;
        ui_fx::update_layered_from_gdi(hwnd, w, h, radius, 255, |hdc| {
            self.paint_end_overlay(hdc);
        });
    }

    fn show_end_overlay(&mut self) {
        self.end_has_next = self
            .playlist_index
            .is_some_and(|i| i + 1 < self.playlist.len());
        self.end_hover = 0;
        self.hide_timeline_preview();
        self.position_end_overlay();
    }

    fn hide_end_overlay(&mut self) {
        self.end_hover = 0;
        if !self.end_popup.is_null() {
            unsafe {
                ShowWindow(self.end_popup, SW_HIDE);
            }
        }
    }

    fn toggle_play(&mut self) {
        self.pending_video_pause_at = None;
        let mut playing = None;
        let music = self.is_music_mode();
        let mut restart_fade = false;
        if let Some(p) = self.player.as_mut() {
            let was_paused = p.state.paused;
            let at_eof = p.state.eof_reached && p.state.paused;
            p.toggle_pause();
            if music && was_paused && !p.state.paused && (at_eof || p.state.time_pos < 0.5) {
                restart_fade = true;
            }
            if at_eof && !p.state.paused {
                p.state.eof_reached = false;
                self.eof_handled = false;
            }
            playing = Some(!p.state.paused);
        }
        if restart_fade {
            self.start_music_fade_in();
        }
        if let Some(playing) = playing {
            self.show_play_indicator(playing);
        }
        self.invalidate_rect(self.layout.bottom_dock);
    }

    fn replay_current(&mut self) {
        self.hide_end_overlay();
        self.eof_handled = false;
        if let Some(p) = self.player.as_mut() {
            p.seek_absolute(0.0);
            p.set_pause(false);
        }
        if self.is_music_mode() {
            self.start_music_fade_in();
        }
        self.last_interaction = Instant::now();
        self.invalidate_rect(self.layout.bottom_dock);
    }

    /// Stop playback (GIF / music Stop button + media Stop key): pause at the
    /// start of the file so Play starts again from the beginning.
    fn stop_playback(&mut self) {
        self.hide_end_overlay();
        self.eof_handled = false;
        let music = self.is_music_mode();
        if let Some(p) = self.player.as_mut() {
            p.seek_absolute(0.0);
            p.set_pause(true);
            p.state.eof_reached = false;
            if music {
                p.set_fade_scale(1.0);
            }
        }
        if music {
            self.music_fade_in = None;
            self.music_fade_scale = 1.0;
        }
        self.invalidate_rect(self.layout.bottom_dock);
    }

    fn reset_shuffle_queue(&mut self) {
        self.shuffle_bag.clear();
        self.shuffle_history.clear();
    }

    fn toggle_shuffle(&mut self) {
        self.shuffle = !self.shuffle;
        self.reset_shuffle_queue();
        crate::settings::modify(|p| p.shuffle = self.shuffle);
        self.show_toast(if self.shuffle {
            "Shuffle: ON"
        } else {
            "Shuffle: OFF"
        });
        self.invalidate_rect(self.layout.bottom_dock);
    }

    fn start_music_fade_in(&mut self) {
        self.music_fade_in = Some(Instant::now());
        self.music_fade_scale = 0.0;
        if let Some(p) = self.player.as_mut() {
            p.set_fade_scale(0.0);
        }
        self.ensure_anim_timer();
    }

    /// Apply the music fade envelope (fade in on start, fade out near EOF).
    fn update_music_fade(&mut self, now: Instant) {
        if !self.is_music_mode() {
            return;
        }
        let (loaded, paused, duration, time_pos) = {
            let Some(p) = self.player.as_ref() else {
                return;
            };
            (
                p.state.is_loaded,
                p.state.paused,
                p.state.duration,
                p.state.time_pos,
            )
        };
        if !loaded {
            return;
        }
        let mut scale = 1.0f32;
        if let Some(start) = self.music_fade_in {
            let t = (now.duration_since(start).as_secs_f32() / 0.55).clamp(0.0, 1.0);
            if t >= 1.0 {
                self.music_fade_in = None;
            } else {
                scale = t * t * (3.0 - 2.0 * t);
            }
        }
        let remaining = duration - time_pos;
        if !paused && duration > 1.2 && remaining > 0.0 && remaining < 0.55 {
            let f = (remaining as f32 / 0.55).clamp(0.0, 1.0);
            scale = scale.min(f * f * (3.0 - 2.0 * f));
        }
        let diff = (scale - self.music_fade_scale).abs();
        if diff > 0.001 || (scale >= 0.9999 && self.music_fade_scale < 0.9999) {
            self.music_fade_scale = scale;
            if let Some(p) = self.player.as_mut() {
                p.set_fade_scale(scale as f64);
            }
        }
    }

    fn music_fade_busy(&self) -> bool {
        if !self.is_music_mode() {
            return false;
        }
        if self.music_fade_in.is_some() {
            return true;
        }
        let Some(p) = self.player.as_ref() else {
            return false;
        };
        let st = &p.state;
        st.is_loaded
            && !st.paused
            && !st.eof_reached
            && st.duration > 1.2
            && st.duration - st.time_pos < 0.62
    }

    /// Media keys (hardware Play/Pause, Stop, Next, Prev) and WM_APPCOMMAND.
    /// Returns true when the command actually did something.
    fn handle_media_key(&mut self, cmd: u32) -> bool {
        let resume_start = |app: &mut App| -> bool {
            if app.image.is_none() && !app.library_view {
                if let Some(path) = app.playlist_index.and_then(|i| app.playlist.get(i).cloned()) {
                    app.play_path_only(path);
                    return true;
                }
            }
            false
        };
        match cmd {
            1 => {
                if self.state().is_loaded {
                    self.toggle_play();
                    true
                } else {
                    resume_start(self)
                }
            }
            2 => {
                if self.state().is_loaded {
                    self.stop_playback();
                    true
                } else {
                    false
                }
            }
            3 => {
                if self.state().is_loaded {
                    self.play_next();
                    true
                } else {
                    false
                }
            }
            4 => {
                if self.state().is_loaded {
                    self.play_prev();
                    true
                } else {
                    false
                }
            }
            5 => {
                // APPCOMMAND_MEDIA_PLAY
                if self.state().is_loaded {
                    if self.state().paused {
                        self.toggle_play();
                    }
                    true
                } else {
                    resume_start(self)
                }
            }
            6 => {
                // APPCOMMAND_MEDIA_PAUSE
                if self.state().is_loaded {
                    if !self.state().paused {
                        self.toggle_play();
                    }
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn find_audio_step(&self, cur: usize, forward: bool, wrap: bool) -> Option<usize> {
        let n = self.playlist.len();
        if n == 0 {
            return None;
        }
        if forward {
            for i in (cur + 1)..n {
                if is_audio_file(&self.playlist[i]) {
                    return Some(i);
                }
            }
            if wrap {
                for i in 0..cur {
                    if is_audio_file(&self.playlist[i]) {
                        return Some(i);
                    }
                }
            }
        } else {
            let mut i = cur;
            while i > 0 {
                i -= 1;
                if is_audio_file(&self.playlist[i]) {
                    return Some(i);
                }
            }
            if wrap {
                for i in ((cur + 1)..n).rev() {
                    if is_audio_file(&self.playlist[i]) {
                        return Some(i);
                    }
                }
            }
        }
        None
    }

    fn shuffle_order(items: &[usize]) -> Vec<usize> {
        let mut v = items.to_vec();
        if v.len() < 2 {
            return v;
        }
        use std::hash::{Hash, Hasher};
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let mut h = std::collections::hash_map::DefaultHasher::new();
        nanos.hash(&mut h);
        std::process::id().hash(&mut h);
        let mut s = h.finish() | 1;
        for i in (1..v.len()).rev() {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            let j = (s as usize) % (i + 1);
            v.swap(i, j);
        }
        v
    }

    /// Step to the next / previous audio file in the playlist (music mode).
    fn advance_music(&mut self, forward: bool, auto: bool) -> bool {
        let Some(cur) = self.playlist_index else {
            return false;
        };
        if cur >= self.playlist.len() {
            return false;
        }
        let audio_indices: Vec<usize> = self
            .playlist
            .iter()
            .enumerate()
            .filter(|(_, p)| is_audio_file(p))
            .map(|(i, _)| i)
            .collect();
        let mut next: Option<usize> = None;
        if self.shuffle {
            self.shuffle_bag.retain(|&x| {
                x != cur && x < self.playlist.len() && is_audio_file(&self.playlist[x])
            });
            if forward {
                // Refill the shuffled bag whenever it runs dry: music keeps
                // playing through the folder (auto-play next) and pressing
                // Next never gets stuck at the end of a shuffle round.
                if self.shuffle_bag.is_empty() {
                    self.shuffle_bag = Self::shuffle_order(&audio_indices);
                    self.shuffle_bag.retain(|&x| x != cur);
                }
                next = self.shuffle_bag.pop();
            } else {
                while let Some(prev) = self.shuffle_history.pop() {
                    if prev != cur
                        && prev < self.playlist.len()
                        && is_audio_file(&self.playlist[prev])
                    {
                        next = Some(prev);
                        break;
                    }
                }
                if next.is_none() {
                    next = self.find_audio_step(cur, false, self.loop_video);
                }
            }
        } else {
            // Auto-play next wraps from the last song back to the first one;
            // the "Loop videos / wrap playlist" setting only controls manual
            // stepping and single-file video looping.
            next = self.find_audio_step(cur, forward, self.loop_video || auto);
        }
        if next.is_none() && auto && self.loop_video && is_audio_file(&self.playlist[cur]) {
            next = Some(cur);
        }
        if let Some(i) = next {
            let prev = cur;
            self.playlist_index = Some(i);
            let path = self.playlist[i].clone();
            self.play_path_only(path);
            if self.shuffle {
                if forward {
                    self.shuffle_history.push(prev);
                    if self.shuffle_history.len() > 200 {
                        self.shuffle_history.remove(0);
                    }
                } else {
                    self.shuffle_bag.push(prev);
                }
            }
            // Guard against repeated EOF events while the new file is loading.
            if auto {
                self.eof_handled = true;
            }
            self.sync_filmstrip_scroll();
            true
        } else {
            false
        }
    }

    fn paint_volume_osd(&self, hdc: HDC) {
        let w = self.s(164);
        let h = self.s(62);
        fill_rect(hdc, IRect::new(0, 0, w, h), rgb(28, 31, 38));
        stroke_round_rect(
            hdc,
            IRect::new(1, 1, w - 2, h - 2),
            self.s(13),
            rgb(76, 82, 98),
            1,
        );
        // Speaker glyph so the popup reads as volume, not zoom.
        draw_vec_icon(hdc, self.s(30), self.s(21), VecIcon::Speaker, CS6_TEXT);
        let txt = format!("{}%", self.osd_pct);
        draw_text(
            hdc,
            IRect::new(self.s(42), self.s(5), w - self.s(42) - self.s(10), self.s(32)),
            &txt,
            self.fonts.ui_title,
            CS6_TEXT_BRIGHT,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        let bw = self.s(112);
        let bh = self.s(4);
        let bx = (w - bw) / 2;
        let by = self.s(44);
        fill_round_rect(hdc, IRect::new(bx, by, bw, bh), bh / 2, rgb(72, 76, 88));
        let frac = (self.osd_pct.clamp(0, 200) as f64 / 200.0) as f32;
        let fw = (bw as f32 * frac).round() as i32;
        if fw > 0 {
            fill_round_rect(
                hdc,
                IRect::new(bx, by, fw.max(bh), bh),
                bh / 2,
                accent(),
            );
        }
        // 100% tick at the middle of the 0-200% bar.
        fill_rect(
            hdc,
            IRect::new(bx + bw / 2 - 1, by - self.s(3), self.s(2), bh + self.s(6)),
            rgb(224, 228, 236),
        );
    }

    fn position_volume_osd(&mut self) {
        if self.osd_popup.is_null() {
            return;
        }
        let w = self.s(164);
        let h = self.s(62);
        let area = self.layout.video_rect;
        let margin = self.s(20);
        let x = (area.right() - w - margin).max(area.x + margin);
        let y = (area.y + margin).min((area.bottom() - h - margin).max(area.y));
        let mut pt = POINT { x, y };
        unsafe {
            ClientToScreen(self.hwnd, &mut pt);
            let placed = (pt.x, pt.y, w, h);
            if self.osd_placed == Some(placed) {
                return;
            }
            self.osd_placed = Some(placed);
            SetWindowPos(
                self.osd_popup,
                std::ptr::null_mut(),
                pt.x,
                pt.y,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOREDRAW,
            );
            InvalidateRect(self.osd_popup, std::ptr::null(), 0);
        }
    }

    fn paint_volume_osd_layered(&self, hwnd: HWND) {
        if hwnd.is_null() {
            return;
        }
        let w = self.s(164);
        let h = self.s(62);
        let radius = self.s(13) as f32;
        let alpha = (self.osd_anim.clamp(0.0, 1.0) * 210.0).round().clamp(0.0, 255.0) as u8;
        ui_fx::update_layered_from_gdi(hwnd, w, h, radius, alpha, |hdc| {
            self.paint_volume_osd(hdc);
        });
    }

    fn show_volume_osd(&mut self, pct: i32) {
        let pct = pct.clamp(0, 200);
        let changed_pct = pct != self.osd_pct;
        self.osd_pct = pct;
        let was_active = self.osd_until.is_some();
        self.osd_until = Some(Instant::now() + std::time::Duration::from_millis(1200));
        if !was_active || self.osd_placed.is_none() {
            // Fresh OSD: place/show the layered popup once and fade in from 0.
            if self.osd_placed.is_none() {
                self.osd_anim = 0.0;
            }
            self.position_volume_osd();
            if !self.osd_popup.is_null() {
                unsafe {
                    InvalidateRect(self.osd_popup, std::ptr::null(), 0);
                }
            }
        } else if changed_pct && !self.osd_popup.is_null() {
            // Already on screen: only repaint its contents, no repositioning,
            // no extra timer round-trips.
            unsafe {
                InvalidateRect(self.osd_popup, std::ptr::null(), 0);
            }
        }
        // The HUD timer is the one that dismisses the OSD, so make sure it is
        // actually running even when playback is paused or windowed.
        if !was_active {
            self.sync_timer();
        }
        self.ensure_anim_timer();
    }

    fn position_play_indicator(&mut self) {
        if self.play_ind_popup.is_null() {
            return;
        }
        let d = self.s(92);
        let area = self.layout.video_rect;
        let x = area.cx() - d / 2;
        let y = area.cy() - d / 2;
        let mut pt = POINT { x, y };
        unsafe {
            ClientToScreen(self.hwnd, &mut pt);
            SetWindowPos(
                self.play_ind_popup,
                std::ptr::null_mut(),
                pt.x,
                pt.y,
                d,
                d,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            InvalidateRect(self.play_ind_popup, std::ptr::null(), 0);
        }
    }

    fn show_play_indicator(&mut self, playing: bool) {
        if self.play_ind_popup.is_null() {
            return;
        }
        self.play_ind_playing = playing;
        self.play_ind_start = Some(Instant::now());
        self.play_ind_alpha = 0;
        self.position_play_indicator();
        self.ensure_anim_timer();
    }

    fn paint_play_indicator(&self, hwnd: HWND) {
        if hwnd.is_null() {
            return;
        }
        let d = self.s(92);
        let pixels = ui_fx::play_badge_pixels(d, self.dpi, self.play_ind_playing);
        ui_fx::update_layered_window_alpha(hwnd, &pixels, d, d, self.play_ind_alpha);
    }
    // ========================================================================
    // Bottom filmstrip (Windows Photos style folder thumbnails)
    // ========================================================================
    fn clear_filmstrip_cache(&mut self) {
        for (_, (hbmp, _, _)) in self.film_thumbs.drain() {
            evict_round_image_cache(hbmp);
            unsafe {
                DeleteObject(hbmp);
            }
        }
        self.film_failed.clear();
        self.film_inflight.clear();
        self.film_scroll = 0;
        self.film_scroll_f = 0.0;
        self.film_scroll_target = 0;
        self.film_sched = None;
        self.film_open = false;
        self.film_reveal = 0.0;
    }

    fn film_max_scroll(&self) -> i32 {
        let l = &self.layout;
        let n = self.playlist.len() as i32;
        if n <= 1 || l.film_tw <= 0 {
            return 0;
        }
        let content = l.film_margin * 2 + n * l.film_tw + (n - 1) * l.film_gap;
        (content - l.filmstrip.w).max(0)
    }

    /// Keep the selected item visible. Runs only when the selection changes or
    /// the drawer opens; manual scrolling is never yanked back by the timer.
    fn sync_filmstrip_scroll(&mut self) {
        let l = &self.layout;
        if l.filmstrip.w <= 0 || self.playlist.len() <= 1 || l.film_tw <= 0 {
            return;
        }
        let max_sc = self.film_max_scroll();
        if max_sc <= 0 {
            if self.film_scroll != 0 || self.film_scroll_target != 0 {
                self.film_scroll = 0;
                self.film_scroll_f = 0.0;
                self.film_scroll_target = 0;
                self.recompute_layout();
                self.invalidate_rect(self.layout.filmstrip);
            }
            return;
        }
        let Some(sel) = self.playlist_index else {
            return;
        };
        if sel >= self.playlist.len() {
            return;
        }
        let step = l.film_tw + l.film_gap;
        let item_left = l.film_margin + sel as i32 * step;
        let item_right = item_left + l.film_tw;
        let view_w = l.filmstrip.w;
        let pad = l.film_gap + l.film_margin;
        let mut sc = self.film_scroll_target;
        if item_left - pad < sc {
            sc = (item_left - pad).max(0);
        } else if item_right + pad > sc + view_w {
            sc = item_right + pad - view_w;
        }
        sc = sc.clamp(0, max_sc);
        if sc != self.film_scroll_target {
            self.film_scroll_target = sc;
            if self.film_open {
                self.ensure_anim_timer();
            } else {
                self.film_scroll = sc;
                self.film_scroll_f = sc as f32;
                self.recompute_layout();
                self.invalidate_rect(self.layout.filmstrip);
            }
        }
    }

    fn request_film_thumb(&mut self, idx: usize) {
        if self.film_inflight.len() >= FILM_MAX_INFLIGHT {
            return;
        }
        let Some(path) = self.playlist.get(idx).cloned() else {
            return;
        };
        if self.film_thumbs.contains_key(&path)
            || self.film_inflight.contains(&path)
            || self.film_failed.contains(&path)
        {
            return;
        }
        if !path.is_file() {
            self.film_failed.insert(path);
            return;
        }
        self.film_inflight.insert(path.clone());
        spawn_film_thumb(
            self.hwnd as isize,
            self.film_tx.clone(),
            path,
            is_image_file(&self.playlist[idx]),
        );
    }

    /// Visible filmstrip item range, computed in O(1) from the scroll offset.
    fn film_visible_range(&self) -> Option<(usize, usize)> {
        let l = &self.layout;
        let n = self.playlist.len();
        if n == 0 || l.filmstrip.h <= 0 || l.film_tw <= 0 || !l.film_has {
            return None;
        }
        let step = (l.film_tw + l.film_gap).max(1);
        let rel0 = (l.filmstrip.x - l.film_x0) as f32;
        let rel1 = (l.filmstrip.right() - l.film_x0) as f32;
        // Item i spans [x0 + i*step, x0 + i*step + tw]; visible when it touches
        // the strip rect.
        let first = ((rel0 - l.film_tw as f32) / step as f32).ceil() as i32;
        let last = (rel1 / step as f32).floor() as i32;
        let first = first.clamp(0, n as i32 - 1) as usize;
        let last = last.clamp(0, n as i32 - 1) as usize;
        if first > last {
            None
        } else {
            Some((first, last))
        }
    }

    /// Called from every paint: only reschedules when the visible window moved.
    fn maybe_schedule_filmstrip_thumbs(&mut self) {
        if self.library_view {
            self.schedule_library_thumbs();
            return;
        }
        let Some((first, last)) = self.film_visible_range() else {
            return;
        };
        if let Some((f0, l0, _)) = self.film_sched {
            if f0 == first && l0 == last {
                return;
            }
        }
        self.film_sched = Some((first, last, Instant::now()));
        self.schedule_filmstrip_thumbs(first, last);
    }

    fn schedule_filmstrip_thumbs(&mut self, first_vis: usize, last_vis: usize) {
        let n = self.playlist.len();
        if n <= 1 || self.layout.filmstrip.h <= 0 || self.layout.film_tw <= 0 {
            return;
        }
        let last_vis = last_vis.min(n - 1);
        let first_vis = first_vis.min(last_vis);
        let (x0, tw, gap, strip_x, strip_w) = {
            let l = &self.layout;
            (l.film_x0, l.film_tw, l.film_gap, l.filmstrip.x, l.filmstrip.w)
        };
        let center_x = strip_x + strip_w / 2;
        let sel = self.playlist_index;
        let mut visible: Vec<usize> = (first_vis..=last_vis).collect();
        // Selected item first (if on screen), then centre-out so what the eye
        // lands on arrives first.
        visible.sort_by_key(|&idx| {
            if sel == Some(idx) {
                (0i32, 0i32)
            } else {
                let cx = x0 + idx as i32 * (tw + gap) + tw / 2;
                (1i32, (cx - center_x).abs())
            }
        });
        let prefetch_from = first_vis.saturating_sub(FILM_PREFETCH_RING);
        let prefetch_to = (last_vis + 1 + FILM_PREFETCH_RING).min(n);

        for idx in visible {
            if self.film_inflight.len() >= FILM_MAX_INFLIGHT {
                break;
            }
            self.request_film_thumb(idx);
        }
        // Prefetch the nearby off-screen ring with a small reserved budget.
        let mut ring: Vec<usize> = Vec::new();
        for idx in prefetch_from..first_vis {
            ring.push(idx);
        }
        for idx in (last_vis + 1)..prefetch_to {
            ring.push(idx);
        }
        ring.sort_by_key(|&idx| {
            let cx = x0 + idx as i32 * (tw + gap) + tw / 2;
            (cx - center_x).abs()
        });
        for idx in ring {
            if self.film_inflight.len() >= FILM_PREFETCH_INFLIGHT {
                break;
            }
            self.request_film_thumb(idx);
        }
    }

    fn handle_thumb_wakeup(&mut self) {
        let mut changed = false;
        self.film_sched = None;
        let mut processed = 0u32;
        while processed < 4 {
            let Ok(msg) = self.film_rx.try_recv() else {
                break;
            };
            processed += 1;
            self.film_inflight.remove(&msg.path);
            let wanted = self.playlist.iter().any(|p| p == &msg.path)
                || (self.library_view && self.library_items.iter().any(|p| p == &msg.path));
            if !wanted {
                continue;
            }
            if msg.ok {
                let hbmp = create_preview_dib(&msg.bgra, msg.w, msg.h);
                if hbmp.is_null() {
                    self.film_failed.insert(msg.path);
                } else {
                    if let Some((old, _, _)) =
                        self.film_thumbs.insert(msg.path, (hbmp, msg.w, msg.h))
                    {
                        evict_round_image_cache(old);
                        unsafe {
                            DeleteObject(old);
                        }
                    }
                    changed = true;
                }
            } else {
                self.film_failed.insert(msg.path);
                changed = true;
            }
        }
        // Keep the UI responsive: process a small batch per wakeup and let the
        // message queue deliver the rest on the next turn.
        if processed >= 4 {
            unsafe {
                PostMessageW(self.hwnd, WM_APP_THUMB_WAKEUP, 0, 0);
            }
        }
        if changed {
            if self.library_view {
                self.invalidate_all();
            } else {
                let r = self.layout.filmstrip;
                if r.w > 0 && r.h > 0 {
                    self.invalidate_rect(r);
                }
            }
        }
    }

    fn clear_cover_dib(&mut self) {
        if let Some((hbmp, _, _)) = self.cover_dib.take() {
            evict_round_image_cache(hbmp);
            unsafe {
                DeleteObject(hbmp);
            }
        }
    }

    /// Drop the current cover and invalidate any in-flight worker result.
    pub(super) fn cancel_cover(&mut self) {
        self.clear_cover_dib();
        self.cover_target = None;
        self.cover_inflight = None;
        self.cover_failed = false;
        self.cover_gen = self.cover_gen.wrapping_add(1);
        self.cover_epoch.store(self.cover_gen, Ordering::SeqCst);
    }

    fn request_music_cover(&mut self, path: &Path) {
        if self.cover_target.as_deref() == Some(path)
            && (self.cover_dib.is_some()
                || self.cover_inflight.is_some()
                || self.cover_failed)
        {
            return;
        }
        self.clear_cover_dib();
        self.cover_failed = false;
        self.cover_gen = self.cover_gen.wrapping_add(1);
        let req_id = self.cover_gen;
        self.cover_epoch.store(req_id, Ordering::SeqCst);
        let (artist, album, title, has_embedded) = {
            let st = self.state();
            (
                st.artist.clone(),
                st.album.clone(),
                st.meta_title.clone(),
                st.tracks.iter().any(|t| t.track_type == "video"),
            )
        };
        self.cover_target = Some(path.to_path_buf());
        self.cover_inflight = Some((path.to_path_buf(), req_id));
        spawn_cover_worker(
            self.hwnd as isize,
            self.cover_tx.clone(),
            self.cover_epoch.clone(),
            path.to_path_buf(),
            req_id,
            artist,
            album,
            title,
            has_embedded,
        );
    }

    fn handle_cover_wakeup(&mut self) {
        let mut processed = 0u32;
        while processed < 4 {
            let Ok(msg) = self.cover_rx.try_recv() else {
                break;
            };
            processed += 1;
            if msg.req_id != self.cover_gen {
                continue;
            }
            if self
                .cover_inflight
                .as_ref()
                .is_some_and(|(p, g)| p == &msg.path && *g == msg.req_id)
            {
                self.cover_inflight = None;
            }
            if self.cover_target.as_deref() != Some(msg.path.as_path()) {
                continue;
            }
            self.clear_cover_dib();
            if msg.ok && msg.w > 0 && msg.h > 0 {
                let hbmp = create_preview_dib(&msg.bgra, msg.w, msg.h);
                if !hbmp.is_null() {
                    self.cover_dib = Some((hbmp, msg.w, msg.h));
                    self.cover_failed = false;
                } else {
                    self.cover_failed = true;
                }
            } else {
                self.cover_failed = true;
            }
            self.invalidate_rect(self.layout.video_rect);
        }
        if processed >= 4 {
            unsafe {
                PostMessageW(self.hwnd, WM_APP_COVER_WAKEUP, 0, 0);
            }
        }
    }

    fn paint_filmstrip(&self, hdc: HDC) {
        let l = &self.layout;
        let fs = l.filmstrip;
        if fs.w <= 0 || fs.h <= 0 || !l.film_has {
            return;
        }
        let p = l.film_progress.clamp(0.0, 1.0);
        let panel_rad = self.s(16).min((fs.h / 2).max(2));
        self.draw_panel(hdc, fs, panel_rad);

        let saved = unsafe { SaveDC(hdc) };
        unsafe {
            IntersectClipRect(hdc, fs.x + 1, fs.y + 1, fs.right() - 1, fs.bottom() - 1);
        }

        // Whole content (thumbnails + scrollbar) rises from below while opening.
        let slide = ((1.0 - p) * (1.0 - p) * self.s(FILM_FULL_H) as f32).round() as i32;
        let tw = l.film_tw;
        let th = l.film_th;
        let gap = l.film_gap;
        let rad = self.s(3);
        if tw > 0 && th > 0 {
            let sel = self.playlist_index;
            for (idx, path) in self.playlist.iter().enumerate() {
                let ix = l.film_x0 + idx as i32 * (tw + gap);
                if ix + tw < fs.x || ix > fs.right() {
                    continue;
                }
                let r = IRect::new(ix, l.film_y + slide, tw, th);
                if r.y >= fs.bottom() || r.bottom() <= fs.y {
                    continue;
                }
                let is_sel = sel == Some(idx);
                let is_hover = self.hover_id == HitId::FilmItem(idx);
                if is_sel {
                    fill_round_rect(
                        hdc,
                        IRect::new(
                            r.x - self.s(2),
                            r.y - self.s(2),
                            r.w + self.s(4),
                            r.h + self.s(4),
                        ),
                        rad + self.s(2),
                        blend_rgb(rgb(22, 22, 24), accent(), 0.35),
                    );
                }
                if let Some((hbmp, bw, bh)) = self.film_thumbs.get(path) {
                    draw_round_image(hdc, *hbmp, *bw, *bh, r, rad);
                } else {
                    fill_round_rect(hdc, r, rad, rgb(32, 33, 37));
                    draw_text(
                        hdc,
                        r,
                        "...",
                        self.fonts.ui_small,
                        CS6_TEXT_DISABLED,
                        DT_CENTER | DT_VCENTER,
                    );
                }
                if is_sel {
                    stroke_round_rect(
                        hdc,
                        IRect::new(
                            r.x - self.s(1),
                            r.y - self.s(1),
                            r.w + self.s(2),
                            r.h + self.s(2),
                        ),
                        rad + self.s(1),
                        accent(),
                        self.s(2),
                    );
                } else if is_hover {
                    stroke_round_rect(
                        hdc,
                        IRect::new(
                            r.x - self.s(1),
                            r.y - self.s(1),
                            r.w + self.s(2),
                            r.h + self.s(2),
                        ),
                        rad + self.s(1),
                        rgb(186, 190, 200),
                        self.s(1).max(1),
                    );
                }
            }
        }

        // Photos-style large horizontal scrollbar under the thumbnails.
        let sbar = l.film_sbar;
        if sbar.w > 0 && sbar.h > 0 {
            let sy = sbar.cy() + slide;
            let disabled = self.film_max_scroll() <= 0;
            let arrow_w = self.s(14);
            for is_left in [true, false] {
                let base_x = if is_left {
                    sbar.x
                } else {
                    sbar.right() - arrow_w
                };
                let r = IRect::new(base_x, sy - sbar.h / 2, arrow_w, sbar.h);
                let id = if is_left {
                    HitId::FilmScrollPrev
                } else {
                    HitId::FilmScrollNext
                };
                let hov = self.hover_id == id && !disabled;
                let col = if disabled {
                    rgb(72, 74, 80)
                } else if hov {
                    CS6_TEXT_BRIGHT
                } else {
                    rgb(156, 160, 168)
                };
                let cx = r.cx();
                let half = self.s(4).max(3);
                let tip = self.s(3).max(2);
                let pts: [POINT; 3] = if is_left {
                    [
                        POINT { x: cx - tip, y: sy },
                        POINT { x: cx + half - tip, y: sy - half },
                        POINT { x: cx + half - tip, y: sy + half },
                    ]
                } else {
                    [
                        POINT { x: cx + tip, y: sy },
                        POINT { x: cx - half + tip, y: sy - half },
                        POINT { x: cx - half + tip, y: sy + half },
                    ]
                };
                fill_poly(hdc, &pts, col, None);
            }
            let tr = l.film_track;
            let th_line = self.s(3).max(2);
            let track_rect = IRect::new(tr.x, sy - th_line / 2, tr.w, th_line);
            fill_round_rect(hdc, track_rect, th_line / 2, rgb(58, 60, 66));
            if !disabled {
                let thumb = l.film_thumb;
                if thumb.w > 0 {
                    let drag_hov = self.hover_id == HitId::FilmScrollThumb
                        || matches!(self.drag_mode, DragMode::FilmScroll { .. });
                    let tr_rect = IRect::new(
                        thumb.x,
                        sy - self.s(5) / 2,
                        thumb.w,
                        self.s(5).max(3),
                    );
                    let col = if drag_hov {
                        rgb(198, 202, 210)
                    } else {
                        rgb(146, 150, 158)
                    };
                    fill_round_rect(hdc, tr_rect, tr_rect.h / 2, col);
                }
            }
        }

        if saved != 0 {
            unsafe {
                RestoreDC(hdc, saved);
            }
        }
    }

    /// Bottom-right fullscreen icon button (normal toolbar-style button).
    fn paint_fs_corner_button(&self, hdc: HDC) {
        let Some(r) = self.layout.rect_of(HitId::FsCorner) else {
            return;
        };
        let hov = self.hover_id == HitId::FsCorner;
        let active = self.fullscreen;
        draw_cs6_button_bg(hdc, r, active, hov, true, accent());
        let col = if active {
            accent()
        } else if hov {
            CS6_TEXT_BRIGHT
        } else {
            CS6_TEXT
        };
        draw_expand_icon(hdc, r.cx(), r.cy(), self.s(17), col, active);
    }

    /// Lower-left Photos-style "show/hide filmstrip" glass button (with chevron).
    fn paint_film_toggle(&self, hdc: HDC) {
        let Some(r) = self.layout.rect_of(HitId::FilmToggle) else {
            return;
        };
        let hov = self.hover_id == HitId::FilmToggle;
        let open = self.film_open;
        let bg = if open {
            blend_rgb(rgb(40, 38, 45), accent(), 0.22)
        } else if hov {
            rgb(56, 55, 63)
        } else {
            rgb(32, 32, 38)
        };
        fill_round_rect(hdc, r, self.s(9), bg);
        let border = if open {
            blend_rgb(accent(), rgb(255, 255, 255), 0.10)
        } else if hov {
            rgb(86, 86, 94)
        } else {
            rgb(58, 57, 65)
        };
        stroke_round_rect(hdc, r, self.s(9), border, 1);
        let col = if open {
            accent()
        } else if hov {
            CS6_TEXT_BRIGHT
        } else {
            CS6_TEXT
        };

        // Filmstrip glyph.
        let ix = r.x + self.s(11);
        let iy = r.cy() - self.s(7);
        stroke_round_rect(
            hdc,
            IRect::new(ix, iy, self.s(18), self.s(14)),
            self.s(3),
            col,
            1,
        );
        for k in 0..3 {
            fill_round_rect(
                hdc,
                IRect::new(
                    ix + self.s(3) + k * self.s(5),
                    iy + self.s(8),
                    self.s(3),
                    self.s(3),
                ),
                1,
                col,
            );
        }
        // Small chevron: points up when hidden, down when open.
        let cx = r.x + self.s(44);
        let cy = r.cy();
        let w = self.s(2).max(1);
        let h = self.s(3);
        if open {
            line_seg(hdc, cx - self.s(4), cy - h, cx, cy + h, w, col);
            line_seg(hdc, cx, cy + h, cx + self.s(4), cy - h, w, col);
        } else {
            line_seg(hdc, cx - self.s(4), cy + h, cx, cy - h, w, col);
            line_seg(hdc, cx, cy - h, cx + self.s(4), cy + h, w, col);
        }
    }

    // ========================================================================
    // Timeline hover seek-preview (ffmpeg frame thumbnail in a popup window)
    // ========================================================================

    fn hide_timeline_preview(&mut self) {
        self.preview_pending = None;
        self.preview_request_at = None;
        self.preview_shown = None;
        if !self.preview_popup.is_null() {
            unsafe {
                ShowWindow(self.preview_popup, SW_HIDE);
            }
        }
    }

    /// Current timeline hover: (file, hover time in seconds).
    fn timeline_hover_time(&self) -> Option<(PathBuf, f64)> {
        if self.image.is_some()
            || self.hover_id != HitId::Timeline
            || self.drag_mode != DragMode::None
        {
            return None;
        }
        let st = self.state();
        if !st.is_loaded || st.duration <= 0.0 {
            return None;
        }
        let l = &self.layout;
        let inner_w = (l.tl_inner_right - l.tl_inner_left).max(1) as f64;
        let mx = self.mouse_pos.0.clamp(l.tl_inner_left, l.tl_inner_right);
        let frac = ((mx - l.tl_inner_left) as f64 / inner_w).clamp(0.0, 1.0);
        Some((st.source_path.clone()?, frac * st.duration))
    }

    fn preview_step_ms(duration: f64) -> i64 {
        if duration <= 60.0 {
            500
        } else if duration <= 300.0 {
            1000
        } else {
            (((duration / 180.0).ceil() as i64) * 1000).max(2000)
        }
    }

    fn preview_bucket_time(bucket: i64, step_ms: i64, duration: f64) -> f64 {
        (((bucket as f64 + 0.5) * step_ms as f64) / 1000.0)
            .min((duration - 0.05).max(0.0))
            .max(0.0)
    }

    fn position_timeline_preview(&mut self) {
        if self.preview_popup.is_null() {
            return;
        }
        if self.preview_shown.is_none() {
            unsafe {
                ShowWindow(self.preview_popup, SW_HIDE);
            }
            return;
        }
        let l = &self.layout;
        let pw = self.s(PREVIEW_W);
        let ph = self.s(PREVIEW_H);
        let gap = self.s(6);
        let x = (self.mouse_pos.0 - pw / 2)
            .clamp(self.s(8), (l.win_w - pw - self.s(8)).max(self.s(8)));
        let y = (l.timeline.y - gap - ph).max(l.top_bar.bottom() + gap);
        let mut pt = POINT { x, y };
        unsafe {
            ClientToScreen(self.hwnd, &mut pt);
            SetWindowPos(
                self.preview_popup,
                HWND_TOPMOST,
                pt.x,
                pt.y,
                pw,
                ph,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            InvalidateRect(self.preview_popup, std::ptr::null(), 1);
        }
    }

    fn set_timeline_preview_image(&mut self, bgra: &[u8]) {
        let hbmp = create_preview_dib(bgra, PREVIEW_W, PREVIEW_H);
        if !hbmp.is_null() {
            if let Some((old, _, _)) = self.preview_dib.replace((hbmp, PREVIEW_W, PREVIEW_H)) {
                unsafe {
                    DeleteObject(old);
                }
            }
            PREVIEW_DIB.store(hbmp as *mut c_void, Ordering::SeqCst);
        }
    }

    fn preview_hover_bucket(&self) -> Option<(PathBuf, i64)> {
        let (path, hover_t) = self.timeline_hover_time()?;
        let duration = self.state().duration;
        let step_ms = Self::preview_step_ms(duration);
        let bucket = ((hover_t * 1000.0) / step_ms as f64).floor() as i64;
        Some((path, bucket))
    }

    /// Prefetch a small ring of buckets around the already-shown one. This runs
    /// only after the hovered frame is on screen, so sweeping the timeline never
    /// floods the machine with stale ffmpeg processes.
    fn prefetch_preview_neighbors(&mut self, path: &Path, bucket: i64, duration: f64, step_ms: i64) {
        if duration <= 0.0 || self.preview_inflight.len() >= PREVIEW_MAX_INFLIGHT {
            return;
        }
        let n_buckets = ((duration * 1000.0) / step_ms as f64).ceil() as i64 + 1;
        let mut wanted: Vec<i64> = Vec::with_capacity(6);
        for d in 1..=3i64 {
            if bucket - d >= 0 {
                wanted.push(bucket - d);
            }
            if bucket + d < n_buckets {
                wanted.push(bucket + d);
            }
        }
        for b in wanted {
            if self.preview_inflight.len() >= PREVIEW_MAX_INFLIGHT {
                break;
            }
            if self.preview_cache.contains_key(&b) || self.preview_inflight.contains(&b) {
                continue;
            }
            self.preview_inflight.insert(b);
            let at = Self::preview_bucket_time(b, step_ms, duration);
            spawn_preview_extract(
                self.hwnd as isize,
                self.preview_tx.clone(),
                path.to_path_buf(),
                b,
                at,
            );
        }
    }

    fn update_timeline_preview(&mut self) {
        let Some((path, hover_t)) = self.timeline_hover_time() else {
            self.hide_timeline_preview();
            return;
        };
        let duration = self.state().duration;
        let step_ms = Self::preview_step_ms(duration);
        let bucket = ((hover_t * 1000.0) / step_ms as f64).floor() as i64;
        let key = (path.clone(), bucket);

        // Instant if this bucket is already cached.
        if self.preview_shown.as_ref() != Some(&key) {
            if let Some(bgra) = self.preview_cache.get(&bucket).cloned() {
                self.set_timeline_preview_image(&bgra);
                self.preview_shown = Some(key.clone());
                self.preview_pending = None;
                self.preview_request_at = None;
            }
        }
        self.position_timeline_preview();

        if self.preview_shown.as_ref() == Some(&key)
            || self.preview_cache.contains_key(&bucket)
        {
            if self.preview_shown.as_ref() != Some(&key) {
                if let Some(bgra) = self.preview_cache.get(&bucket).cloned() {
                    self.set_timeline_preview_image(&bgra);
                    self.preview_shown = Some(key.clone());
                }
            }
            self.preview_pending = None;
            self.preview_request_at = None;
            self.prefetch_preview_neighbors(&path, bucket, duration, step_ms);
            return;
        }

        if self.preview_inflight.contains(&bucket) {
            // Already being extracted: just wait for the wakeup.
            self.preview_pending = None;
            self.preview_request_at = None;
            return;
        }

        // Debounce rapid sweeps: only extract the bucket under the pointer, and
        // only once the pointer rests on it for a few frames.
        self.preview_pending = Some((path, bucket));
        self.preview_request_at =
            Some(Instant::now() + std::time::Duration::from_millis(26));
        self.ensure_anim_timer();
    }

    /// Called from the fast animation timer: starts the single debounced
    /// preview extraction for the bucket currently under the pointer.
    fn service_preview_debounce(&mut self, now: Instant) {
        let Some(at) = self.preview_request_at else {
            return;
        };
        if now < at {
            return;
        }
        let Some((path, bucket)) = self.preview_pending.clone() else {
            self.preview_request_at = None;
            return;
        };
        if self.hover_id != HitId::Timeline {
            self.preview_request_at = None;
            self.preview_pending = None;
            return;
        }
        let Some((hover_path, hover_bucket)) = self.preview_hover_bucket() else {
            self.preview_request_at = None;
            self.preview_pending = None;
            return;
        };
        if hover_path != path || hover_bucket != bucket {
            // stale request; update_timeline_preview will already have replaced it
            self.preview_request_at = None;
            return;
        }
        if self.preview_cache.contains_key(&bucket) {
            self.preview_request_at = None;
            self.preview_pending = None;
            if let Some(bgra) = self.preview_cache.get(&bucket).cloned() {
                self.set_timeline_preview_image(&bgra);
                self.preview_shown = Some((path, bucket));
                self.position_timeline_preview();
            }
            return;
        }
        if self.preview_inflight.contains(&bucket) {
            self.preview_request_at = None;
            self.preview_pending = None;
            return;
        }
        if self.preview_inflight.len() >= PREVIEW_MAX_INFLIGHT {
            // Retry shortly once a stale extraction finishes.
            self.preview_request_at = Some(now + std::time::Duration::from_millis(20));
            return;
        }
        self.preview_request_at = None;
        self.preview_pending = None;
        let duration = self.state().duration;
        let step_ms = Self::preview_step_ms(duration);
        self.preview_inflight.insert(bucket);
        let at = Self::preview_bucket_time(bucket, step_ms, duration);
        spawn_preview_extract(
            self.hwnd as isize,
            self.preview_tx.clone(),
            path,
            bucket,
            at,
        );
    }

    fn handle_preview_wakeup(&mut self) {
        let current = self.state().source_path.clone();
        let duration = self.state().duration;
        let step_ms = Self::preview_step_ms(duration);
        let mut arrived_for_hover: Option<(PathBuf, i64)> = None;
        while let Ok(msg) = self.preview_rx.try_recv() {
            let bucket = msg.key.1;
            if current.as_ref() != Some(&msg.key.0) {
                continue;
            }
            self.preview_inflight.remove(&bucket);
            if msg.bgra.len() != (PREVIEW_W * PREVIEW_H * 4) as usize {
                continue;
            }
            if !self.preview_cache.contains_key(&bucket) {
                if self.preview_cache.len() >= 120 {
                    if let Some(old_key) = self.preview_cache.keys().next().copied() {
                        self.preview_cache.remove(&old_key);
                    }
                }
                self.preview_cache.insert(bucket, msg.bgra);
            }
            let hover = self.timeline_hover_time().map(|(p, t)| {
                (p, ((t * 1000.0) / step_ms as f64).floor() as i64)
            });
            if hover.as_ref().is_some_and(|(p, b)| p == &msg.key.0 && *b == bucket) {
                if let Some(bgra) = self.preview_cache.get(&bucket).cloned() {
                    self.set_timeline_preview_image(&bgra);
                    self.preview_shown = Some(msg.key.clone());
                    self.preview_pending = None;
                    self.preview_request_at = None;
                    self.position_timeline_preview();
                    arrived_for_hover = Some(msg.key.clone());
                }
            }
        }
        if let Some((path, bucket)) = arrived_for_hover {
            self.prefetch_preview_neighbors(&path, bucket, duration, step_ms);
        }
    }

    fn take_screenshot(&mut self) {
        let Some(p) = self.player.as_ref() else {
            return;
        };
        if !p.state.is_loaded {
            return;
        }
        let base_dir = p
            .state
            .source_path
            .as_deref()
            .and_then(|d| d.parent())
            .map(|d| d.to_path_buf())
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let stem = p
            .state
            .source_path
            .as_deref()
            .and_then(|d| d.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("viewitall");
        let ts = format_time_compact(p.state.time_pos).replace(':', "-");
        let out_path = base_dir.join(format!("{}_snap_{}.png", stem, ts));
        match p.take_screenshot(&out_path) {
            Ok(()) => self.show_toast("PNG snapshot saved"),
            Err(e) => self.show_toast(format!("Snapshot failed: {}", e)),
        }
    }

    fn trigger_trim_export(&mut self) {
        if self.trimmer.is_running() || !self.trim_allowed() {
            return;
        }
        let Some(p) = self.player.as_ref() else {
            return;
        };
        let Some(input_path) = p.state.source_path.clone() else {
            self.show_toast("Trim works on local files only.");
            return;
        };
        if !p.state.is_loaded || self.trim_end <= self.trim_start + 0.05 {
            self.show_toast("Set a valid Trim In / Out range first.");
            return;
        }
        let fallback_bps = if p.state.media_info.video_bitrate_bps > 100_000.0 {
            Some(p.state.media_info.video_bitrate_bps as u64)
        } else {
            let overall = p.state.media_info.overall_bitrate_bps(p.state.duration);
            if overall > 200_000.0 {
                Some((overall as u64).saturating_sub(192_000))
            } else {
                None
            }
        };
        let fallback_codec = Some(p.state.media_info.video_codec.clone());

        let orig_name = input_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "video".to_string());
        let orig_dir = input_path
            .parent()
            .map(|d| d.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        let suggested = suggested_trim_output_path(&input_path, self.trim_start, self.trim_end);
        let suggested_name = suggested
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "trimmed.mp4".to_string());

        // 1) Ask: replace the original video, or add the trim as a new clip?
        let mut replace_original;
        loop {
            let msg = format!(
                "How do you want to save the trimmed clip?\n\nReplace Original  -  overwrite \"{}\" with the trimmed video (the original will be lost)\n\nAdd as New Clip  -  keep the original and save the trimmed video as a separate file",
                orig_name
            );
            let choice = show_choice_dialog(
                self.hwnd,
                self.hinstance,
                "Save Trimmed Clip",
                &msg,
                &[
                    ("Replace Original", 1, false),
                    ("Add as New Clip", 2, true),
                    ("Cancel", 3, false),
                ],
            );
            match choice {
                1 => {
                    let warn = format!(
                        "Replace the original video?\n\n\"{}\" will be permanently overwritten by the trimmed clip. This cannot be undone.",
                        orig_name
                    );
                    let confirm = show_choice_dialog(
                        self.hwnd,
                        self.hinstance,
                        "Replace Original?",
                        &warn,
                        &[("Replace Original", 1, false), ("Cancel", 3, true)],
                    );
                    if confirm == 1 {
                        replace_original = true;
                        break;
                    }
                    // Cancelled -> go back to the first choice dialog.
                }
                2 => {
                    replace_original = false;
                    break;
                }
                _ => return,
            }
        }

        // 2) For a new clip: ask where to save it (same folder / another folder).
        let mut destination_dir = orig_dir.clone();
        if !replace_original {
            loop {
                let msg = format!(
                    "Where do you want to save the new clip?\n\nSame folder as the original:\n{}\n\nFile name: {}\n(a number is added automatically if a file with that name already exists)",
                    orig_dir.display(),
                    suggested_name
                );
                let choice = show_choice_dialog(
                    self.hwnd,
                    self.hinstance,
                    "Save Trimmed Clip - Location",
                    &msg,
                    &[
                        ("Same Folder", 1, true),
                        ("Choose Folder...", 2, false),
                        ("Cancel", 3, false),
                    ],
                );
                match choice {
                    1 => {
                        destination_dir = orig_dir.clone();
                        break;
                    }
                    2 => {
                        let picked = rfd::FileDialog::new()
                            .set_title("Choose Folder for Trimmed Clip")
                            .set_directory(&orig_dir)
                            .pick_folder();
                        if let Some(dir) = picked {
                            destination_dir = dir;
                            break;
                        }
                        // Folder picker cancelled -> ask again.
                    }
                    _ => return,
                }
            }
        }

        let (output_path, replace_target) = if replace_original {
            let ext = input_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("mp4");
            let stem = input_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("video");
            // FFmpeg writes to a temp file next to the original; the trimmer
            // thread then atomically swaps it over the original once playback
            // has released the file.
            let tmp = orig_dir.join(format!("{}.viewitall-trim-tmp.{}", stem, ext));
            let _ = std::fs::remove_file(&tmp);
            (tmp, Some(input_path.clone()))
        } else {
            let base = destination_dir.join(&suggested_name);
            (unique_output_path(&base), None)
        };

        let req = TrimRequest {
            input_path,
            output_path,
            start_secs: self.trim_start,
            end_secs: self.trim_end,
            mode: self.trim_mode,
            include_subtitles: self.trim_include_subs,
            fallback_video_bitrate_bps: fallback_bps,
            fallback_video_codec: fallback_codec,
            replace_target: replace_target.clone(),
        };

        self.trim_replace_target = replace_target;
        self.trim_finalize_stopped = false;
        self.show_trim = true;
        self.trimmer.start_trim(req, Arc::clone(&self.trim_wakeup));
        self.recompute_layout();
        self.update_video_hwnd_bounds();
        self.sync_timer();
        self.invalidate_all();
    }

    /// Persist the last non-fullscreen window geometry (size, position and
    /// maximized state) so the next launch opens at the same size.
    fn save_window_placement(&self) {
        if !crate::settings::Prefs::load().remember_placement {
            return;
        }
        unsafe {
            let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
            wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
            let (rect, maximized) = if self.fullscreen {
                let saved = &self.saved_placement;
                let mut r = saved.rcNormalPosition;
                if r.right <= r.left || r.bottom <= r.top {
                    let mut wr: RECT = std::mem::zeroed();
                    GetWindowRect(self.hwnd, &mut wr);
                    r = wr;
                }
                let max = saved.showCmd == SW_SHOWMAXIMIZED as u32
                    || (saved.flags & WPF_RESTORETOMAXIMIZED) != 0;
                (r, max)
            } else {
                if GetWindowPlacement(self.hwnd, &mut wp) == 0 {
                    return;
                }
                let mut r = wp.rcNormalPosition;
                if r.right <= r.left || r.bottom <= r.top {
                    let mut wr: RECT = std::mem::zeroed();
                    GetWindowRect(self.hwnd, &mut wr);
                    r = wr;
                }
                let max = wp.showCmd == SW_SHOWMAXIMIZED as u32
                    || (wp.showCmd == SW_SHOWMINIMIZED as u32
                        && (wp.flags & WPF_RESTORETOMAXIMIZED) != 0);
                (r, max)
            };
            let w = rect.right - rect.left;
            let h = rect.bottom - rect.top;
            if w >= 320 && h >= 240 {
                crate::settings::set_window_rect(rect.left, rect.top, w, h);
                crate::settings::set_window_maximized(maximized);
            }
        }
    }

    /// Apply the exact final window state after a fullscreen tween and refresh
    /// the whole UI once.
    fn finish_fs_anim(&mut self) {
        let Some(fa) = self.fs_anim.take() else {
            return;
        };
        unsafe {
            if fa.entering {
                SetWindowPos(
                    self.hwnd,
                    std::ptr::null_mut(),
                    fa.to.left,
                    fa.to.top,
                    fa.to.right - fa.to.left,
                    fa.to.bottom - fa.to.top,
                    SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            } else {
                SetWindowLongW(self.hwnd, GWL_STYLE, self.saved_style);
                self.saved_placement.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
                SetWindowPlacement(self.hwnd, &self.saved_placement);
                SetWindowPos(
                    self.hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
            }
        }
        self.recompute_layout();
        self.update_video_hwnd_bounds();
        self.sync_timer();
        self.invalidate_all();
    }

    fn toggle_fullscreen(&mut self) {
        // Settle any tween still in flight so rapid toggles never stack.
        if self.fs_anim.is_some() {
            self.finish_fs_anim();
        }
        let mut from: RECT = unsafe { std::mem::zeroed() };
        unsafe {
            GetWindowRect(self.hwnd, &mut from);
        }
        if !self.fullscreen {
            unsafe {
                self.saved_placement.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
                GetWindowPlacement(self.hwnd, &mut self.saved_placement);
                self.saved_style = GetWindowLongW(self.hwnd, GWL_STYLE);
                self.fs_return_rect = from;

                let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi: MONITORINFO = std::mem::zeroed();
                mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                GetMonitorInfoW(mon, &mut mi);

                SetWindowLongW(
                    self.hwnd,
                    GWL_STYLE,
                    self.saved_style & !(WS_OVERLAPPEDWINDOW as i32),
                );
                // Strip the frame at the current rect first; the tween below
                // then grows the frameless surface to the monitor rect.
                SetWindowPos(
                    self.hwnd,
                    std::ptr::null_mut(),
                    from.left,
                    from.top,
                    from.right - from.left,
                    from.bottom - from.top,
                    SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
                self.fullscreen = true;
                self.chrome_visible = true;
                self.fs_anim = Some(FsAnim {
                    from,
                    to: mi.rcMonitor,
                    start: Instant::now(),
                    dur: 0.24,
                    entering: true,
                });
            }
        } else {
            let mut to = self.fs_return_rect;
            if to.right <= to.left || to.bottom <= to.top {
                let mut wp = self.saved_placement;
                wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
                to = wp.rcNormalPosition;
            }
            unsafe {
                SetWindowLongW(self.hwnd, GWL_STYLE, self.saved_style);
                // Re-apply the frame at the current (fullscreen) rect so the
                // tween below shrinks an already framed window.
                SetWindowPos(
                    self.hwnd,
                    std::ptr::null_mut(),
                    from.left,
                    from.top,
                    from.right - from.left,
                    from.bottom - from.top,
                    SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
            self.fullscreen = false;
            self.chrome_visible = true;
            self.fs_anim = Some(FsAnim {
                from,
                to,
                start: Instant::now(),
                dur: 0.24,
                entering: false,
            });
        }
        self.show_os_cursor();
        self.last_interaction = Instant::now();
        self.recompute_layout();
        self.update_video_hwnd_bounds();
        self.sync_timer();
        self.invalidate_all();
        self.ensure_anim_timer();
    }

    fn toggle_always_on_top(&mut self) {
        self.always_on_top = !self.always_on_top;
        crate::settings::modify(|p| p.always_on_top = self.always_on_top);
        unsafe {
            SetWindowPos(
                self.hwnd,
                if self.always_on_top {
                    HWND_TOPMOST
                } else {
                    HWND_NOTOPMOST
                },
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        self.show_toast(if self.always_on_top {
            "Always on Top: ON"
        } else {
            "Always on Top: OFF"
        });
    }

    fn trigger_manual_update_check(&mut self) {
        self.update_feedback_handled = false;
        self.update_prompted_tag = None;
        self.show_toast("Checking for updates...");
        self.updater
            .check_for_updates(true, Arc::clone(&self.update_wakeup));
        self.sync_timer();
    }

    fn prompt_update_dialog(&mut self, rel: ReleaseInfo) {
        let cur = effective_current_version();
        let size_str = if rel.msi_size > 0 {
            format!(" ({})", format_bytes(rel.msi_size))
        } else {
            String::new()
        };
        let notes = if rel.body.trim().is_empty() {
            String::new()
        } else {
            let trimmed: String = rel.body.trim().chars().take(600).collect();
            format!("\n\nRelease notes:\n{}", trimmed)
        };
        let prompt = format!(
            "A ViewItAll update is available: v{} -> v{}{}{}\n\nDownload and install it (.msi) now?",
            cur, rel.version, size_str, notes
        );
        let wide_msg = to_wide(&prompt);
        let wide_cap = to_wide("ViewItAll Update");
        let ans = unsafe {
            MessageBoxW(
                self.hwnd,
                wide_msg.as_ptr(),
                wide_cap.as_ptr(),
                MB_YESNO | MB_ICONINFORMATION,
            )
        };
        if ans == IDYES {
            self.update_install_launched = false;
            self.updater
                .download_msi(rel, Arc::clone(&self.update_wakeup));
            self.sync_timer();
            self.invalidate_rect(self.layout.top_bar);
        }
    }

    fn handle_update_wakeup(&mut self) {
        self.update_wakeup.clear();
        let st = self.updater.current_state();
        match st {
            UpdateState::UpdateAvailable(rel) => {
                if self.update_prompted_tag.as_deref() != Some(rel.tag_name.as_str()) {
                    self.update_prompted_tag = Some(rel.tag_name.clone());
                    self.recompute_layout();
                    self.invalidate_rect(self.layout.top_bar);
                    self.prompt_update_dialog(rel);
                }
            }
            UpdateState::Downloading { .. } => {
                self.recompute_layout();
                self.invalidate_rect(self.layout.top_bar);
            }
            UpdateState::ReadyToInstall { msi_path, .. } => {
                if !self.update_install_launched {
                    self.update_install_launched = true;
                    match launch_msi_installer(&msi_path) {
                        Ok(()) => unsafe {
                            PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
                        },
                        Err(e) => self.show_toast(e),
                    }
                }
            }
            UpdateState::UpToDate {
                current,
                manual: true,
            } => {
                if !self.update_feedback_handled {
                    self.update_feedback_handled = true;
                    self.show_toast(format!("ViewItAll v{} is up to date", current));
                }
            }
            UpdateState::Error {
                message,
                manual: true,
            } => {
                if !self.update_feedback_handled {
                    self.update_feedback_handled = true;
                    self.show_toast(format!("Update failed: {}", message));
                }
            }
            _ => {}
        }
        self.sync_timer();
    }

    fn handle_trim_wakeup(&mut self) {
        self.trim_wakeup.clear();
        let status = self.trimmer.current_status();
        match status {
            TrimStatus::Finalizing => {
                // The trimmed temp file is ready; release the original file by
                // stopping playback so the trimmer thread can swap it in.
                if !self.trim_finalize_stopped {
                    self.trim_finalize_stopped = true;
                    if let Some(p) = self.player.as_mut() {
                        p.stop();
                    }
                }
            }
            TrimStatus::Done { .. } => {
                if let Some(target) = self.trim_replace_target.take() {
                    self.trim_finalize_stopped = false;
                    self.trimmer.reset_status();
                    // Reload the original path: it now holds the trimmed clip.
                    self.open_media_file(target, false);
                    self.show_toast("Original video replaced with trimmed clip");
                } else {
                    self.trim_finalize_stopped = false;
                }
            }
            TrimStatus::Failed { .. } | TrimStatus::Cancelled | TrimStatus::Idle => {
                self.trim_replace_target = None;
                self.trim_finalize_stopped = false;
            }
            TrimStatus::Running { .. } => {}
        }
        self.recompute_layout();
        self.update_video_hwnd_bounds();
        self.sync_timer();
        self.invalidate_rect(self.layout.bottom_dock);
    }

    fn handle_mpv_wakeup(&mut self) {
        let (poll, loaded, duration, paused, eof_reached, time_pos) = {
            let Some(p) = self.player.as_mut() else {
                return;
            };
            let poll = p.poll_events();
            if self.image.is_some() {
                // Ignore leftover events from the previous video
                p.state.is_loaded = false;
                return;
            }
            let loaded = p.state.is_loaded;
            let duration = p.state.duration;
            let paused = p.state.paused;
            let eof_reached = p.state.eof_reached;
            let time_pos = p.state.time_pos;
            // Loop Work Area preview
            if !poll.newly_loaded
                && self.trim_loop_preview
                && loaded
                && !paused
                && self.trim_end > self.trim_start + 0.1
                && (time_pos >= self.trim_end || time_pos < self.trim_start - 0.5)
            {
                p.seek_absolute(self.trim_start);
            }
            (poll, loaded, duration, paused, eof_reached, time_pos)
        };
        let _ = paused;
        let _ = time_pos;

        if poll.newly_loaded {
            self.trim_start = 0.0;
            self.trim_end = duration;
            self.eof_handled = false;
            self.hide_timeline_preview();
            self.hide_end_overlay();
            if self.is_music_mode() {
                self.music_fade_scale = 0.0;
                self.music_fade_in = Some(Instant::now());
                if let Some(path) = self.current_path() {
                    self.request_music_cover(&path);
                }
                self.ensure_anim_timer();
            }
            self.recompute_layout();
            self.update_video_hwnd_bounds();
            self.sync_window_title();
            self.sync_timer();
            self.invalidate_all();
            self.preview_cache.clear();
            self.preview_inflight.clear();
            self.preview_pending = None;
            self.preview_shown = None;
            #[cfg(debug_assertions)]
            if std::env::var_os("VIEWITALL_PREVIEW_TEST").is_some() {
                let (mx, my) = {
                    let l = &self.layout;
                    (
                        l.tl_inner_left + (l.tl_inner_right - l.tl_inner_left) * 60 / 100,
                        l.timeline.y + l.timeline.h / 2,
                    )
                };
                self.hover_id = HitId::Timeline;
                self.mouse_pos = (mx, my);
                self.update_timeline_preview();
            }
            return;
        }

        if loaded && duration > 0.0 && self.trim_end <= 0.0 {
            self.trim_end = duration;
        }

        // End of media. GIFs loop automatically; music advances to the next
        // track in the playlist; videos stop on the Replay / Next overlay.
        if !self.trim_loop_preview && loaded && eof_reached && !self.eof_handled {
            self.eof_handled = true;
            if self.is_gif_mode() {
                if let Some(p) = self.player.as_mut() {
                    p.seek_absolute(0.0);
                    p.set_pause(false);
                }
                // If the fallback restart ever runs, keep handling future EOFs.
                self.eof_handled = false;
                return;
            }
            if self.is_music_mode() {
                if self.auto_advance {
                    self.advance_music(true, true);
                }
                return;
            }
            self.show_end_overlay();
            return;
        }

        if self.is_music_mode() && loaded {
            let now = Instant::now();
            self.update_music_fade(now);
            if self.music_fade_busy() {
                self.ensure_anim_timer();
            }
        }

        if poll.ui_changed {
            self.sync_window_title();
            self.sync_timer();
            self.recompute_layout();
            self.update_video_hwnd_bounds();
            self.invalidate_rect(self.layout.top_bar);
            self.invalidate_rect(self.layout.bottom_dock);
            if self.show_right_dock {
                self.invalidate_rect(self.layout.right_dock);
            }
        } else if poll.time_changed && self.chrome_visible {
            // Throttle timecode/timeline redraws to ~12 Hz — keeps UI CPU < 0.05%!
            if self.last_time_paint.elapsed().as_millis() >= 80 {
                self.last_time_paint = Instant::now();
                self.invalidate_rect(self.layout.bottom_dock);
            }
        }
    }

    // ========================================================================
    // Layout Calculation (Exact Pixel Heights — Zero Stretching!)
    // ========================================================================
    fn recompute_layout(&mut self) {
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        unsafe {
            GetClientRect(self.hwnd, &mut rc);
        }
        let w = (rc.right - rc.left).max(1);
        let h = (rc.bottom - rc.top).max(1);

        let mut l = LayoutCache::default();
        l.win_w = w;
        l.win_h = h;

        let loaded = self.state().is_loaded;
        let ca = self.chrome_anim.clamp(0.0, 1.0);
        let show_chrome = ca > 0.001;

        let top_full = self.full_top_bar_h();
        let top_h = ((top_full as f32) * ca).round() as i32;
        let has_trim_status = !matches!(self.trimmer.current_status(), TrimStatus::Idle);
        let bottom_full = self.full_bottom_dock_h();
        let bottom_h = ((bottom_full as f32) * ca).round() as i32;
        let right_full = if self.show_right_dock {
            self.s(260).min(w / 2)
        } else {
            0
        };
        let right_w = ((right_full as f32) * ca).round() as i32;

        // The filmstrip is collapsed to zero height until the user toggles the
        // drawer; it rises while `film_reveal` eases toward 1 and slides away
        // together with the rest of the chrome when the OSD hides.
        let has_film = show_chrome && self.playlist.len() > 1;
        let full_h = if has_film { self.s(FILM_FULL_H) } else { 0 };
        let reveal = if has_film {
            self.film_reveal.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let film_h = if has_film {
            (full_h as f32 * reveal * ca).round() as i32
        } else {
            0
        };

        l.top_bar = IRect::new(0, 0, w, top_h);
        // Photos-style filmstrip drawer sits at the very bottom, below the
        // timeline dock, and is hidden by default (film_reveal = 0). It is a
        // floating rounded Windows 11 card with a small side/bottom margin.
        let film_y = (h - film_h).max(top_h);
        l.filmstrip = IRect::new(
            self.s(10),
            film_y,
            (w - self.s(20)).max(0),
            (film_h - self.s(4)).max(0),
        );
        l.film_has = has_film;
        l.film_progress = reveal;
        // The dock keeps its full panel height and slides below the window as
        // the chrome animates away; its top edge follows the video bottom.
        l.bottom_dock = IRect::new(0, (film_y - bottom_h).max(top_h), w, bottom_full);
        let mid_h = (film_y - bottom_h - top_h).max(0);
        // Right dock is a floating rounded card too, with a small gap from the video.
        if right_full > 0 {
            let rm = self.s(6);
            l.right_dock = IRect::new(
                w - right_full + rm + (right_full - right_w),
                top_h + rm,
                (right_full - rm * 2).max(0),
                (mid_h - rm * 2).max(0),
            );
        }
        l.video_rect = IRect::new(0, top_h, (w - right_w).max(0), mid_h);
        // Photos-style full-bleed canvas in image mode: the picture runs edge
        // to edge behind the translucent chrome so the glass bars actually
        // show the photo through them.
        if self.image.is_some() && !self.library_view {
            l.video_rect = IRect::new(0, 0, w, h);
        }

        // --- Photos-style prev/next navigation arrows ---
        if !self.library_view
            && show_chrome
            && (self.image.is_some() || loaded)
            && self.playlist.len() > 1
            && !self.is_music_mode()
        {
            let area = l.video_rect;
            let d = self.s(48);
            let margin = self.s(10);
            if area.w > d * 3 && area.h > d * 2 {
                let cy = area.y + area.h / 2;
                let zone_w = self.s(120).min(area.w / 3).max(d + margin * 2);
                let show_prev = self.playlist_index.unwrap_or(0) > 0;
                let show_next = self
                    .playlist_index
                    .is_some_and(|i| i + 1 < self.playlist.len());
                if show_prev {
                    let r = IRect::new(area.x + margin, cy - d / 2, d, d);
                    l.nav_prev = Some(r);
                    l.nav_prev_zone = Some(IRect::new(area.x, area.y, zone_w, area.h));
                    l.hits.push((r, HitId::NavPrev));
                }
                if show_next {
                    let r = IRect::new(area.right() - margin - d, cy - d / 2, d, d);
                    l.nav_next = Some(r);
                    l.nav_next_zone = Some(IRect::new(area.right() - zone_w, area.y, zone_w, area.h));
                    l.hits.push((r, HitId::NavNext));
                }
            }
        }

        // --- Top bar hit rects ---
        if show_chrome {
            let pad = self.s(14);
            let btn_h = self.s(32);
            // Controls move together with the sliding top bar panel.
            let btn_y = (top_h - top_full) + (top_full - btn_h) / 2;
            let mut x = pad + self.s(2);

            let m_file = IRect::new(x, btn_y, self.s(48), btn_h);
            l.hits.push((m_file, HitId::MenuFile));
            x += m_file.w + self.s(2);

            let m_vid = IRect::new(x, btn_y, self.s(56), btn_h);
            l.hits.push((m_vid, HitId::MenuVideo));
            x += m_vid.w + self.s(2);

            let m_help = IRect::new(x, btn_y, self.s(48), btn_h);
            l.hits.push((m_help, HitId::MenuHelp));

            // Right-aligned top bar buttons (fullscreen lives bottom-right)
            let mut rx = w - pad;
            let info_w = self.s(52);
            rx -= info_w;
            l.hits
                .push((IRect::new(rx, btn_y, info_w, btn_h), HitId::InfoBtn));
            rx -= self.s(6);

            let list_w = self.s(66);
            rx -= list_w;
            l.hits
                .push((IRect::new(rx, btn_y, list_w, btn_h), HitId::ListBtn));
            rx -= self.s(10);

            // Photo actions + Library (Photos-style), left of List / Info.
            for (id, wpx) in [
                (HitId::MoreBtn, 36),
                (HitId::CopyBtn, 36),
                (HitId::AlbumAddBtn, 36),
                (HitId::FavBtn, 36),
            ] {
                let bw = self.s(wpx);
                rx -= bw;
                l.hits.push((IRect::new(rx, btn_y, bw, btn_h), id));
                rx -= self.s(2);
            }
            rx += self.s(2);
            rx -= self.s(8);

            let lib_w = self.s(74);
            rx -= lib_w;
            l.hits
                .push((IRect::new(rx, btn_y, lib_w, btn_h), HitId::LibraryBtn));
            rx -= self.s(4);

            let has_upd_btn = matches!(
                self.updater.current_state(),
                UpdateState::UpdateAvailable(_)
                    | UpdateState::Downloading { .. }
                    | UpdateState::ReadyToInstall { .. }
            );
            if has_upd_btn {
                rx -= self.s(4);
                let uw = self.s(96);
                rx -= uw;
                l.hits
                    .push((IRect::new(rx, btn_y, uw, btn_h), HitId::UpdateBtn));
            }
            l.top_right_bound = rx.max(0);
        }

        // --- Right dock hit rects ---
        if !self.library_view && right_w > 0 {
            let rd = l.right_dock;
            let tab_h = self.s(24);
            let t1 = IRect::new(rd.x + self.s(4), rd.y + 2, self.s(72), tab_h - 2);
            let t2 = IRect::new(t1.right() + 2, rd.y + 2, self.s(50), tab_h - 2);
            let close = IRect::new(rd.right() - self.s(22), rd.y + 2, self.s(20), tab_h - 4);
            l.hits.push((t1, HitId::TabList));
            l.hits.push((t2, HitId::TabInfo));
            l.hits.push((close, HitId::CloseDock));

            if self.right_tab == RightTab::List {
                let by = rd.y + tab_h + self.s(6);
                let bh = self.s(20);
                let b_add = IRect::new(rd.x + self.s(6), by, self.s(46), bh);
                let b_clr = IRect::new(b_add.right() + self.s(4), by, self.s(44), bh);
                l.hits.push((b_add, HitId::ListAdd));
                l.hits.push((b_clr, HitId::ListClear));

                let list_top = by + bh + self.s(6);
                l.list_area = IRect::new(
                    rd.x + self.s(6),
                    list_top,
                    (rd.w - self.s(12)).max(0),
                    (rd.bottom() - list_top - self.s(6)).max(0),
                );
                let row_h = self.s(22);
                let del_w = self.s(18);
                for idx in 0..self.playlist.len() {
                    let ry = l.list_area.y + (idx as i32) * row_h - self.list_scroll;
                    if ry + row_h <= l.list_area.y || ry >= l.list_area.bottom() {
                        continue;
                    }
                    let row_r = IRect::new(l.list_area.x + 1, ry, (l.list_area.w - 2 - del_w).max(0), row_h);
                    let del_r = IRect::new(l.list_area.right() - 1 - del_w, ry, del_w, row_h);
                    l.hits.push((row_r, HitId::ListRow(idx)));
                    l.hits.push((del_r, HitId::ListDel(idx)));
                }
            }
        }

        // --- Bottom dock hit rects ---
        if self.library_view {
            // The library view builds its own hit rects in build_library_layout.
        } else if self.image.is_some() {
            let hits = self.image_toolbar(l.bottom_dock);
            l.hits.extend(hits);
        } else if show_chrome && bottom_full > 0 {
            let bd = l.bottom_dock;
            let pad_x = self.s(24);
            let mut y = bd.y + self.s(6);

            // Row 1: slim timeline directly under the media
            let tl_h = if self.show_trim { self.s(44) } else { self.s(24) };
            l.timeline = IRect::new(pad_x, y, (w - pad_x * 2).max(40), tl_h);
            l.tl_inner_left = l.timeline.x + self.s(6);
            l.tl_inner_right = (l.timeline.right() - self.s(6)).max(l.tl_inner_left + 1);
            let ruler_h = self.s(12);
            l.ruler = IRect::new(l.timeline.x, l.timeline.y, l.timeline.w, ruler_h);
            if self.show_trim {
                let wa_h = self.s(10);
                let wa = IRect::new(l.timeline.x + 1, l.ruler.bottom(), l.timeline.w - 2, wa_h);
                l.workarea = Some(wa);
                l.track = IRect::new(
                    l.timeline.x + 1,
                    wa.bottom() + 1,
                    l.timeline.w - 2,
                    (l.timeline.bottom() - (wa.bottom() + 1)).max(6),
                );
            } else {
                l.workarea = None;
                l.track = IRect::new(
                    l.timeline.x + 1,
                    l.ruler.bottom(),
                    l.timeline.w - 2,
                    (l.timeline.bottom() - l.ruler.bottom()).max(6),
                );
            }
            if !self.is_gif_mode() {
                l.hits.push((l.timeline, HitId::Timeline));
            }
            y += tl_h + self.s(2);

            // Row 2: floating control pill with Play/Pause centred in the
            // window, the ±10 s seek buttons right beside it and the remaining
            // controls grouped to the left and right of that centre group.
            let pill_h = self.s(40);
            let row_h = self.s(28);
            let g = self.s(2);
            let gap = self.s(4);
            let play_d = self.s(34);
            let seek_d = self.s(34);
            let side_gap = self.s(7);
            let group_gap = self.s(12);
            let pad = self.s(8);
            let music_mode = self.is_music_mode();
            let gif_mode = self.is_gif_mode();
            let has_audio = !music_mode
                && !gif_mode
                && self
                    .state()
                    .tracks
                    .iter()
                    .filter(|t| t.track_type == "audio")
                    .count()
                    > 1;
            let time_w = self.s(84);
            let mute_w = self.s(26);
            let vol_w = self.s(68);
            let speed_w = self.s(42);
            let audio_w = if has_audio { self.s(34) } else { 0 };
            let cc_w = if music_mode || gif_mode { 0 } else { self.s(34) };
            let trim_w = if music_mode || gif_mode { 0 } else { self.s(56) };
            let stop_w = if music_mode || gif_mode { self.s(56) } else { 0 };
            let shuffle_w = if music_mode { self.s(64) } else { 0 };
            let left_extent = time_w + g + mute_w + g + vol_w + g + speed_w;
            let right_extent = if music_mode {
                shuffle_w + g + stop_w
            } else if gif_mode {
                stop_w
            } else {
                (if has_audio { audio_w + g } else { 0 }) + cc_w + g + trim_w
            };
            let half_w = left_extent.max(right_extent);
            let center_w = seek_d * 2 + play_d + side_gap * 2;
            let pill_w = (pad * 2 + half_w * 2 + center_w + group_gap * 2)
                .min((w - self.s(16)).max(self.s(200)));
            let pill_x = ((w - pill_w) / 2).max(self.s(8));
            let pill = IRect::new(pill_x, y, pill_w, pill_h);
            l.transport_pill = pill;
            let cy = pill.y + (pill.h - row_h) / 2;
            let cx = pill.x + pill.w / 2;

            // Centre group: [ -10s ] [ Play/Pause ] [ +10s ] (music: Prev / Play / Next)
            let py = pill.y + (pill.h - play_d) / 2;
            let play_r = IRect::new(cx - play_d / 2, py, play_d, play_d);
            let sy = pill.y + (pill.h - seek_d) / 2;
            let left_c = IRect::new(play_r.x - side_gap - seek_d, sy, seek_d, seek_d);
            let right_c = IRect::new(play_r.right() + side_gap, sy, seek_d, seek_d);
            if music_mode || gif_mode {
                l.hits.push((left_c, HitId::Prev));
                l.hits.push((play_r, HitId::PlayPause));
                l.hits.push((right_c, HitId::Next));
            } else {
                l.hits.push((left_c, HitId::SeekBack));
                l.hits.push((play_r, HitId::PlayPause));
                l.hits.push((right_c, HitId::SeekFwd));
            }

            // Left group: time / mute / volume / speed
            let mut x = pill.x + pad;
            l.transport_time = IRect::new(x, cy, time_w, row_h);
            x += time_w + g;
            l.hits
                .push((IRect::new(x, cy, mute_w, row_h), HitId::Mute));
            x += mute_w + g;
            l.vol_track = IRect::new(x, cy, vol_w, row_h);
            l.hits.push((l.vol_track, HitId::VolumeTrack));
            x += vol_w + g;
            l.hits
                .push((IRect::new(x, cy, speed_w, row_h), HitId::SpeedMenu));

            // Right group (right-aligned in the pill)
            let mut rx = pill.right() - pad;
            if music_mode {
                rx -= stop_w;
                l.hits
                    .push((IRect::new(rx, cy, stop_w, row_h), HitId::StopPlayback));
                rx -= shuffle_w + g;
                l.hits
                    .push((IRect::new(rx, cy, shuffle_w, row_h), HitId::Shuffle));
            } else if gif_mode {
                rx -= stop_w;
                l.hits
                    .push((IRect::new(rx, cy, stop_w, row_h), HitId::StopPlayback));
            } else {
                rx -= trim_w;
                l.hits
                    .push((IRect::new(rx, cy, trim_w, row_h), HitId::TrimToggle));
                rx -= cc_w + g;
                l.hits
                    .push((IRect::new(rx, cy, cc_w, row_h), HitId::SubMenu));
                if has_audio {
                    rx -= audio_w;
                    l.hits
                        .push((IRect::new(rx, cy, audio_w, row_h), HitId::AudioMenu));
                }
            }
            // Row 3: Trim strip card (shared geometry with paint_trim_strip)
            if self.show_trim {
                let trim_top = bd.y + self.s(98);
                let ty = trim_top + self.s(6);
                // Keep trim controls clear of the pinned corner buttons: the
                // filmstrip toggle on the left (multi-item playlist) and the
                // fullscreen button on the right.
                let has_film_toggle =
                    self.playlist.len() > 1 && (self.image.is_some() || loaded);
                let mut tx = if has_film_toggle {
                    self.s(20) + self.s(58) + self.s(10)
                } else {
                    pad_x + self.s(6)
                };
                let right_edge = (w - self.s(20) - self.s(34) - self.s(8)).max(tx + self.s(40));

                let in_w = self.s(54);
                l.hits.push((IRect::new(tx, ty, in_w, row_h), HitId::TrimIn));
                tx += in_w + gap;

                let pill_w = self.s(54);
                l.hits
                    .push((IRect::new(tx, ty, pill_w, row_h), HitId::TrimInJump));
                tx += pill_w + self.s(6);

                let out_w = self.s(58);
                l.hits
                    .push((IRect::new(tx, ty, out_w, row_h), HitId::TrimOut));
                tx += out_w + gap;

                l.hits
                    .push((IRect::new(tx, ty, pill_w, row_h), HitId::TrimOutJump));
                tx += pill_w + self.s(98); // leaves room for duration + gap

                // Optional group collapses on narrow windows so the primary
                // export button never overlaps the trim controls.
                let compact_trim = w < self.s(880);
                if !compact_trim {
                    let loop_w = self.s(44);
                    l.hits
                        .push((IRect::new(tx, ty, loop_w, row_h), HitId::TrimLoop));
                    tx += loop_w + gap;

                    let rst_w = self.s(48);
                    l.hits
                        .push((IRect::new(tx, ty, rst_w, row_h), HitId::TrimReset));
                    tx += rst_w + self.s(10);

                    let mode_w = self.s(120);
                    l.hits
                        .push((IRect::new(tx, ty, mode_w, row_h), HitId::TrimModeMenu));
                    tx += mode_w + self.s(6);

                    let sub_chk_w = self.s(90);
                    l.hits
                        .push((IRect::new(tx, ty, sub_chk_w, row_h), HitId::TrimSubCheck));
                }

                let exp_w = self.s(106);
                let exp_x = right_edge - exp_w;
                l.hits
                    .push((IRect::new(exp_x, ty, exp_w, row_h), HitId::TrimExport));

                if has_trim_status {
                    let sy = trim_top + self.s(6) + row_h + self.s(4);
                    let sh = self.s(20);
                    match self.trimmer.current_status() {
                        TrimStatus::Running { .. } => {
                            let sw = self.s(48);
                            l.hits.push((
                                IRect::new(right_edge - sw, sy, sw, sh),
                                HitId::TrimStop,
                            ));
                        }
                        TrimStatus::Done { .. } => {
                            let mut sx = right_edge;
                            let xw = self.s(22);
                            sx -= xw;
                            l.hits.push((IRect::new(sx, sy, xw, sh), HitId::TrimDismiss));
                            sx -= gap;
                            let fw = self.s(52);
                            sx -= fw;
                            l.hits
                                .push((IRect::new(sx, sy, fw, sh), HitId::TrimOpenFolder));
                            sx -= gap;
                            let pw = self.s(46);
                            sx -= pw;
                            l.hits.push((IRect::new(sx, sy, pw, sh), HitId::TrimPlayOut));
                        }
                        TrimStatus::Failed { .. } | TrimStatus::Cancelled => {
                            let xw = self.s(22);
                            l.hits.push((
                                IRect::new(right_edge - xw, sy, xw, sh),
                                HitId::TrimDismiss,
                            ));
                        }
                        TrimStatus::Finalizing | TrimStatus::Idle => {}
                    }
                }
            }
        }

        // Photos-style lower-left filmstrip toggle, pinned to the window corner
        // so it stays under the pointer while the drawer opens and closes.
        // Corner controls slide down together with the rest of the chrome.
        let corner_dy = ((1.0 - ca) * (self.s(32) + self.s(8)) as f32).round() as i32;
        if !self.library_view
            && show_chrome
            && self.playlist.len() > 1
            && (self.image.is_some() || loaded)
        {
            let tb_w = self.s(58);
            let tb_h = self.s(32);
            l.hits.push((
                IRect::new(self.s(20), h - self.s(8) - tb_h + corner_dy, tb_w, tb_h),
                HitId::FilmToggle,
            ));
        }
        // Fullscreen icon button pinned to the bottom-right corner.
        if show_chrome && !self.library_view {
            let fb_w = self.s(34);
            let fb_h = self.s(32);
            l.hits.push((
                IRect::new(
                    (w - self.s(20) - fb_w).max(0),
                    h - self.s(8) - fb_h + corner_dy,
                    fb_w,
                    fb_h,
                ),
                HitId::FsCorner,
            ));
        }

        // --- Bottom filmstrip geometry (computed even while closed so the
        // scrollbar / thumbnails are already laid out when the drawer opens) ---
        if has_film && !self.library_view {
            let fs = l.filmstrip;
            let tw = ((self.s(68) as f32) * 16.0 / 9.0).round() as i32;
            let th = self.s(68);
            let gap = self.s(4);
            let margin = self.s(8);
            let n = self.playlist.len() as i32;
            let content = margin * 2 + n * tw + (n - 1).max(0) * gap;
            let max_sc = (content - fs.w).max(0);
            let sc = self.film_scroll.clamp(0, max_sc);
            l.film_tw = tw;
            l.film_th = th;
            l.film_gap = gap;
            l.film_margin = margin;
            l.film_x0 = fs.x + margin - sc;
            l.film_y = fs.y + self.s(FILM_TOP_PAD);

            // Horizontal scrollbar row: [◀] ─────────thumb───────── [▶]
            // It sits above the Photos-style bottom toolbar row.
            let sbar_h = self.s(FILM_SBAR_H);
            let sbar = IRect::new(
                fs.x + self.s(8),
                fs.bottom()
                    - self.s(FILM_TOOLBAR_H)
                    - self.s(FILM_SBAR_GAP)
                    - sbar_h,
                (fs.w - self.s(16)).max(0),
                sbar_h,
            );
            let arrow_w = self.s(14);
            let track = IRect::new(
                sbar.x + arrow_w,
                sbar.y,
                (sbar.w - arrow_w * 2).max(0),
                sbar.h,
            );
            l.film_sbar = sbar;
            l.film_track = track;
            if max_sc > 0 && track.w > 0 && fs.w > 0 {
                let thumb_w = ((track.w as f64 * fs.w as f64 / content as f64).round() as i32)
                    .clamp(self.s(36).min(track.w), track.w);
                let travel = (track.w - thumb_w).max(0);
                let frac = sc as f32 / max_sc as f32;
                let tx = track.x + (travel as f32 * frac.clamp(0.0, 1.0)).round() as i32;
                l.film_thumb = IRect::new(tx, sbar.y, thumb_w, sbar.h);
            }

            // Items and scrollbar only become clickable once the drawer is
            // (almost) fully open; while it is rising clicks stay underneath.
            if self.film_reveal > 0.85 && film_h > 0 {
                for idx in 0..self.playlist.len() {
                    let ix = l.film_x0 + idx as i32 * (tw + gap);
                    if ix + tw < fs.x || ix > fs.right() {
                        continue;
                    }
                    l.hits
                        .push((IRect::new(ix, l.film_y, tw, th), HitId::FilmItem(idx)));
                }
                if max_sc > 0 {
                    l.hits.push((track, HitId::FilmScrollTrack));
                    if l.film_thumb.w > 0 {
                        l.hits.push((l.film_thumb, HitId::FilmScrollThumb));
                    }
                    l.hits.push((
                        IRect::new(sbar.x, sbar.y, arrow_w, sbar.h),
                        HitId::FilmScrollPrev,
                    ));
                    l.hits.push((
                        IRect::new(sbar.right() - arrow_w, sbar.y, arrow_w, sbar.h),
                        HitId::FilmScrollNext,
                    ));
                }
            }
        }

        if self.library_view {
            self.build_library_layout(&mut l, w, h, top_h);
        }
        self.layout = l;
        self.sync_nav_windows();
        let max_sc = self.film_max_scroll();
        self.film_scroll = self.film_scroll.clamp(0, max_sc);
        self.film_scroll_target = self.film_scroll_target.clamp(0, max_sc);
        self.film_scroll_f = self.film_scroll_f.clamp(0.0, max_sc as f32);

        // Only a real playlist change resets the drawer; hiding chrome in
        // fullscreen keeps the user's open/closed choice for when it returns.
        if self.playlist.len() <= 1 {
            self.film_open = false;
            self.film_reveal = 0.0;
        }
        let mut need_anim = false;
        if self.layout.nav_prev.is_none() && self.nav_target_left != 0.0 {
            self.nav_target_left = 0.0;
            need_anim = true;
        }
        if self.layout.nav_next.is_none() && self.nav_target_right != 0.0 {
            self.nav_target_right = 0.0;
            need_anim = true;
        }
        // Switching between video and image mode can change the chrome
        // target; make sure the slide animation is running whenever layout
        // and animation state disagree.
        if (self.chrome_anim - self.chrome_anim_target()).abs() > 0.0005 {
            need_anim = true;
        }
        if need_anim {
            self.ensure_anim_timer();
        }
    }

    // Double-buffered GDI dirty-rect painting (only allocates the dirty region — near-zero CPU!)
    fn paint(&mut self, hdc_screen: HDC, dirty: RECT) {
        let dx = dirty.left.max(0);
        let dy = dirty.top.max(0);
        let dw = (dirty.right.min(self.layout.win_w) - dx).max(0);
        let dh = (dirty.bottom.min(self.layout.win_h) - dy).max(0);
        if dw <= 0 || dh <= 0 {
            return;
        }

        self.maybe_schedule_filmstrip_thumbs();

        // Fullscreen tween in photo mode: the whole window changes every frame
        // and is redrawn in one go, so skip the intermediate 4K back buffer
        // (create + clear + BitBlt) and paint straight into the window DC.
        if self.fs_anim.is_some()
            && self.image.is_some()
            && dx == 0
            && dy == 0
            && dw == self.layout.win_w
            && dh == self.layout.win_h
        {
            self.paint_scene(hdc_screen, IRect::new(0, 0, dw, dh));
            return;
        }

        unsafe {
            let mem_dc = CreateCompatibleDC(hdc_screen);
            let bmp = CreateCompatibleBitmap(hdc_screen, dw, dh);
            let old_bmp = SelectObject(mem_dc, bmp);
            SetViewportOrgEx(mem_dc, -dx, -dy, std::ptr::null_mut());

            self.paint_scene(mem_dc, IRect::new(dx, dy, dw, dh));

            SetViewportOrgEx(mem_dc, 0, 0, std::ptr::null_mut());
            BitBlt(hdc_screen, dx, dy, dw, dh, mem_dc, 0, 0, SRCCOPY);
            SelectObject(mem_dc, old_bmp);
            DeleteObject(bmp);
            DeleteDC(mem_dc);
        }
    }

    fn paint_scene(&self, hdc: HDC, dirty: IRect) {
        let l = &self.layout;
        let st = self.state();

        let overlaps = |a: IRect, b: IRect| -> bool {
            a.w > 0 && a.h > 0 && a.x < b.right() && a.right() > b.x && a.y < b.bottom() && a.bottom() > b.y
        };

        // Soft Mica-like backdrop behind the floating cards / gaps.
        paint_backdrop(hdc, l.win_w, l.win_h, dirty);

        // Library view (Favorites + albums) replaces the media surface.
        if self.library_view {
            if l.top_bar.h > 0 && overlaps(l.top_bar, dirty) {
                self.paint_top_bar(hdc);
            }
            if overlaps(l.video_rect, dirty) {
                self.paint_library(hdc);
            }
            return;
        }

        // Only paint panels intersecting the dirty rect!
        if self.image.is_some() {
            if overlaps(l.video_rect, dirty) {
                self.paint_image(hdc);
            }
        } else if self.is_music_mode() {
            if overlaps(l.video_rect, dirty) {
                self.paint_music(hdc);
            }
        } else if !st.is_loaded && overlaps(l.video_rect, dirty) {
            fill_rect(hdc, l.video_rect, CS6_COMP_BG);
            if let Some(ref err) = self.init_error {
                let box_w = self.s(480).min(l.video_rect.w - 24);
                let box_h = self.s(90);
                let r = IRect::new(
                    l.video_rect.cx() - box_w / 2,
                    l.video_rect.cy() - box_h / 2,
                    box_w,
                    box_h,
                );
                fill_rect(hdc, r, rgb(44, 24, 24));
                stroke_rect(hdc, r, AE_RED);
                draw_text(
                    hdc,
                    IRect::new(r.x + 12, r.y + 8, r.w - 24, r.h - 16),
                    err,
                    self.fonts.mono,
                    CS6_TEXT_BRIGHT,
                    DT_CENTER | DT_VCENTER,
                );
            }
        } else if overlaps(l.video_rect, dirty) {
            fill_rect(hdc, l.video_rect, CS6_COMP_BG);
        }

        if l.top_bar.h > 0 && overlaps(l.top_bar, dirty) {
            self.paint_top_bar(hdc);
        }
        if l.right_dock.w > 0 && overlaps(l.right_dock, dirty) {
            self.paint_right_dock(hdc);
        }
        if l.filmstrip.h > 0 && overlaps(l.filmstrip, dirty) {
            self.paint_filmstrip(hdc);
        }
        if l.bottom_dock.h > 0 && overlaps(l.bottom_dock, dirty) {
            if self.image.is_some() {
                self.paint_image_toolbar(hdc);
            } else {
                self.paint_bottom_dock(hdc);
                if self.show_trim {
                    self.paint_trim_strip(hdc);
                }
            }
        }
        if let Some(tr) = l.rect_of(HitId::FilmToggle) {
            if overlaps(tr, dirty) {
                self.paint_film_toggle(hdc);
            }
        }
        if let Some(fr) = l.rect_of(HitId::FsCorner) {
            if overlaps(fr, dirty) {
                self.paint_fs_corner_button(hdc);
            }
        }

    }

    /// Music screen: a single square album cover centered on the backdrop,
    /// with the track title / artist line fading out together with the chrome.
    fn paint_music(&self, hdc: HDC) {
        let l = &self.layout;
        let area = l.video_rect;
        if area.w <= 0 || area.h <= 0 {
            return;
        }
        let st = self.state();
        let vis = self.chrome_anim.clamp(0.0, 1.0);
        let show_text = vis > 0.01;
        let full = area.w.min(area.h) as f32;
        // Slightly larger when the chrome is hidden (immersive square cover).
        // The text block keeps its height so the cover never jumps when the
        // controls auto-hide; only its opacity changes.
        let side_frac = 0.66 + 0.16 * (1.0 - vis);
        let max_side = self.s(560).max(self.s(140));
        let min_side = self.s(120).min(area.w.max(1)).min(area.h.max(1));
        let side = ((full * side_frac).round() as i32).clamp(min_side, max_side.max(min_side));
        let text_gap = self.s(18);
        let text_h = self.s(52);
        let block_h = side + text_gap + text_h;
        let top = area.y + (area.h - block_h) / 2;
        let cover = IRect::new(area.cx() - side / 2, top, side, side);
        let rad = self.s(18);

        // Soft drop shadow under the cover card.
        for i in (1..=6).rev() {
            let e = self.s(i);
            fill_round_rect_alpha(
                hdc,
                IRect::new(
                    cover.x - e / 2,
                    cover.y - e / 2 + self.s(5),
                    cover.w + e,
                    cover.h + e,
                ),
                rad + e / 2,
                rgb(0, 0, 0),
                0.040,
            );
        }

        if let Some((hbmp, bw, bh)) = self.cover_dib {
            draw_round_image(hdc, hbmp, bw, bh, cover, rad);
        } else {
            fill_round_rect(hdc, cover, rad, rgb(38, 38, 45));
            stroke_round_rect(hdc, cover, rad, rgb(74, 72, 84), 1);
            // Stylised music note placeholder.
            let col = blend_rgb(rgb(38, 38, 45), accent(), 0.70);
            let n = (side as f32 * 0.20).round() as i32;
            let ncx = cover.cx();
            let ncy = cover.cy();
            fill_circle(
                hdc,
                ncx - n * 20 / 100,
                ncy + n * 48 / 100,
                (n * 28 / 100).max(self.s(5)),
                col,
            );
            let stem_w = (n * 9 / 100).max(self.s(3));
            let stem_x = ncx + n * 3 / 100;
            let stem_y = ncy - n * 70 / 100;
            fill_rect(
                hdc,
                IRect::new(stem_x, stem_y, stem_w, n * 118 / 100),
                col,
            );
            let fx = stem_x + stem_w;
            let pts = [
                POINT { x: fx, y: stem_y },
                POINT { x: fx + n * 34 / 100, y: stem_y + n * 10 / 100 },
                POINT { x: fx + n * 28 / 100, y: stem_y + n * 36 / 100 },
                POINT { x: fx, y: stem_y + n * 22 / 100 },
            ];
            fill_poly(hdc, &pts, col, None);
        }

        if show_text {
            let base = rgb(19, 19, 25);
            let title = if !st.meta_title.is_empty() {
                st.meta_title.clone()
            } else if let Some(stem) = self
                .current_path()
                .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
            {
                if !stem.is_empty() {
                    stem
                } else {
                    st.title.clone()
                }
            } else {
                st.title.clone()
            };
            let mut parts = Vec::new();
            if !st.artist.is_empty() {
                parts.push(st.artist.clone());
            }
            if !st.album.is_empty() {
                parts.push(st.album.clone());
            }
            let sub = parts.join("  \u{2022}  ");
            let tr = IRect::new(
                area.x + self.s(24),
                cover.bottom() + text_gap,
                (area.w - self.s(48)).max(0),
                self.s(26),
            );
            draw_text(
                hdc,
                tr,
                &title,
                self.fonts.ui_bold,
                blend_rgb(base, CS6_TEXT_BRIGHT, vis),
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            if !sub.is_empty() {
                let sr = IRect::new(tr.x, tr.bottom() - self.s(2), tr.w, self.s(22));
                draw_text(
                    hdc,
                    sr,
                    &sub,
                    self.fonts.ui_small,
                    blend_rgb(base, CS6_TEXT_DIM, vis),
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
            }
        }
    }

    fn paint_top_bar(&self, hdc: HDC) {
        let l = &self.layout;
        // Full-height virtual bar; it slides upward while the chrome hides.
        let top_full = self.full_top_bar_h();
        let bar = IRect::new(
            l.top_bar.x,
            l.top_bar.bottom() - top_full,
            l.top_bar.w,
            top_full,
        );

        let panel = IRect::new(
            bar.x + self.s(8),
            bar.y + self.s(6),
            (bar.w - self.s(16)).max(0),
            (bar.h - self.s(12)).max(0),
        );
        self.draw_panel(hdc, panel, self.s(12));

        // Subtle flat menus (left)
        for (id, label) in [
            (HitId::MenuFile, "File"),
            (HitId::MenuVideo, "Video"),
            (HitId::MenuHelp, "Help"),
        ] {
            if let Some(r) = l.rect_of(id) {
                let hov = self.hover_id == id;
                if hov {
                    fill_round_rect_alpha(hdc, r, self.s(8), rgb(255, 255, 255), 0.08);
                }
                draw_text(
                    hdc,
                    r,
                    label,
                    self.fonts.ui,
                    if hov { CS6_TEXT_BRIGHT } else { CS6_TEXT },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
            }
        }

        // File name centered in the header (like Photos' title). In Library
        // view the page has its own heading, so don't repeat it here.
        let title = if self.library_view {
            String::new()
        } else {
            self.current_path()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "ViewItAll".to_string())
        };
        let left_bound = l
            .rect_of(HitId::MenuHelp)
            .map(|r| r.right() + self.s(16))
            .unwrap_or(bar.x + self.s(170));
        let right_bound = if l.top_right_bound > 0 {
            l.top_right_bound - self.s(16)
        } else {
            l.rect_of(HitId::ListBtn)
                .map(|r| r.x - self.s(16))
                .unwrap_or(bar.right() - self.s(160))
        };
        if !title.is_empty() && right_bound > left_bound + self.s(40) {
            let title_r = IRect::new(left_bound, bar.y, right_bound - left_bound, bar.h);
            draw_text(
                hdc,
                title_r,
                &title,
                self.fonts.ui_bold,
                CS6_TEXT,
                DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS | DT_SINGLELINE,
            );
        }

        // Hairline separators between the top-bar command groups.
        if let (Some(lib), Some(fav)) = (l.rect_of(HitId::LibraryBtn), l.rect_of(HitId::FavBtn)) {
            draw_cs6_vsep(hdc, (lib.right() + fav.x) / 2, fav.cy() - self.s(9), self.s(18));
        }
        if let (Some(more), Some(list)) = (l.rect_of(HitId::MoreBtn), l.rect_of(HitId::ListBtn)) {
            draw_cs6_vsep(hdc, (more.right() + list.x) / 2, list.cy() - self.s(9), self.s(18));
        }

        // Right-aligned buttons
        if let Some(r) = l.rect_of(HitId::UpdateBtn) {
            let (lbl, accent) = match self.updater.current_state() {
                UpdateState::UpdateAvailable(rel) => (format!("Update v{}", rel.version), AE_GREEN),
                UpdateState::Downloading {
                    downloaded, total, ..
                } => {
                    let pct = if total > 0 {
                        (downloaded as f64 / total as f64 * 100.0) as u32
                    } else {
                        0
                    };
                    (format!("Update {}%", pct), AE_GOLD)
                }
                UpdateState::ReadyToInstall { .. } => ("Install Update".to_string(), AE_GREEN),
                _ => (String::new(), AE_GREEN),
            };
            if !lbl.is_empty() {
                draw_cs6_button(
                    hdc,
                    r,
                    &lbl,
                    self.fonts.ui_small,
                    true,
                    self.hover_id == HitId::UpdateBtn,
                    true,
                    accent,
                );
            }
        }

        if let Some(r) = l.rect_of(HitId::ListBtn) {
            let lbl = if self.playlist.len() > 1 {
                format!("List ({})", self.playlist.len())
            } else {
                "List".to_string()
            };
            let active = self.show_right_dock && self.right_tab == RightTab::List;
            draw_cs6_button(
                hdc,
                r,
                &lbl,
                self.fonts.ui_small,
                active,
                self.hover_id == HitId::ListBtn,
                true,
                accent(),
            );
        }

        if let Some(r) = l.rect_of(HitId::InfoBtn) {
            let active = self.show_right_dock && self.right_tab == RightTab::Info;
            draw_cs6_button(
                hdc,
                r,
                "Info",
                self.fonts.ui_small,
                active,
                self.hover_id == HitId::InfoBtn,
                true,
                accent(),
            );
        }

        if let Some(r) = l.rect_of(HitId::LibraryBtn) {
            draw_cs6_button(
                hdc,
                r,
                "Library",
                self.fonts.ui_small,
                self.library_view,
                self.hover_id == HitId::LibraryBtn,
                true,
                accent(),
            );
        }

        let is_fav = self
            .media_action_path()
            .is_some_and(|p| crate::library::is_favorite(&p));
        if let Some(r) = l.rect_of(HitId::FavBtn) {
            let hov = self.hover_id == HitId::FavBtn;
            draw_cs6_button_bg(hdc, r, false, hov, true, AE_RED);
            let col = if is_fav {
                AE_RED
            } else if hov {
                CS6_TEXT_BRIGHT
            } else {
                CS6_TEXT
            };
            draw_heart_icon(hdc, r.cx(), r.cy(), self.s(16), col, is_fav);
        }
        if let Some(r) = l.rect_of(HitId::AlbumAddBtn) {
            let hov = self.hover_id == HitId::AlbumAddBtn;
            draw_cs6_button_bg(hdc, r, false, hov, true, accent());
            draw_plus_icon(
                hdc,
                r.cx(),
                r.cy(),
                self.s(16),
                if hov { CS6_TEXT_BRIGHT } else { CS6_TEXT },
            );
        }
        if let Some(r) = l.rect_of(HitId::CopyBtn) {
            let hov = self.hover_id == HitId::CopyBtn;
            draw_cs6_button_bg(hdc, r, false, hov, true, accent());
            draw_copy_icon(
                hdc,
                r.cx(),
                r.cy(),
                self.s(15),
                if hov { CS6_TEXT_BRIGHT } else { CS6_TEXT },
            );
        }
        if let Some(r) = l.rect_of(HitId::MoreBtn) {
            let hov = self.hover_id == HitId::MoreBtn;
            draw_cs6_button_bg(hdc, r, false, hov, true, accent());
            draw_dots_icon(
                hdc,
                r.cx(),
                r.cy(),
                self.s(16),
                if hov { CS6_TEXT_BRIGHT } else { CS6_TEXT },
            );
        }

    }

    fn paint_right_dock(&self, hdc: HDC) {
        let l = &self.layout;
        let rd = l.right_dock;
        self.draw_panel(hdc, rd, self.s(16));

        let tab_h = self.s(24);
        hline(
            hdc,
            rd.x + self.s(10),
            rd.right() - self.s(10),
            rd.y + tab_h,
            rgb(54, 54, 60),
        );

        for (id, title, active) in [
            (
                HitId::TabList,
                format!("List ({})", self.playlist.len()),
                self.right_tab == RightTab::List,
            ),
            (
                HitId::TabInfo,
                "Info".to_string(),
                self.right_tab == RightTab::Info,
            ),
        ] {
            if let Some(r) = l.rect_of(id) {
                let hov = self.hover_id == id;
                if active {
                    fill_round_rect_alpha(
                        hdc,
                        IRect::new(r.x, r.y + self.s(5), r.w, (r.h - self.s(5)).max(0)),
                        self.s(8),
                        rgb(255, 255, 255),
                        0.10,
                    );
                    fill_round_rect(
                        hdc,
                        IRect::new(
                            r.x + self.s(10),
                            r.bottom() - self.s(2),
                            (r.w - self.s(20)).max(0),
                            self.s(2),
                        ),
                        1,
                        accent(),
                    );
                } else if hov {
                    fill_round_rect_alpha(
                        hdc,
                        IRect::new(r.x, r.y + self.s(5), r.w, (r.h - self.s(5)).max(0)),
                        self.s(8),
                        rgb(255, 255, 255),
                        0.05,
                    );
                }
                draw_text(
                    hdc,
                    r,
                    &title,
                    self.fonts.ui_small,
                    if active {
                        CS6_TEXT_BRIGHT
                    } else if hov {
                        CS6_TEXT
                    } else {
                        CS6_TEXT_DIM
                    },
                    DT_CENTER | DT_VCENTER,
                );
            }
        }

        if let Some(r) = l.rect_of(HitId::CloseDock) {
            let hov = self.hover_id == HitId::CloseDock;
            if hov {
                fill_round_rect_alpha(
                    hdc,
                    IRect::new(r.x, r.y + self.s(2), r.w, (r.h - self.s(4)).max(0)),
                    self.s(6),
                    rgb(255, 255, 255),
                    0.08,
                );
            }
            draw_text(
                hdc,
                r,
                "x",
                self.fonts.ui_small,
                if hov { AE_RED } else { CS6_TEXT_DIM },
                DT_CENTER | DT_VCENTER,
            );
        }

        match self.right_tab {
            RightTab::List => {
                if let Some(r) = l.rect_of(HitId::ListAdd) {
                    draw_cs6_button(
                        hdc,
                        r,
                        "+ File",
                        self.fonts.ui_small,
                        false,
                        self.hover_id == HitId::ListAdd,
                        true,
                        accent(),
                    );
                }
                if let Some(r) = l.rect_of(HitId::ListClear) {
                    draw_cs6_button(
                        hdc,
                        r,
                        "Clear",
                        self.fonts.ui_small,
                        false,
                        self.hover_id == HitId::ListClear,
                        true,
                        AE_RED,
                    );
                }
                let area = l.list_area;
                fill_round_rect_alpha(hdc, area, self.s(10), rgb(0, 0, 0), 0.22);
                stroke_round_rect(hdc, area, self.s(10), rgb(54, 54, 60), 1);

                if self.playlist.is_empty() {
                    draw_text(
                        hdc,
                        area,
                        "Playlist is empty",
                        self.fonts.ui_small,
                        CS6_TEXT_DIM,
                        DT_CENTER | DT_VCENTER,
                    );
                } else {
                    let clip_saved = unsafe {
                        let s = SaveDC(hdc);
                        // IntersectClipRect uses logical coordinates, so it stays
                        // correct with the dirty-rect viewport offset (a device-
                        // coord SelectClipRgn made every row disappear on hover).
                        IntersectClipRect(
                            hdc,
                            area.x + 1,
                            area.y + 1,
                            area.right() - 1,
                            area.bottom() - 1,
                        );
                        s
                    };
                        let row_h = self.s(22);
                        let del_w = self.s(18);
                        for (idx, path) in self.playlist.iter().enumerate() {
                            let ry = area.y + (idx as i32) * row_h - self.list_scroll;
                            if ry + row_h <= area.y || ry >= area.bottom() {
                                continue;
                            }
                            let active = self.playlist_index == Some(idx);
                            let hov = self.hover_id == HitId::ListRow(idx);
                            let row_r = IRect::new(
                                area.x + self.s(4),
                                ry + self.s(1),
                                (area.w - self.s(8)).max(0),
                                (row_h - self.s(2)).max(1),
                            );
                            if active {
                                fill_round_rect_alpha(hdc, row_r, self.s(6), accent(), 0.20);
                            } else if hov {
                                fill_round_rect_alpha(hdc, row_r, self.s(6), rgb(255, 255, 255), 0.06);
                            }
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            let label = format!("{:>2}. {}", idx + 1, name);
                            draw_text(
                                hdc,
                                IRect::new(area.x + 6, ry, (area.w - 10 - del_w).max(0), row_h),
                                &label,
                                self.fonts.ui_small,
                                if active { CS6_TEXT_BRIGHT } else { CS6_TEXT },
                                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                            );
                            draw_text(
                                hdc,
                                IRect::new(area.right() - 1 - del_w, ry, del_w, row_h),
                                "x",
                                self.fonts.ui_small,
                                if self.hover_id == HitId::ListDel(idx) {
                                    AE_RED
                                } else {
                                    CS6_TEXT_DIM
                                },
                                DT_CENTER | DT_VCENTER,
                            );
                        }
                    if clip_saved != 0 {
                        unsafe {
                            RestoreDC(hdc, clip_saved);
                        }
                    }
                }
            }
            RightTab::Info => {
                let st = self.state();
                let info = &st.media_info;
                let rows = self.image_info_rows().unwrap_or_else(|| vec![
                    ("File", st.title.clone()),
                    ("Resolution", info.resolution_label()),
                    ("FPS", format!("{:.2}", info.fps)),
                    ("Video", short_codec_name(&info.video_codec)),
                    ("Bitrate", format_bitrate(info.overall_bitrate_bps(st.duration))),
                    ("HW Decode", info.hwdec_current.clone()),
                    (
                        "Audio",
                        format!("{} {}ch", short_codec_name(&info.audio_codec), info.audio_channels),
                    ),
                    ("Size", format_bytes(info.file_size.max(0) as u64)),
                    ("Engine", "libmpv D3D11".to_string()),
                    ("Version", format!("v{}", CURRENT_VERSION)),
                ]);
                let mut iy = rd.y + tab_h + self.s(10);
                let rh = self.s(19);
                let kw = self.s(74);
                for (k, v) in rows {
                    draw_text(
                        hdc,
                        IRect::new(rd.x + self.s(8), iy, kw, rh),
                        k,
                        self.fonts.ui_small,
                        CS6_TEXT_DIM,
                        DT_LEFT | DT_VCENTER,
                    );
                    let display = if v.is_empty() { "-" } else { &v };
                    draw_text(
                        hdc,
                        IRect::new(rd.x + self.s(8) + kw, iy, (rd.w - self.s(14) - kw).max(0), rh),
                        display,
                        self.fonts.mono,
                        CS6_TEXT,
                        DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                    );
                    iy += rh;
                }
            }
        }
    }

    fn paint_bottom_dock(&self, hdc: HDC) {
        let l = &self.layout;
        let st = self.state();
        let bd = l.bottom_dock;

        let panel = IRect::new(
            bd.x + self.s(10),
            bd.y + self.s(2),
            (bd.w - self.s(20)).max(0),
            (bd.h - self.s(4)).max(0),
        );
        self.draw_panel(hdc, panel, self.s(16));
        if self.show_trim && st.is_loaded {
            // Hairline warm accent outline: Trim mode is unmistakable without
            // shouting over the rest of the dock.
            stroke_round_rect(
                hdc,
                panel,
                self.s(16),
                blend_rgb(AE_GOLD, rgb(255, 255, 255), 0.10),
                1,
            );
        }

        // 1. Slim progress bar
        self.paint_timeline(hdc);

        // 2. Controls sit directly on the card, separated by a hairline.
        let pill = l.transport_pill;
        if pill.w > 0 && pill.h > 0 {
            fill_round_rect_alpha(
                hdc,
                IRect::new(
                    panel.x + self.s(18),
                    pill.y - self.s(4),
                    (panel.w - self.s(36)).max(0),
                    1,
                ),
                0,
                rgb(255, 255, 255),
                0.08,
            );
        }

        let loaded = st.is_loaded;
        let is_playing = loaded && !st.paused;

        // Round ±10 s seek buttons flanking Play/Pause
        for (id, forward) in [(HitId::SeekBack, false), (HitId::SeekFwd, true)] {
            if let Some(r) = l.rect_of(id) {
                let hov = self.hover_id == id && loaded;
                let rad = r.w / 2;
                let rim = if !loaded {
                    rgb(54, 54, 60)
                } else if hov {
                    blend_rgb(accent(), rgb(255, 255, 255), 0.25)
                } else {
                    rgb(86, 86, 94)
                };
                let inner = if !loaded {
                    rgb(38, 38, 44)
                } else if hov {
                    blend_rgb(rgb(54, 54, 60), accent(), 0.22)
                } else {
                    rgb(48, 48, 54)
                };
                fill_circle(hdc, r.cx(), r.cy(), rad, rim);
                fill_circle(hdc, r.cx(), r.cy(), (rad - self.s(1)).max(1), inner);
                let glyph_col = if !loaded {
                    CS6_TEXT_DISABLED
                } else if hov {
                    CS6_TEXT_BRIGHT
                } else {
                    CS6_TEXT
                };
                draw_seek10_icon(hdc, r.cx(), r.cy(), r.w, glyph_col, forward);
                let txt = IRect::new(r.x, r.y - self.s(1), r.w, r.h);
                draw_text(
                    hdc,
                    txt,
                    "10",
                    self.fonts.ui_small,
                    glyph_col,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
            }
        }

        // Music: previous / next track circles flanking Play/Pause
        for (id, icon) in [(HitId::Prev, VecIcon::Prev), (HitId::Next, VecIcon::Next)] {
            if let Some(r) = l.rect_of(id) {
                let hov = self.hover_id == id && loaded;
                let rad = r.w / 2;
                let rim = if !loaded {
                    rgb(54, 54, 60)
                } else if hov {
                    blend_rgb(accent(), rgb(255, 255, 255), 0.25)
                } else {
                    rgb(86, 86, 94)
                };
                let inner = if !loaded {
                    rgb(38, 38, 44)
                } else if hov {
                    blend_rgb(rgb(54, 54, 60), accent(), 0.22)
                } else {
                    rgb(48, 48, 54)
                };
                fill_circle(hdc, r.cx(), r.cy(), rad, rim);
                fill_circle(hdc, r.cx(), r.cy(), (rad - self.s(1)).max(1), inner);
                let glyph_col = if !loaded {
                    CS6_TEXT_DISABLED
                } else if hov {
                    CS6_TEXT_BRIGHT
                } else {
                    CS6_TEXT
                };
                draw_vec_icon(hdc, r.cx(), r.cy(), icon, glyph_col);
            }
        }

        // Big accent play/pause circle
        if let Some(r) = l.rect_of(HitId::PlayPause) {
            let hov = self.hover_id == HitId::PlayPause && loaded;
            let rad = r.w / 2;
            let fill = if !loaded {
                rgb(46, 46, 52)
            } else if hov {
                blend_rgb(accent(), rgb(255, 255, 255), 0.14)
            } else {
                accent()
            };
            fill_circle(hdc, r.cx(), r.cy(), rad, fill);
            let icon = if is_playing { VecIcon::Pause } else { VecIcon::Play };
            draw_vec_icon(
                hdc,
                r.cx() + if is_playing { 0 } else { self.s(1) },
                r.cy(),
                icon,
                if loaded { rgb(14, 15, 18) } else { CS6_TEXT_DISABLED },
            );
        }

        // Time "1:23 / 4:56"
        let tr = l.transport_time;
        if tr.w > 0 {
            let (cur, dur) = if loaded {
                let shown_pos = if matches!(self.drag_mode, DragMode::Playhead) {
                    self.x_to_time(self.mouse_pos.0)
                } else {
                    st.time_pos
                };
                (
                    format_time_compact(shown_pos),
                    format_time_compact(st.duration),
                )
            } else {
                ("0:00".to_string(), "0:00".to_string())
            };
            draw_text(
                hdc,
                tr,
                &format!("{} / {}", cur, dur),
                self.fonts.ui_small,
                if loaded { CS6_TEXT } else { CS6_TEXT_DIM },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
        }

        // Mute icon
        if let Some(r) = l.rect_of(HitId::Mute) {
            let hov = self.hover_id == HitId::Mute;
            if hov {
                fill_round_rect(hdc, r, self.s(8), CS6_RAISED_HOVER);
            }
            let icon = if st.muted || st.volume <= 0.1 {
                VecIcon::Muted
            } else {
                VecIcon::Speaker
            };
            let col = if st.muted {
                CS6_TEXT_DIM
            } else if hov {
                CS6_TEXT_BRIGHT
            } else {
                CS6_TEXT
            };
            draw_vec_icon(hdc, r.cx(), r.cy(), icon, col);
        }

        // Volume slider (slim rounded track)
        let vr = l.vol_track;
        if vr.w > 0 {
            let th = self.s(4);
            let track = IRect::new(vr.x + self.s(2), vr.cy() - th / 2, vr.w - self.s(4), th);
            fill_round_rect(hdc, track, th / 2, rgb(70, 70, 78));
            let vfrac = (st.volume / 200.0).clamp(0.0, 1.0);
            let fw = (track.w as f64 * vfrac).round() as i32;
            if fw > 0 {
                fill_round_rect(
                    hdc,
                    IRect::new(track.x, track.y, fw.max(th), track.h),
                    th / 2,
                    if st.muted { CS6_TEXT_DIM } else { accent() },
                );
            }
            // 100% reference mark (track spans 0-200%).
            fill_rect(
                hdc,
                IRect::new(track.x + track.w / 2 - 1, track.cy() - self.s(4), self.s(2), self.s(8)),
                rgb(150, 154, 164),
            );
            let knob_x = track.x + fw;
            fill_circle(
                hdc,
                knob_x,
                vr.cy(),
                self.s(5),
                if st.muted { CS6_TEXT_DIM } else { CS6_TEXT_BRIGHT },
            );
        }

        // Speed
        if let Some(r) = l.rect_of(HitId::SpeedMenu) {
            let active = (st.speed - 1.0).abs() > 0.01;
            let hov = self.hover_id == HitId::SpeedMenu;
            if hov {
                fill_round_rect(hdc, r, self.s(8), CS6_RAISED_HOVER);
            }
            draw_text(
                hdc,
                r,
                &format_speed(st.speed),
                self.fonts.ui_small,
                if active {
                    accent()
                } else if hov {
                    CS6_TEXT_BRIGHT
                } else {
                    CS6_TEXT
                },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }

        // Audio track selector (only when multiple tracks)
        if let Some(r) = l.rect_of(HitId::AudioMenu) {
            let hov = self.hover_id == HitId::AudioMenu;
            if hov {
                fill_round_rect(hdc, r, self.s(8), CS6_RAISED_HOVER);
            }
            draw_text(
                hdc,
                r,
                "Audio",
                self.fonts.ui_small,
                if hov { CS6_TEXT_BRIGHT } else { CS6_TEXT },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }

        // Subtitles / CC
        if let Some(r) = l.rect_of(HitId::SubMenu) {
            let sub_on = st
                .tracks
                .iter()
                .any(|t| t.track_type == "sub" && t.selected && st.sub_visible);
            let hov = self.hover_id == HitId::SubMenu;
            if hov {
                fill_round_rect(hdc, r, self.s(8), CS6_RAISED_HOVER);
            }
            let col = if sub_on {
                accent()
            } else if hov {
                CS6_TEXT_BRIGHT
            } else {
                CS6_TEXT
            };
            draw_text(
                hdc,
                r,
                "CC",
                self.fonts.ui_small,
                col,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }

        // Shuffle (music mode)
        if let Some(r) = l.rect_of(HitId::Shuffle) {
            let hov = self.hover_id == HitId::Shuffle && loaded;
            draw_cs6_button(
                hdc,
                r,
                "Shuffle",
                self.fonts.ui_small,
                self.shuffle,
                hov,
                loaded,
                accent(),
            );
        }

        // Stop (GIF / music mode)
        if let Some(r) = l.rect_of(HitId::StopPlayback) {
            let hov = self.hover_id == HitId::StopPlayback && loaded;
            draw_cs6_button(
                hdc,
                r,
                "Stop",
                self.fonts.ui_small,
                false,
                hov,
                loaded,
                AE_RED,
            );
        }

        // Trim
        if let Some(r) = l.rect_of(HitId::TrimToggle) {
            let hov = self.hover_id == HitId::TrimToggle;
            if self.show_trim {
                // Outlined gold chip: clearly "on" without competing with
                // the filled gold primary action (Save trim...).
                draw_cs6_button(
                    hdc,
                    r,
                    "Trim ON",
                    self.fonts.ui_bold,
                    true,
                    hov && loaded,
                    loaded,
                    AE_GOLD,
                );
            } else {
                draw_cs6_button(
                    hdc,
                    r,
                    "Trim",
                    self.fonts.ui_small,
                    false,
                    hov && loaded,
                    loaded,
                    AE_GOLD,
                );
            }
        }
    }

    fn paint_timeline(&self, hdc: HDC) {
        if self.is_gif_mode() {
            return;
        }
        let l = &self.layout;
        let st = self.state();

        let inner_w = (l.tl_inner_right - l.tl_inner_left).max(1) as f64;
        let track_y = l.track.cy();
        let th = self.s(4);

        let duration = st.duration;
        if !st.is_loaded || duration <= 0.0 {
            let empty = IRect::new(
                l.tl_inner_left,
                track_y - th / 2,
                (l.tl_inner_right - l.tl_inner_left).max(1),
                th,
            );
            fill_round_rect(hdc, empty, th / 2, rgb(60, 60, 68));
            return;
        }

        let time_to_x = |t: f64| -> i32 {
            l.tl_inner_left + ((t / duration).clamp(0.0, 1.0) * inner_w).round() as i32
        };

        // Trim range lane: bright gold range with chunky handles, only while trimming
        if self.show_trim {
            if let Some(wa) = l.workarea {
                let lane = IRect::new(
                    l.tl_inner_left,
                    wa.cy() - self.s(4),
                    (l.tl_inner_right - l.tl_inner_left).max(1),
                    self.s(8),
                );
                fill_round_rect(hdc, lane, self.s(4), rgb(66, 54, 38));
                stroke_round_rect(hdc, lane, self.s(4), rgb(122, 102, 64), 1);
                let ws = time_to_x(self.trim_start).max(lane.x);
                let we = time_to_x(self.trim_end)
                    .min(lane.right())
                    .max(ws + self.s(4));
                fill_round_rect(
                    hdc,
                    IRect::new(ws, lane.y + 1, (we - ws).max(self.s(4)), (lane.h - 2).max(2)),
                    self.s(3),
                    blend_rgb(AE_GOLD, rgb(255, 255, 255), 0.10),
                );
                fill_circle(hdc, ws, wa.cy(), self.s(6), AE_GOLD);
                fill_circle(hdc, ws, wa.cy(), self.s(3), rgb(24, 18, 8));
                fill_circle(hdc, we, wa.cy(), self.s(6), AE_GOLD);
                fill_circle(hdc, we, wa.cy(), self.s(3), rgb(24, 18, 8));
            }
        }

        // Base track
        let track = IRect::new(
            l.tl_inner_left,
            track_y - th / 2,
            (l.tl_inner_right - l.tl_inner_left).max(1),
            th,
        );
        // In Trim mode the playable span is only the selected range: the parts
        // outside [Trim In, Trim Out] are dimmed, and the blue progress starts
        // at Trim In instead of the beginning of the file.
        let trim_span = if self.show_trim {
            let ws = time_to_x(self.trim_start).clamp(l.tl_inner_left, l.tl_inner_right);
            let we = time_to_x(self.trim_end)
                .clamp(l.tl_inner_left, l.tl_inner_right)
                .max(ws + self.s(4));
            Some((ws, we))
        } else {
            None
        };
        let (prog_start, prog_end) = trim_span.unwrap_or((l.tl_inner_left, l.tl_inner_right));
        let in_track_col = rgb(100, 96, 108);
        let base_track_col = rgb(66, 66, 74);
        if let Some((ws, we)) = trim_span {
            // Dimmed base for the excluded ends, brighter running track inside.
            fill_round_rect(hdc, track, th / 2, rgb(38, 40, 44));
            fill_round_rect(
                hdc,
                IRect::new(ws, track.y, (we - ws).max(1), track.h),
                th / 2,
                in_track_col,
            );
            // Soft dark veil over the parts outside the trim selection.
            let veil = self.s(1);
            if ws > track.x + 1 {
                fill_round_rect_alpha(
                    hdc,
                    IRect::new(track.x, track.y - veil, ws - track.x, track.h + veil * 2),
                    self.s(4),
                    rgb(8, 8, 10),
                    0.42,
                );
            }
            if we < track.right() - 1 {
                fill_round_rect_alpha(
                    hdc,
                    IRect::new(we, track.y - veil, track.right() - we, track.h + veil * 2),
                    self.s(4),
                    rgb(8, 8, 10),
                    0.42,
                );
            }
        } else {
            fill_round_rect(hdc, track, th / 2, base_track_col);
        }

        // Played portion (follows the pointer immediately while scrubbing)
        let shown_pos = if matches!(self.drag_mode, DragMode::Playhead) {
            self.x_to_time(self.mouse_pos.0)
        } else {
            st.time_pos
        };
        let cti_x = time_to_x(shown_pos).clamp(l.tl_inner_left, l.tl_inner_right);
        let played_end = if self.show_trim {
            cti_x.clamp(prog_start, prog_end)
        } else {
            cti_x
        };
        let played_w = (played_end - prog_start).max(0);
        if played_w > 0 {
            let min_w = if self.show_trim { self.s(3) } else { th };
            fill_round_rect(
                hdc,
                IRect::new(prog_start, track.y, played_w.max(min_w), track.h),
                th / 2,
                accent(),
            );
        }

        // Knob
        let active = self.hover_id == HitId::Timeline
            || matches!(
                self.drag_mode,
                DragMode::Playhead
                    | DragMode::WorkAreaStart
                    | DragMode::WorkAreaEnd
                    | DragMode::WorkAreaSlide { .. }
            );
        if active {
            fill_circle(hdc, cti_x, track_y, self.s(7), accent());
            fill_circle(hdc, cti_x, track_y, self.s(4), CS6_TEXT_BRIGHT);
        } else {
            fill_circle(hdc, cti_x, track_y, self.s(6), CS6_TEXT_BRIGHT);
        }

        // Hover timestamp chip
        if active {
            let mx = self.mouse_pos.0.clamp(l.tl_inner_left, l.tl_inner_right);
            let frac = ((mx - l.tl_inner_left) as f64 / inner_w).clamp(0.0, 1.0);
            let tip = if self.show_trim {
                format_time_short_ms(frac * duration)
            } else {
                format_time_compact(frac * duration)
            };
            let tw = measure_text_width(hdc, &tip, self.fonts.ui_small) + self.s(14);
            let thh = self.s(18);
            let px = (mx - tw / 2).clamp(
                l.ruler.x + self.s(2),
                (l.ruler.right() - tw - self.s(2)).max(l.ruler.x + self.s(2)),
            );
            let pr = IRect::new(px, l.ruler.y + self.s(1), tw, thh);
            fill_round_rect(hdc, pr, thh / 2, rgb(34, 35, 38));
            stroke_round_rect(hdc, pr, thh / 2, accent(), 1);
            draw_text(
                hdc,
                pr,
                &tip,
                self.fonts.ui_small,
                CS6_TEXT_BRIGHT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
    }

    fn paint_trim_strip(&self, hdc: HDC) {
        let l = &self.layout;
        let st = self.state();
        let pad_x = self.s(10);
        let has_status = !matches!(self.trimmer.current_status(), TrimStatus::Idle);
        let strip_h = if has_status { self.s(64) } else { self.s(40) };
        let strip_y = l.bottom_dock.y + self.s(98);
        let strip = IRect::new(l.bottom_dock.x + pad_x, strip_y, (l.win_w - pad_x * 2).max(40), strip_h);

        // Quiet warm-tinted glass card so Trim controls stand out from the dock
        // without breaking the flat translucent Windows 11 look.
        fill_round_rect_alpha(hdc, strip, self.s(12), AE_GOLD, 0.07);
        stroke_round_rect(
            hdc,
            strip,
            self.s(12),
            blend_rgb(rgb(64, 60, 56), AE_GOLD, 0.42),
            1,
        );

        let draw_key_btn = |r: IRect, label: &str, key: &str, hovered: bool| {
            draw_cs6_button_bg(hdc, r, true, hovered, true, AE_GOLD);
            let lw = measure_text_width(hdc, label, self.fonts.ui_small);
            let kw = self.s(16);
            let gap = self.s(5);
            let total = lw + gap + kw;
            let x = r.x + (r.w - total) / 2;
            draw_text(
                hdc,
                IRect::new(x, r.y, lw, r.h),
                label,
                self.fonts.ui_small,
                AE_GOLD,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
            let kr = IRect::new(x + lw + gap, r.cy() - kw / 2, kw, kw);
            fill_round_rect_alpha(hdc, kr, self.s(4), rgb(0, 0, 0), 0.35);
            stroke_round_rect(hdc, kr, self.s(4), rgb(110, 92, 60), 1);
            draw_text(
                hdc,
                kr,
                key,
                self.fonts.mono_small,
                rgb(214, 188, 132),
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        };
        if let Some(r) = l.rect_of(HitId::TrimIn) {
            draw_key_btn(r, "In", "I", self.hover_id == HitId::TrimIn);
        }
        if let Some(r) = l.rect_of(HitId::TrimInJump) {
            fill_round_rect_alpha(hdc, r, self.s(8), rgb(0, 0, 0), 0.28);
            stroke_round_rect(
                hdc,
                r,
                self.s(8),
                if self.hover_id == HitId::TrimInJump {
                    AE_GOLD
                } else {
                    rgb(92, 80, 62)
                },
                1,
            );
            draw_text(
                hdc,
                r,
                &format_time_short_ms(self.trim_start),
                self.fonts.mono,
                AE_GOLD,
                DT_CENTER | DT_VCENTER,
            );
        }
        if let Some(r) = l.rect_of(HitId::TrimOut) {
            draw_key_btn(r, "Out", "O", self.hover_id == HitId::TrimOut);
        }
        if let Some(r) = l.rect_of(HitId::TrimOutJump) {
            fill_round_rect_alpha(hdc, r, self.s(8), rgb(0, 0, 0), 0.28);
            stroke_round_rect(
                hdc,
                r,
                self.s(8),
                if self.hover_id == HitId::TrimOutJump {
                    AE_GOLD
                } else {
                    rgb(92, 80, 62)
                },
                1,
            );
            draw_text(
                hdc,
                r,
                &format_time_short_ms(self.trim_end),
                self.fonts.mono,
                AE_GOLD,
                DT_CENTER | DT_VCENTER,
            );

            let clip_dur = (self.trim_end - self.trim_start).max(0.0);
            draw_text(
                hdc,
                IRect::new(r.right() + self.s(6), r.y, self.s(92), r.h),
                &format!("Dur {}", format_time_short_ms(clip_dur)),
                self.fonts.ui_small,
                rgb(198, 180, 152),
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
        }

        if let Some(r) = l.rect_of(HitId::TrimLoop) {
            draw_cs6_button(
                hdc,
                r,
                "Loop",
                self.fonts.ui_small,
                self.trim_loop_preview,
                self.hover_id == HitId::TrimLoop,
                true,
                AE_GOLD,
            );
        }
        if let Some(r) = l.rect_of(HitId::TrimReset) {
            draw_cs6_button(
                hdc,
                r,
                "Reset",
                self.fonts.ui_small,
                false,
                self.hover_id == HitId::TrimReset,
                true,
                AE_GOLD,
            );
        }
        if let Some(r) = l.rect_of(HitId::TrimModeMenu) {
            let lbl = match self.trim_mode {
                TrimMode::LosslessCopy => "Lossless copy",
                TrimMode::FrameAccurateMatchBitrate => "Frame accurate",
            };
            let hov = self.hover_id == HitId::TrimModeMenu;
            draw_cs6_button_bg(hdc, r, false, hov, true, AE_GOLD);
            draw_text(
                hdc,
                IRect::new(r.x + self.s(8), r.y, (r.w - self.s(26)).max(0), r.h),
                lbl,
                self.fonts.ui_small,
                if hov { CS6_TEXT_BRIGHT } else { CS6_TEXT },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
            draw_chevron_down(
                hdc,
                r.right() - self.s(14),
                r.cy(),
                self.s(8),
                if hov { CS6_TEXT_BRIGHT } else { CS6_TEXT_DIM },
            );
        }
        if let Some(r) = l.rect_of(HitId::TrimSubCheck) {
            let hov = self.hover_id == HitId::TrimSubCheck;
            draw_cs6_button_bg(hdc, r, false, hov, true, AE_GOLD);
            let box_s = self.s(14);
            let bx = r.x + self.s(8);
            let by = r.cy() - box_s / 2;
            let br = IRect::new(bx, by, box_s, box_s);
            if self.trim_include_subs {
                fill_round_rect(hdc, br, self.s(3), AE_GOLD);
                let c = rgb(24, 19, 10);
                let p = |u: f32, v: f32| POINT {
                    x: bx + (u * box_s as f32).round() as i32,
                    y: by + (v * box_s as f32).round() as i32,
                };
                let pts = [
                    p(0.18, 0.52),
                    p(0.42, 0.76),
                    p(0.84, 0.26),
                    p(0.70, 0.14),
                    p(0.42, 0.50),
                    p(0.30, 0.39),
                ];
                fill_poly(hdc, &pts, c, None);
            } else {
                stroke_round_rect(
                    hdc,
                    br,
                    self.s(3),
                    if hov { CS6_TEXT } else { CS6_TEXT_DIM },
                    1,
                );
            }
            let tx = bx + box_s + self.s(7);
            draw_text(
                hdc,
                IRect::new(tx, r.y, (r.right() - tx - self.s(4)).max(0), r.h),
                "Subtitles",
                self.fonts.ui_small,
                if self.trim_include_subs {
                    CS6_TEXT_BRIGHT
                } else {
                    CS6_TEXT
                },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
        }
        if let Some(r) = l.rect_of(HitId::TrimExport) {
            let can = !self.trimmer.is_running()
                && self.trimmer.ffmpeg_path.is_some()
                && st.source_path.is_some()
                && self.trim_end > self.trim_start + 0.05;
            draw_cs6_accent_button(
                hdc,
                r,
                "Save trim…",
                self.fonts.ui_bold,
                AE_GOLD,
                rgb(18, 14, 8),
                self.hover_id == HitId::TrimExport,
                can,
            );
        }

        // Status row (running / done / failed)
        if has_status {
            let sy = strip.y + self.s(38);
            let sh = self.s(20);
            let sx = strip.x + self.s(6);
            match self.trimmer.current_status() {
                TrimStatus::Running {
                    progress,
                    speed,
                    elapsed_secs,
                } => {
                    let bar_w = (strip.w - self.s(66)).max(40);
                    let br = IRect::new(sx, sy, bar_w, sh);
                    fill_round_rect_alpha(hdc, br, self.s(6), rgb(0, 0, 0), 0.28);
                    stroke_round_rect(hdc, br, self.s(6), rgb(92, 80, 62), 1);
                    let fw = ((bar_w - 2) as f32 * progress.clamp(0.0, 1.0)).round() as i32;
                    if fw > 0 {
                        fill_round_rect(
                            hdc,
                            IRect::new(br.x + 1, br.y + 1, fw.max(self.s(4)), br.h - 2),
                            self.s(5),
                            AE_GOLD,
                        );
                    }
                    let txt = if speed.is_empty() {
                        format!("{:.0}% ({:.1}s)", progress * 100.0, elapsed_secs)
                    } else {
                        format!("{:.0}% · {} · {:.1}s", progress * 100.0, speed, elapsed_secs)
                    };
                    draw_text(
                        hdc,
                        br,
                        &txt,
                        self.fonts.mono,
                        CS6_TEXT_BRIGHT,
                        DT_CENTER | DT_VCENTER,
                    );
                    if let Some(r) = l.rect_of(HitId::TrimStop) {
                        draw_cs6_button(
                            hdc,
                            r,
                            "Stop",
                            self.fonts.ui_small,
                            false,
                            self.hover_id == HitId::TrimStop,
                            true,
                            AE_RED,
                        );
                    }
                }
                TrimStatus::Done {
                    elapsed_secs,
                    output_size_bytes,
                    probe,
                    ..
                } => {
                    let mut msg = format!(
                        "Done ({:.1}s) · {}",
                        elapsed_secs,
                        format_bytes(output_size_bytes)
                    );
                    if let Some(p) = probe {
                        if p.width > 0 && p.height > 0 {
                            msg.push_str(&format!(" · {}x{}", p.width, p.height));
                        }
                        let bps = if p.video_bitrate_bps > 0 {
                            p.video_bitrate_bps as f64
                        } else {
                            p.overall_bitrate_bps as f64
                        };
                        if bps > 10_000.0 {
                            msg.push_str(&format!(" · {}", format_bitrate(bps)));
                        }
                    }
                    draw_text(
                        hdc,
                        IRect::new(sx, sy, (strip.w - self.s(146)).max(0), sh),
                        &msg,
                        self.fonts.mono,
                        AE_GREEN,
                        DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                    );
                    if let Some(r) = l.rect_of(HitId::TrimPlayOut) {
                        draw_cs6_button(
                            hdc,
                            r,
                            "Play",
                            self.fonts.ui_small,
                            false,
                            self.hover_id == HitId::TrimPlayOut,
                            true,
                            accent(),
                        );
                    }
                    if let Some(r) = l.rect_of(HitId::TrimOpenFolder) {
                        draw_cs6_button(
                            hdc,
                            r,
                            "Folder",
                            self.fonts.ui_small,
                            false,
                            self.hover_id == HitId::TrimOpenFolder,
                            true,
                            accent(),
                        );
                    }
                    if let Some(r) = l.rect_of(HitId::TrimDismiss) {
                        draw_cs6_button(
                            hdc,
                            r,
                            "×",
                            self.fonts.ui_small,
                            false,
                            self.hover_id == HitId::TrimDismiss,
                            true,
                            AE_RED,
                        );
                    }
                }
                TrimStatus::Failed { error } => {
                    draw_text(
                        hdc,
                        IRect::new(sx, sy, (strip.w - self.s(40)).max(0), sh),
                        &format!("Failed: {}", error),
                        self.fonts.ui_small,
                        AE_RED,
                        DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                    );
                    if let Some(r) = l.rect_of(HitId::TrimDismiss) {
                        draw_cs6_button(
                            hdc,
                            r,
                            "×",
                            self.fonts.ui_small,
                            false,
                            self.hover_id == HitId::TrimDismiss,
                            true,
                            AE_RED,
                        );
                    }
                }
                TrimStatus::Cancelled => {
                    draw_text(
                        hdc,
                        IRect::new(sx, sy, self.s(180), sh),
                        "Trim cancelled.",
                        self.fonts.ui_small,
                        CS6_TEXT_DIM,
                        DT_LEFT | DT_VCENTER,
                    );
                    if let Some(r) = l.rect_of(HitId::TrimDismiss) {
                        draw_cs6_button(
                            hdc,
                            r,
                            "×",
                            self.fonts.ui_small,
                            false,
                            self.hover_id == HitId::TrimDismiss,
                            true,
                            accent(),
                        );
                    }
                }
                TrimStatus::Finalizing => {
                    draw_text(
                        hdc,
                        IRect::new(sx, sy, (strip.w - self.s(24)).max(0), sh),
                        "Replacing original video...",
                        self.fonts.ui_small,
                        AE_GOLD,
                        DT_LEFT | DT_VCENTER,
                    );
                }
                TrimStatus::Idle => {}
            }
        }
    }

    // ========================================================================
    // Native Win32 Popup Menus (Zero Airspace Conflict Over D3D11 Video!)
    // ========================================================================
    fn show_popup_menu(&self, anchor: HitId, items: &[(u32, &str, bool, bool)]) -> u32 {
        unsafe {
            let hmenu = CreatePopupMenu();
            for &(id, text, enabled, checked) in items {
                if id == 0 {
                    AppendMenuW(hmenu, MF_SEPARATOR, 0, std::ptr::null());
                } else {
                    let mut flags = MF_STRING;
                    if !enabled {
                        flags |= MF_GRAYED;
                    }
                    if checked {
                        flags |= MF_CHECKED;
                    }
                    let wide = to_wide(text);
                    AppendMenuW(hmenu, flags, id as usize, wide.as_ptr());
                }
            }
            let r = self
                .layout
                .rect_of(anchor)
                .unwrap_or(IRect::new(self.mouse_pos.0, self.mouse_pos.1, 1, 1));
            // Bottom-dock menus (Speed / Audio / Subtitles / Trim mode) open
            // fully ABOVE their button, centred over it, so the button stays
            // visible and is never covered by the popup.
            let open_above = matches!(
                anchor,
                HitId::SpeedMenu | HitId::AudioMenu | HitId::SubMenu | HitId::TrimModeMenu
            );
            let (mut pt, flags) = if open_above {
                (
                    POINT {
                        x: r.cx(),
                        y: r.y - self.s(4),
                    },
                    TPM_RETURNCMD | TPM_NONOTIFY | TPM_CENTERALIGN | TPM_BOTTOMALIGN,
                )
            } else {
                (
                    POINT {
                        x: r.x,
                        y: r.bottom(),
                    },
                    TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN,
                )
            };
            ClientToScreen(self.hwnd, &mut pt);
            let cmd = TrackPopupMenuEx(hmenu, flags, pt.x, pt.y, self.hwnd, std::ptr::null());
            DestroyMenu(hmenu);
            cmd as u32
        }
    }

    fn open_file_menu(&mut self) {
        let loaded = self.state().is_loaded;
        let is_image = self.image.is_some();
        let path = self.current_path();
        let has_path = path.is_some();
        let has_source = self.state().source_path.is_some();
        let cmd = self.show_popup_menu(
            HitId::MenuFile,
            &[
                (1, "Open file…\tCtrl+O", true, false),
                (2, "Open URL…\tCtrl+U", true, false),
                (0, "", true, false),
                (8, "Save image…\tCtrl+S", is_image, false),
                (3, "Load subtitle…", loaded, false),
                (4, "Save trim…\tCtrl+E", loaded && has_source, false),
                (5, "Snapshot PNG\tShift+S", loaded, false),
                (0, "", true, false),
                (6, "Open file location", has_path, false),
                (0, "", true, false),
                (9, "Settings…\tCtrl+,", true, false),
                (7, "Exit\tCtrl+Q", true, false),
            ],
        );
        match cmd {
            1 => self.open_file_dialog(),
            2 => self.prompt_url_dialog(),
            3 => self.open_subtitle_dialog(),
            4 => self.trigger_trim_export(),
            5 => self.take_screenshot(),
            6 => {
                if let Some(p) = path.as_deref() {
                    reveal_in_explorer(p);
                }
            }
            7 => unsafe {
                PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
            },
            8 => self.save_image(),
            9 => self.open_settings_dialog(),
            _ => {}
        }
    }

    fn open_settings_dialog(&mut self) {
        self.show_os_cursor();
        show_settings_modal(self.hwnd, self.hinstance);
        self.apply_prefs_from_settings();
    }

    /// Re-read preferences after the Settings dialog closed and apply the
    /// ones that live on the main window (appearance globals are already set).
    fn apply_prefs_from_settings(&mut self) {
        let prefs = crate::settings::Prefs::load();
        crate::gdi::apply_appearance(&prefs);
        if self.always_on_top != prefs.always_on_top {
            self.always_on_top = prefs.always_on_top;
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    if self.always_on_top {
                        HWND_TOPMOST
                    } else {
                        HWND_NOTOPMOST
                    },
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
        self.autohide_in_window = prefs.autohide_controls;
        if self.loop_video != prefs.loop_video {
            self.loop_video = prefs.loop_video;
        }
        if self.shuffle != prefs.shuffle {
            self.shuffle = prefs.shuffle;
            self.reset_shuffle_queue();
        }
        self.auto_advance = prefs.autoplay_next;
        self.sync_loop();
        self.library_tiles = prefs.library_tiles;
        self.chrome_visible = true;
        self.recompute_layout();
        self.update_video_hwnd_bounds();
        self.sync_timer();
        self.invalidate_all();
    }

    /// The video repeats unless the Trim panel is in charge of playback.
    /// GIFs always loop; music never loops at the mpv level so the player can
    /// fade out and advance to the next track in the playlist.
    fn sync_loop(&mut self) {
        let music = self.is_music_mode();
        let gif = self.is_gif_mode();
        let on = !music && (self.loop_video || gif) && !self.show_trim && !self.trim_loop_preview;
        if let Some(p) = self.player.as_mut() {
            p.set_loop(on);
        }
    }

    fn toggle_loop_video(&mut self) {
        if self.is_gif_mode() {
            self.show_toast("GIFs always loop");
            return;
        }
        self.loop_video = !self.loop_video;
        crate::settings::set_loop_video(self.loop_video);
        self.sync_loop();
        // A video that already stopped on its last frame starts over right away
        let is_music = self.is_music_mode();
        let is_gif = self.is_gif_mode();
        if let Some(p) = self.player.as_mut() {
            if self.loop_video && !self.show_trim && !is_music && !is_gif && p.state.eof_reached {
                p.seek_absolute(0.0);
                p.set_pause(false);
            }
        }
        let toast = if self.is_music_mode() {
            if self.loop_video {
                "Wrap playlist on"
            } else {
                "Wrap playlist off"
            }
        } else if self.loop_video {
            "Loop on"
        } else {
            "Loop off"
        };
        self.show_toast(toast);
    }

    fn open_video_menu(&mut self) {
        let loaded = self.state().is_loaded;
        let rot_lbl = format!("Rotate 90° ({}°)\tR", self.state().video_rotate);
        let hw_on = self.state().hwdec_enabled;
        let thumbs_on = is_explorer_video_thumbnails_enabled();
        let has_thumb_dll = find_thumb_provider_dll().is_some();
        let cmd = self.show_popup_menu(
            HitId::MenuVideo,
            &[
                (6, "Loop Video\tL", true, self.loop_video),
                (1, &rot_lbl, loaded, false),
                (2, "Hardware Decode (D3D11VA)", loaded, hw_on),
                (0, "", true, false),
                (3, "Auto-Hide Panels During Playback", true, self.autohide_in_window),
                (4, "Always on Top\tCtrl+T", true, self.always_on_top),
                (0, "", true, false),
                (7, "Explorer Video Thumbnails (MOV, MKV...)", has_thumb_dll || thumbs_on, thumbs_on),
                (5, "Set as Default Player...", true, false),
            ],
        );
        match cmd {
            1 => {
                if let Some(p) = self.player.as_mut() {
                    p.rotate_video_cw();
                }
            }
            2 => {
                if let Some(p) = self.player.as_mut() {
                    p.toggle_hwdec();
                }
            }
            3 => {
                self.autohide_in_window = !self.autohide_in_window;
                crate::settings::modify(|p| p.autohide_controls = self.autohide_in_window);
                self.chrome_visible = true;
                self.sync_timer();
                self.ensure_anim_timer();
            }
            4 => self.toggle_always_on_top(),
            5 => self.open_default_apps_settings(),
            6 => self.toggle_loop_video(),
            7 => self.toggle_explorer_video_thumbnails(),
            _ => {}
        }
    }

    fn toggle_explorer_video_thumbnails(&mut self) {
        if is_explorer_video_thumbnails_enabled() {
            unregister_user_video_thumbnails();
            self.show_toast("Explorer video thumbnails disabled");
        } else if let Some(dll_path) = find_thumb_provider_dll() {
            if register_user_video_thumbnails(&dll_path) {
                self.show_toast("Explorer thumbnails enabled (MOV, MKV, WebM...)");
            } else {
                self.show_toast("Failed to register thumbnail provider");
            }
        } else {
            self.show_toast("viewitall_thumb.dll not found next to viewitall.exe");
        }
    }

    fn open_default_apps_settings(&mut self) {
        let Ok(exe) = std::env::current_exe() else {
            let _ = shell_open_uri(self.hwnd, "ms-settings:defaultapps");
            return;
        };
        let uri = if is_machine_default_app_registered(&exe) {
            "ms-settings:defaultapps?registeredAppMachine=ViewItAll"
        } else {
            let _ = register_user_default_app(&exe);
            "ms-settings:defaultapps?registeredAppUser=ViewItAll"
        };
        if !shell_open_uri(self.hwnd, uri) {
            let _ = shell_open_uri(self.hwnd, "ms-settings:defaultapps");
        }
        self.show_toast("Choose ViewItAll in Windows Default Apps");
    }

    fn open_help_menu(&mut self) {
        let upd_lbl = format!("Check GitHub for Updates (v{})", CURRENT_VERSION);
        let cmd = self.show_popup_menu(
            HitId::MenuHelp,
            &[
                (1, "Keyboard Shortcuts", true, false),
                (0, "", true, false),
                (2, &upd_lbl, !self.updater.is_busy(), false),
                (3, "Open GitHub (Sogo165/ViewItAll)", true, false),
            ],
        );
        match cmd {
            1 => {
                let text = "Space: Play / Pause\nF / F11: Fullscreen (Esc leaves)\nLeft / Right: Prev / Next photo or video   Right Ctrl + Left / Right: Seek 10s\nShift+Left / Right: 3s   Alt: 10s   Ctrl: 60s   Ctrl+Alt: 5 min seek\n(seek buttons ±10s sit beside Play/Pause)\n, / . or PgUp / PgDn or E: Prev / Next Frame (Shift+E = previous)\nN / P: Next / Previous video\nCtrl+L: Playlist   Tab: Info\nT: Trim panel   I / O: Set Trim In / Out   L: Loop (Trim: In-Out range)\nCtrl+E: Save Trim\nUp / Down or Ctrl+Up / Ctrl+Down: Volume (M = Mute)\nMouse wheel: Volume   Ctrl + wheel: Subtitle size\n+ / - or ] / [: Speed up / down   = or Backspace: Normal speed\nV: Cycle subtitle track   Alt+V: Reverse   Shift+V or S: Subtitles on/off\nB: Cycle audio track (Shift/Alt = reverse)\nG / H: Subtitle delay -/+ 0.05s (Z / X also work)\nJ / K: Audio delay -/+ 0.05s\nCtrl++ / Ctrl+-: Bigger / smaller subtitles   Ctrl+0: Reset size\nAlt+Up / Alt+Down: Subtitles higher / lower\nCtrl+Shift+K: Reset audio & subtitle delay\nF12 or Shift+S: PNG Snapshot   R: Rotate 90 deg   H/V: Flip (auto-saved)\nTop bar: Library / heart / + album / Copy / ... (Set as Desktop Background)\nCtrl+C: Copy photo to clipboard (video: file path)\nCtrl+O / Ctrl+U / Ctrl+T / Ctrl+Q: Open file / URL / Always on Top / Quit\nCtrl+, : Settings (accent color, panel opacity, backdrop, library layout, ...)\nMedia keys: Play/Pause, Stop, Next, Prev (while media is loaded)\nMusic: album cover (embedded or online), Shuffle, auto-advance to next track\nGIFs loop automatically; Stop button pauses at the start\n\nImages: Left / Right = previous / next, C = crop (Enter = apply),\nR = rotate, H / V = flip, 0 / 1 = fit / 100%, Ctrl+Z = undo, Ctrl+S = save";
                let wt = to_wide(text);
                let wc = to_wide("Keyboard Shortcuts — ViewItAll");
                unsafe {
                    MessageBoxW(self.hwnd, wt.as_ptr(), wc.as_ptr(), MB_OK | MB_ICONINFORMATION);
                }
            }
            2 => self.trigger_manual_update_check(),
            3 => open_url_in_browser(&releases_page_url()),
            _ => {}
        }
    }

    fn open_speed_menu(&mut self) {
        let cur = self.state().speed;
        let speeds = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0];
        let labels: Vec<String> = speeds.iter().map(|s| format_speed(*s)).collect();
        let items: Vec<(u32, &str, bool, bool)> = speeds
            .iter()
            .enumerate()
            .map(|(i, &s)| ((i + 1) as u32, labels[i].as_str(), true, (cur - s).abs() < 0.01))
            .collect();
        let cmd = self.show_popup_menu(HitId::SpeedMenu, &items);
        if cmd >= 1 && (cmd as usize) <= speeds.len() {
            let sp = speeds[(cmd - 1) as usize];
            if let Some(p) = self.player.as_mut() {
                p.set_speed(sp);
            }
            self.invalidate_rect(self.layout.bottom_dock);
        }
    }

    fn open_audio_menu(&mut self) {
        let tracks: Vec<_> = self
            .state()
            .tracks
            .iter()
            .filter(|t| t.track_type == "audio")
            .cloned()
            .collect();
        let labels: Vec<String> = tracks.iter().map(|t| t.display_label()).collect();
        let mut items: Vec<(u32, &str, bool, bool)> = vec![(
            1,
            "Off",
            true,
            tracks.iter().all(|t| !t.selected),
        )];
        for (i, t) in tracks.iter().enumerate() {
            items.push(((i + 2) as u32, labels[i].as_str(), true, t.selected));
        }
        let cmd = self.show_popup_menu(HitId::AudioMenu, &items);
        if cmd == 1 {
            if let Some(p) = self.player.as_mut() {
                p.set_audio_track(None);
            }
        } else if cmd >= 2 && ((cmd - 2) as usize) < tracks.len() {
            let id = tracks[(cmd - 2) as usize].id;
            if let Some(p) = self.player.as_mut() {
                p.set_audio_track(Some(id));
            }
        }
    }

    fn open_sub_menu(&mut self) {
        let tracks: Vec<_> = self
            .state()
            .tracks
            .iter()
            .filter(|t| t.track_type == "sub")
            .cloned()
            .collect();
        let sub_vis = self.state().sub_visible;
        let delay = self.state().sub_delay;
        let sub_scale = self.state().sub_scale;
        let sub_pos = self.state().sub_pos;
        let labels: Vec<String> = tracks.iter().map(|t| t.display_label()).collect();
        let any_active = tracks.iter().any(|t| t.selected && sub_vis);

        let mut items: Vec<(u32, &str, bool, bool)> = vec![(1, "Off", true, !any_active)];
        for (i, t) in tracks.iter().enumerate() {
            items.push(((i + 20) as u32, labels[i].as_str(), true, t.selected && sub_vis));
        }
        let delay_lbl = format!("Current delay: {:+.2}s (Reset)", delay);
        let size_lbl = format!("Bigger Subtitles  ({:.2}x)", sub_scale);
        let pos_lbl = format!("Subtitles Higher  ({:.0}%)", sub_pos);
        items.push((0, "", true, false));
        items.push((2, "+ Load Subtitle File...", true, false));
        items.push((0, "", true, false));
        items.push((3, "Delay -0.05s\tG", true, false));
        items.push((4, &delay_lbl, true, false));
        items.push((5, "Delay +0.05s\tH", true, false));
        items.push((0, "", true, false));
        items.push((6, "Smaller Subtitles\tCtrl+-", true, false));
        items.push((7, &size_lbl, true, false));
        items.push((8, &pos_lbl, true, false));
        items.push((9, "Subtitles Lower\tAlt+Down", true, false));
        items.push((10, "Reset Subtitle Size & Position\tCtrl+0", true, false));

        let cmd = self.show_popup_menu(HitId::SubMenu, &items);
        match cmd {
            1 => {
                if let Some(p) = self.player.as_mut() {
                    p.set_sub_track(None);
                }
            }
            2 => self.open_subtitle_dialog(),
            3 => {
                if let Some(p) = self.player.as_mut() {
                    p.set_sub_delay(delay - 0.05);
                }
            }
            4 => {
                if let Some(p) = self.player.as_mut() {
                    p.set_sub_delay(0.0);
                }
            }
            5 => {
                if let Some(p) = self.player.as_mut() {
                    p.set_sub_delay(delay + 0.05);
                }
            }
            6 => {
                if let Some(p) = self.player.as_mut() {
                    p.set_sub_scale(sub_scale * 0.9);
                }
            }
            7 => {
                if let Some(p) = self.player.as_mut() {
                    p.set_sub_scale(sub_scale * 1.1);
                }
            }
            8 => {
                if let Some(p) = self.player.as_mut() {
                    p.set_sub_pos(sub_pos - 5.0);
                }
            }
            9 => {
                if let Some(p) = self.player.as_mut() {
                    p.set_sub_pos(sub_pos + 5.0);
                }
            }
            10 => {
                if let Some(p) = self.player.as_mut() {
                    p.set_sub_scale(1.0);
                    p.set_sub_pos(100.0);
                }
            }
            c if c >= 20 && ((c - 20) as usize) < tracks.len() => {
                let id = tracks[(c - 20) as usize].id;
                if let Some(p) = self.player.as_mut() {
                    p.set_sub_track(Some(id));
                }
            }
            _ => {}
        }
        self.invalidate_rect(self.layout.bottom_dock);
    }

    fn open_trim_mode_menu(&mut self) {
        let cmd = self.show_popup_menu(
            HitId::TrimModeMenu,
            &[
                (
                    1,
                    "Lossless Copy (Original Bitrate & Resolution · Instant)",
                    true,
                    self.trim_mode == TrimMode::LosslessCopy,
                ),
                (
                    2,
                    "Frame Accurate (Matches Resolution & Bitrate)",
                    true,
                    self.trim_mode == TrimMode::FrameAccurateMatchBitrate,
                ),
            ],
        );
        match cmd {
            1 => self.trim_mode = TrimMode::LosslessCopy,
            2 => self.trim_mode = TrimMode::FrameAccurateMatchBitrate,
            _ => {}
        }
        self.invalidate_rect(self.layout.bottom_dock);
    }

    fn prompt_url_dialog(&mut self) {
        if let Some(url) = show_url_input_modal(self.hwnd, self.hinstance) {
            self.open_url(&url);
        }
    }

    // ========================================================================
    // Pointer, Keyboard & Drag-and-Drop Handlers
    // ========================================================================
    fn x_to_time(&self, x: i32) -> f64 {
        let dur = self.state().duration;
        let w = (self.layout.tl_inner_right - self.layout.tl_inner_left).max(1) as f64;
        let frac = ((x - self.layout.tl_inner_left) as f64 / w).clamp(0.0, 1.0);
        frac * dur
    }

    fn time_to_x(&self, t: f64) -> i32 {
        let dur = self.state().duration.max(0.001);
        let w = (self.layout.tl_inner_right - self.layout.tl_inner_left).max(1) as f64;
        self.layout.tl_inner_left + ((t / dur).clamp(0.0, 1.0) * w).round() as i32
    }

    fn on_lbutton_down(&mut self, x: i32, y: i32) {
        self.last_interaction = Instant::now();
        self.hide_tooltip();
        self.hide_timeline_preview();
        self.hide_end_overlay();
        let hit = self.layout.hit_test(x, y);
        if self.library_view {
            self.on_library_click(hit, x, y);
            return;
        }
        #[cfg(debug_assertions)]
        eprintln!(
            "[click] {},{} hit={:?} film=({},{},{},{}) x0={} fy={} tw={} th={} n={}",
            x,
            y,
            hit,
            self.layout.filmstrip.x,
            self.layout.filmstrip.y,
            self.layout.filmstrip.w,
            self.layout.filmstrip.h,
            self.layout.film_x0,
            self.layout.film_y,
            self.layout.film_tw,
            self.layout.film_th,
            self.playlist.len()
        );

        match hit {
            HitId::Timeline if self.state().is_loaded && self.state().duration > 0.0 => {
                let in_wa = self
                    .layout
                    .workarea
                    .is_some_and(|wa| y >= wa.y - 2 && y <= wa.bottom() + 2);
                let ws = self.time_to_x(self.trim_start);
                let we = self.time_to_x(self.trim_end);

                if in_wa && (x - ws).abs() <= 10 {
                    self.drag_mode = DragMode::WorkAreaStart;
                } else if in_wa && (x - we).abs() <= 10 {
                    self.drag_mode = DragMode::WorkAreaEnd;
                } else if in_wa && x > ws + 10 && x < we - 10 {
                    let grab_t = self.x_to_time(x);
                    self.drag_mode = DragMode::WorkAreaSlide {
                        grab_offset_ms: ((grab_t - self.trim_start) * 1000.0) as i64,
                        span_ms: ((self.trim_end - self.trim_start) * 1000.0) as i64,
                    };
                } else {
                    self.drag_mode = DragMode::Playhead;
                    let t = self.x_to_time(x);
                    if let Some(p) = self.player.as_mut() {
                        p.seek_absolute(t);
                        p.state.time_pos = t;
                    }
                }
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.invalidate_rect(self.layout.bottom_dock);
            }
            HitId::VolumeTrack => {
                self.drag_mode = DragMode::Volume;
                self.apply_volume_from_x(x);
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            HitId::MenuFile => self.open_file_menu(),
            HitId::MenuVideo => self.open_video_menu(),
            HitId::MenuHelp => self.open_help_menu(),
            HitId::UpdateBtn => match self.updater.current_state() {
                UpdateState::UpdateAvailable(rel) => self.prompt_update_dialog(rel),
                UpdateState::Downloading { .. } => {
                    let wt = to_wide("Cancel the update download?");
                    let wc = to_wide("ViewItAll");
                    if unsafe { MessageBoxW(self.hwnd, wt.as_ptr(), wc.as_ptr(), MB_YESNO) } == IDYES {
                        self.updater.cancel();
                    }
                }
                UpdateState::ReadyToInstall { msi_path, .. } => {
                    if launch_msi_installer(&msi_path).is_ok() {
                        unsafe {
                            PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
                        }
                    }
                }
                _ => {}
            },
            HitId::ListBtn => {
                if self.show_right_dock && self.right_tab == RightTab::List {
                    self.show_right_dock = false;
                } else {
                    self.show_right_dock = true;
                    self.right_tab = RightTab::List;
                }
                self.recompute_layout();
                self.update_video_hwnd_bounds();
                self.invalidate_all();
            }
            HitId::InfoBtn => {
                if self.show_right_dock && self.right_tab == RightTab::Info {
                    self.show_right_dock = false;
                } else {
                    self.show_right_dock = true;
                    self.right_tab = RightTab::Info;
                }
                self.recompute_layout();
                self.update_video_hwnd_bounds();
                self.invalidate_all();
            }
            HitId::FsCorner => self.toggle_fullscreen(),
            HitId::TabList => {
                self.right_tab = RightTab::List;
                self.recompute_layout();
                self.invalidate_rect(self.layout.right_dock);
            }
            HitId::TabInfo => {
                self.right_tab = RightTab::Info;
                self.recompute_layout();
                self.invalidate_rect(self.layout.right_dock);
            }
            HitId::CloseDock => {
                self.show_right_dock = false;
                self.recompute_layout();
                self.update_video_hwnd_bounds();
                self.invalidate_all();
            }
            HitId::ListAdd => self.add_files_dialog(),
            HitId::ListClear => {
                self.clear_filmstrip_cache();
                self.playlist.clear();
                self.playlist_index = None;
                self.list_scroll = 0;
                self.recompute_layout();
                self.update_video_hwnd_bounds();
                self.invalidate_all();
            }
            HitId::ListRow(idx) => {
                if let Some(p) = self.playlist.get(idx).cloned() {
                    self.playlist_index = Some(idx);
                    self.play_path_only(p);
                }
            }
            HitId::FilmToggle => self.toggle_filmstrip(),
            HitId::FilmScrollPrev => {
                let page = self.film_scroll_page();
                self.scroll_film_by(-page);
            }
            HitId::FilmScrollNext => {
                let page = self.film_scroll_page();
                self.scroll_film_by(page);
            }
            HitId::FilmScrollThumb => {
                let thumb = self.layout.film_thumb;
                let grab = (x - thumb.x).clamp(0, thumb.w.max(1) - 1);
                self.drag_mode = DragMode::FilmScroll { grab_offset: grab };
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.invalidate_rect(self.layout.filmstrip);
            }
            HitId::FilmScrollTrack => {
                // Clicking the track jumps the thumb centre under the cursor,
                // then keeps dragging it until the button is released.
                self.film_scroll_to_thumb_center(x);
                let thumb_w = self.layout.film_thumb.w;
                let grab = (thumb_w / 2).clamp(0, thumb_w.max(1) - 1);
                self.drag_mode = DragMode::FilmScroll { grab_offset: grab };
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.invalidate_rect(self.layout.filmstrip);
            }
            HitId::FilmItem(idx) => {
                #[cfg(debug_assertions)]
                eprintln!("[film] click item {} at {},{}", idx, x, y);
                if let Some(p) = self.playlist.get(idx).cloned() {
                    self.playlist_index = Some(idx);
                    self.play_path_only(p);
                }
            }
            HitId::ListDel(idx) => {
                if idx < self.playlist.len() {
                    let removed = self.playlist.remove(idx);
                    if let Some((hbmp, _, _)) = self.film_thumbs.remove(&removed) {
                        evict_round_image_cache(hbmp);
                        unsafe {
                            DeleteObject(hbmp);
                        }
                    }
                    self.film_failed.remove(&removed);
                    if let Some(cur) = self.playlist_index {
                        if cur == idx {
                            self.playlist_index = None;
                        } else if cur > idx {
                            self.playlist_index = Some(cur - 1);
                        }
                    }
                    self.recompute_layout();
                    self.update_video_hwnd_bounds();
                    self.invalidate_all();
                }
            }
            HitId::NavPrev => self.play_prev(),
            HitId::NavNext => self.play_next(),
            HitId::Prev => self.play_prev(),
            HitId::Next => self.play_next(),
            HitId::SeekBack => {
                if self.image.is_none() && self.state().is_loaded {
                    self.seek_relative(-10.0);
                }
            }
            HitId::SeekFwd => {
                if self.image.is_none() && self.state().is_loaded {
                    self.seek_relative(10.0);
                }
            }
            HitId::Loop => self.toggle_loop_video(),
            HitId::StopPlayback => self.stop_playback(),
            HitId::Shuffle => self.toggle_shuffle(),
            HitId::FrameBack => {
                if let Some(p) = self.player.as_mut() {
                    p.frame_back_step();
                }
            }
            HitId::FrameFwd => {
                if let Some(p) = self.player.as_mut() {
                    p.frame_step();
                }
            }
            HitId::PlayPause => self.toggle_play(),
            HitId::Mute => {
                if let Some(p) = self.player.as_mut() {
                    p.toggle_mute();
                }
                self.invalidate_rect(self.layout.bottom_dock);
            }
            HitId::SpeedMenu => self.open_speed_menu(),
            HitId::AudioMenu => self.open_audio_menu(),
            HitId::SubMenu => self.open_sub_menu(),
            HitId::TrimToggle => {
                if self.state().is_loaded && self.trim_allowed() {
                    let was_open = self.show_trim;
                    self.show_trim = !self.show_trim;
                    // The range preview belongs to the Trim panel; remember its
                    // last state / preference when the panel opens.
                    if self.show_trim {
                        self.trim_loop_preview =
                            !was_open && crate::settings::Prefs::load().trim_loop_preview;
                    } else {
                        self.trim_loop_preview = false;
                    }
                    self.recompute_layout();
                    self.update_video_hwnd_bounds();
                    self.invalidate_all();
                    self.show_toast(if self.show_trim {
                        "Trim mode: ON"
                    } else {
                        "Trim mode: OFF"
                    });
                }
            }
            HitId::TrimIn => {
                let dur = self.state().duration;
                self.trim_start = self.state().time_pos.clamp(0.0, dur);
                if self.trim_end <= self.trim_start + 0.05 {
                    self.trim_end = dur;
                }
                self.invalidate_rect(self.layout.bottom_dock);
            }
            HitId::TrimInJump => {
                let t = self.trim_start;
                if let Some(p) = self.player.as_mut() {
                    p.seek_absolute(t);
                }
            }
            HitId::TrimOut => {
                let dur = self.state().duration;
                self.trim_end = self.state().time_pos.clamp(0.0, dur);
                if self.trim_start >= self.trim_end {
                    self.trim_start = 0.0;
                }
                self.invalidate_rect(self.layout.bottom_dock);
            }
            HitId::TrimOutJump => {
                let t = self.trim_end;
                if let Some(p) = self.player.as_mut() {
                    p.seek_absolute(t);
                }
            }
            HitId::TrimLoop => {
                self.trim_loop_preview = !self.trim_loop_preview;
                crate::settings::modify(|p| p.trim_loop_preview = self.trim_loop_preview);
                if self.trim_loop_preview {
                    let s = self.trim_start;
                    if let Some(p) = self.player.as_mut() {
                        p.seek_absolute(s);
                        p.set_pause(false);
                    }
                }
                self.invalidate_rect(self.layout.bottom_dock);
            }
            HitId::TrimReset => {
                self.trim_start = 0.0;
                self.trim_end = self.state().duration;
                self.trim_loop_preview = false;
                crate::settings::modify(|p| p.trim_loop_preview = false);
                self.invalidate_rect(self.layout.bottom_dock);
            }
            HitId::TrimModeMenu => self.open_trim_mode_menu(),
            HitId::TrimSubCheck => {
                self.trim_include_subs = !self.trim_include_subs;
                self.invalidate_rect(self.layout.bottom_dock);
            }
            HitId::TrimExport => self.trigger_trim_export(),
            HitId::TrimStop => self.trimmer.cancel(),
            HitId::TrimPlayOut => {
                if let TrimStatus::Done { output_path, .. } = self.trimmer.current_status() {
                    self.open_media_file(output_path, false);
                }
            }
            HitId::TrimOpenFolder => {
                if let TrimStatus::Done { output_path, .. } = self.trimmer.current_status() {
                    reveal_in_explorer(&output_path);
                }
            }
            HitId::TrimDismiss => {
                self.trimmer.reset_status();
                self.recompute_layout();
                self.update_video_hwnd_bounds();
                self.invalidate_all();
            }
            HitId::Image(btn) => self.image_action(btn),
            HitId::VideoArea if self.image.is_some() => self.image_mouse_down(x, y),
            HitId::VideoArea => {
                if self.player.as_ref().is_some_and(|p| p.state.is_loaded) {
                    // Small cooldown: wait briefly before treating this as a
                    // single click so a double-click (fullscreen) never pauses.
                    self.pending_video_pause_at =
                        Some(Instant::now() + std::time::Duration::from_millis(250));
                    self.ensure_anim_timer();
                }
            }
            HitId::LibraryBtn
            | HitId::FavBtn
            | HitId::AlbumAddBtn
            | HitId::CopyBtn
            | HitId::MoreBtn => self.on_library_click(hit, x, y),
            HitId::Timeline | HitId::None => {}
            _ => {}
        }
    }

    fn on_lbutton_dblclk(&mut self, x: i32, y: i32) {
        if self.library_view {
            if let HitId::LibItem(i) = self.layout.hit_test(x, y) {
                self.library_selected = Some(i);
                self.open_library_item(i);
            }
            return;
        }
        // A quick second click on the image toolbar / while cropping still counts as a click
        if matches!(self.layout.hit_test(x, y), HitId::Image(_)) || self.is_cropping() {
            self.on_lbutton_down(x, y);
            return;
        }
        let viewable = self.state().is_loaded || self.image.is_some();
        if self.layout.hit_test(x, y) == HitId::VideoArea && viewable {
            // Cancel the pending single-click pause: double click is fullscreen only.
            self.pending_video_pause_at = None;
            self.toggle_fullscreen();
        }
    }

    fn on_mouse_move(&mut self, x: i32, y: i32) {
        // Windows re-sends WM_MOUSEMOVE with unchanged coordinates when the
        // window/children move or repaint under a stationary pointer. Only real
        // pointer motion may wake the hidden cursor, otherwise hiding the
        // controls in fullscreen would instantly show the cursor again.
        let moved = x != self.mouse_pos.0 || y != self.mouse_pos.1;
        self.mouse_pos = (x, y);
        if moved {
            self.show_os_cursor();
            self.last_interaction = Instant::now();
            if !self.chrome_visible {
                self.chrome_visible = true;
                // Slide the chrome back in and make sure the idle timer that
                // hides it again is running (it was stopped while hidden).
                self.ensure_anim_timer();
                self.sync_timer();
                if self.film_open && self.layout.film_has && self.film_reveal < 1.0 {
                    self.ensure_anim_timer();
                }
            }
        }

        if !self.mouse_in_window {
            self.mouse_in_window = true;
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                TrackMouseEvent(&mut tme);
            }
        }

        if self.library_view {
            let old = self.hover_id;
            let new = self.layout.hit_test(x, y);
            if new != old {
                self.hover_id = new;
                self.invalidate_all();
            }
            self.refresh_tooltip(new);
            return;
        }

        // Proximity glow of the prev/next arrows.
        let ls = self.nav_strength(true, x, y);
        let rs = self.nav_strength(false, x, y);
        self.set_nav_target(true, ls);
        self.set_nav_target(false, rs);

        if self.image_mouse_move(x, y) {
            return;
        }

        match self.drag_mode {
            DragMode::Playhead => {
                let t = self.x_to_time(x);
                if let Some(p) = self.player.as_mut() {
                    p.seek_absolute_fast(t);
                    p.state.time_pos = t;
                }
                self.invalidate_rect(self.layout.bottom_dock);
                return;
            }
            DragMode::WorkAreaStart => {
                let t = self.x_to_time(x);
                self.trim_start = t.clamp(0.0, (self.trim_end - 0.05).max(0.0));
                let s = self.trim_start;
                if let Some(p) = self.player.as_mut() {
                    p.seek_absolute_fast(s);
                }
                self.invalidate_rect(self.layout.bottom_dock);
                return;
            }
            DragMode::WorkAreaEnd => {
                let dur = self.state().duration;
                let t = self.x_to_time(x);
                self.trim_end = t.clamp((self.trim_start + 0.05).min(dur), dur);
                let e = self.trim_end;
                if let Some(p) = self.player.as_mut() {
                    p.seek_absolute_fast(e);
                }
                self.invalidate_rect(self.layout.bottom_dock);
                return;
            }
            DragMode::WorkAreaSlide {
                grab_offset_ms,
                span_ms,
            } => {
                let dur = self.state().duration;
                let span = (span_ms as f64 / 1000.0).clamp(0.05, dur);
                let t = self.x_to_time(x);
                let ns = (t - grab_offset_ms as f64 / 1000.0).clamp(0.0, (dur - span).max(0.0));
                self.trim_start = ns;
                self.trim_end = (ns + span).min(dur);
                if let Some(p) = self.player.as_mut() {
                    p.seek_absolute_fast(ns);
                }
                self.invalidate_rect(self.layout.bottom_dock);
                return;
            }
            DragMode::Volume => {
                self.apply_volume_from_x(x);
                return;
            }
            DragMode::FilmScroll { grab_offset } => {
                let max_sc = self.film_max_scroll();
                let (track, thumb_w) = (self.layout.film_track, self.layout.film_thumb.w);
                let travel = (track.w - thumb_w).max(0);
                if max_sc > 0 && travel > 0 {
                    let frac = (((x - grab_offset) - track.x) as f32 / travel as f32)
                        .clamp(0.0, 1.0);
                    let sc = (frac * max_sc as f32).round() as i32;
                    self.set_film_scroll(sc);
                }
                return;
            }
            DragMode::None => {}
        }

        let old_hover = self.hover_id;
        let new_hover = self.layout.hit_test(x, y);
        let hover_changed = new_hover != self.hover_id;
        if hover_changed || new_hover == HitId::Timeline {
            self.hover_id = new_hover;
            if hover_changed {
                self.refresh_tooltip(new_hover);
            }
            self.update_timeline_preview();
            let film_part = |h: HitId| {
                matches!(
                    h,
                    HitId::FilmItem(_)
                        | HitId::FilmScrollPrev
                        | HitId::FilmScrollNext
                        | HitId::FilmScrollTrack
                        | HitId::FilmScrollThumb
                )
            };
            if hover_changed
                && self.layout.filmstrip.h > 0
                && (film_part(old_hover) || film_part(new_hover))
            {
                self.invalidate_rect(self.layout.filmstrip);
            }
            if hover_changed
                && (old_hover == HitId::FilmToggle || new_hover == HitId::FilmToggle)
            {
                if let Some(tr) = self.layout.rect_of(HitId::FilmToggle) {
                    self.invalidate_rect(tr);
                }
            }
            if hover_changed && (old_hover == HitId::FsCorner || new_hover == HitId::FsCorner) {
                if let Some(fr) = self.layout.rect_of(HitId::FsCorner) {
                    self.invalidate_rect(fr);
                }
            }
            if hover_changed {
                unsafe {
                    if !self.nav_left.is_null() {
                        InvalidateRect(self.nav_left, std::ptr::null(), 0);
                    }
                    if !self.nav_right.is_null() {
                        InvalidateRect(self.nav_right, std::ptr::null(), 0);
                    }
                }
            }
            if self.layout.top_bar.contains(x, y) {
                self.invalidate_rect(self.layout.top_bar);
            } else if self.layout.bottom_dock.contains(x, y) {
                self.invalidate_rect(self.layout.bottom_dock);
            } else if self.layout.right_dock.contains(x, y) {
                self.invalidate_rect(self.layout.right_dock);
            } else if !self.state().is_loaded {
                self.invalidate_rect(self.layout.video_rect);
            } else {
                self.invalidate_rect(self.layout.top_bar);
                self.invalidate_rect(self.layout.bottom_dock);
            }
        }
    }

    fn on_lbutton_up(&mut self, x: i32) {
        self.image_mouse_up();
        if self.drag_mode != DragMode::None {
            let mode = self.drag_mode;
            self.drag_mode = DragMode::None;
            unsafe {
                ReleaseCapture();
            }
            let target_time = match mode {
                DragMode::Playhead => Some(self.x_to_time(x)),
                DragMode::WorkAreaStart | DragMode::WorkAreaSlide { .. } => Some(self.trim_start),
                DragMode::WorkAreaEnd => Some(self.trim_end),
                _ => None,
            };
            if let (Some(t), Some(p)) = (target_time, self.player.as_mut()) {
                p.seek_absolute(t);
                p.state.time_pos = t;
            }
            self.invalidate_rect(self.layout.bottom_dock);
        }
    }

    fn apply_volume_from_x(&mut self, x: i32) {
        let vr = self.layout.vol_track;
        let frac = ((x - (vr.x + 2)) as f64 / (vr.w - 4).max(1) as f64).clamp(0.0, 1.0);
        let vol = (frac * 200.0).round();
        if let Some(p) = self.player.as_mut() {
            p.set_volume(vol);
        }
        self.show_volume_osd(vol as i32);
        self.invalidate_volume_area();
    }

    fn on_mouse_wheel(&mut self, delta: i16) {
        self.last_interaction = Instant::now();
        if self.library_view {
            let step = self.s(96);
            let max_scroll = self.layout.lib_scroll_max.max(0);
            if max_scroll > 0 {
                self.library_scroll = if delta > 0 {
                    (self.library_scroll - step).clamp(0, max_scroll)
                } else {
                    (self.library_scroll + step).clamp(0, max_scroll)
                };
                self.recompute_layout();
                self.invalidate_all();
            }
            return;
        }
        let ctrl = unsafe { (GetKeyState(VK_CONTROL as i32) as u16 & 0x8000) != 0 };
        if ctrl && self.image.is_none() && self.state().is_loaded {
            // VLC behaviour: Ctrl + mouse wheel scales subtitle text.
            if delta > 0 {
                self.adjust_sub_scale(1.1);
            } else if delta < 0 {
                self.adjust_sub_scale(0.9);
            }
            return;
        }
        if self.layout.filmstrip.h > 0
            && self
                .layout
                .filmstrip
                .contains(self.mouse_pos.0, self.mouse_pos.1)
        {
            let step = (self.layout.film_tw + self.layout.film_gap) as f64;
            let delta_px = (-(delta as f64) / 120.0 * step * 2.0).round() as i32;
            if delta_px != 0 {
                self.scroll_film_by(delta_px);
            }
            return;
        }
        if self.show_right_dock
            && self.right_tab == RightTab::List
            && self.layout.list_area.contains(self.mouse_pos.0, self.mouse_pos.1)
        {
            let row_h = self.s(22);
            let max_scroll = ((self.playlist.len() as i32 * row_h) - self.layout.list_area.h).max(0);
            self.list_scroll = (self.list_scroll - (delta as i32 / 120) * row_h * 2).clamp(0, max_scroll);
            self.recompute_layout();
            self.invalidate_rect(self.layout.right_dock);
            return;
        }

        if self.image.is_some() {
            self.image_wheel(delta);
            return;
        }

        let step = if delta > 0 { 5.0 } else { -5.0 };
        let mut shown: Option<f64> = None;
        if let Some(p) = self.player.as_mut() {
            let v = (p.state.volume + step).clamp(0.0, 200.0);
            p.set_volume(v);
            shown = Some(v);
        }
        if let Some(v) = shown {
            self.show_volume_osd(v.round() as i32);
            self.invalidate_volume_area();
        }
    }

    fn adjust_sub_scale(&mut self, factor: f64) {
        let next = (self.state().sub_scale * factor).clamp(0.3, 3.0);
        if let Some(p) = self.player.as_mut() {
            p.set_sub_scale(next);
        }
        self.show_toast(format!("Subtitle size: {:.2}x", next));
    }

    fn reset_sub_scale(&mut self) {
        if let Some(p) = self.player.as_mut() {
            p.set_sub_scale(1.0);
        }
        self.show_toast("Subtitle size: 1.00x");
    }

    fn adjust_sub_pos(&mut self, delta: f64) {
        let next = (self.state().sub_pos + delta).clamp(0.0, 100.0);
        if let Some(p) = self.player.as_mut() {
            p.set_sub_pos(next);
        }
        self.show_toast(format!("Subtitle position: {:.0}%", next));
    }

    fn adjust_sub_delay(&mut self, delta: f64) {
        let next = (self.state().sub_delay + delta).clamp(-60.0, 60.0);
        if let Some(p) = self.player.as_mut() {
            p.set_sub_delay(next);
        }
        self.show_toast(format!("Subtitle delay: {:+.2} s", next));
    }

    fn adjust_audio_delay(&mut self, delta: f64) {
        let next = (self.state().audio_delay + delta).clamp(-60.0, 60.0);
        if let Some(p) = self.player.as_mut() {
            p.set_audio_delay(next);
        }
        self.show_toast(format!("Audio delay: {:+.2} s", next));
    }

    fn reset_sync_delays(&mut self) {
        if let Some(p) = self.player.as_mut() {
            p.set_sub_delay(0.0);
            p.set_audio_delay(0.0);
        }
        self.show_toast("Audio & subtitle delay reset");
    }

    fn toggle_subtitles(&mut self) {
        if !self.state().is_loaded {
            return;
        }
        if let Some(p) = self.player.as_mut() {
            p.toggle_sub_visibility();
        }
        let on = self.state().sub_visible;
        self.show_toast(if on { "Subtitles: On" } else { "Subtitles: Off" });
        self.invalidate_rect(self.layout.bottom_dock);
    }

    /// VLC-style subtitle track cycle: Off -> track 1 -> ... -> Off.
    fn cycle_sub_track(&mut self, reverse: bool) {
        if !self.state().is_loaded {
            return;
        }
        let tracks: Vec<(i64, String, bool)> = self
            .state()
            .tracks
            .iter()
            .filter(|t| t.track_type == "sub")
            .map(|t| (t.id, t.display_label(), t.selected))
            .collect();
        if tracks.is_empty() {
            self.show_toast("No subtitle tracks");
            return;
        }
        let vis = self.state().sub_visible;
        // Index 0 = Off, track i sits at i + 1.
        let cur = if vis {
            tracks.iter().position(|t| t.2).map(|i| i + 1).unwrap_or(0)
        } else {
            0
        };
        let count = tracks.len() + 1;
        let next = if reverse {
            (cur + count - 1) % count
        } else {
            (cur + 1) % count
        };
        if next == 0 {
            if let Some(p) = self.player.as_mut() {
                p.set_sub_track(None);
            }
            self.show_toast("Subtitles: Off");
        } else {
            let (id, label, _) = &tracks[next - 1];
            if let Some(p) = self.player.as_mut() {
                p.set_sub_track(Some(*id));
            }
            self.show_toast(format!("Subtitles: {}", label));
        }
        self.invalidate_rect(self.layout.bottom_dock);
    }

    /// VLC-style audio track cycle (B).
    fn cycle_audio_track(&mut self, reverse: bool) {
        if !self.state().is_loaded {
            return;
        }
        let tracks: Vec<(i64, String, bool)> = self
            .state()
            .tracks
            .iter()
            .filter(|t| t.track_type == "audio")
            .map(|t| (t.id, t.display_label(), t.selected))
            .collect();
        if tracks.is_empty() {
            self.show_toast("No audio tracks");
            return;
        }
        let n = tracks.len();
        let cur = tracks.iter().position(|t| t.2);
        let next = match cur {
            Some(i) => {
                if reverse {
                    (i + n - 1) % n
                } else {
                    (i + 1) % n
                }
            }
            None => {
                if reverse {
                    n - 1
                } else {
                    0
                }
            }
        };
        let (id, label, _) = &tracks[next];
        if let Some(p) = self.player.as_mut() {
            p.set_audio_track(Some(*id));
        }
        self.show_toast(format!("Audio: {}", label));
        self.invalidate_rect(self.layout.bottom_dock);
    }

    fn adjust_speed(&mut self, delta: f64) {
        let next = (((self.state().speed + delta) * 4.0).round() / 4.0).clamp(0.25, 4.0);
        if let Some(p) = self.player.as_mut() {
            p.set_speed(next);
        }
        self.show_toast(format!("Speed: {:.2}x", next));
        self.invalidate_rect(self.layout.bottom_dock);
    }

    fn reset_speed(&mut self) {
        if let Some(p) = self.player.as_mut() {
            p.set_speed(1.0);
        }
        self.show_toast("Speed: 1.00x (Normal)");
        self.invalidate_rect(self.layout.bottom_dock);
    }

    fn adjust_volume(&mut self, delta: f64) {
        let mut shown = None;
        if let Some(p) = self.player.as_mut() {
            let v = (p.state.volume + delta).clamp(0.0, 200.0);
            p.set_volume(v);
            shown = Some(v);
        }
        if let Some(v) = shown {
            self.show_volume_osd(v.round() as i32);
            self.invalidate_volume_area();
        }
    }

    fn on_key_down(&mut self, vk: u16) {
        self.last_interaction = Instant::now();
        let ctrl = unsafe { (GetKeyState(VK_CONTROL as i32) as u16 & 0x8000) != 0 };
        let rctrl = unsafe { (GetKeyState(VK_RCONTROL as i32) as u16 & 0x8000) != 0 };
        let shift = unsafe { (GetKeyState(VK_SHIFT as i32) as u16 & 0x8000) != 0 };
        let alt = unsafe { (GetKeyState(VK_MENU as i32) as u16 & 0x8000) != 0 };

        // Hardware media keys (also caught globally by the low-level hook).
        let media_cmd = match vk {
            0xB3 => Some(1),
            0xB2 => Some(2),
            0xB0 => Some(3),
            0xB1 => Some(4),
            _ => None,
        };
        if let Some(m) = media_cmd {
            if self.handle_media_key(m) {
                return;
            }
        }

        // Ctrl+,: open Settings from any view (including Library).
        if ctrl && vk == 0xBC {
            self.open_settings_dialog();
            return;
        }

        if self.library_view {
            if ctrl && vk == 0x43 {
                self.copy_media_to_clipboard();
                return;
            }
            match vk {
                VK_ESCAPE => self.set_library_view(false),
                VK_RETURN => {
                    if let Some(i) = self.library_selected {
                        self.open_library_item(i);
                    }
                }
                VK_UP | VK_LEFT => self.library_move_selection(-1),
                VK_DOWN | VK_RIGHT => self.library_move_selection(1),
                _ => {}
            }
            return;
        }

        if self.image_key(vk, ctrl, shift) {
            return;
        }
        if vk == VK_SPACE as u16
            && !self.end_popup.is_null()
            && unsafe { IsWindowVisible(self.end_popup) } != 0
        {
            self.replay_current();
            return;
        }

        if ctrl {
            match vk {
                0x43 => {
                    self.copy_media_to_clipboard();
                    return;
                } // Ctrl+C: copy photo to clipboard / video file path
                0x4F => {
                    self.open_file_dialog();
                    return;
                } // Ctrl+O
                0x55 => {
                    self.prompt_url_dialog();
                    return;
                } // Ctrl+U
                0x54 => {
                    self.toggle_always_on_top();
                    return;
                } // Ctrl+T
                0x45 => {
                    self.trigger_trim_export();
                    return;
                } // Ctrl+E
                0x51 => {
                    // Ctrl+Q: quit (VLC)
                    unsafe {
                        PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
                    }
                    return;
                }
                0x4C => {
                    // Ctrl+L: playlist / List (VLC)
                    if self.show_right_dock && self.right_tab == RightTab::List {
                        self.show_right_dock = false;
                    } else {
                        self.show_right_dock = true;
                        self.right_tab = RightTab::List;
                    }
                    self.recompute_layout();
                    self.update_video_hwnd_bounds();
                    self.invalidate_all();
                    return;
                }
                0x30 => {
                    // Ctrl+0: reset subtitle text scale (VLC)
                    self.reset_sub_scale();
                    return;
                }
                0x4B if shift => {
                    // Ctrl+Shift+K: reset audio & subtitle delay (VLC)
                    self.reset_sync_delays();
                    return;
                }
                VK_OEM_COMMA => {
                    // Ctrl+,: open Settings
                    self.open_settings_dialog();
                    return;
                }
                VK_OEM_PLUS | VK_ADD => {
                    // Ctrl++ : bigger subtitles
                    self.adjust_sub_scale(1.1);
                    return;
                }
                VK_OEM_MINUS | VK_SUBTRACT => {
                    // Ctrl+- : smaller subtitles
                    self.adjust_sub_scale(0.9);
                    return;
                }
                _ => {}
            }
        }

        match vk {
            VK_SPACE => self.toggle_play(),
            VK_LEFT => {
                if rctrl && !shift && !alt {
                    // Right Ctrl + arrow: jump ±10 s inside the current video.
                    if self.image.is_none() && self.state().is_loaded {
                        self.seek_relative(-10.0);
                    }
                } else if ctrl || shift || alt {
                    // VLC jump sizes: Shift 3 s, Alt 10 s, Ctrl 60 s, Ctrl+Alt 5 min.
                    let secs = if ctrl && alt {
                        -300.0
                    } else if ctrl {
                        -60.0
                    } else if alt {
                        -10.0
                    } else {
                        -3.0
                    };
                    self.seek_relative(secs);
                } else {
                    // Plain arrows always switch between photos/videos.
                    self.play_prev();
                }
            }
            VK_RIGHT => {
                if rctrl && !shift && !alt {
                    if self.image.is_none() && self.state().is_loaded {
                        self.seek_relative(10.0);
                    }
                } else if ctrl || shift || alt {
                    let secs = if ctrl && alt {
                        300.0
                    } else if ctrl {
                        60.0
                    } else if alt {
                        10.0
                    } else {
                        3.0
                    };
                    self.seek_relative(secs);
                } else {
                    self.play_next();
                }
            }
            VK_OEM_COMMA | VK_PRIOR => {
                if let Some(p) = self.player.as_mut() {
                    p.frame_back_step();
                }
            }
            VK_OEM_PERIOD | VK_NEXT => {
                if let Some(p) = self.player.as_mut() {
                    p.frame_step();
                }
            }
            VK_UP => {
                if alt {
                    // Alt+Up: subtitles higher
                    self.adjust_sub_pos(-5.0);
                } else {
                    self.adjust_volume(5.0);
                }
            }
            VK_DOWN => {
                if alt {
                    // Alt+Down: subtitles lower
                    self.adjust_sub_pos(5.0);
                } else {
                    self.adjust_volume(-5.0);
                }
            }
            VK_HOME => {
                let target = if shift { self.trim_start } else { 0.0 };
                if let Some(p) = self.player.as_mut() {
                    p.seek_absolute(target);
                }
            }
            VK_END => {
                let target = if shift {
                    self.trim_end
                } else {
                    self.state().duration
                };
                if let Some(p) = self.player.as_mut() {
                    p.seek_absolute(target);
                }
            }
            0x4D => {
                // M: mute
                if let Some(p) = self.player.as_mut() {
                    p.toggle_mute();
                }
                self.invalidate_rect(self.layout.bottom_dock);
            }
            0x46 | VK_F11 => self.toggle_fullscreen(), // F / F11
            VK_ESCAPE => {
                if self.fullscreen {
                    self.toggle_fullscreen();
                }
            }
            VK_F12 => self.take_screenshot(),
            0x53 => {
                // S: subtitles on/off (ViewItAll) · Shift+S: snapshot (VLC)
                if shift {
                    self.take_screenshot();
                } else {
                    self.toggle_subtitles();
                }
            }
            0x56 => {
                // V: cycle subtitle track · Shift+V: toggle · Alt+V: reverse (VLC)
                if alt {
                    self.cycle_sub_track(true);
                } else if shift {
                    self.toggle_subtitles();
                } else {
                    self.cycle_sub_track(false);
                }
            }
            0x42 => {
                // B: cycle audio track (Shift/Alt = reverse) (VLC)
                self.cycle_audio_track(shift || alt);
            }
            0x47 => self.adjust_sub_delay(-0.05), // G: subtitles earlier (VLC)
            0x48 => self.adjust_sub_delay(0.05),  // H: subtitles later (VLC)
            0x4A => self.adjust_audio_delay(-0.05), // J: audio earlier (VLC)
            0x4B => self.adjust_audio_delay(0.05),  // K: audio later (VLC)
            0x45 => {
                // E: next frame · Shift+E: previous frame (VLC)
                if let Some(p) = self.player.as_mut() {
                    if shift {
                        p.frame_back_step();
                    } else {
                        p.frame_step();
                    }
                }
            }
            0x54 => {
                // T: Trim panel
                if self.state().is_loaded && self.trim_allowed() {
                    self.show_trim = !self.show_trim;
                    self.trim_loop_preview &= self.show_trim;
                    self.recompute_layout();
                    self.update_video_hwnd_bounds();
                    self.invalidate_all();
                    self.show_toast(if self.show_trim {
                        "Trim mode: ON"
                    } else {
                        "Trim mode: OFF"
                    });
                }
            }
            0x49 => {
                // I: set Trim In
                if self.state().is_loaded && self.trim_allowed() {
                    self.show_trim = true;
                    let dur = self.state().duration;
                    self.trim_start = self.state().time_pos.clamp(0.0, dur);
                    if self.trim_end <= self.trim_start + 0.05 {
                        self.trim_end = dur;
                    }
                    self.recompute_layout();
                    self.update_video_hwnd_bounds();
                    self.invalidate_all();
                }
            }
            0x4F => {
                // O: set Trim Out
                if self.state().is_loaded && self.trim_allowed() {
                    self.show_trim = true;
                    let dur = self.state().duration;
                    self.trim_end = self.state().time_pos.clamp(0.0, dur);
                    if self.trim_start >= self.trim_end {
                        self.trim_start = 0.0;
                    }
                    self.recompute_layout();
                    self.update_video_hwnd_bounds();
                    self.invalidate_all();
                }
            }
            0x4C => {
                // L: loop the video, or the In-Out range while the Trim panel is open
                if !self.show_trim {
                    self.toggle_loop_video();
                } else if self.state().is_loaded {
                    self.trim_loop_preview = !self.trim_loop_preview;
                    if self.trim_loop_preview {
                        let s = self.trim_start;
                        if let Some(p) = self.player.as_mut() {
                            p.seek_absolute(s);
                            p.set_pause(false);
                        }
                    }
                    self.invalidate_rect(self.layout.bottom_dock);
                }
            }
            0x4E => self.play_next(), // N: next video (VLC)
            0x50 => self.play_prev(), // P: previous video (VLC)
            VK_TAB => {
                if self.show_right_dock && self.right_tab == RightTab::Info {
                    self.show_right_dock = false;
                } else {
                    self.show_right_dock = true;
                    self.right_tab = RightTab::Info;
                }
                self.recompute_layout();
                self.update_video_hwnd_bounds();
                self.invalidate_all();
            }
            0x5A => self.adjust_sub_delay(-0.05), // Z: alias (VLC sub delay down)
            0x58 => self.adjust_sub_delay(0.05),  // X: alias (VLC sub delay up)
            0x52 => {
                // R: rotate 90°
                if let Some(p) = self.player.as_mut() {
                    p.rotate_video_cw();
                }
            }
            VK_OEM_4 => self.adjust_speed(-0.25), // [ slower (fine)
            VK_OEM_6 => self.adjust_speed(0.25),  // ] faster (fine)
            VK_OEM_PLUS => {
                // + faster · = normal speed (VLC)
                if shift {
                    self.adjust_speed(0.25);
                } else {
                    self.reset_speed();
                }
            }
            VK_ADD => self.adjust_speed(0.25),
            VK_OEM_MINUS | VK_SUBTRACT => self.adjust_speed(-0.25),
            VK_BACK => self.reset_speed(),
            _ => {}
        }
    }

    fn on_drop_files(&mut self, hdrop: HDROP) {
        let mut paths = Vec::new();
        unsafe {
            let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, std::ptr::null_mut(), 0);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, std::ptr::null_mut(), 0);
                if len > 0 {
                    let mut buf = vec![0u16; (len + 1) as usize];
                    DragQueryFileW(hdrop, i, buf.as_mut_ptr(), len + 1);
                    if let Some(s) = String::from_utf16(&buf[..len as usize]).ok() {
                        paths.push(PathBuf::from(s));
                    }
                }
            }
            DragFinish(hdrop);
        }

        let mut media_paths = Vec::new();
        let mut sub_paths = Vec::new();
        for p in paths {
            if p.is_dir() {
                if let Ok(entries) = std::fs::read_dir(&p) {
                    let mut dir_media: Vec<PathBuf> = entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|ep| ep.is_file() && (is_media_file(ep) || is_image_file(ep)))
                        .collect();
                    dir_media.sort();
                    media_paths.extend(dir_media);
                }
            } else if is_subtitle_file(&p) {
                sub_paths.push(p);
            } else {
                media_paths.push(p);
            }
        }

        if media_paths.len() == 1 {
            self.open_media_file(media_paths[0].clone(), true);
        } else if media_paths.len() > 1 {
            self.clear_filmstrip_cache();
            self.playlist = media_paths;
            self.reset_shuffle_queue();
            self.playlist_index = Some(0);
            if let Some(first) = self.playlist.first().cloned() {
                self.play_path_only(first);
            }
        }
        for sub in sub_paths {
            if let Some(p) = self.player.as_mut() {
                if p.state.is_loaded && p.add_external_sub(&sub).is_ok() {
                    self.show_toast("Subtitle loaded");
                }
            }
        }
    }

    fn on_timer(&mut self) {
        if let Some(ref toast) = self.toast {
            if Instant::now() >= toast.until {
                // Fade the toast pill out; the animation timer hides it.
                self.ensure_anim_timer();
            }
        }
        if let Some(until) = self.osd_until {
            if Instant::now() >= until {
                // Fade the OSD out smoothly; the animation timer hides the
                // popup and resets `last_interaction` once it reaches zero.
                self.ensure_anim_timer();
            }
        }

        // Fullscreen hides the chrome for photos and videos alike; in a window
        // only actual playback auto-hides (photos keep their editing toolbar).
        let allow_hide = (self.fullscreen || (self.autohide_in_window && self.state().is_loaded))
            && (self.state().is_loaded || self.image.is_some())
            && !self.library_view
            && !self.is_cropping()
            && !self.is_dragging_image()
            && self.drag_mode == DragMode::None;
        let idle_enough = self.osd_until.is_none()
            && self.last_interaction.elapsed().as_secs_f32() > 1.8;
        if allow_hide && idle_enough {
            // Photos-style immersive mode: hide every control when idle, and in
            // fullscreen also park the mouse cursor (only after the OSD is gone).
            if self.chrome_visible {
                // Ease the arrows back to rest and slide the whole chrome out
                // via the animation timer instead of hiding it abruptly.
                self.nav_target_left = 0.0;
                self.nav_target_right = 0.0;
                self.chrome_visible = false;
                self.hide_tooltip();
                self.hide_timeline_preview();
                self.ensure_anim_timer();
            }
            if self.fullscreen {
                self.hide_os_cursor();
            }
        }
        self.sync_timer();
    }
}

// ============================================================================
// Win32 Entry Point & Window Procedures
// ============================================================================
fn find_ffmpeg() -> Option<PathBuf> {
    if let Ok(paths) = std::env::var("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join("ffmpeg.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let cand = dir.join("ffmpeg.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn extract_thumb_frame(ffmpeg: &Path, path: &Path, at_secs: Option<f64>) -> Option<Vec<u8>> {
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.arg("-nostdin")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error");
    if let Some(t) = at_secs {
        cmd.arg("-ss").arg(format!("{:.3}", t));
    }
    cmd.arg("-threads").arg("2");
    cmd.arg("-i")
        .arg(path)
        .arg("-an")
        .arg("-sn")
        .arg("-dn")
        .arg("-frames:v")
        .arg("1")
        .arg("-vf")
        .arg(format!(
            "scale={}:{}:force_original_aspect_ratio=decrease,pad={}:{}:(ow-iw)/2:(oh-ih)/2",
            THUMB_W, THUMB_H, THUMB_W, THUMB_H
        ))
        .arg("-f")
        .arg("rawvideo")
        .arg("-pix_fmt")
        .arg("bgra")
        .arg("pipe:1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().ok()?;
    if out.status.success() && out.stdout.len() == (THUMB_W * THUMB_H * 4) as usize {
        Some(out.stdout)
    } else {
        None
    }
}

fn film_thumb_cache_file(path: &Path) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    use std::time::UNIX_EPOCH;
    let base = std::env::var_os("LOCALAPPDATA")?;
    let meta = std::fs::metadata(path).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.to_string_lossy().hash(&mut h);
    meta.len().hash(&mut h);
    if let Ok(mtime) = meta.modified() {
        if let Ok(d) = mtime.duration_since(UNIX_EPOCH) {
            d.as_secs().hash(&mut h);
        }
    }
    THUMB_W.hash(&mut h);
    THUMB_H.hash(&mut h);
    Some(
        PathBuf::from(base)
            .join("ViewItAll")
            .join("thumbcache")
            .join(format!("{:016x}.bgra", h.finish())),
    )
}

fn spawn_film_thumb(hwnd: isize, tx: Sender<ThumbMsg>, path: PathBuf, is_image: bool) {
    std::thread::spawn(move || {
        let expected = (THUMB_W * THUMB_H * 4) as usize;
        let cache_file = film_thumb_cache_file(&path);
        // Reuse the on-disk thumbnail cache (instant on repeat visits/scrolling).
        let mut frame = None;
        if let Some(ref cache) = cache_file {
            if let Ok(data) = std::fs::read(cache) {
                if data.len() == expected {
                    frame = Some(data);
                }
            }
        }
        if frame.is_none() {
            frame = find_ffmpeg().and_then(|ffmpeg| {
                if is_image {
                    extract_thumb_frame(&ffmpeg, &path, None)
                } else {
                    extract_thumb_frame(&ffmpeg, &path, Some(0.5))
                        .or_else(|| extract_thumb_frame(&ffmpeg, &path, Some(0.0)))
                }
            });
            if let (Some(data), Some(cache)) = (&frame, &cache_file) {
                if data.len() == expected {
                    if let Some(parent) = cache.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let tmp = cache.with_extension(format!("tmp{}", std::process::id()));
                    if std::fs::write(&tmp, data).is_ok() {
                        let _ = std::fs::rename(&tmp, cache);
                    }
                }
            }
        }
        let msg = match frame {
            Some(bgra) => ThumbMsg {
                path,
                bgra,
                w: THUMB_W,
                h: THUMB_H,
                ok: true,
            },
            None => ThumbMsg {
                path,
                bgra: Vec::new(),
                w: THUMB_W,
                h: THUMB_H,
                ok: false,
            },
        };
        if tx.send(msg).is_ok() {
            unsafe {
                PostMessageW(hwnd as HWND, WM_APP_THUMB_WAKEUP, 0, 0);
            }
        }
    });
}

fn spawn_preview_extract(
    hwnd: isize,
    tx: Sender<PreviewMsg>,
    path: PathBuf,
    bucket: i64,
    at_secs: f64,
) {
    std::thread::spawn(move || {
        let Some(ffmpeg) = find_ffmpeg() else {
            #[cfg(debug_assertions)]
            eprintln!("[preview] ffmpeg not found");
            return;
        };
        #[cfg(debug_assertions)]
        eprintln!("[preview] worker ffmpeg={:?} at={} bucket={}", ffmpeg, at_secs, bucket);
        let mut cmd = std::process::Command::new(ffmpeg);
        cmd.arg("-nostdin")
            .arg("-hide_banner")
            .arg("-loglevel")
            .arg("error")
            .arg("-ss")
            .arg(format!("{:.3}", at_secs))
            .arg("-i")
            .arg(&path)
            .arg("-an")
            .arg("-sn")
            .arg("-dn")
            .arg("-frames:v")
            .arg("1")
            .arg("-vf")
            .arg(format!(
                "scale={}:{}:force_original_aspect_ratio=decrease,pad={}:{}:(ow-iw)/2:(oh-ih)/2",
                PREVIEW_W, PREVIEW_H, PREVIEW_W, PREVIEW_H
            ))
            .arg("-f")
            .arg("rawvideo")
            .arg("-pix_fmt")
            .arg("bgra")
            .arg("pipe:1");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let expected = (PREVIEW_W * PREVIEW_H * 4) as usize;
        if let Ok(out) = cmd.output() {
            #[cfg(debug_assertions)]
            eprintln!("[preview] worker done status={} len={} err={}", out.status, out.stdout.len(), String::from_utf8_lossy(&out.stderr));
            if out.status.success() && out.stdout.len() == expected {
                let msg = PreviewMsg {
                    key: (path, bucket),
                    bgra: out.stdout,
                    w: PREVIEW_W,
                    h: PREVIEW_H,
                };
                if tx.send(msg).is_ok() {
                    unsafe {
                        PostMessageW(hwnd as HWND, WM_APP_PREVIEW_WAKEUP, 0, 0);
                    }
                }
            }
        }
    });
}

// ============================================================================
// Music album covers: embedded tag extraction + online lookup (iTunes Search)
// ============================================================================
const COVER_SIZE: u32 = 600;

fn cover_cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    Some(base.join("ViewItAll").join("covers"))
}

fn hash_text(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn hash_file_path(path: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    use std::time::UNIX_EPOCH;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.to_string_lossy().to_lowercase().hash(&mut h);
    if let Ok(meta) = std::fs::metadata(path) {
        meta.len().hash(&mut h);
        if let Ok(mtime) = meta.modified() {
            if let Ok(d) = mtime.duration_since(UNIX_EPOCH) {
                d.as_secs().hash(&mut h);
                d.subsec_nanos().hash(&mut h);
            }
        }
    }
    h.finish()
}

fn write_cache_file(path: &Path, bytes: &[u8]) {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp{}_{}", std::process::id(), n));
    if std::fs::write(&tmp, bytes).is_ok() {
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::rename(&tmp, path);
        }
        let _ = std::fs::remove_file(&tmp);
    }
}

fn decode_square_bgra(bytes: &[u8]) -> Option<(i32, i32, Vec<u8>)> {
    let img = image::load_from_memory(bytes).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let side = w.min(h);
    let x0 = (w - side) / 2;
    let y0 = (h - side) / 2;
    let cropped = image::imageops::crop_imm(&rgba, x0, y0, side, side).to_image();
    let out = if side != COVER_SIZE {
        image::imageops::resize(
            &cropped,
            COVER_SIZE,
            COVER_SIZE,
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        cropped
    };
    let (ow, oh) = out.dimensions();
    let mut bgra = Vec::with_capacity((ow * oh * 4) as usize);
    for p in out.pixels() {
        bgra.extend_from_slice(&[p[2], p[1], p[0], 255]);
    }
    Some((ow as i32, oh as i32, bgra))
}

fn extract_embedded_cover(path: &Path) -> Option<Vec<u8>> {
    let ffmpeg = find_ffmpeg()?;
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.arg("-nostdin")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(path)
        .arg("-map")
        .arg("0:v:0")
        .arg("-an")
        .arg("-sn")
        .arg("-dn")
        .arg("-frames:v")
        .arg("1")
        .arg("-f")
        .arg("image2pipe")
        .arg("-vcodec")
        .arg("png")
        .arg("pipe:1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().ok()?;
    if out.status.success() && out.stdout.len() > 64 {
        Some(out.stdout)
    } else {
        None
    }
}

fn cover_http_agent() -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_connect(Some(std::time::Duration::from_secs(6)))
        .timeout_global(Some(std::time::Duration::from_secs(10)))
        .build()
        .into()
}

fn url_encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Lowercase, strip diacritics and punctuation so loose music matching works
/// even when tags and the online catalogue differ in case or accents.
fn cover_normalize(s: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for ch in s.to_lowercase().chars() {
        let base = match ch {
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ą' => 'a',
            'č' | 'ç' | 'ć' => 'c',
            'ď' | 'đ' => 'd',
            'é' | 'è' | 'ê' | 'ë' | 'ě' | 'ę' => 'e',
            'í' | 'ì' | 'î' | 'ï' | 'ı' => 'i',
            'ň' | 'ñ' | 'ń' => 'n',
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' | 'ő' => 'o',
            'ř' => 'r',
            'š' | 'ś' | 'ş' => 's',
            'ť' | 'ţ' => 't',
            'ú' | 'ù' | 'û' | 'ü' | 'ů' | 'ű' | 'ų' => 'u',
            'ý' | 'ÿ' => 'y',
            'ž' | 'ź' | 'ż' => 'z',
            _ => ch,
        };
        if base.is_alphanumeric() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            out.push(base);
            pending_space = false;
        } else {
            pending_space = true;
        }
    }
    out
}

fn cover_is_junk_tag(s: &str) -> bool {
    let n = cover_normalize(s);
    matches!(
        n.as_str(),
        ""
            | "unknown"
            | "unknown album"
            | "unknown artist"
            | "unknown title"
            | "untitled"
            | "neznamy"
            | "nezname"
            | "nezname album"
            | "neznamy interpret"
            | "none"
            | "null"
    )
}

/// Fallback for untagged files: "01 Artist - Title" -> (artist, title).
fn cover_guess_from_filename(stem: &str) -> (String, String) {
    let mut s = stem.trim();
    let digits = s.chars().take_while(|c| c.is_ascii_digit()).count();
    if (1..=3).contains(&digits) {
        let num = &s[..digits];
        let after = &s[digits..];
        let leading_zero = digits >= 2 && num.starts_with('0');
        let punct_sep = after
            .chars()
            .next()
            .is_some_and(|c| matches!(c, '.' | '-' | '_' | ')' | ']'));
        let spaced_dash = after
            .trim_start()
            .chars()
            .next()
            .is_some_and(|c| matches!(c, '\u{2013}' | '\u{2014}' | '\u{2212}'));
        // Only strip real track-number prefixes ("01 ", "01. ", "03 – ..."),
        // not songs whose title starts with a number ("99 Luftballons - Nena").
        if leading_zero || punct_sep || spaced_dash {
            let rest = after.trim_start_matches(|c: char| {
                c == ' '
                    || c == '.'
                    || c == '-'
                    || c == '_'
                    || c == ')'
                    || c == ']'
                    || c == '\u{2013}'
                    || c == '\u{2014}'
                    || c == '\u{2212}'
            });
            if rest.chars().count() >= 2 {
                s = rest.trim();
            }
        }
    }
    for sep in [" - ", " – ", " — ", " − ", " _ "] {
        if let Some((a, b)) = s.split_once(sep) {
            let a = a.trim();
            let b = b.trim();
            if !a.is_empty() && !b.is_empty() {
                return (a.to_string(), b.to_string());
            }
        }
    }
    (String::new(), s.to_string())
}

struct CoverQuery {
    artist: String,
    album: String,
    title: String,
    n_artist: String,
    n_album: String,
    n_title: String,
}

impl CoverQuery {
    fn build(artist: &str, album: &str, title: &str, file_stem: &str) -> Option<Self> {
        let mut artist = if cover_is_junk_tag(artist) {
            String::new()
        } else {
            artist.trim().to_string()
        };
        let album = if cover_is_junk_tag(album) {
            String::new()
        } else {
            album.trim().to_string()
        };
        let mut title = if cover_is_junk_tag(title) {
            String::new()
        } else {
            title.trim().to_string()
        };
        let (guess_artist, guess_title) = cover_guess_from_filename(file_stem);
        let has_pair = !guess_artist.is_empty() && !guess_title.is_empty();
        if artist.is_empty() && !cover_is_junk_tag(&guess_artist) {
            artist = guess_artist;
        }
        if title.is_empty() && !cover_is_junk_tag(&guess_title) {
            // A bare one-word filename ("voice memo") is too ambiguous to
            // search; accept it only as part of an "Artist - Title" pair or
            // when it has at least two words.
            let words = guess_title.split_whitespace().count();
            if has_pair || !artist.is_empty() || words >= 2 {
                title = guess_title;
            }
        }
        if artist.is_empty() && album.is_empty() && title.is_empty() {
            return None;
        }
        Some(Self {
            n_artist: cover_normalize(&artist),
            n_album: cover_normalize(&album),
            n_title: cover_normalize(&title),
            artist,
            album,
            title,
        })
    }

    fn search_terms(&self) -> Vec<String> {
        let mut terms: Vec<String> = Vec::new();
        let mut push = |t: String| {
            let t = t.trim().to_string();
            if !t.is_empty() && !terms.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
                terms.push(t);
            }
        };
        if !self.artist.is_empty() && !self.album.is_empty() {
            push(format!("{} {}", self.artist, self.album));
        }
        if !self.artist.is_empty() && !self.title.is_empty() {
            push(format!("{} {}", self.artist, self.title));
        }
        if !self.album.is_empty() && self.artist.is_empty() {
            push(self.album.clone());
        }
        if !self.title.is_empty() {
            push(self.title.clone());
        }
        terms.truncate(4);
        terms
    }

    /// Canonical cache key built from the cleaned/normalized fields only, so
    /// junk tags ("Unknown Album") or case/diacritic differences can never
    /// make two different songs share one cached cover.
    fn cache_key(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.n_artist.is_empty() {
            parts.push(format!("a={}", self.n_artist));
        }
        if !self.n_album.is_empty() {
            parts.push(format!("al={}", self.n_album));
        }
        if !self.n_title.is_empty() {
            parts.push(format!("t={}", self.n_title));
        }
        format!("v2|{}", parts.join("|"))
    }

    fn matches(&self, r_artist: &str, r_album: &str, r_title: &str) -> bool {
        let words_contain = |hay: &str, needle: &str| -> bool {
            if hay.is_empty() || needle.is_empty() {
                return false;
            }
            format!(" {} ", hay).contains(&format!(" {} ", needle))
        };
        let strip_artist_extras = |s: &str| -> String {
            let mut end = s.len();
            for marker in [" feat ", " ft ", " featuring ", " with "] {
                if let Some(i) = s.find(marker) {
                    end = end.min(i);
                }
            }
            let t = s[..end].trim();
            t.strip_prefix("the ").unwrap_or(t).to_string()
        };
        let artist_match = |want: &str, got_raw: &str| -> bool {
            if want.is_empty() {
                return false;
            }
            let got = cover_normalize(got_raw);
            if got.is_empty() {
                return false;
            }
            // Artist names must match exactly (after trimming "feat." etc.) -
            // substring matching would let "Air" match "Airbag".
            strip_artist_extras(want) == strip_artist_extras(&got)
        };
        let field_match = |want: &str, got_raw: &str| -> bool {
            if want.is_empty() {
                return false;
            }
            let got = cover_normalize(got_raw);
            if got.is_empty() {
                return false;
            }
            // Whole-word containment allows "(Remastered)" suffixes without
            // matching partial words like "Air" -> "Airbag".
            got == want
                || (want.len() >= 3 && words_contain(&got, want))
                || (got.len() >= 3 && words_contain(want, &got))
        };
        let a = artist_match(&self.n_artist, r_artist);
        let al = field_match(&self.n_album, r_album);
        let t = field_match(&self.n_title, r_title);
        let has_a = !self.n_artist.is_empty();
        let has_al = !self.n_album.is_empty();
        let has_t = !self.n_title.is_empty();
        if has_a && has_t {
            // Require the artist plus either the song or the album, so a wrong
            // album tag (compilation, "Unknown album") doesn't block a match.
            a && (t || al)
        } else if has_a && has_al {
            a && al
        } else if has_a {
            a
        } else if has_t && has_al {
            t && al
        } else if has_t {
            t
        } else if has_al {
            al
        } else {
            false
        }
    }
}

fn download_cover_bytes(agent: &ureq::Agent, ua: &str, url: &str) -> Option<Vec<u8>> {
    let resp = agent.get(url).header("User-Agent", ua).call().ok()?;
    use std::io::Read;
    let reader = resp.into_body().into_reader();
    let mut bytes = Vec::new();
    if reader.take(16 * 1024 * 1024).read_to_end(&mut bytes).is_ok() && bytes.len() > 256 {
        Some(bytes)
    } else {
        None
    }
}

fn fetch_online_cover(
    artist: &str,
    album: &str,
    title: &str,
    file_stem: &str,
    stale: &dyn Fn() -> bool,
) -> Option<Vec<u8>> {
    let q = CoverQuery::build(artist, album, title, file_stem)?;
    let terms = q.search_terms();
    if terms.is_empty() {
        return None;
    }
    let agent = cover_http_agent();
    let ua = format!("ViewItAll/{}", crate::updater::CURRENT_VERSION);
    for term in &terms {
        if stale() {
            return None;
        }
        let url = format!(
            "https://itunes.apple.com/search?term={}&media=music&entity=song&limit=8",
            url_encode_component(term)
        );
        let Ok(mut resp) = agent
            .get(&url)
            .header("User-Agent", &ua)
            .header("Accept", "application/json")
            .call()
        else {
            continue;
        };
        let Ok(text) = resp.body_mut().read_to_string() else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(results) = json.get("results").and_then(|v| v.as_array()) else {
            continue;
        };
        for r in results {
            let coll = r
                .get("collectionName")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let art_name = r
                .get("artistName")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let track = r.get("trackName").and_then(|v| v.as_str()).unwrap_or("");
            if !q.matches(art_name, coll, track) {
                continue;
            }
            let Some(art) = r.get("artworkUrl100").and_then(|v| v.as_str()) else {
                continue;
            };
            if art.is_empty() {
                continue;
            }
            if stale() {
                return None;
            }
            let hi = art
                .replace("100x100bb", "600x600bb")
                .replace("100x100-75", "600x600-75");
            if let Some(bytes) = download_cover_bytes(&agent, &ua, &hi) {
                if !stale() {
                    return Some(bytes);
                }
                return None;
            }
        }
    }
    // Fallback catalogue when iTunes has no match (regional / indie releases).
    for term in &terms {
        if stale() {
            return None;
        }
        let url = format!(
            "https://api.deezer.com/search?q={}&limit=8",
            url_encode_component(term)
        );
        let Ok(mut resp) = agent
            .get(&url)
            .header("User-Agent", &ua)
            .header("Accept", "application/json")
            .call()
        else {
            continue;
        };
        let Ok(text) = resp.body_mut().read_to_string() else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(results) = json.get("data").and_then(|v| v.as_array()) else {
            continue;
        };
        for r in results {
            let track = r.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let art_name = r
                .get("artist")
                .and_then(|v| v.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let album_obj = r.get("album");
            let coll = album_obj
                .and_then(|v| v.get("title"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !q.matches(art_name, coll, track) {
                continue;
            }
            let art = album_obj
                .and_then(|v| v.get("cover_xl").or_else(|| v.get("cover_big")))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if art.is_empty() {
                continue;
            }
            if stale() {
                return None;
            }
            if let Some(bytes) = download_cover_bytes(&agent, &ua, art) {
                if !stale() {
                    return Some(bytes);
                }
                return None;
            }
        }
    }
    None
}

fn spawn_cover_worker(
    hwnd: isize,
    tx: Sender<CoverMsg>,
    epoch: Arc<AtomicU64>,
    path: PathBuf,
    req_id: u64,
    artist: String,
    album: String,
    title: String,
    has_embedded: bool,
) {
    std::thread::spawn(move || {
        let stale = || epoch.load(Ordering::SeqCst) != req_id;
        let mut result: Option<(i32, i32, Vec<u8>)> = None;
        let cache_dir = cover_cache_dir();
        if let Some(dir) = &cache_dir {
            let _ = std::fs::create_dir_all(dir);
        }
        let emb_cache = cache_dir
            .as_ref()
            .map(|d| d.join(format!("emb_{:016x}.img", hash_file_path(&path))));
        if let Some(f) = &emb_cache {
            if let Ok(bytes) = std::fs::read(f) {
                result = decode_square_bgra(&bytes);
            }
        }
        if result.is_none() && has_embedded && !stale() {
            if let Some(bytes) = extract_embedded_cover(&path) {
                if let Some(f) = &emb_cache {
                    write_cache_file(f, &bytes);
                }
                result = decode_square_bgra(&bytes);
            }
        }
        if result.is_none() && !stale() {
            let file_stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            let dl_cache = cache_dir.as_ref().map(|d| {
                let key_src = match CoverQuery::build(&artist, &album, &title, &file_stem) {
                    Some(q) => q.cache_key(),
                    None => format!("v2|file={:016x}", hash_file_path(&path)),
                };
                d.join(format!("dl_{:016x}.img", hash_text(&key_src)))
            });
            if let Some(f) = &dl_cache {
                if let Ok(bytes) = std::fs::read(f) {
                    result = decode_square_bgra(&bytes);
                }
            }
            if result.is_none() && !stale() {
                if let Some(bytes) =
                    fetch_online_cover(&artist, &album, &title, &file_stem, &stale)
                {
                    if !stale() {
                        if let Some(f) = &dl_cache {
                            write_cache_file(f, &bytes);
                        }
                        result = decode_square_bgra(&bytes);
                    }
                }
            }
        }
        if stale() {
            return;
        }
        let msg = match result {
            Some((w, h, bgra)) => CoverMsg {
                path,
                req_id,
                w,
                h,
                bgra,
                ok: true,
            },
            None => CoverMsg {
                path,
                req_id,
                w: 0,
                h: 0,
                bgra: Vec::new(),
                ok: false,
            },
        };
        if tx.send(msg).is_ok() {
            unsafe {
                PostMessageW(hwnd as HWND, WM_APP_COVER_WAKEUP, 0, 0);
            }
        }
    });
}

fn create_preview_dib(bgra: &[u8], w: i32, h: i32) -> HBITMAP {
    if w <= 0 || h <= 0 || bgra.len() < (w * h * 4) as usize {
        return std::ptr::null_mut();
    }
    let bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: (w * h * 4) as u32,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [RGBQUAD {
            rgbBlue: 0,
            rgbGreen: 0,
            rgbRed: 0,
            rgbReserved: 0,
        }],
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let hbmp = unsafe {
        CreateDIBSection(
            std::ptr::null_mut(),
            &bi,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        )
    };
    if !hbmp.is_null() && !bits.is_null() {
        unsafe {
            std::ptr::copy_nonoverlapping(
                bgra.as_ptr(),
                bits as *mut u8,
                (w * h * 4) as usize,
            );
        }
    }
    hbmp
}

unsafe extern "system" fn preview_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Shared popup class: timeline preview, nav arrows + hit zones, end overlay, volume OSD.
    let owner = unsafe { GetWindow(hwnd, GW_OWNER) };
    let ptr = if owner.is_null() {
        std::ptr::null_mut()
    } else {
        unsafe { GetWindowLongPtrW(owner, GWLP_USERDATA) as *mut App }
    };
    if !ptr.is_null() {
        let app = unsafe { &mut *ptr };
        if msg == WM_SETCURSOR && app.cursor_hidden {
            return 1;
        }
        let is_nav_visual = hwnd == app.nav_left || hwnd == app.nav_right;
        let is_nav_hit = hwnd == app.nav_hit_left || hwnd == app.nav_hit_right;
        if is_nav_visual || is_nav_hit {
            if msg == WM_MOUSEACTIVATE {
                return MA_NOACTIVATE as LRESULT;
            }
            if msg == WM_ERASEBKGND {
                return 1;
            }
            if msg == WM_SETCURSOR && is_nav_hit && (lparam & 0xFFFF) as u32 == HTCLIENT {
                let left = hwnd == app.nav_hit_left;
                let active = if left {
                    app.nav_target_left
                } else {
                    app.nav_target_right
                };
                if active > 0.15 {
                    let cur = unsafe { LoadCursorW(std::ptr::null_mut(), IDC_HAND) };
                    unsafe {
                        SetCursor(cur);
                    }
                    return 1;
                }
            }
            if msg == WM_MOUSEMOVE {
                let left = hwnd == app.nav_left || hwnd == app.nav_hit_left;
                let target = if left { HitId::NavPrev } else { HitId::NavNext };
                if app.hover_id != target {
                    app.hover_id = target;
                    unsafe {
                        InvalidateRect(app.nav_left, std::ptr::null(), 0);
                        InvalidateRect(app.nav_right, std::ptr::null(), 0);
                    }
                }
                // Glow follows how close the pointer is to the actual button, so
                // the wide invisible click zone doesn't light up from far away.
                let mut pt = POINT { x: 0, y: 0 };
                let strength = if unsafe { GetCursorPos(&mut pt) } != 0 {
                    unsafe {
                        ScreenToClient(app.hwnd, &mut pt);
                    }
                    app.nav_strength(left, pt.x, pt.y)
                } else {
                    1.0
                };
                app.set_nav_target(left, strength);
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    TrackMouseEvent(&mut tme);
                }
                return 0;
            }
            if msg == WM_MOUSELEAVE_MSG {
                let left = hwnd == app.nav_left || hwnd == app.nav_hit_left;
                let target = if left { HitId::NavPrev } else { HitId::NavNext };
                if app.hover_id == target {
                    app.hover_id = HitId::None;
                    unsafe {
                        InvalidateRect(app.nav_left, std::ptr::null(), 0);
                        InvalidateRect(app.nav_right, std::ptr::null(), 0);
                    }
                }
                app.set_nav_target(left, 0.0);
                return 0;
            }
            if msg == WM_LBUTTONDOWN {
                let left = hwnd == app.nav_left || hwnd == app.nav_hit_left;
                if left {
                    app.play_prev();
                } else {
                    app.play_next();
                }
                return 0;
            }
            if msg == WM_PAINT {
                unsafe {
                    let mut ps: PAINTSTRUCT = std::mem::zeroed();
                    let _hdc = BeginPaint(hwnd, &mut ps);
                    if is_nav_visual {
                        app.paint_nav_button(hwnd, hwnd == app.nav_left);
                    }
                    EndPaint(hwnd, &ps);
                }
                return 0;
            }
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        if hwnd == app.play_ind_popup {
            if msg == WM_MOUSEACTIVATE {
                return MA_NOACTIVATE as LRESULT;
            }
            if msg == WM_ERASEBKGND {
                return 1;
            }
            if msg == WM_PAINT {
                unsafe {
                    let mut ps: PAINTSTRUCT = std::mem::zeroed();
                    let _hdc = BeginPaint(hwnd, &mut ps);
                    app.paint_play_indicator(hwnd);
                    EndPaint(hwnd, &ps);
                }
                return 0;
            }
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        if hwnd == app.toast_popup {
            if msg == WM_MOUSEACTIVATE {
                return MA_NOACTIVATE as LRESULT;
            }
            if msg == WM_ERASEBKGND {
                return 1;
            }
            if msg == WM_PAINT {
                unsafe {
                    let mut ps: PAINTSTRUCT = std::mem::zeroed();
                    let _hdc = BeginPaint(hwnd, &mut ps);
                    app.paint_toast_layered(hwnd);
                    EndPaint(hwnd, &ps);
                }
                return 0;
            }
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        if hwnd == app.tooltip_popup {
            if msg == WM_MOUSEACTIVATE {
                return MA_NOACTIVATE as LRESULT;
            }
            if msg == WM_ERASEBKGND {
                return 1;
            }
            if msg == WM_PAINT {
                unsafe {
                    let mut ps: PAINTSTRUCT = std::mem::zeroed();
                    let _hdc = BeginPaint(hwnd, &mut ps);
                    app.paint_tooltip_layered(hwnd);
                    EndPaint(hwnd, &ps);
                }
                return 0;
            }
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        if hwnd == app.end_popup {
            if msg == WM_MOUSEACTIVATE {
                return MA_NOACTIVATE as LRESULT;
            }
            if msg == WM_ERASEBKGND {
                return 1;
            }
            if msg == WM_MOUSEMOVE {
                let x = (lparam & 0xFFFF) as i16 as i32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                let (replay, next) = app.end_overlay_buttons();
                let h = if replay.contains(x, y) {
                    1
                } else if next.is_some_and(|nr| nr.contains(x, y)) {
                    2
                } else {
                    0
                };
                if app.end_hover != h {
                    app.end_hover = h;
                    unsafe {
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                }
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    TrackMouseEvent(&mut tme);
                }
                return 0;
            }
            if msg == WM_MOUSELEAVE_MSG {
                if app.end_hover != 0 {
                    app.end_hover = 0;
                    unsafe {
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                }
                return 0;
            }
            if msg == WM_LBUTTONDOWN {
                match app.end_hover {
                    1 => app.replay_current(),
                    2 if app.end_has_next => app.play_next(),
                    _ => {}
                }
                return 0;
            }
            if msg == WM_PAINT {
                unsafe {
                    let mut ps: PAINTSTRUCT = std::mem::zeroed();
                    let _hdc = BeginPaint(hwnd, &mut ps);
                    app.paint_end_overlay_layered(hwnd);
                    EndPaint(hwnd, &ps);
                }
                return 0;
            }
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        if hwnd == app.osd_popup {
            if msg == WM_ERASEBKGND {
                return 1;
            }
            if msg == WM_PAINT {
                unsafe {
                    let mut ps: PAINTSTRUCT = std::mem::zeroed();
                    let _hdc = BeginPaint(hwnd, &mut ps);
                    app.paint_volume_osd_layered(hwnd);
                    EndPaint(hwnd, &ps);
                }
                return 0;
            }
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
    }
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => unsafe {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let hbmp = PREVIEW_DIB.load(Ordering::SeqCst);
            if !hbmp.is_null() {
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                let w = rc.right - rc.left;
                let h = rc.bottom - rc.top;
                let mem = CreateCompatibleDC(hdc);
                let old = SelectObject(mem, hbmp);
                SetStretchBltMode(hdc, HALFTONE);
                let _ = SetBrushOrgEx(hdc, 0, 0, std::ptr::null_mut());
                StretchBlt(hdc, 0, 0, w, h, mem, 0, 0, PREVIEW_W, PREVIEW_H, SRCCOPY);
                SelectObject(mem, old);
                DeleteDC(mem);
            }
            EndPaint(hwnd, &ps);
            0
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
/// Undocumented-but-stable uxtheme.dll ordinals used by Windows 10 1903+ and
/// Windows 11 to opt the process into the dark native theme (context menus,
/// message boxes, common dialogs). Feature-detected; a missing ordinal is a
/// harmless no-op.
unsafe fn uxtheme_ordinal(ordinal: usize) -> Option<unsafe extern "system" fn() -> isize> {
    unsafe {
        let name = to_wide("uxtheme.dll");
        let mut module = GetModuleHandleW(name.as_ptr());
        if module.is_null() {
            // uxtheme is not loaded until the first themed control appears;
            // load it explicitly so the dark-mode opt-in takes effect early.
            module = LoadLibraryW(name.as_ptr());
        }
        if module.is_null() {
            return None;
        }
        GetProcAddress(module, ordinal as *const u8)
    }
}

/// Opt the whole process into dark native controls before any window exists.
fn enable_dark_app_mode() {
    unsafe {
        if let Some(proc_) = uxtheme_ordinal(135) {
            // SetPreferredAppMode(ForceDark = 2)
            let set_preferred: unsafe extern "system" fn(i32) -> i32 =
                std::mem::transmute(proc_);
            set_preferred(2);
        }
        if let Some(proc_) = uxtheme_ordinal(136) {
            // FlushMenuThemes()
            let flush: unsafe extern "system" fn() = std::mem::transmute(proc_);
            flush();
        }
    }
}

/// Allow the dark theme for a specific window (menus owned by it, scrollbars).
fn allow_dark_mode_for_window(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        if let Some(proc_) = uxtheme_ordinal(133) {
            // AllowDarkModeForWindow(hwnd, allow = true)
            let allow: unsafe extern "system" fn(HWND, i32) -> i32 =
                std::mem::transmute(proc_);
            allow(hwnd, 1);
        }
    }
}

/// Compact playback-speed label: 1 -> "1x", 1.5 -> "1.5x", 0.25 -> "0.25x".
fn format_speed(speed: f64) -> String {
    let txt = format!("{:.2}", speed);
    let trimmed = txt.trim_end_matches('0').trim_end_matches('.');
    format!("{}x", trimmed)
}

pub fn run(initial_file: Option<PathBuf>) {
    unsafe {
        enable_dark_app_mode();
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        let hinstance = GetModuleHandleW(std::ptr::null());
        let main_class = to_wide("ViewItAllMainWndClass");
        let video_class = to_wide("ViewItAllVideoChildClass");

        let icon = LoadIconW(hinstance, 1 as *const u16);
        let arrow = LoadCursorW(std::ptr::null_mut(), IDC_ARROW);

        let wc_main = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(main_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: icon,
            hCursor: arrow,
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: main_class.as_ptr(),
            hIconSm: icon,
        };
        RegisterClassExW(&wc_main);

        let wc_video = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(video_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: arrow,
            hbrBackground: CreateSolidBrush(CS6_COMP_BG),
            lpszMenuName: std::ptr::null(),
            lpszClassName: video_class.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        RegisterClassExW(&wc_video);

        let preview_class = to_wide("ViewItAllPreviewPopupClass");
        let wc_preview = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(preview_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: arrow,
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: preview_class.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        RegisterClassExW(&wc_preview);

        // Load persisted preferences before creating any window so appearance
        // globals, placement and Always on Top are right from the first frame.
        let startup_prefs = crate::settings::Prefs::load();
        crate::gdi::apply_appearance(&startup_prefs);

        // Center 1180x720 window on primary monitor (first launch), otherwise
        // restore the last remembered normal window size/position and maximized
        // state (never fullscreen).
        let scr_w = GetSystemMetrics(SM_CXSCREEN);
        let scr_h = GetSystemMetrics(SM_CYSCREEN);
        let mut win_w = 1180.min(scr_w - 80);
        let mut win_h = 720.min(scr_h - 80);
        let mut pos_x = ((scr_w - win_w) / 2).max(0);
        let mut pos_y = ((scr_h - win_h) / 2).max(0);
        let remember_placement = startup_prefs.remember_placement;
        let restore_maximized = remember_placement && crate::settings::window_maximized();
        if let Some((sx, sy, sw, sh)) = if remember_placement {
            crate::settings::window_rect()
        } else {
            None
        } {
            let vw = sw.max(640);
            let vh = sh.max(380);
            let rect = RECT {
                left: sx,
                top: sy,
                right: sx + sw.max(1),
                bottom: sy + sh.max(1),
            };
            let mon = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
            let mut mi: MONITORINFO = std::mem::zeroed();
            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if !mon.is_null() && GetMonitorInfoW(mon, &mut mi) != 0 {
                let work = mi.rcWork;
                let max_w = (work.right - work.left).max(640);
                let max_h = (work.bottom - work.top).max(380);
                win_w = vw.min(max_w);
                win_h = vh.min(max_h);
                // Keep the title bar reachable even if a monitor was unplugged.
                pos_x = sx.clamp(work.left - win_w + 180, work.right - 180);
                pos_y = sy.clamp(work.top, (work.bottom - 90).max(work.top));
            }
        }

        let title = to_wide("ViewItAll");
        let ex_style = WS_EX_ACCEPTFILES
            | if startup_prefs.always_on_top {
                WS_EX_TOPMOST
            } else {
                0
            };
        let hwnd = CreateWindowExW(
            ex_style,
            main_class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            pos_x,
            pos_y,
            win_w,
            win_h,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        allow_dark_mode_for_window(hwnd);

        // Global media-key hook (Play/Pause, Stop, Next, Prev) posts WM_APP_MEDIA.
        MAIN_HWND.store(hwnd as *mut c_void, Ordering::SeqCst);
        let kb_hook = SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(media_kb_proc),
            GetModuleHandleW(std::ptr::null()),
            0,
        );
        KEYBOARD_HOOK.store(kb_hook as *mut c_void, Ordering::SeqCst);

        // Native Windows 10/11 dark titlebar + rounded Windows 11 corners
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        );
        let corner: i32 = 2; // DWMWCP_ROUND
        let _ = DwmSetWindowAttribute(
            hwnd,
            33, // DWMWA_WINDOW_CORNER_PREFERENCE
            (&corner as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        );

        let video_hwnd = CreateWindowExW(
            0,
            video_class.as_ptr(),
            std::ptr::null(),
            WS_CHILD | WS_CLIPSIBLINGS,
            0,
            28,
            win_w,
            win_h - 104,
            hwnd,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );

        DragAcceptFiles(hwnd, 1);

        let preview_popup = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            preview_class.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            10,
            10,
            hwnd,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );

        let make_popup = |ex: u32| -> HWND {
            CreateWindowExW(
                ex,
                preview_class.as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                0,
                0,
                10,
                10,
                hwnd,
                std::ptr::null_mut(),
                hinstance,
                std::ptr::null(),
            )
        };
        // Layered + click-through: painted per-pixel with a soft shadow/glow,
        // while the invisible hit zones below receive all mouse input.
        let nav_left = make_popup(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        );
        let nav_right = make_popup(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        );
        let nav_hit_left = make_popup(WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE);
        let nav_hit_right = make_popup(WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE);
        if !nav_hit_left.is_null() {
            SetLayeredWindowAttributes(nav_hit_left, 0, 1, 2);
        }
        if !nav_hit_right.is_null() {
            SetLayeredWindowAttributes(nav_hit_right, 0, 1, 2);
        }
        // Per-pixel alpha popups (smooth rounded corners, animated opacity).
        let end_popup = make_popup(WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE);
        let osd_popup = make_popup(WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE);
        let play_ind_popup = make_popup(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        );
        let toast_popup = make_popup(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        );
        let tooltip_popup = make_popup(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        );

        let dpi = GetDpiForWindow(hwnd).max(96);
        let trim_wakeup = WakeupSignal::new(hwnd, WM_APP_TRIM_WAKEUP);
        let update_wakeup = WakeupSignal::new(hwnd, WM_APP_UPDATE_WAKEUP);
        let (preview_tx, preview_rx) = mpsc::channel();
        let (film_tx, film_rx) = mpsc::channel();
        let (cover_tx, cover_rx) = mpsc::channel();

        let app = Box::new(App {
            hwnd,
            video_hwnd,
            hinstance,
            fonts: FontPack::new(dpi),
            dpi,
            player: None,
            init_error: None,
            idle_state: PlayerState::default(),
            trimmer: TrimController::new(),
            trim_wakeup,
            updater: UpdateController::new(),
            update_wakeup: Arc::clone(&update_wakeup),
            update_prompted_tag: None,
            update_feedback_handled: false,
            update_install_launched: false,
            image: None,
            playlist: Vec::new(),
            playlist_index: None,
            auto_advance: startup_prefs.autoplay_next,
            eof_handled: false,
            list_scroll: 0,
            preview_tx,
            preview_rx,
            preview_pending: None,
            preview_shown: None,
            preview_dib: None,
            preview_popup,
            preview_cache: HashMap::new(),
            preview_inflight: HashSet::new(),
            preview_request_at: None,
            cursor_hidden: false,
            nav_left,
            nav_right,
            nav_hit_left,
            nav_hit_right,
            end_popup,
            end_has_next: false,
            end_hover: 0,
            osd_popup,
            osd_pct: 100,
            osd_until: None,
            osd_anim: 0.0,
            play_ind_popup,
            play_ind_start: None,
            play_ind_playing: false,
            play_ind_alpha: 0,
            film_tx,
            film_rx,
            film_inflight: HashSet::new(),
            film_failed: HashSet::new(),
            film_thumbs: HashMap::new(),
            film_scroll: 0,
            film_scroll_f: 0.0,
            film_scroll_target: 0,
            film_sched: None,
            nav_synced: [None; 4],
            fs_anim: None,
            fs_return_rect: std::mem::zeroed(),
            osd_placed: None,
            film_open: false,
            film_reveal: 0.0,
            nav_glow_left: 0.0,
            nav_glow_right: 0.0,
            nav_target_left: 0.0,
            nav_target_right: 0.0,
            anim_timer_on: false,
            last_anim_tick: Instant::now(),
            show_right_dock: false,
            right_tab: RightTab::List,
            show_trim: false,
            fullscreen: false,
            saved_placement: std::mem::zeroed(),
            saved_style: 0,
            always_on_top: startup_prefs.always_on_top,
            autohide_in_window: startup_prefs.autohide_controls,
            chrome_visible: true,
            chrome_anim: 1.0,
            trim_replace_target: None,
            trim_finalize_stopped: false,
            library_view: false,
            library_tab: LibTab::Favorites,
            library_tiles: startup_prefs.library_tiles,
            library_scroll: 0,
            library_items: Vec::new(),
            library_selected: None,
            library_albums: Vec::new(),
            lib_fav_count: 0,
            lib_album_counts: Vec::new(),
            lib_resume_play: false,
            trim_start: 0.0,
            trim_end: 0.0,
            trim_mode: TrimMode::LosslessCopy,
            trim_include_subs: true,
            trim_loop_preview: false,
            loop_video: startup_prefs.loop_video,
            drag_mode: DragMode::None,
            hover_id: HitId::None,
            mouse_pos: (0, 0),
            mouse_in_window: false,
            last_interaction: Instant::now(),
            last_time_paint: Instant::now(),
            pending_video_pause_at: None,
            toast: None,
            toast_popup,
            toast_alpha: 0.0,
            tooltip_popup,
            tip_text: String::new(),
            tip_hit: HitId::None,
            tip_anchor: IRect::new(0, 0, 0, 0),
            tip_w: 0,
            tip_since: None,
            tip_visible: false,
            pending_initial: initial_file,
            last_title: "ViewItAll".to_string(),
            layout: LayoutCache::default(),
            cover_tx,
            cover_rx,
            cover_gen: 0,
            cover_target: None,
            cover_inflight: None,
            cover_dib: None,
            cover_failed: false,
            cover_epoch: Arc::new(AtomicU64::new(0)),
            shuffle: startup_prefs.shuffle,
            shuffle_bag: Vec::new(),
            shuffle_history: Vec::new(),
            music_fade_in: None,
            music_fade_scale: 1.0,
        });

        let app_ptr = Box::into_raw(app);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, app_ptr as isize);

        ShowWindow(
            hwnd,
            if restore_maximized {
                SW_SHOWMAXIMIZED
            } else {
                SW_SHOW
            },
        );
        (*app_ptr).recompute_layout();
        (*app_ptr).update_video_hwnd_bounds();
        UpdateWindow(hwnd);

        // Open CLI file right after window is visible so startup feels instantaneous!
        if (*app_ptr).pending_initial.is_some() {
            PostMessageW(hwnd, WM_APP_OPEN_INITIAL, 0, 0);
        }

        // Silent background GitHub update check (can be turned off in Settings)
        if startup_prefs.check_updates_startup {
            (*app_ptr).updater.check_for_updates(false, update_wakeup);
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Clean teardown
        let kb_hook = KEYBOARD_HOOK.swap(std::ptr::null_mut(), Ordering::SeqCst);
        if !kb_hook.is_null() {
            UnhookWindowsHookEx(kb_hook as HHOOK);
        }
        MAIN_HWND.store(std::ptr::null_mut(), Ordering::SeqCst);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let mut boxed = Box::from_raw(app_ptr);
        PREVIEW_DIB.store(std::ptr::null_mut(), Ordering::SeqCst);
        if let Some((hbmp, _, _)) = boxed.preview_dib.take() {
            DeleteObject(hbmp);
        }
        if let Some((hbmp, _, _)) = boxed.cover_dib.take() {
            evict_round_image_cache(hbmp);
            DeleteObject(hbmp);
        }
        for (_, (hbmp, _, _)) in boxed.film_thumbs.drain() {
            evict_round_image_cache(hbmp);
            DeleteObject(hbmp);
        }
        if let Some(p) = boxed.player.as_mut() {
            p.shutdown();
        }
        drop(boxed);
    }
}

unsafe extern "system" fn video_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // Route all mouse clicks, double-clicks, wheel, hover, and drag-drop straight to main window!
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_ERASEBKGND => 1,
        WM_SETCURSOR => {
            let parent = unsafe { GetParent(hwnd) };
            if !parent.is_null() {
                let ptr = unsafe { GetWindowLongPtrW(parent, GWLP_USERDATA) } as *const App;
                if !ptr.is_null() && unsafe { (*ptr).cursor_hidden } {
                    return 1;
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Decompose the window's update region into its rectangles. Must be called
/// before `BeginPaint` (which validates and clears the region).
unsafe fn update_region_rects(hwnd: HWND) -> Vec<RECT> {
    let mut out: Vec<RECT> = Vec::new();
    unsafe {
        let rgn = CreateRectRgn(0, 0, 0, 0);
        if rgn.is_null() {
            return out;
        }
        let kind = GetUpdateRgn(hwnd, rgn, 0);
        if kind == SIMPLEREGION || kind == COMPLEXREGION {
            let bytes = GetRegionData(rgn, 0, std::ptr::null_mut());
            if bytes > 0 {
                let mut buf: Vec<u8> = vec![0; bytes as usize];
                let got = GetRegionData(rgn, bytes, buf.as_mut_ptr() as *mut RGNDATA);
                if got > 0 && buf.len() >= 32 {
                    // RGNDATAHEADER: dwSize(0), iType(4), nCount(8), nRgnSize(12),
                    // rcBound(16..32); the RECT array starts right after it.
                    let n = u32::from_ne_bytes([buf[8], buf[9], buf[10], buf[11]]) as usize;
                    let rsz = std::mem::size_of::<RECT>();
                    let max = (buf.len() - 32) / rsz;
                    for i in 0..n.min(max) {
                        let off = 32 + i * rsz;
                        out.push(std::ptr::read_unaligned(buf.as_ptr().add(off) as *const RECT));
                    }
                }
            }
        }
        DeleteObject(rgn);
    }
    out
}

unsafe extern "system" fn media_kb_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0
        && (wparam == WM_KEYDOWN as usize || wparam == WM_SYSKEYDOWN as usize)
        && lparam != 0
    {
        let kb = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let cmd = match kb.vkCode {
            0xB3 => 1usize, // VK_MEDIA_PLAY_PAUSE
            0xB2 => 2,      // VK_MEDIA_STOP
            0xB0 => 3,      // VK_MEDIA_NEXT_TRACK
            0xB1 => 4,      // VK_MEDIA_PREV_TRACK
            _ => 0,
        };
        if cmd != 0 {
            let hwnd = MAIN_HWND.load(Ordering::SeqCst) as HWND;
            if !hwnd.is_null() {
                // Only take over the media keys while ViewItAll actually has
                // media loaded; otherwise let Windows / other apps handle them.
                let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const App;
                let active = !ptr.is_null()
                    && unsafe { (*ptr).player.as_ref().is_some_and(|p| p.state.is_loaded) };
                if active {
                    // Swallow key auto-repeat: one media action per press.
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    let last_vk = LAST_MEDIA_VK.load(Ordering::Relaxed);
                    let last_tick = LAST_MEDIA_TICK.load(Ordering::Relaxed);
                    if !(last_vk == kb.vkCode && now.saturating_sub(last_tick) < 300) {
                        LAST_MEDIA_VK.store(kb.vkCode, Ordering::Relaxed);
                        LAST_MEDIA_TICK.store(now, Ordering::Relaxed);
                        unsafe {
                            PostMessageW(hwnd, WM_APP_MEDIA, cmd, 0);
                        }
                    }
                    return 1;
                }
            }
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut App;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let app = unsafe { &mut *ptr };

    match msg {
        WM_APP_OPEN_INITIAL => {
            if let Some(path) = app.pending_initial.take() {
                app.open_media_file(path, true);
            }
            0
        }
        WM_APP_MPV_WAKEUP => {
            app.handle_mpv_wakeup();
            0
        }
        WM_APP_TRIM_WAKEUP => {
            app.handle_trim_wakeup();
            0
        }
        WM_APP_UPDATE_WAKEUP => {
            app.handle_update_wakeup();
            0
        }
        WM_APP_PREVIEW_WAKEUP => {
            app.handle_preview_wakeup();
            0
        }
        WM_APP_THUMB_WAKEUP => {
            app.handle_thumb_wakeup();
            0
        }
        WM_APP_MEDIA => {
            app.handle_media_key(wparam as u32);
            0
        }

        WM_APP_COVER_WAKEUP => {
            app.handle_cover_wakeup();
            0
        }
        WM_APPCOMMAND => {
            // GET_APPCOMMAND_LPARAM: HIWORD(lParam) & ~FAPPCOMMAND_MASK (0x0FFF)
            let cmd = ((lparam >> 16) & 0x0FFF) as u32;
            let media = match cmd {
                11 => Some(3), // APPCOMMAND_MEDIA_NEXTTRACK
                12 => Some(4), // APPCOMMAND_MEDIA_PREVTRACK
                13 => Some(2), // APPCOMMAND_MEDIA_STOP
                14 => Some(1), // APPCOMMAND_MEDIA_PLAY_PAUSE
                46 => Some(5), // APPCOMMAND_MEDIA_PLAY
                47 => Some(6), // APPCOMMAND_MEDIA_PAUSE
                _ => None,
            };
            if let Some(m) = media {
                if app.handle_media_key(m) {
                    1
                } else {
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_TIMER => {
            if wparam == TIMER_HUD {
                app.on_timer();
            } else if wparam == TIMER_ANIM {
                app.on_anim_timer();
            } else if wparam == TIMER_TIP {
                app.on_tip_timer();
            }
            0
        }
        WM_SIZE => {
            app.recompute_layout();
            app.update_video_hwnd_bounds();
            let video_tween = app.fs_anim.is_some()
                && app.image.is_none()
                && app.state().is_loaded
                && !app.library_view;
            if video_tween {
                // During the fullscreen tween the video child covers the media
                // area; only the chrome bands need repainting.
                app.invalidate_chrome_bands();
            } else {
                app.invalidate_all();
            }
            if wparam == SIZE_MAXIMIZED as usize {
                // Remember the maximized state as soon as it changes too.
                app.save_window_placement();
            }
            0
        }
        WM_EXITSIZEMOVE => {
            app.save_window_placement();
            0
        }
        WM_MOVE => {
            app.sync_nav_windows();
            0
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam & 0xFFFF) as u32;
            if new_dpi >= 96 && new_dpi != app.dpi {
                app.dpi = new_dpi;
                app.fonts = FontPack::new(new_dpi);
                app.recompute_layout();
                app.update_video_hwnd_bounds();
                app.invalidate_all();
            }
            0
        }
        WM_GETMINMAXINFO => {
            let mmi = unsafe { &mut *(lparam as *mut MINMAXINFO) };
            mmi.ptMinTrackSize.x = app.s(640);
            mmi.ptMinTrackSize.y = app.s(380);
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
            // Read the update region before BeginPaint validates it so we can
            // blit/paint each dirty rectangle with its own small offscreen
            // buffer instead of one huge full-window allocation.
            let rects = unsafe { update_region_rects(hwnd) };
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if rects.is_empty() || rects.len() > 8 {
                app.paint(hdc, ps.rcPaint);
            } else {
                for r in rects {
                    app.paint(hdc, r);
                }
            }
            unsafe { EndPaint(hwnd, &ps) };
            0
        }
        WM_MOUSEMOVE => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            app.on_mouse_move(x, y);
            0
        }
        WM_MOUSELEAVE_MSG => {
            app.mouse_in_window = false;
            app.hide_tooltip();
            app.hide_timeline_preview();
            app.set_nav_target(true, 0.0);
            app.set_nav_target(false, 0.0);
            if app.hover_id != HitId::None {
                app.hover_id = HitId::None;
                app.invalidate_rect(app.layout.top_bar);
                app.invalidate_rect(app.layout.bottom_dock);
                if app.show_right_dock {
                    app.invalidate_rect(app.layout.right_dock);
                }
            }
            if app.layout.filmstrip.h > 0 {
                app.invalidate_rect(app.layout.filmstrip);
            }
            0
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            app.on_lbutton_down(x, y);
            app.sync_loop();
            0
        }
        WM_LBUTTONDBLCLK => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            app.on_lbutton_dblclk(x, y);
            0
        }
        WM_LBUTTONUP => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            app.on_lbutton_up(x);
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) & 0xFFFF) as i16;
            app.on_mouse_wheel(delta);
            0
        }
        WM_SETCURSOR => {
            if app.cursor_hidden {
                return 1;
            }
            if (lparam & 0xFFFF) as u32 == HTCLIENT {
                let mut cur_id = IDC_ARROW;
                let (mx, my) = app.mouse_pos;
                if app.hover_id == HitId::Timeline && app.state().is_loaded {
                    let in_wa = app
                        .layout
                        .workarea
                        .is_some_and(|wa| my >= wa.y - 2 && my <= wa.bottom() + 2);
                    let ws = app.time_to_x(app.trim_start);
                    let we = app.time_to_x(app.trim_end);
                    if in_wa && ((mx - ws).abs() <= 9 || (mx - we).abs() <= 9) {
                        cur_id = IDC_SIZEWE;
                    } else {
                        cur_id = IDC_HAND;
                    }
                } else if app.hover_id == HitId::FilmScrollThumb
                    || matches!(app.drag_mode, DragMode::FilmScroll { .. })
                {
                    // Classic click pointer over the filmstrip scrollbar (no resize arrows).
                    cur_id = IDC_HAND;
                } else if !matches!(app.hover_id, HitId::None | HitId::VideoArea) {
                    cur_id = IDC_HAND;
                }
                unsafe {
                    SetCursor(LoadCursorW(std::ptr::null_mut(), cur_id));
                }
                return 1;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_KEYDOWN => {
            app.on_key_down((wparam & 0xFFFF) as u16);
            app.sync_loop();
            0
        }
        WM_SYSKEYDOWN => {
            // Alt+<key> combinations (VLC-style jumps / track / subtitle keys).
            let vk = (wparam & 0xFFFF) as u16;
            if matches!(vk, VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | 0x56 | 0x42) {
                app.on_key_down(vk);
                app.sync_loop();
                0
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_SYSCHAR => 0,
        WM_DROPFILES => {
            app.on_drop_files(wparam as HDROP);
            0
        }
        WM_CLOSE => {
            if !app.confirm_discard_image() {
                return 0;
            }
            app.save_window_placement();
            if let Some(p) = app.player.as_mut() {
                p.shutdown();
            }
            unsafe {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            unsafe {
                PostQuitMessage(0);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

// ============================================================================
// Fluent modal text prompt (New Album / Open Stream URL): custom-painted dark
// card with a real EDIT child, rounded region + drop shadow.
// ============================================================================
struct UrlDialogState {
    edit_hwnd: HWND,
    result: Option<String>,
    done: bool,
    ok_btn: IRect,
    cancel_btn: IRect,
    close_btn: IRect,
    hover: u8,
    edit_focused: bool,
    brush_bg: HBRUSH,
    fonts: FontPack,
    title: String,
    prompt: String,
    ok_label: String,
    title_h: i32,
    edit_frame: IRect,
    dpi: u32,
}

/// Append " (2)", " (3)" ... when the target file already exists so
/// "Add as New Clip" never silently overwrites an earlier trim.
fn unique_output_path(base: &Path) -> PathBuf {
    if !base.exists() {
        return base.to_path_buf();
    }
    let dir = base.parent().unwrap_or_else(|| Path::new("."));
    let stem = base
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("clip");
    let ext = base.extension().and_then(|e| e.to_str());
    for n in 2..=9999 {
        let name = match ext {
            Some(e) => format!("{} ({}).{}", stem, n, e),
            None => format!("{} ({})", stem, n),
        };
        let cand = dir.join(name);
        if !cand.exists() {
            return cand;
        }
    }
    base.to_path_buf()
}

struct ChoiceDialogState {
    choice: u32,
    done: bool,
    bg_brush: HBRUSH,
}

/// Modal dark-themed dialog with a message and up to three custom buttons.
/// Button ids must be 1..=3. Returns the chosen id, or 0 on Esc / close.
fn show_choice_dialog(
    owner: HWND,
    hinstance: HINSTANCE,
    title: &str,
    message: &str,
    buttons: &[(&str, u32, bool)],
) -> u32 {
    unsafe {
        let cls = to_wide("ViewItAllChoiceDlgClass");
        let bg_brush = CreateSolidBrush(CS6_PANEL);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(choice_dlg_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        RegisterClassExW(&wc);

        let mut owner_rc: RECT = std::mem::zeroed();
        GetWindowRect(owner, &mut owner_rc);
        let dw = 640;
        let dh = 236;
        let dx = owner_rc.left + ((owner_rc.right - owner_rc.left - dw) / 2).max(0);
        let dy = owner_rc.top + ((owner_rc.bottom - owner_rc.top - dh) / 2).max(0);

        let wtitle = to_wide(title);
        let dlg = CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            cls.as_ptr(),
            wtitle.as_ptr(),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            dx,
            dy,
            dw,
            dh,
            owner,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if dlg.is_null() {
            DeleteObject(bg_brush);
            return 0;
        }
        allow_dark_mode_for_window(dlg);
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            dlg,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const i32).cast(),
            4,
        );

        let font = FontPack::new(96);
        let static_cls = to_wide("STATIC");
        let btn_cls = to_wide("BUTTON");
        let msg_w = to_wide(message);
        let msg_ctl = CreateWindowExW(
            0,
            static_cls.as_ptr(),
            msg_w.as_ptr(),
            WS_CHILD | WS_VISIBLE,
            24,
            20,
            dw - 48,
            dh - 104,
            dlg,
            0 as HMENU,
            hinstance,
            std::ptr::null(),
        );
        SendMessageW(msg_ctl, WM_SETFONT, font.ui as WPARAM, 1);

        // Measure button labels and lay them out right-aligned.
        let hdc = GetDC(dlg);
        let mut widths: Vec<i32> = Vec::new();
        for (label, _, _) in buttons {
            let tw = measure_text_width(hdc, label, font.ui_small);
            widths.push((tw + 34).max(104));
        }
        ReleaseDC(dlg, hdc);
        let gap = 10;
        let total: i32 = widths.iter().sum::<i32>() + gap * (widths.len() as i32 - 1).max(0);
        let mut bx = dw - 24 - total;
        let by = dh - 58;
        let bh = 32;
        let mut default_btn: HWND = std::ptr::null_mut();
        for (i, (label, id, is_default)) in buttons.iter().enumerate() {
            let bl = to_wide(label);
            let style = WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | if *is_default {
                    BS_DEFPUSHBUTTON as u32
                } else {
                    BS_PUSHBUTTON as u32
                };
            let btn = CreateWindowExW(
                0,
                btn_cls.as_ptr(),
                bl.as_ptr(),
                style,
                bx,
                by,
                widths[i],
                bh,
                dlg,
                (100 + *id) as usize as HMENU,
                hinstance,
                std::ptr::null(),
            );
            SendMessageW(btn, WM_SETFONT, font.ui_small as WPARAM, 1);
            if *is_default {
                default_btn = btn;
            }
            bx += widths[i] + gap;
        }

        let mut st = ChoiceDialogState {
            choice: 0,
            done: false,
            bg_brush,
        };
        SetWindowLongPtrW(
            dlg,
            GWLP_USERDATA,
            (&mut st as *mut ChoiceDialogState) as isize,
        );

        EnableWindow(owner, 0);
        ShowWindow(dlg, SW_SHOW);
        if !default_btn.is_null() {
            SetFocus(default_btn);
        }

        let mut msg: MSG = std::mem::zeroed();
        while !st.done && GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            // Standard dialog keyboard handling: Tab / Shift+Tab switch focus,
            // Enter presses the default button and Esc cancels.
            if IsDialogMessageW(dlg, &msg) != 0 {
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let result = st.choice;
        EnableWindow(owner, 1);
        SetForegroundWindow(owner);
        DestroyWindow(dlg);
        DeleteObject(bg_brush);
        result
    }
}

unsafe extern "system" fn choice_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut ChoiceDialogState;
    if !ptr.is_null() {
        let st = unsafe { &mut *ptr };
        match msg {
            WM_COMMAND => {
                let id = (wparam & 0xFFFF) as u32;
                if (101..=103).contains(&id) {
                    st.choice = id - 100;
                    st.done = true;
                    return 0;
                }
                if id == IDOK as u32 || id == IDCANCEL as u32 {
                    st.choice = 0;
                    st.done = true;
                    return 0;
                }
            }
            WM_CLOSE => {
                st.choice = 0;
                st.done = true;
                return 0;
            }
            WM_ERASEBKGND => {
                let hdc = wparam as HDC;
                unsafe {
                    let mut rc: RECT = std::mem::zeroed();
                    GetClientRect(hwnd, &mut rc);
                    FillRect(hdc, &rc, st.bg_brush);
                }
                return 1;
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORDLG => {
                let hdc = wparam as HDC;
                unsafe {
                    SetTextColor(hdc, CS6_TEXT_BRIGHT);
                    SetBkColor(hdc, CS6_PANEL);
                }
                return st.bg_brush as LRESULT;
            }
            _ => {}
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Export a Library tab (favourites or an album) into `<root>/<name>/`:
/// copies every existing item and writes an `<name>.m3u8` playlist next to
/// them (file names only, so the folder can be moved as a unit).
fn export_library_items(items: &[PathBuf], name: &str, root: &Path) -> Result<(usize, PathBuf), String> {
    let safe: String = name
        .chars()
        .map(|c| {
            if "<>:\"/\\|?*".contains(c) || (c as u32) < 32 {
                '_'
            } else {
                c
            }
        })
        .collect();
    let safe = safe.trim().trim_end_matches('.').to_string();
    let safe = if safe.is_empty() { "Album".to_string() } else { safe };
    let dest_dir = root.join(&safe);
    std::fs::create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
    let mut copied = 0usize;
    let mut used = HashSet::new();
    let mut playlist_text = String::from("#EXTM3U\n");
    for src in items {
        if !src.is_file() {
            continue;
        }
        let Some(base) = src.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        // Two items with the same file name (from different folders) must not
        // overwrite each other in the exported folder.
        let mut fname = base.to_string();
        if !used.insert(fname.to_lowercase()) {
            let stem = Path::new(base).file_stem().and_then(|s| s.to_str()).unwrap_or(base);
            let ext = Path::new(base).extension().and_then(|s| s.to_str());
            let mut n = 2;
            loop {
                let cand = match ext {
                    Some(e) => format!("{} ({}).{}", stem, n, e),
                    None => format!("{} ({})", stem, n),
                };
                if used.insert(cand.to_lowercase()) {
                    fname = cand;
                    break;
                }
                n += 1;
            }
        }
        if std::fs::copy(src, dest_dir.join(&fname)).is_ok() {
            copied += 1;
            playlist_text.push_str(&fname);
            playlist_text.push('\n');
        }
    }
    std::fs::write(dest_dir.join(format!("{}.m3u8", safe)), playlist_text).map_err(|e| e.to_string())?;
    Ok((copied, dest_dir))
}

fn intersect_rect(a: IRect, b: IRect) -> IRect {
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = a.right().min(b.right());
    let y2 = a.bottom().min(b.bottom());
    IRect::new(x1, y1, (x2 - x1).max(0), (y2 - y1).max(0))
}

/// Put a 24-bit bottom-up DIB of `img` on the clipboard (CF_DIB).
fn copy_rgba_to_clipboard(hwnd: HWND, img: &image::RgbaImage) -> bool {
    let w = img.width() as i32;
    let h = img.height() as i32;
    if w <= 0 || h <= 0 {
        return false;
    }
    let stride = ((w * 3 + 3) & !3) as usize;
    let pixel_bytes = stride * h as usize;
    let total = 40 + pixel_bytes;
    let mut buf = vec![0u8; total];
    buf[0..4].copy_from_slice(&40i32.to_le_bytes());
    buf[4..8].copy_from_slice(&w.to_le_bytes());
    buf[8..12].copy_from_slice(&h.to_le_bytes());
    buf[12..14].copy_from_slice(&1u16.to_le_bytes());
    buf[14..16].copy_from_slice(&24u16.to_le_bytes());
    buf[16..20].copy_from_slice(&0i32.to_le_bytes());
    buf[20..24].copy_from_slice(&(pixel_bytes as i32).to_le_bytes());
    for y in 0..h {
        let src_y = (h - 1 - y) as u32;
        let row = 40 + y as usize * stride;
        for x in 0..w {
            let p = img.get_pixel(x as u32, src_y).0;
            let o = row + x as usize * 3;
            buf[o] = p[2];
            buf[o + 1] = p[1];
            buf[o + 2] = p[0];
        }
    }
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return false;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total);
        if hmem.is_null() {
            CloseClipboard();
            return false;
        }
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(buf.as_ptr(), ptr, total);
        GlobalUnlock(hmem);
        let ok = !SetClipboardData(8, hmem).is_null(); // CF_DIB
        if !ok {
            GlobalFree(hmem);
        }
        CloseClipboard();
        ok
    }
}

fn copy_text_to_clipboard(hwnd: HWND, text: &str) -> bool {
    let wide = to_wide(text);
    let bytes = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return false;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if hmem.is_null() {
            CloseClipboard();
            return false;
        }
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        GlobalUnlock(hmem);
        let ok = !SetClipboardData(13, hmem).is_null(); // CF_UNICODETEXT
        if !ok {
            GlobalFree(hmem);
        }
        CloseClipboard();
        ok
    }
}

/// Modal dark Fluent text prompt used for "New Album" and "Open Stream URL".
fn show_fluent_text_modal(
    owner: HWND,
    hinstance: HINSTANCE,
    dlg_title: &str,
    prompt: &str,
    initial: &str,
    ok_label: &str,
) -> Option<String> {
    unsafe {
        let dpi = {
            let d = GetDpiForWindow(owner);
            if d == 0 { 96 } else { d }
        };
        let sc = |px: i32| (px * dpi as i32 + 48) / 96;
        let cls = to_wide("ViewItAllTextDlgClass");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(url_dlg_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        RegisterClassExW(&wc);

        let fonts = FontPack::new(dpi);
        let pad = sc(20);
        let title_h = sc(46);
        let prompt_h = if prompt.is_empty() { 0 } else { sc(24) };
        let edit_y = title_h + sc(2) + prompt_h;
        let edit_h = sc(36);
        let btn_h = sc(34);
        let btn_y = edit_y + edit_h + sc(16);
        let dw = sc(420);
        let dh = btn_y + btn_h + sc(16);

        let ok_w = sc(96);
        let cancel_w = sc(88);
        let ok_btn = IRect::new(dw - pad - ok_w, btn_y, ok_w, btn_h);
        let cancel_btn = IRect::new(ok_btn.x - sc(8) - cancel_w, btn_y, cancel_w, btn_h);
        let close_btn = IRect::new(dw - sc(14) - sc(28), sc(9), sc(28), sc(28));
        let edit_frame = IRect::new(pad, edit_y, dw - pad * 2, edit_h);

        let mut owner_rc: RECT = std::mem::zeroed();
        GetWindowRect(owner, &mut owner_rc);
        let dx = owner_rc.left + (owner_rc.right - owner_rc.left - dw) / 2;
        let dy = owner_rc.top + (owner_rc.bottom - owner_rc.top - dh) / 2;

        let wtitle = to_wide(dlg_title);
        let dlg = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            cls.as_ptr(),
            wtitle.as_ptr(),
            WS_POPUP,
            dx,
            dy,
            dw,
            dh,
            owner,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if dlg.is_null() {
            return None;
        }
        let rad = sc(12);
        let rgn = CreateRoundRectRgn(0, 0, dw + 1, dh + 1, rad, rad);
        SetWindowRgn(dlg, rgn, 0);
        allow_dark_mode_for_window(dlg);
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            dlg,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const i32).cast(),
            4,
        );

        let edit_cls = to_wide("EDIT");
        let edit_x = edit_frame.x + sc(8);
        let edit_w = (edit_frame.w - sc(16)).max(sc(20));
        let edit_text_h = sc(20);
        let edit_child_y = edit_frame.y + (edit_frame.h - edit_text_h) / 2;
        let edit = CreateWindowExW(
            0,
            edit_cls.as_ptr(),
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32,
            edit_x,
            edit_child_y,
            edit_w,
            edit_text_h,
            dlg,
            101 as HMENU,
            hinstance,
            std::ptr::null(),
        );
        SendMessageW(edit, WM_SETFONT, fonts.ui as WPARAM, 1);
        let init_w = to_wide(initial);
        SetWindowTextW(edit, init_w.as_ptr());

        let mut st = UrlDialogState {
            edit_hwnd: edit,
            result: None,
            done: false,
            ok_btn,
            cancel_btn,
            close_btn,
            hover: 0,
            edit_focused: true,
            brush_bg: CreateSolidBrush(rgb(24, 24, 29)),
            fonts,
            title: dlg_title.to_string(),
            prompt: prompt.to_string(),
            ok_label: ok_label.to_string(),
            title_h,
            edit_frame,
            dpi,
        };
        SetWindowLongPtrW(dlg, GWLP_USERDATA, (&mut st as *mut UrlDialogState) as isize);

        EnableWindow(owner, 0);
        ShowWindow(dlg, SW_SHOW);
        SetForegroundWindow(dlg);
        SetFocus(edit);
        SendMessageW(edit, 0x00B1, 0, -1); // EM_SETSEL: select the initial text

        let mut msg: MSG = std::mem::zeroed();
        while !st.done && GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if msg.message == WM_KEYDOWN && msg.wParam == VK_RETURN as usize {
                SendMessageW(dlg, WM_COMMAND, 1, 0);
                continue;
            }
            if msg.message == WM_KEYDOWN && msg.wParam == VK_ESCAPE as usize {
                SendMessageW(dlg, WM_COMMAND, 2, 0);
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        EnableWindow(owner, 1);
        SetForegroundWindow(owner);
        DestroyWindow(dlg);
        DeleteObject(st.brush_bg);
        st.result
    }
}

/// Simple modal text prompt used for "New Album".
fn show_text_input_modal(
    owner: HWND,
    hinstance: HINSTANCE,
    dlg_title: &str,
    prompt: &str,
    initial: &str,
    ok_label: &str,
) -> Option<String> {
    show_fluent_text_modal(owner, hinstance, dlg_title, prompt, initial, ok_label)
}

fn show_url_input_modal(owner: HWND, hinstance: HINSTANCE) -> Option<String> {
    show_fluent_text_modal(owner, hinstance, "Open Stream URL", "", "", "Play")
}

unsafe extern "system" fn url_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut UrlDialogState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let st = unsafe { &mut *ptr };
    match msg {
        WM_COMMAND => {
            let code = ((wparam >> 16) & 0xFFFF) as u16;
            if lparam == 0 {
                match wparam & 0xFFFF {
                    1 => {
                        let len = unsafe { GetWindowTextLengthW(st.edit_hwnd) };
                        if len > 0 {
                            let mut buf = vec![0u16; (len + 1) as usize];
                            unsafe {
                                GetWindowTextW(st.edit_hwnd, buf.as_mut_ptr(), len + 1);
                            }
                            if let Ok(s) = String::from_utf16(&buf[..len as usize]) {
                                let t = s.trim().to_string();
                                if !t.is_empty() {
                                    st.result = Some(t);
                                    st.done = true;
                                }
                            }
                        }
                    }
                    2 => st.done = true,
                    _ => {}
                }
            } else if code == 0x0100 || code == 0x0200 || code == 0x0300 {
                // EN_SETFOCUS / EN_KILLFOCUS / EN_CHANGE on the edit field.
                if code != 0x0300 {
                    st.edit_focused = code == 0x0100;
                }
                unsafe {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
            }
            0
        }
        WM_CLOSE => {
            st.done = true;
            0
        }
        WM_ERASEBKGND => 1,
        WM_SIZE => {
            let w = (lparam & 0xFFFF) as i32;
            let h = ((lparam >> 16) & 0xFFFF) as i32;
            let rad = (12 * st.dpi as i32 + 48) / 96;
            let rgn = unsafe { CreateRoundRectRgn(0, 0, w + 1, h + 1, rad, rad) };
            unsafe {
                SetWindowRgn(hwnd, rgn, 1);
            }
            0
        }
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: (lparam & 0xFFFF) as i16 as i32,
                y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
            };
            unsafe {
                ScreenToClient(hwnd, &mut pt);
            }
            if pt.y < st.title_h && !st.close_btn.contains(pt.x, pt.y) {
                return HTCAPTION as LRESULT;
            }
            HTCLIENT as LRESULT
        }
        WM_MOUSEMOVE => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let hov = if st.ok_btn.contains(x, y) {
                1
            } else if st.cancel_btn.contains(x, y) {
                2
            } else if st.close_btn.contains(x, y) {
                3
            } else {
                0
            };
            if hov != st.hover {
                st.hover = hov;
                unsafe {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
            }
            unsafe {
                let mut tme: TRACKMOUSEEVENT = std::mem::zeroed();
                tme.cbSize = std::mem::size_of::<TRACKMOUSEEVENT>() as u32;
                tme.dwFlags = TME_LEAVE;
                tme.hwndTrack = hwnd;
                TrackMouseEvent(&mut tme);
            }
            0
        }
        WM_MOUSELEAVE_MSG => {
            if st.hover != 0 {
                st.hover = 0;
                unsafe {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
            }
            0
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            if st.ok_btn.contains(x, y) {
                if unsafe { GetWindowTextLengthW(st.edit_hwnd) } > 0 {
                    unsafe {
                        SendMessageW(hwnd, WM_COMMAND, 1, 0);
                    }
                }
            } else if st.cancel_btn.contains(x, y) || st.close_btn.contains(x, y) {
                unsafe {
                    SendMessageW(hwnd, WM_COMMAND, 2, 0);
                }
            }
            0
        }
        WM_CTLCOLOREDIT => {
            let hdc = wparam as HDC;
            unsafe {
                SetTextColor(hdc, CS6_TEXT_BRIGHT);
                SetBkColor(hdc, rgb(24, 24, 29));
            }
            st.brush_bg as LRESULT
        }
        WM_PAINT => unsafe {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;
            let sc = |px: i32| (px * st.dpi as i32 + 48) / 96;
            let rad = sc(12);
            fill_rect(hdc, IRect::new(0, 0, w, h), rgb(31, 31, 36));
            for i in 0..sc(1).max(1) {
                stroke_round_rect(
                    hdc,
                    IRect::new(i, i, w - 2 * i, h - 2 * i),
                    (rad - i).max(1),
                    rgb(64, 62, 72),
                    1,
                );
            }
            let pad = sc(20);
            let title_r = IRect::new(
                pad,
                sc(10),
                (w - pad - st.close_btn.w - sc(8)).max(0),
                sc(30),
            );
            draw_text(
                hdc,
                title_r,
                &st.title,
                st.fonts.ui_title,
                CS6_TEXT_BRIGHT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            let cb = st.close_btn;
            if st.hover == 3 {
                fill_round_rect_alpha(hdc, cb, sc(7), rgb(255, 255, 255), 0.10);
            }
            draw_text(
                hdc,
                cb,
                "✕",
                st.fonts.ui_small,
                if st.hover == 3 { CS6_TEXT_BRIGHT } else { CS6_TEXT_DIM },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            if !st.prompt.is_empty() {
                let pr = IRect::new(pad, sc(48), (w - pad * 2).max(0), sc(20));
                draw_text(
                    hdc,
                    pr,
                    &st.prompt,
                    st.fonts.ui,
                    CS6_TEXT_DIM,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                );
            }
            let ef = st.edit_frame;
            fill_round_rect(hdc, ef, sc(8), rgb(24, 24, 29));
            let ef_col = if st.edit_focused {
                accent()
            } else {
                rgb(66, 64, 74)
            };
            stroke_round_rect(hdc, ef, sc(8), ef_col, if st.edit_focused { 2 } else { 1 });
            let ob = st.ok_btn;
            let ok_enabled = GetWindowTextLengthW(st.edit_hwnd) > 0;
            if ok_enabled {
                let ok_bg = if st.hover == 1 {
                    blend_rgb(accent(), rgb(255, 255, 255), 0.14)
                } else {
                    accent()
                };
                fill_round_rect(hdc, ob, ob.h / 2, ok_bg);
            } else {
                fill_round_rect_alpha(hdc, ob, ob.h / 2, rgb(255, 255, 255), 0.06);
            }
            draw_text(
                hdc,
                ob,
                &st.ok_label,
                st.fonts.ui_bold,
                if ok_enabled {
                    rgb(20, 17, 22)
                } else {
                    CS6_TEXT_DISABLED
                },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            let cn = st.cancel_btn;
            if st.hover == 2 {
                fill_round_rect_alpha(hdc, cn, cn.h / 2, rgb(255, 255, 255), 0.10);
            } else {
                fill_round_rect_alpha(hdc, cn, cn.h / 2, rgb(255, 255, 255), 0.05);
            }
            stroke_round_rect(hdc, cn, cn.h / 2, rgb(72, 70, 80), 1);
            draw_text(
                hdc,
                cn,
                "Cancel",
                st.fonts.ui,
                CS6_TEXT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            EndPaint(hwnd, &ps);
            0
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
// ============================================================================
// Settings dialog (dark Fluent modal, drawn with the same glass palette)
// ============================================================================
const SET_DONE: u8 = 1;
const SET_RESET: u8 = 2;
const SET_CLOSE: u8 = 3;
const SET_SWATCH0: u8 = 10; // 10..=14
const SET_SLIDER: u8 = 20;
const SET_TGL_BACKDROP: u8 = 30;
const SET_TGL_LOOP: u8 = 31;
const SET_TGL_SHUFFLE: u8 = 38;
const SET_TGL_AUTOPLAY: u8 = 39;
const SET_TGL_AUTOHIDE: u8 = 32;
const SET_TGL_TRIMLOOP: u8 = 33;
const SET_TGL_TOPMOST: u8 = 34;
const SET_TGL_REMEMBER: u8 = 35;
const SET_TGL_UPDATES: u8 = 36;
const SET_TGL_THUMBS: u8 = 37;
const SET_SEG_TILES: u8 = 40;
const SET_SEG_DETAILS: u8 = 41;

struct SettingsLayout {
    w: i32,
    h: i32,
    title_h: i32,
    close_btn: IRect,
    done_btn: IRect,
    reset_btn: IRect,
    sec_appearance: IRect,
    sec_playback: IRect,
    sec_window: IRect,
    lbl_accent: IRect,
    swatches: [IRect; 5],
    lbl_opacity: IRect,
    slider: IRect,
    val_opacity: IRect,
    lbl_glow: IRect,
    tgl_glow: IRect,
    lbl_lib_layout: IRect,
    seg_tiles: IRect,
    seg_details: IRect,
    lbl_loop: IRect,
    tgl_loop: IRect,
    lbl_shuffle: IRect,
    tgl_shuffle: IRect,
    lbl_autoplay: IRect,
    tgl_autoplay: IRect,
    lbl_autohide: IRect,
    tgl_autohide: IRect,
    lbl_trimloop: IRect,
    tgl_trimloop: IRect,
    lbl_topmost: IRect,
    tgl_topmost: IRect,
    lbl_remember: IRect,
    tgl_remember: IRect,
    lbl_updates: IRect,
    tgl_updates: IRect,
    lbl_thumbs: IRect,
    tgl_thumbs: IRect,
}

fn settings_layout(dpi: u32) -> SettingsLayout {
    let sc = |px: i32| (px * dpi as i32 + 48) / 96;
    let w = sc(560);
    let pad = sc(22);
    let row_h = sc(32);
    let sec_h = sc(28);
    let sw_w = sc(42);
    let sw_h = sc(24);
    let right = w - pad;
    let mut y = sc(54);

    let title_h = sc(46);
    let close_btn = IRect::new(w - sc(14) - sc(28), sc(9), sc(28), sc(28));

    let sec_appearance = IRect::new(pad, y, w - pad * 2, sec_h);
    y += sec_h + sc(2);
    let lbl_accent = IRect::new(pad, y, sc(200), row_h);
    let sw_w_hit = sc(28);
    let sw_gap = sc(4);
    let sw_total = 5 * sw_w_hit + 4 * sw_gap;
    let sw_start = right - sw_total;
    let swatches: [IRect; 5] = std::array::from_fn(|i| {
        IRect::new(
            sw_start + i as i32 * (sw_w_hit + sw_gap),
            y,
            sw_w_hit,
            row_h,
        )
    });
    y += row_h;

    let lbl_opacity = IRect::new(pad, y, sc(200), row_h);
    let val_w = sc(44);
    let val_opacity = IRect::new(right - val_w, y, val_w, row_h);
    let slider_w = sc(168);
    let slider = IRect::new(
        right - val_w - sc(10) - slider_w,
        y,
        slider_w,
        row_h,
    );
    y += row_h;

    let lbl_glow = IRect::new(pad, y, sc(300), row_h);
    let tgl_glow = IRect::new(right - sw_w, y + (row_h - sw_h) / 2, sw_w, sw_h);
    y += row_h;

    let lbl_lib_layout = IRect::new(pad, y, sc(240), row_h);
    let seg_h = sc(28);
    let seg_w = sc(68);
    let seg_gap = sc(2);
    let seg_x = right - (seg_w * 2 + seg_gap);
    let seg_tiles = IRect::new(seg_x, y + (row_h - seg_h) / 2, seg_w, seg_h);
    let seg_details = IRect::new(
        seg_x + seg_w + seg_gap,
        y + (row_h - seg_h) / 2,
        seg_w,
        seg_h,
    );
    y += row_h + sc(10);

    let sec_playback = IRect::new(pad, y, w - pad * 2, sec_h);
    y += sec_h + sc(2);
    let lbl_loop = IRect::new(pad, y, sc(320), row_h);
    let tgl_loop = IRect::new(right - sw_w, y + (row_h - sw_h) / 2, sw_w, sw_h);
    y += row_h;

    let lbl_shuffle = IRect::new(pad, y, sc(320), row_h);
    let tgl_shuffle = IRect::new(right - sw_w, y + (row_h - sw_h) / 2, sw_w, sw_h);
    y += row_h;

    let lbl_autoplay = IRect::new(pad, y, sc(320), row_h);
    let tgl_autoplay = IRect::new(right - sw_w, y + (row_h - sw_h) / 2, sw_w, sw_h);
    y += row_h;

    let lbl_autohide = IRect::new(pad, y, sc(340), row_h);
    let tgl_autohide = IRect::new(right - sw_w, y + (row_h - sw_h) / 2, sw_w, sw_h);
    y += row_h;

    let lbl_trimloop = IRect::new(pad, y, sc(300), row_h);
    let tgl_trimloop = IRect::new(right - sw_w, y + (row_h - sw_h) / 2, sw_w, sw_h);
    y += row_h + sc(10);

    let sec_window = IRect::new(pad, y, w - pad * 2, sec_h);
    y += sec_h + sc(2);
    let lbl_topmost = IRect::new(pad, y, sc(320), row_h);
    let tgl_topmost = IRect::new(right - sw_w, y + (row_h - sw_h) / 2, sw_w, sw_h);
    y += row_h;

    let lbl_remember = IRect::new(pad, y, sc(360), row_h);
    let tgl_remember = IRect::new(right - sw_w, y + (row_h - sw_h) / 2, sw_w, sw_h);
    y += row_h;

    let lbl_updates = IRect::new(pad, y, sc(320), row_h);
    let tgl_updates = IRect::new(right - sw_w, y + (row_h - sw_h) / 2, sw_w, sw_h);
    y += row_h;

    let lbl_thumbs = IRect::new(pad, y, sc(360), row_h);
    let tgl_thumbs = IRect::new(right - sw_w, y + (row_h - sw_h) / 2, sw_w, sw_h);
    y += row_h + sc(14);

    let btn_h = sc(34);
    let done_w = sc(92);
    let reset_w = sc(150);
    let done_btn = IRect::new(right - done_w, y, done_w, btn_h);
    let reset_btn = IRect::new(pad, y, reset_w, btn_h);
    let h = y + btn_h + sc(18);

    SettingsLayout {
        w,
        h,
        title_h,
        close_btn,
        done_btn,
        reset_btn,
        sec_appearance,
        sec_playback,
        sec_window,
        lbl_accent,
        swatches,
        lbl_opacity,
        slider,
        val_opacity,
        lbl_glow,
        tgl_glow,
        lbl_lib_layout,
        seg_tiles,
        seg_details,
        lbl_loop,
        tgl_loop,
        lbl_shuffle,
        tgl_shuffle,
        lbl_autoplay,
        tgl_autoplay,
        lbl_autohide,
        tgl_autohide,
        lbl_trimloop,
        tgl_trimloop,
        lbl_topmost,
        tgl_topmost,
        lbl_remember,
        tgl_remember,
        lbl_updates,
        tgl_updates,
        lbl_thumbs,
        tgl_thumbs,
    }
}

struct SettingsDlgState {
    prefs: crate::settings::Prefs,
    explorer_thumbs: bool,
    has_thumb_dll: bool,
    done: bool,
    hover: u8,
    drag_slider: bool,
    brush_bg: HBRUSH,
    fonts: FontPack,
    dpi: u32,
    layout: SettingsLayout,
}

fn settings_commit(st: &mut SettingsDlgState) {
    st.prefs.save();
    crate::gdi::apply_appearance(&st.prefs);
}

fn settings_hit(st: &SettingsDlgState, x: i32, y: i32) -> u8 {
    let l = &st.layout;
    if l.close_btn.contains(x, y) {
        return SET_CLOSE;
    }
    if l.done_btn.contains(x, y) {
        return SET_DONE;
    }
    if l.reset_btn.contains(x, y) {
        return SET_RESET;
    }
    for (i, r) in l.swatches.iter().enumerate() {
        if r.contains(x, y) {
            return SET_SWATCH0 + i as u8;
        }
    }
    if l.slider.contains(x, y) {
        return SET_SLIDER;
    }
    let toggles = [
        (l.tgl_glow, SET_TGL_BACKDROP),
        (l.tgl_loop, SET_TGL_LOOP),
        (l.tgl_shuffle, SET_TGL_SHUFFLE),
        (l.tgl_autoplay, SET_TGL_AUTOPLAY),
        (l.tgl_autohide, SET_TGL_AUTOHIDE),
        (l.tgl_trimloop, SET_TGL_TRIMLOOP),
        (l.tgl_topmost, SET_TGL_TOPMOST),
        (l.tgl_remember, SET_TGL_REMEMBER),
        (l.tgl_updates, SET_TGL_UPDATES),
        (l.tgl_thumbs, SET_TGL_THUMBS),
    ];
    for (r, id) in toggles {
        if r.contains(x, y) {
            return id;
        }
    }
    if l.seg_tiles.contains(x, y) {
        return SET_SEG_TILES;
    }
    if l.seg_details.contains(x, y) {
        return SET_SEG_DETAILS;
    }
    0
}

fn settings_apply_slider(st: &mut SettingsDlgState, x: i32) {
    let r = st.layout.slider;
    let ratio = ((x - r.x) as f32 / r.w.max(1) as f32).clamp(0.0, 1.0);
    let raw = 50.0 + ratio * 50.0;
    let pct = ((raw / 5.0).round() * 5.0).clamp(50.0, 100.0) as u8;
    if st.prefs.panel_opacity != pct {
        st.prefs.panel_opacity = pct;
        settings_commit(st);
    }
}

fn settings_click(st: &mut SettingsDlgState, id: u8, x: i32) {
    match id {
        SET_DONE | SET_CLOSE => st.done = true,
        SET_RESET => {
            st.prefs = crate::settings::Prefs::default();
            settings_commit(st);
        }
        SET_SWATCH0..=14 => {
            let idx = (id - SET_SWATCH0) as usize;
            if let Some((_, _, _)) = ACCENT_OPTIONS.get(idx) {
                st.prefs.accent = ACCENT_OPTIONS[idx].0.to_string();
                settings_commit(st);
            }
        }
        SET_SLIDER => {
            st.drag_slider = true;
            settings_apply_slider(st, x);
        }
        SET_TGL_BACKDROP => {
            st.prefs.backdrop_glow = !st.prefs.backdrop_glow;
            settings_commit(st);
        }
        SET_TGL_LOOP => {
            st.prefs.loop_video = !st.prefs.loop_video;
            settings_commit(st);
        }
        SET_TGL_SHUFFLE => {
            st.prefs.shuffle = !st.prefs.shuffle;
            settings_commit(st);
        }
        SET_TGL_AUTOPLAY => {
            st.prefs.autoplay_next = !st.prefs.autoplay_next;
            settings_commit(st);
        }
        SET_TGL_AUTOHIDE => {
            st.prefs.autohide_controls = !st.prefs.autohide_controls;
            settings_commit(st);
        }
        SET_TGL_TRIMLOOP => {
            st.prefs.trim_loop_preview = !st.prefs.trim_loop_preview;
            settings_commit(st);
        }
        SET_TGL_TOPMOST => {
            st.prefs.always_on_top = !st.prefs.always_on_top;
            settings_commit(st);
        }
        SET_TGL_REMEMBER => {
            st.prefs.remember_placement = !st.prefs.remember_placement;
            settings_commit(st);
        }
        SET_TGL_UPDATES => {
            st.prefs.check_updates_startup = !st.prefs.check_updates_startup;
            settings_commit(st);
        }
        SET_TGL_THUMBS => {
            if st.explorer_thumbs {
                unregister_user_video_thumbnails();
                st.explorer_thumbs = false;
            } else if let Some(dll_path) = find_thumb_provider_dll() {
                if register_user_video_thumbnails(&dll_path) {
                    st.explorer_thumbs = true;
                }
            }
        }
        SET_SEG_TILES => {
            st.prefs.library_tiles = true;
            settings_commit(st);
        }
        SET_SEG_DETAILS => {
            st.prefs.library_tiles = false;
            settings_commit(st);
        }
        _ => {}
    }
}

fn show_settings_modal(owner: HWND, hinstance: HINSTANCE) {
    unsafe {
        let dpi = {
            let d = GetDpiForWindow(owner);
            if d == 0 { 96 } else { d }
        };
        let cls = to_wide("ViewItAllSettingsDlgClass");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(settings_dlg_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        RegisterClassExW(&wc);

        let layout = settings_layout(dpi);
        let mut owner_rc: RECT = std::mem::zeroed();
        GetWindowRect(owner, &mut owner_rc);
        let dx = owner_rc.left + (owner_rc.right - owner_rc.left - layout.w) / 2;
        let dy = owner_rc.top + (owner_rc.bottom - owner_rc.top - layout.h) / 2;
        let wtitle = to_wide("Settings");
        let dlg = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            cls.as_ptr(),
            wtitle.as_ptr(),
            WS_POPUP,
            dx,
            dy,
            layout.w,
            layout.h,
            owner,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if dlg.is_null() {
            return;
        }
        let sc = |px: i32| (px * dpi as i32 + 48) / 96;
        let rad = sc(12);
        let rgn = CreateRoundRectRgn(0, 0, layout.w + 1, layout.h + 1, rad, rad);
        SetWindowRgn(dlg, rgn, 0);
        allow_dark_mode_for_window(dlg);
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            dlg,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const i32).cast(),
            4,
        );

        let mut st = SettingsDlgState {
            prefs: crate::settings::Prefs::load(),
            explorer_thumbs: is_explorer_video_thumbnails_enabled(),
            has_thumb_dll: find_thumb_provider_dll().is_some(),
            done: false,
            hover: 0,
            drag_slider: false,
            brush_bg: CreateSolidBrush(rgb(31, 31, 36)),
            fonts: FontPack::new(dpi),
            dpi,
            layout,
        };
        SetWindowLongPtrW(dlg, GWLP_USERDATA, (&mut st as *mut SettingsDlgState) as isize);

        EnableWindow(owner, 0);
        ShowWindow(dlg, SW_SHOW);
        SetForegroundWindow(dlg);

        let mut msg: MSG = std::mem::zeroed();
        while !st.done && GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if msg.message == WM_KEYDOWN
                && (msg.wParam == VK_ESCAPE as usize || msg.wParam == VK_RETURN as usize)
            {
                st.done = true;
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        EnableWindow(owner, 1);
        SetForegroundWindow(owner);
        DestroyWindow(dlg);
        DeleteObject(st.brush_bg);
    }
}

unsafe extern "system" fn settings_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut SettingsDlgState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let st = unsafe { &mut *ptr };
    match msg {
        WM_CLOSE => {
            st.done = true;
            0
        }
        WM_ERASEBKGND => 1,
        WM_SIZE => {
            let w = (lparam & 0xFFFF) as i32;
            let h = ((lparam >> 16) & 0xFFFF) as i32;
            let rad = (12 * st.dpi as i32 + 48) / 96;
            let rgn = unsafe { CreateRoundRectRgn(0, 0, w + 1, h + 1, rad, rad) };
            unsafe {
                SetWindowRgn(hwnd, rgn, 1);
            }
            0
        }
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: (lparam & 0xFFFF) as i16 as i32,
                y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
            };
            unsafe {
                ScreenToClient(hwnd, &mut pt);
            }
            if pt.y < st.layout.title_h && !st.layout.close_btn.contains(pt.x, pt.y) {
                return HTCAPTION as LRESULT;
            }
            HTCLIENT as LRESULT
        }
        WM_MOUSEMOVE => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            if st.drag_slider {
                settings_apply_slider(st, x);
                unsafe {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
            } else {
                let hov = settings_hit(st, x, y);
                if hov != st.hover {
                    st.hover = hov;
                    unsafe {
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                }
            }
            unsafe {
                let mut tme: TRACKMOUSEEVENT = std::mem::zeroed();
                tme.cbSize = std::mem::size_of::<TRACKMOUSEEVENT>() as u32;
                tme.dwFlags = TME_LEAVE;
                tme.hwndTrack = hwnd;
                TrackMouseEvent(&mut tme);
            }
            0
        }
        WM_MOUSELEAVE_MSG => {
            if st.hover != 0 {
                st.hover = 0;
                unsafe {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
            }
            0
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let id = settings_hit(st, x, y);
            settings_click(st, id, x);
            if id == SET_SLIDER {
                unsafe {
                    SetCapture(hwnd);
                }
            }
            if st.done {
                unsafe {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
            } else {
                unsafe {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
            }
            0
        }
        WM_LBUTTONUP => {
            if st.drag_slider {
                st.drag_slider = false;
                unsafe {
                    ReleaseCapture();
                }
            }
            0
        }
        WM_PAINT => unsafe {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;
            let sc = |px: i32| (px * st.dpi as i32 + 48) / 96;
            let rad = sc(12);
            let l = &st.layout;
            fill_rect(hdc, IRect::new(0, 0, w, h), rgb(31, 31, 36));
            for i in 0..sc(1).max(1) {
                stroke_round_rect(
                    hdc,
                    IRect::new(i, i, w - 2 * i, h - 2 * i),
                    (rad - i).max(1),
                    rgb(64, 62, 72),
                    1,
                );
            }
            let pad = sc(22);
            let title_r = IRect::new(
                pad,
                sc(10),
                (w - pad - l.close_btn.w - sc(8)).max(0),
                sc(30),
            );
            draw_text(
                hdc,
                title_r,
                "Settings",
                st.fonts.ui_title,
                CS6_TEXT_BRIGHT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            let cb = l.close_btn;
            if st.hover == SET_CLOSE {
                fill_round_rect_alpha(hdc, cb, sc(7), rgb(255, 255, 255), 0.10);
            }
            draw_text(
                hdc,
                cb,
                "✕",
                st.fonts.ui_small,
                if st.hover == SET_CLOSE {
                    CS6_TEXT_BRIGHT
                } else {
                    CS6_TEXT_DIM
                },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );

            // Section headers with a quiet hairline to the right.
            for (hr, label) in [
                (l.sec_appearance, "Appearance"),
                (l.sec_playback, "Playback"),
                (l.sec_window, "Window & system"),
            ] {
                draw_text(
                    hdc,
                    hr,
                    label,
                    st.fonts.ui_bold,
                    CS6_TEXT_DIM,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                );
                let tw = measure_text_width(hdc, label, st.fonts.ui_bold);
                let lx = hr.x + tw + sc(12);
                let lw = hr.right() - lx;
                if lw > 0 {
                    fill_rect(
                        hdc,
                        IRect::new(lx, hr.cy(), lw, sc(1).max(1)),
                        rgb(58, 58, 66),
                    );
                }
            }

            let row_label = |r: IRect, text: &str| {
                draw_text(
                    hdc,
                    r,
                    text,
                    st.fonts.ui,
                    CS6_TEXT,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                );
            };

            // Accent swatches
            row_label(l.lbl_accent, "Accent color");
            for (i, r) in l.swatches.iter().enumerate() {
                let key = ACCENT_OPTIONS[i].0;
                let col = ACCENT_OPTIONS[i].2;
                let cx = r.cx();
                let cy = r.cy();
                let radius = sc(9);
                if st.prefs.accent == key {
                    let ring = radius + sc(4);
                    stroke_round_rect(
                        hdc,
                        IRect::new(cx - ring, cy - ring, ring * 2, ring * 2),
                        ring,
                        CS6_TEXT_BRIGHT,
                        2,
                    );
                } else if st.hover == SET_SWATCH0 + i as u8 {
                    let ring = radius + sc(4);
                    stroke_round_rect(
                        hdc,
                        IRect::new(cx - ring, cy - ring, ring * 2, ring * 2),
                        ring,
                        blend_rgb(rgb(31, 31, 36), CS6_TEXT_BRIGHT, 0.40),
                        1,
                    );
                }
                fill_circle(hdc, cx, cy, radius, col);
            }

            // Panel opacity slider
            row_label(l.lbl_opacity, "Panel opacity");
            let sr = l.slider;
            let cy = sr.cy();
            let track_h = sc(4).max(2);
            let track = IRect::new(sr.x, cy - track_h / 2, sr.w, track_h);
            let ratio = ((st.prefs.panel_opacity as i32 - 50) as f32 / 50.0).clamp(0.0, 1.0);
            let kx = sr.x + (ratio * sr.w as f32).round() as i32;
            fill_round_rect(hdc, track, track_h / 2, rgb(68, 68, 76));
            if kx > sr.x {
                fill_round_rect(
                    hdc,
                    IRect::new(sr.x, cy - track_h / 2, kx - sr.x, track_h),
                    track_h / 2,
                    accent(),
                );
            }
            let kr = if st.hover == SET_SLIDER || st.drag_slider {
                sc(8)
            } else {
                sc(7)
            };
            fill_circle(hdc, kx, cy, kr + sc(1), accent());
            fill_circle(hdc, kx, cy, kr, rgb(250, 250, 252));
            draw_text(
                hdc,
                l.val_opacity,
                &format!("{}%", st.prefs.panel_opacity),
                st.fonts.ui_small,
                CS6_TEXT_DIM,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
            );

            // Toggles
            let draw_toggle = |hdc: HDC, r: IRect, on: bool, hov: bool, enabled: bool| {
                if on {
                    let fill = if hov {
                        blend_rgb(accent(), rgb(255, 255, 255), 0.12)
                    } else {
                        accent()
                    };
                    fill_round_rect(hdc, r, r.h / 2, fill);
                } else {
                    let a = if !enabled {
                        0.04
                    } else if hov {
                        0.14
                    } else {
                        0.08
                    };
                    fill_round_rect_alpha(hdc, r, r.h / 2, rgb(255, 255, 255), a);
                    stroke_round_rect(
                        hdc,
                        r,
                        r.h / 2,
                        if enabled {
                            rgb(86, 84, 96)
                        } else {
                            rgb(62, 61, 70)
                        },
                        1,
                    );
                }
                let kd = r.h - sc(6);
                let kx = if on {
                    r.right() - sc(3) - kd
                } else {
                    r.x + sc(3)
                };
                let ky = r.y + (r.h - kd) / 2;
                let kcol = if !enabled {
                    rgb(110, 112, 120)
                } else if on {
                    rgb(24, 20, 26)
                } else {
                    CS6_TEXT_BRIGHT
                };
                fill_circle(hdc, kx + kd / 2, ky + kd / 2, kd / 2, kcol);
            };

            row_label(l.lbl_glow, "Ambient backdrop glow");
            draw_toggle(
                hdc,
                l.tgl_glow,
                st.prefs.backdrop_glow,
                st.hover == SET_TGL_BACKDROP,
                true,
            );

            row_label(l.lbl_lib_layout, "Library layout");
            let group = IRect::new(
                l.seg_tiles.x.min(l.seg_details.x) - sc(2),
                l.seg_tiles.y.min(l.seg_details.y) - sc(2),
                (l.seg_tiles.right().max(l.seg_details.right())
                    - l.seg_tiles.x.min(l.seg_details.x))
                    + sc(4),
                l.seg_tiles.h + sc(4),
            );
            fill_round_rect_alpha(hdc, group, sc(10), rgb(255, 255, 255), 0.04);
            stroke_round_rect(hdc, group, sc(10), rgb(56, 56, 62), 1);
            for (id, label, active, rect) in [
                (SET_SEG_TILES, "Tiles", st.prefs.library_tiles, l.seg_tiles),
                (SET_SEG_DETAILS, "Details", !st.prefs.library_tiles, l.seg_details),
            ] {
                let hov = st.hover == id;
                if active {
                    fill_round_rect_alpha(hdc, rect, sc(8), rgb(255, 255, 255), 0.12);
                    stroke_round_rect(hdc, rect, sc(8), rgb(78, 76, 86), 1);
                } else if hov {
                    fill_round_rect_alpha(hdc, rect, sc(8), rgb(255, 255, 255), 0.06);
                }
                draw_text(
                    hdc,
                    rect,
                    label,
                    st.fonts.ui_small,
                    if active { CS6_TEXT_BRIGHT } else { CS6_TEXT_DIM },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
            }

            row_label(l.lbl_loop, "Loop videos / wrap playlist");
            draw_toggle(hdc, l.tgl_loop, st.prefs.loop_video, st.hover == SET_TGL_LOOP, true);

            row_label(l.lbl_shuffle, "Shuffle music");
            draw_toggle(hdc, l.tgl_shuffle, st.prefs.shuffle, st.hover == SET_TGL_SHUFFLE, true);

            row_label(l.lbl_autoplay, "Auto-play next song");
            draw_toggle(
                hdc,
                l.tgl_autoplay,
                st.prefs.autoplay_next,
                st.hover == SET_TGL_AUTOPLAY,
                true,
            );

            row_label(l.lbl_autohide, "Auto-hide controls during playback");
            draw_toggle(
                hdc,
                l.tgl_autohide,
                st.prefs.autohide_controls,
                st.hover == SET_TGL_AUTOHIDE,
                true,
            );

            row_label(l.lbl_trimloop, "Loop trim preview by default");
            draw_toggle(
                hdc,
                l.tgl_trimloop,
                st.prefs.trim_loop_preview,
                st.hover == SET_TGL_TRIMLOOP,
                true,
            );

            row_label(l.lbl_topmost, "Always on top");
            draw_toggle(
                hdc,
                l.tgl_topmost,
                st.prefs.always_on_top,
                st.hover == SET_TGL_TOPMOST,
                true,
            );

            row_label(l.lbl_remember, "Remember window size and position");
            draw_toggle(
                hdc,
                l.tgl_remember,
                st.prefs.remember_placement,
                st.hover == SET_TGL_REMEMBER,
                true,
            );

            row_label(l.lbl_updates, "Check for updates on startup");
            draw_toggle(
                hdc,
                l.tgl_updates,
                st.prefs.check_updates_startup,
                st.hover == SET_TGL_UPDATES,
                true,
            );

            row_label(l.lbl_thumbs, "Explorer video thumbnails (MOV, MKV…)");
            let thumbs_enabled = st.explorer_thumbs || st.has_thumb_dll;
            draw_toggle(
                hdc,
                l.tgl_thumbs,
                st.explorer_thumbs,
                st.hover == SET_TGL_THUMBS,
                thumbs_enabled,
            );

            // Footer: ghost Reset on the left, accent Done on the right.
            let rb = l.reset_btn;
            let rhov = st.hover == SET_RESET;
            fill_round_rect_alpha(
                hdc,
                rb,
                rb.h / 2,
                rgb(255, 255, 255),
                if rhov { 0.10 } else { 0.05 },
            );
            stroke_round_rect(hdc, rb, rb.h / 2, rgb(72, 70, 80), 1);
            draw_text(
                hdc,
                rb,
                "Reset to defaults",
                st.fonts.ui,
                CS6_TEXT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            let db = l.done_btn;
            let dhover = st.hover == SET_DONE;
            let fill = if dhover {
                blend_rgb(accent(), rgb(255, 255, 255), 0.14)
            } else {
                accent()
            };
            fill_round_rect(hdc, db, db.h / 2, fill);
            draw_text(
                hdc,
                db,
                "Done",
                st.fonts.ui_bold,
                rgb(20, 17, 22),
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );

            EndPaint(hwnd, &ps);
            0
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

// ============================================================================
// Windows Default Apps Registration (HKLM check + HKCU portable fallback)
// ============================================================================
fn reg_set_sz(root: HKEY, subkey: &str, value_name: Option<&str>, data: &str) -> bool {
    let subkey_w = to_wide(subkey);
    let mut hkey: HKEY = std::ptr::null_mut();
    let status = unsafe { RegCreateKeyW(root, subkey_w.as_ptr(), &mut hkey) };
    if status != ERROR_SUCCESS {
        return false;
    }
    let name_w = value_name.map(to_wide);
    let name_ptr = name_w
        .as_ref()
        .map_or(std::ptr::null(), |v| v.as_ptr());
    let data_w = to_wide(data);
    let cb_data = (data_w.len() * std::mem::size_of::<u16>()) as u32;
    let set_status = unsafe {
        RegSetValueExW(
            hkey,
            name_ptr,
            0,
            REG_SZ,
            data_w.as_ptr() as *const u8,
            cb_data,
        )
    };
    unsafe {
        RegCloseKey(hkey);
    }
    set_status == ERROR_SUCCESS
}

fn reg_read_sz(root: HKEY, subkey: &str, value_name: Option<&str>) -> Option<String> {
    let subkey_w = to_wide(subkey);
    let mut hkey: HKEY = std::ptr::null_mut();
    let status = unsafe { RegOpenKeyExW(root, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS {
        return None;
    }
    let name_w = value_name.map(to_wide);
    let name_ptr = name_w
        .as_ref()
        .map_or(std::ptr::null(), |v| v.as_ptr());
    let mut val_type: u32 = 0;
    let mut cb_data: u32 = 0;
    let q1 = unsafe {
        RegQueryValueExW(
            hkey,
            name_ptr,
            std::ptr::null_mut(),
            &mut val_type,
            std::ptr::null_mut(),
            &mut cb_data,
        )
    };
    if q1 != ERROR_SUCCESS || cb_data == 0 {
        unsafe {
            RegCloseKey(hkey);
        }
        return None;
    }
    let mut buf = vec![0u16; (cb_data as usize).div_ceil(2)];
    let mut cb_read = (buf.len() * 2) as u32;
    let q2 = unsafe {
        RegQueryValueExW(
            hkey,
            name_ptr,
            std::ptr::null_mut(),
            &mut val_type,
            buf.as_mut_ptr() as *mut u8,
            &mut cb_read,
        )
    };
    unsafe {
        RegCloseKey(hkey);
    }
    if q2 != ERROR_SUCCESS {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16(&buf[..end]).ok()
}

fn is_machine_default_app_registered(exe_path: &Path) -> bool {
    let Some(caps) = reg_read_sz(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\RegisteredApplications",
        Some("ViewItAll"),
    ) else {
        return false;
    };
    if caps.trim().is_empty() {
        return false;
    }
    let Some(cmd) = reg_read_sz(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Classes\ViewItAll.Media\shell\open\command",
        None,
    ) else {
        return false;
    };
    let exe_low = exe_path.to_string_lossy().to_ascii_lowercase();
    cmd.to_ascii_lowercase().contains(&exe_low)
}

fn register_user_default_app(exe_path: &Path) -> bool {
    let exe_str = exe_path.to_string_lossy();
    let icon = format!("{},0", exe_str);
    let open_cmd = format!("\"{}\" \"%1\"", exe_str);

    let mut ok = true;
    ok &= reg_set_sz(
        HKEY_CURRENT_USER,
        r"Software\Classes\ViewItAll.Media",
        None,
        "ViewItAll Media File",
    );
    ok &= reg_set_sz(
        HKEY_CURRENT_USER,
        r"Software\Classes\ViewItAll.Media",
        Some("FriendlyTypeName"),
        "ViewItAll Media File",
    );
    ok &= reg_set_sz(
        HKEY_CURRENT_USER,
        r"Software\Classes\ViewItAll.Media\DefaultIcon",
        None,
        &icon,
    );
    ok &= reg_set_sz(
        HKEY_CURRENT_USER,
        r"Software\Classes\ViewItAll.Media\shell\open",
        None,
        "Open with ViewItAll",
    );
    ok &= reg_set_sz(
        HKEY_CURRENT_USER,
        r"Software\Classes\ViewItAll.Media\shell\open\command",
        None,
        &open_cmd,
    );

    ok &= reg_set_sz(
        HKEY_CURRENT_USER,
        r"Software\Sogo165\ViewItAll\Capabilities",
        Some("ApplicationName"),
        "ViewItAll",
    );
    ok &= reg_set_sz(
        HKEY_CURRENT_USER,
        r"Software\Sogo165\ViewItAll\Capabilities",
        Some("ApplicationDescription"),
        "Lightweight Multi-Format Video Player & Lossless Trimmer",
    );
    ok &= reg_set_sz(
        HKEY_CURRENT_USER,
        r"Software\Sogo165\ViewItAll\Capabilities",
        Some("ApplicationIcon"),
        &icon,
    );

    for ext in MEDIA_EXTENSIONS.iter().chain(IMAGE_EXTENSIONS) {
        let dot_ext = format!(".{}", ext);
        ok &= reg_set_sz(
            HKEY_CURRENT_USER,
            r"Software\Sogo165\ViewItAll\Capabilities\FileAssociations",
            Some(&dot_ext),
            "ViewItAll.Media",
        );
        let owp_key = format!(r"Software\Classes\{}\OpenWithProgids", dot_ext);
        let _ = reg_set_sz(HKEY_CURRENT_USER, &owp_key, Some("ViewItAll.Media"), "");
    }

    ok &= reg_set_sz(
        HKEY_CURRENT_USER,
        r"Software\RegisteredApplications",
        Some("ViewItAll"),
        r"Software\Sogo165\ViewItAll\Capabilities",
    );
    let _ = reg_set_sz(
        HKEY_CURRENT_USER,
        r"Software\Classes\Applications\viewitall.exe",
        Some("FriendlyAppName"),
        "ViewItAll",
    );
    let _ = reg_set_sz(
        HKEY_CURRENT_USER,
        r"Software\Classes\Applications\viewitall.exe\DefaultIcon",
        None,
        &icon,
    );
    let _ = reg_set_sz(
        HKEY_CURRENT_USER,
        r"Software\Classes\Applications\viewitall.exe\shell\open\command",
        None,
        &open_cmd,
    );

    if let Some(dll_path) = find_thumb_provider_dll() {
        let _ = register_user_video_thumbnails(&dll_path);
    }
    notify_shell_assoc_changed();
    ok
}

pub fn notify_shell_assoc_changed() {
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
}

fn find_thumb_provider_dll() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let candidate = dir.join("viewitall_thumb.dll");
    if candidate.exists() {
        return Some(candidate);
    }
    None
}

fn is_explorer_video_thumbnails_enabled() -> bool {
    let key = format!(r"Software\Classes\.mkv\ShellEx\{}", THUMB_HANDLER_IID);
    reg_read_sz(HKEY_CURRENT_USER, &key, None)
        .is_some_and(|v| v.eq_ignore_ascii_case(THUMB_PROVIDER_CLSID))
}

fn register_user_video_thumbnails(dll_path: &Path) -> bool {
    let dll_str = dll_path.to_string_lossy();
    let clsid_key = format!(r"Software\Classes\CLSID\{}", THUMB_PROVIDER_CLSID);
    let inproc_key = format!(r"{}\InprocServer32", clsid_key);

    // Ensure CLSID is registered for current user if not already registered machine-wide
    let hklm_clsid = format!(r"SOFTWARE\Classes\CLSID\{}\InprocServer32", THUMB_PROVIDER_CLSID);
    let machine_matches = reg_read_sz(HKEY_LOCAL_MACHINE, &hklm_clsid, None)
        .is_some_and(|v| v.eq_ignore_ascii_case(&dll_str));
    if !machine_matches {
        let _ = reg_set_sz(
            HKEY_CURRENT_USER,
            &clsid_key,
            None,
            "ViewItAll Video Thumbnail Provider",
        );
        let _ = reg_set_sz(HKEY_CURRENT_USER, &inproc_key, None, &dll_str);
        let _ = reg_set_sz(
            HKEY_CURRENT_USER,
            &inproc_key,
            Some("ThreadingModel"),
            "Both",
        );
    }

    let mut ok = true;
    for ext in VIDEO_THUMB_EXTENSIONS {
        let key = format!(r"Software\Classes\.{}\ShellEx\{}", ext, THUMB_HANDLER_IID);
        ok &= reg_set_sz(HKEY_CURRENT_USER, &key, None, THUMB_PROVIDER_CLSID);
    }
    notify_shell_assoc_changed();
    ok
}

fn unregister_user_video_thumbnails() {
    for ext in VIDEO_THUMB_EXTENSIONS {
        let key = format!(r"Software\Classes\.{}\ShellEx\{}", ext, THUMB_HANDLER_IID);
        let key_w = to_wide(&key);
        unsafe {
            RegDeleteTreeW(HKEY_CURRENT_USER, key_w.as_ptr());
        }
    }
    let clsid_key = to_wide(&format!(r"Software\Classes\CLSID\{}", THUMB_PROVIDER_CLSID));
    unsafe {
        RegDeleteTreeW(HKEY_CURRENT_USER, clsid_key.as_ptr());
    }
    notify_shell_assoc_changed();
}

fn shell_open_uri(hwnd: HWND, uri: &str) -> bool {
    let op = to_wide("open");
    let target = to_wide(uri);
    let res = unsafe {
        ShellExecuteW(
            hwnd,
            op.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    (res as isize) > 32
}

// ============================================================================
// Formatting Helpers
// ============================================================================
fn short_codec_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let low = trimmed.to_ascii_lowercase();
    if low.contains("h.264") || low.contains("h264") || low.contains("avc") {
        return "H.264".to_string();
    }
    if low.contains("hevc") || low.contains("h.265") || low.contains("h265") {
        return "HEVC".to_string();
    }
    if low.contains("av1") {
        return "AV1".to_string();
    }
    if low.contains("vp9") {
        return "VP9".to_string();
    }
    if low.contains("vp8") {
        return "VP8".to_string();
    }
    if low.contains("prores") {
        return "ProRes".to_string();
    }
    if low.contains("aac") {
        return "AAC".to_string();
    }
    if low.contains("opus") {
        return "Opus".to_string();
    }
    if low.contains("flac") {
        return "FLAC".to_string();
    }
    if low.contains("mp3") {
        return "MP3".to_string();
    }
    trimmed
        .split(['/', '('])
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

fn choose_ruler_step(duration: f64, width_px: f32) -> f64 {
    let max_labels = (width_px / 72.0).max(2.0) as f64;
    let raw = duration / max_labels;
    const STEPS: &[f64] = &[
        1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0,
    ];
    for &s in STEPS {
        if s >= raw {
            return s;
        }
    }
    3600.0
}

fn media_dialog(title: &str) -> rfd::FileDialog {
    let all: Vec<&str> = MEDIA_EXTENSIONS.iter().chain(IMAGE_EXTENSIONS).copied().collect();
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter("All Supported", &all)
        .add_filter("Video / Audio", MEDIA_EXTENSIONS)
        .add_filter("Images", IMAGE_EXTENSIONS)
        .add_filter("All Files", &["*"])
}

fn is_media_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| MEDIA_EXTENSIONS.contains(&s.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| AUDIO_EXTENSIONS.contains(&s.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

fn is_gif_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| s.eq_ignore_ascii_case("gif"))
        .unwrap_or(false)
}

fn is_subtitle_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| SUBTITLE_EXTENSIONS.contains(&s.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

fn format_time_compact(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{:02}:{:02}:{:02}", h, m, s)
    } else {
        format!("{:02}:{:02}", m, s)
    }
}

fn format_time_short_ms(secs: f64) -> String {
    let clamped = secs.max(0.0);
    let tenths = ((clamped * 10.0).floor() as u64) % 10;
    let total = clamped.floor() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{:02}:{:02}:{:02}.{}", h, m, s, tenths)
    } else {
        format!("{:02}:{:02}.{}", m, s, tenths)
    }
}

fn format_bitrate(bps: f64) -> String {
    if bps <= 0.0 {
        "-".to_string()
    } else if bps >= 1_000_000.0 {
        format!("{:.1} Mbps", bps / 1_000_000.0)
    } else {
        format!("{:.0} kbps", bps / 1_000.0)
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

#[cfg(test)]
mod library_export_tests {
    use super::*;

    #[test]
    fn export_copies_items_and_writes_playlist() {
        let base = std::env::temp_dir().join(format!("viewitall_export_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src_a = base.join("src_a");
        let src_b = base.join("src_b");
        let out = base.join("out");
        std::fs::create_dir_all(&src_a).unwrap();
        std::fs::create_dir_all(&src_b).unwrap();
        std::fs::write(src_a.join("one.png"), b"A").unwrap();
        std::fs::write(src_b.join("one.png"), b"B").unwrap();
        std::fs::write(src_a.join("two.mp4"), b"VIDEO").unwrap();
        let missing = src_a.join("gone.png");
        let items = vec![
            src_a.join("one.png"),
            src_b.join("one.png"),
            src_a.join("two.mp4"),
            missing,
        ];
        let (copied, dest) = export_library_items(&items, "My: Trip.", &out).unwrap();
        assert_eq!(copied, 3);
        assert_eq!(dest, out.join("My_ Trip"));
        assert_eq!(std::fs::read(dest.join("one.png")).unwrap(), b"A");
        assert_eq!(std::fs::read(dest.join("one (2).png")).unwrap(), b"B");
        assert_eq!(std::fs::read(dest.join("two.mp4")).unwrap(), b"VIDEO");
        let m3u8 = std::fs::read_to_string(dest.join("My_ Trip.m3u8")).unwrap();
        assert_eq!(m3u8, "#EXTM3U\none.png\none (2).png\ntwo.mp4\n");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cover_filename_guesses_artist_and_title() {
        assert_eq!(
            cover_guess_from_filename("01 Daft Punk - One More Time"),
            ("Daft Punk".to_string(), "One More Time".to_string())
        );
        assert_eq!(
            cover_guess_from_filename("03 \u{2013} Karel Gott \u{2013} Trezor"),
            ("Karel Gott".to_string(), "Trezor".to_string())
        );
        assert_eq!(
            cover_guess_from_filename("One More Time"),
            (String::new(), "One More Time".to_string())
        );
        assert_eq!(
            cover_guess_from_filename("99 Luftballons - Nena"),
            ("99 Luftballons".to_string(), "Nena".to_string())
        );
        assert_eq!(
            cover_guess_from_filename("7 Rings - Ariana Grande"),
            ("7 Rings".to_string(), "Ariana Grande".to_string())
        );
    }

    #[test]
    fn cover_matching_ignores_bad_album_and_diacritics() {
        let q = CoverQuery::build("Daft Punk", "Unknown Album", "One More Time", "").unwrap();
        assert!(q.matches("Daft Punk", "Discovery", "One More Time (Remastered)"));
        assert!(!q.matches("Someone Else", "Discovery", "One More Time"));

        let q = CoverQuery::build("Daft Punk", "Greatest Hits", "One More Time", "").unwrap();
        assert!(q.matches("Daft Punk", "Discovery", "One More Time"));
        assert!(!q.matches("Daft Punk", "Some Other Album", "Different Song"));

        let q = CoverQuery::build("Čechomor", "", "Proměny", "").unwrap();
        assert!(q.matches("Cechomor", "Promeny", "Promeny"));
    }

    #[test]
    fn cover_lookup_uses_filename_only_when_recognizable() {
        let q = CoverQuery::build("", "", "", "Daft Punk - One More Time").unwrap();
        assert!(q.matches("Daft Punk", "Discovery", "One More Time"));
        assert_eq!(q.search_terms()[0], "Daft Punk One More Time");

        let q = CoverQuery::build("", "", "", "One More Time").unwrap();
        assert!(q.matches("Daft Punk", "Discovery", "One More Time"));
        assert!(CoverQuery::build("", "", "", "voice").is_none());
        assert!(CoverQuery::build("", "", "", "03 Untagged").is_none());
    }

    #[test]
    fn cover_matching_rejects_partial_artist_names() {
        let q = CoverQuery::build("Air", "", "Air", "").unwrap();
        assert!(!q.matches("Airbag", "Air", "Air"));
        let q = CoverQuery::build("Daft Punk", "", "One More Time", "").unwrap();
        assert!(!q.matches("Daft", "Discovery", "One More Time"));
        assert!(q.matches("Daft Punk feat. Pharrell Williams", "Discovery", "One More Time"));
    }

    #[test]
    fn cover_cache_key_never_collides_on_junk_album() {
        let q1 = CoverQuery::build("Daft Punk", "Unknown Album", "One More Time", "").unwrap();
        let q2 = CoverQuery::build("Daft Punk", "Unknown Album", "Get Lucky", "").unwrap();
        assert!(q1.cache_key().starts_with("v2|"));
        assert!(!q1.cache_key().contains("unknown"));
        assert_ne!(q1.cache_key(), q2.cache_key());
        let q3 = CoverQuery::build("Daft Punk", "Discovery", "One More Time", "").unwrap();
        let q4 = CoverQuery::build("Daft Punk", "Discovery", "Get Lucky", "").unwrap();
        assert_ne!(q3.cache_key(), q4.cache_key());
    }
}
