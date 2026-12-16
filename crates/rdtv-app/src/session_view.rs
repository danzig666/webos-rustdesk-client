//! The remote desktop session: video, input routing, toolbar, on-screen keyboard.
//!
//! Remote-button contract (owner decision) while the desktop has input focus:
//! Magic Remote pointer = absolute pointing; OK = left click (D-pad mouse mode) or Enter
//! (arrow mode); D-pad = virtual mouse or arrow keys; Yellow = toggle mouse/arrow mode;
//! Green = next monitor; Red = right click; Blue = keyboard; short Back = close the top
//! local panel, else show/hide the toolbar (never Escape, never disconnect); wheel =
//! scroll. Home/long Back stay with the TV. Overlays own their input: colour shortcuts
//! and clicks never leak through an open menu or keyboard to the remote desktop.

use crate::{
    app::{App, AppMsg, Screen},
    gfx::{size, theme, Gfx, H, W},
    keys::{physical_to_remote, In, KeyMods, PtrButton, Remote, RemoteKey},
    osk::{Mode as OskMode, Osk, OskAction},
    ui::{id, idx, Frame, Nav, UiIn, UiState},
    view::{self, Monitor, RectF, ViewState},
};
use rdtv_core::{
    input::{self, HeldInput, Mods, MouseButton},
    keymap::{self, HostPlatform},
    message_proto::{AudioFormat, AudioFrame, ControlKey, VideoFrame},
    session::{
        self, DecodeCaps, DisplayDesc, MediaSink, PeerSummary, SessionCommand, SessionEvent, SessionHandle,
    },
    store::{default_shortcuts, DpadMode, OskPresentation, PeerSettings, Quality, Store, ViewMode},
    transport::Route,
};
use rdtv_media::{
    audio::AudioRing,
    pipeline::{Codec, PipelineConfig, PipelineEvent, VideoPipeline},
};
use sdl2::{
    keyboard::Keycode,
    pixels::{Color, PixelFormatEnum},
    rect::Rect,
    render::Texture,
};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

const TOOLBAR_HIDE: Duration = Duration::from_secs(5);
const TOOLBAR_H: i32 = 104;
const KEYBOARD_ACTIVE: Duration = Duration::from_secs(10);
/// Holding the Magic Remote wheel/OK this long without moving = right click.
const LONG_PRESS: Duration = Duration::from_millis(500);
/// Pointer travel (UI px) that turns a held press into a drag instead of a long press.
const DRAG_SLOP: i32 = 18;
/// Zoom/1:1: the Magic Remote pointer this close to a screen edge pans the view.
const EDGE_PAN_ZONE: f32 = 90.0;
/// Pan speed (UI px/s) with the pointer at the very edge.
const EDGE_PAN_SPEED: f32 = 1400.0;
/// Edge panning stops once the pointer has been still this long (the TV hides it).
const EDGE_PAN_POINTER_IDLE: Duration = Duration::from_secs(3);
/// View changes (zoom, view mode, keyboard open/close) animate over this long.
const VIEW_ANIM: Duration = Duration::from_millis(280);
/// A click this recent is taken as the text field the keyboard is opened for.
const FOLLOW_CLICK_MAX_AGE: Duration = Duration::from_secs(30);

/// A left press that is not sent yet: it becomes a click (released early), a drag (pointer
/// moved) or a right click (held for `LONG_PRESS`).
#[derive(Debug, Clone, Copy)]
struct PendingPress {
    since: Instant,
    ui: (i32, i32),
    host: (i32, i32),
    fired: bool,
}

struct Sink {
    pipe: Arc<VideoPipeline>,
    ring: Arc<AudioRing>,
    paused: Arc<AtomicBool>,
}

impl MediaSink for Sink {
    fn video(&self, _g: u64, f: VideoFrame) {
        if !self.paused.load(Ordering::Relaxed) {
            self.pipe.push(f);
        }
    }
    fn audio_format(&self, _g: u64, f: AudioFormat) {
        self.ring.set_format(f.sample_rate, f.channels);
    }
    fn audio(&self, _g: u64, f: AudioFrame) {
        if !self.paused.load(Ordering::Relaxed) {
            self.ring.push_packet(&f.data);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Menu {
    None,
    Monitors,
    View,
    Keys,
    Quality,
    Info,
}

struct CursorTex {
    tex: Texture<'static>,
    hotx: i32,
    hoty: i32,
    w: u32,
    h: u32,
}

pub struct ActiveSession {
    pub handle: SessionHandle,
    pub profile_id: String,
    pub peer_id: String,
    pub connected: bool,
    pub peer: Option<PeerSummary>,
    pub route: Option<Route>,
    pub secured: bool,
    pub displays: Vec<DisplayDesc>,
    pub current: Option<DisplayDesc>,
    pipe: Arc<VideoPipeline>,
    ring: Arc<AudioRing>,
    paused: Arc<AtomicBool>,
    video_tex: Option<(Texture<'static>, u32, u32)>,
    pub presenting: Option<(Codec, bool, i32, i32)>,
    cursors: HashMap<u64, CursorTex>,
    cursor_id: u64,
    pending_cursors: Vec<session::CursorImage>,
    remote_cursor: Option<(i32, i32)>,
    pub settings: PeerSettings,
    pub view: ViewState,
    held: HeldInput,
    pub toolbar: bool,
    toolbar_activity: Instant,
    pub menu: Menu,
    pub osk: Option<Osk>,
    /// Modifiers held on a grabbed keyboard (bits: 1 Ctrl, 2 Alt, 4 Shift, 8 Win).
    grab_mods: u8,
    /// Lock state of the grabbed keyboard (Num Lock starts on, as on most PCs).
    caps_lock: bool,
    num_lock: bool,
    /// A captured mouse moved last (not the Magic Remote): draw the computer's cursor.
    pub grab_pointer: bool,
    grab_pos: (f32, f32),
    last_grab_motion: Option<Instant>,
    view_before_osk: Option<ViewState>,
    /// Host position of the last mouse-button press, and when.
    last_click: Option<(Instant, (i32, i32))>,
    /// While the keyboard is open: the clicked spot to keep visible above it.
    osk_focus: Option<(i32, i32)>,
    /// The picture rectangle as drawn (animated towards `target_view_rect`).
    shown: Option<RectF>,
    anim: Option<(RectF, Instant)>,
    last_target: Option<RectF>,
    /// The next change of the target rectangle animates (set by zoom/view/keyboard actions).
    animate_next: bool,
    pub reduced_motion: bool,
    vmouse: (i32, i32),
    dpad: [bool; 4],
    dpad_since: Option<Instant>,
    last_pointer: Option<Instant>,
    pointer_ui: (i32, i32),
    last_tick: Instant,
    drag_lock: bool,
    ok_down: bool,
    press: Option<PendingPress>,
    last_ptr_button: Option<Instant>,
    keyboard_active_until: Option<Instant>,
    banner: Option<(String, Instant)>,
    win_alone: bool,
    pub background: bool,
    last_move_sent: (i32, i32),
    fps_count: (Instant, u64, f32),
    pub notice: Option<(String, Instant)>,
    pub uac: bool,
    px_per_logical: f32,
    /// Hardware picture placement active (exported window bound to the decoder).
    pub placement: bool,
    /// The placed hardware picture can also be cropped (zoom, 1:1).
    pub crop: bool,
}

pub fn keycode_char(key: Keycode, mods: &KeyMods) -> Option<char> {
    // Keypad digits (remote number buttons on some models, USB numpads) type digits.
    if matches!(
        key,
        Keycode::Kp0
            | Keycode::Kp1
            | Keycode::Kp2
            | Keycode::Kp3
            | Keycode::Kp4
            | Keycode::Kp5
            | Keycode::Kp6
            | Keycode::Kp7
            | Keycode::Kp8
            | Keycode::Kp9
    ) {
        return crate::keys::digit_of(key);
    }
    let n = key.into_i32();
    if !(0x20..0x7f).contains(&n) {
        // Non-ASCII keycodes (e.g. a Hungarian keyboard's á) are the character itself.
        if n > 0xff && (n & (1 << 30)) == 0 {
            if let Some(c) = char::from_u32(n as u32) {
                return Some(if mods.shift ^ mods.caps {
                    c.to_uppercase().next().unwrap_or(c)
                } else {
                    c
                });
            }
        }
        return None;
    }
    let c = n as u8 as char;
    if !mods.shift {
        return Some(if mods.caps && c.is_ascii_alphabetic() {
            c.to_ascii_uppercase()
        } else {
            c
        });
    }
    Some(match c {
        'a'..='z' => {
            if mods.caps {
                c
            } else {
                c.to_ascii_uppercase()
            }
        }
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '-' => '_',
        '=' => '+',
        '[' => '{',
        ']' => '}',
        '\\' => '|',
        ';' => ':',
        '\'' => '"',
        ',' => '<',
        '.' => '>',
        '/' => '?',
        '`' => '~',
        other => other,
    })
}

impl ActiveSession {
    pub fn start(
        app: &mut App,
        req: session::SessionRequest,
        ring: Arc<AudioRing>,
        settings: PeerSettings,
    ) -> ActiveSession {
        let gen_cell = Arc::new(AtomicU64::new(0));
        let tx = app.tx.clone();
        let g2 = gen_cell.clone();
        let pipe = Arc::new(VideoPipeline::start(
            PipelineConfig {
                hardware: app.platform.ndl_available && app.store.state.settings.prefer_hardware_decoding,
                vp9_hardware: rdtv_media::caps::vp9_in_hardware(
                    &app.platform,
                    app.hw_policy(),
                    &app.failed_codecs,
                ),
            },
            Arc::new(move |e| {
                let _ = tx.send(AppMsg::Pipeline(g2.load(Ordering::SeqCst), e));
            }),
        ));
        pipe.set_pacing(
            settings.smooth_motion,
            if settings.effective_fps() > 60 { 120 } else { 60 },
        );
        let paused = Arc::new(AtomicBool::new(false));
        let sink = Arc::new(Sink {
            pipe: pipe.clone(),
            ring: ring.clone(),
            paused: paused.clone(),
        });
        let tx = app.tx.clone();
        let profile_id = req.profile.id.clone();
        let peer_id = req.target.as_str().to_owned();
        let handle = session::start(
            app.rt.handle(),
            req,
            sink,
            Arc::new(move |g, e| {
                let _ = tx.send(AppMsg::Session(g, e));
            }),
        );
        gen_cell.store(handle.generation, Ordering::SeqCst);
        let view = ViewState {
            mode: settings.view,
            zoom: settings.zoom.max(1.0),
            pan_x: settings.pan_x,
            pan_y: settings.pan_y,
        };
        ActiveSession {
            handle,
            profile_id,
            peer_id,
            connected: false,
            peer: None,
            route: None,
            secured: false,
            displays: Vec::new(),
            current: None,
            pipe,
            ring,
            paused,
            video_tex: None,
            presenting: None,
            cursors: HashMap::new(),
            cursor_id: 0,
            pending_cursors: Vec::new(),
            remote_cursor: None,
            settings,
            view,
            held: HeldInput::default(),
            toolbar: true,
            toolbar_activity: Instant::now(),
            menu: Menu::None,
            osk: None,
            grab_mods: 0,
            caps_lock: false,
            num_lock: true,
            grab_pointer: false,
            grab_pos: (0.0, 0.0),
            last_grab_motion: None,
            view_before_osk: None,
            last_click: None,
            osk_focus: None,
            shown: None,
            anim: None,
            last_target: None,
            animate_next: false,
            reduced_motion: false,
            vmouse: (0, 0),
            dpad: [false; 4],
            dpad_since: None,
            last_pointer: None,
            pointer_ui: (W / 2, H / 2),
            last_tick: Instant::now(),
            drag_lock: false,
            ok_down: false,
            press: None,
            last_ptr_button: None,
            keyboard_active_until: None,
            banner: None,
            win_alone: false,
            background: false,
            last_move_sent: (i32::MIN, i32::MIN),
            fps_count: (Instant::now(), 0, 0.0),
            notice: None,
            uac: false,
            px_per_logical: 1.0,
            placement: false,
            crop: false,
        }
    }

    pub fn stop(self, lock: bool) {
        let mut s = self;
        if s.connected {
            let rel = s.held.release_all();
            if !rel.is_empty() {
                s.handle.send(SessionCommand::SendMany(rel));
            }
        }
        s.handle.send(SessionCommand::Disconnect {
            lock: lock && s.connected,
        });
        s.pipe.reset();
        s.ring.clear();
    }

    fn send(&self, m: rdtv_core::message_proto::Message) {
        self.handle.send_msg(m);
    }

    fn monitor(&self) -> Option<Monitor> {
        self.current.as_ref().map(|d| Monitor {
            x: d.x,
            y: d.y,
            w: d.width.max(1),
            h: d.height.max(1),
        })
    }

    pub fn on_connected(&mut self, peer: PeerSummary, route: Route, secured: bool) {
        self.connected = true;
        self.displays = peer.displays.clone();
        let idx = if (peer.current_display as usize) < self.displays.len() {
            peer.current_display as usize
        } else {
            0
        };
        let want = self.settings.monitor;
        let pick = if want >= 0 && (want as usize) < self.displays.len() {
            want as usize
        } else {
            idx
        };
        if want as usize >= self.displays.len() && !self.settings.monitor_name.is_empty() {
            self.notice = Some((
                format!(
                    "Saved monitor \"{}\" is not available; showing monitor {}",
                    self.settings.monitor_name,
                    idx + 1
                ),
                Instant::now(),
            ));
        }
        self.current = self
            .displays
            .get(pick)
            .cloned()
            .or_else(|| self.displays.first().cloned());
        if let Some(d) = &self.current {
            self.pipe.set_stream_size(d.width, d.height);
            self.vmouse = (d.x + d.width / 2, d.y + d.height / 2);
        }
        if self.settings.shortcuts.is_none() {
            self.settings.shortcuts = Some(default_shortcuts(peer.platform.eq_ignore_ascii_case("Mac OS")));
        }
        self.peer = Some(peer);
        self.route = Some(route);
        self.secured = secured;
        self.toolbar = true;
        self.toolbar_activity = Instant::now();
    }

    pub fn on_event(&mut self, ev: SessionEvent, store: &mut Store) {
        match ev {
            SessionEvent::Displays(d) => {
                self.displays = d;
                if let Some(cur) = &self.current {
                    if !self.displays.iter().any(|x| x.index == cur.index) {
                        self.notice = Some((
                            "The selected monitor disappeared; switched to the first monitor".into(),
                            Instant::now(),
                        ));
                        self.switch_monitor(0, store);
                    }
                }
            }
            SessionEvent::SwitchDisplay(d) => {
                if d.width > 0 && d.height > 0 {
                    self.pipe.set_stream_size(d.width, d.height);
                }
                self.pipe.reset();
                self.video_tex = None;
                let name = if d.name.is_empty() {
                    format!("Monitor {}", d.index + 1)
                } else {
                    d.name.clone()
                };
                self.banner = Some((
                    format!(
                        "Monitor {} of {} · {}",
                        d.index + 1,
                        self.displays.len().max(1),
                        name
                    ),
                    Instant::now(),
                ));
                self.current = Some(d);
                if let Some(m) = self.monitor() {
                    self.vmouse = view::clamp_host(m, self.vmouse.0, self.vmouse.1);
                }
            }
            SessionEvent::Cursor(c) => {
                if self.cursors.len() > 64 {
                    self.cursors.clear();
                }
                // Texture creation happens lazily at draw time (needs the texture creator).
                self.pending_cursors.push(c);
            }
            SessionEvent::CursorId(i) => self.cursor_id = i,
            SessionEvent::CursorPosition { x, y } => self.remote_cursor = Some((x, y)),
            SessionEvent::Permission { name, enabled } => {
                self.notice = Some((
                    format!(
                        "Host {} permission: {}",
                        name,
                        if enabled { "allowed" } else { "denied" }
                    ),
                    Instant::now(),
                ));
            }
            SessionEvent::Notice { title, text } => {
                self.notice = Some((format!("{title}: {text}"), Instant::now()));
            }
            SessionEvent::Uac(on) => self.uac = on,
            _ => {}
        }
    }

    pub fn on_pipeline_event(&mut self, ev: PipelineEvent) {
        match ev {
            PipelineEvent::Presenting {
                codec,
                hardware,
                width,
                height,
            } => {
                log::info!(
                    "presenting {} {}x{} ({})",
                    codec.name(),
                    width,
                    height,
                    if hardware { "hardware" } else { "software" }
                );
                self.presenting = Some((codec, hardware, width, height));
                if hardware {
                    self.video_tex = None;
                }
            }
            PipelineEvent::NeedKeyframe(d) => {
                self.handle.send(SessionCommand::RefreshVideo(d));
            }
            PipelineEvent::CodecFailed { .. } => {}
        }
    }

    /// Tell the video pipeline the smooth-motion and frame-rate choice.
    pub fn apply_pacing(&self) {
        let max_fps = if self.settings.effective_fps() > 60 {
            120
        } else {
            60
        };
        self.pipe.set_pacing(self.settings.smooth_motion, max_fps);
    }

    pub fn on_codec_failed(&mut self, codec: Codec, reason: &str, caps: DecodeCaps, vp9_hw: bool) {
        log::warn!(
            "codec {} failed: {reason}; re-advertising {:?}",
            codec.name(),
            caps
        );
        self.pipe.set_config(PipelineConfig {
            hardware: caps.h264 || caps.h265 || caps.av1 || vp9_hw,
            vp9_hardware: vp9_hw,
        });
        self.handle.send(SessionCommand::UpdateDecoding(caps));
        if let Some(d) = &self.current {
            self.handle.send(SessionCommand::RefreshVideo(d.index));
        }
    }

    // ----- lifecycle ---------------------------------------------------------------------

    pub fn pause_input(&mut self) {
        let rel = self.held.release_all();
        if !rel.is_empty() && self.connected {
            self.handle.send(SessionCommand::SendMany(rel));
        }
        self.dpad = [false; 4];
        self.dpad_since = None;
        self.drag_lock = false;
        self.ok_down = false;
        self.press = None;
        if let Some(o) = self.osk.as_mut() {
            o.reset_modifiers();
        }
    }

    pub fn enter_background(&mut self) {
        log::info!("keeping the session in the background: input paused, audio muted, video stopped");
        self.background = true;
        self.paused.store(true, Ordering::SeqCst);
        self.ring.set_muted(true);
        self.pipe.reset();
        self.video_tex = None;
    }

    pub fn resume_from_background(&mut self) {
        if self.background {
            self.background = false;
            self.paused.store(false, Ordering::SeqCst);
            self.ring.set_muted(self.settings.muted);
            self.pipe.reset();
            if let Some(d) = &self.current {
                self.handle.send(SessionCommand::RefreshVideo(d.index));
            }
        }
    }

    // ----- helpers -----------------------------------------------------------------------

    fn save_settings(&self, store: &mut Store) {
        let rec = store.peer_mut(&self.profile_id, &self.peer_id);
        let mut s = self.settings.clone();
        s.view = self.view.mode;
        s.zoom = self.view.zoom;
        s.pan_x = self.view.pan_x;
        s.pan_y = self.view.pan_y;
        rec.settings = s;
        store.save();
    }

    pub fn toggle_toolbar(&mut self) {
        self.toolbar = !self.toolbar;
        self.menu = Menu::None;
        self.toolbar_activity = Instant::now();
    }

    fn touch_toolbar(&mut self) {
        self.toolbar_activity = Instant::now();
    }

    pub fn switch_monitor(&mut self, index: usize, store: &mut Store) {
        if let Some(d) = self.displays.get(index).cloned() {
            self.handle.send(SessionCommand::SwitchDisplay(d.index));
            self.settings.monitor = d.index;
            self.settings.monitor_name = d.name.clone();
            self.save_settings(store);
            let name = if d.name.is_empty() {
                format!("Monitor {}", d.index + 1)
            } else {
                d.name.clone()
            };
            self.banner = Some((
                format!(
                    "Switching to monitor {} of {} · {}",
                    d.index + 1,
                    self.displays.len(),
                    name
                ),
                Instant::now(),
            ));
        }
    }

    fn next_monitor(&mut self, store: &mut Store) {
        let n = self.displays.len();
        if n <= 1 {
            self.banner = Some(("Only one monitor".into(), Instant::now()));
            return;
        }
        let cur = self.current.as_ref().map(|d| d.index as usize).unwrap_or(0);
        self.switch_monitor((cur + 1) % n, store);
    }

    fn hardware(&self) -> bool {
        self.presenting.is_some_and(|p| p.1)
    }

    /// Hardware picture that the TV can only show full-screen (no exported-window placement).
    fn hw_fullscreen(&self) -> bool {
        self.hardware() && !self.placement
    }

    /// Hardware picture that can only be shown whole (Fit), never cropped.
    fn hw_fit_only(&self) -> bool {
        self.hardware() && !(self.placement && self.crop)
    }

    fn stream_size(&self) -> (f32, f32) {
        if let Some((_, w, h)) = &self.video_tex {
            return (*w as f32, *h as f32);
        }
        if let Some((_, _, w, h)) = self.presenting {
            return (w as f32, h as f32);
        }
        self.current
            .as_ref()
            .map(|d| (d.width as f32, d.height as f32))
            .unwrap_or((1920.0, 1080.0))
    }

    /// The picture rectangle as currently drawn; input mapping uses the same rectangle.
    pub fn view_rect(&self) -> RectF {
        self.shown.unwrap_or_else(|| self.target_view_rect())
    }

    /// Advance the view animation one frame (call once per frame before drawing).
    pub fn update_view_anim(&mut self) {
        let target = self.target_view_rect();
        if self.last_target != Some(target) {
            if self.animate_next && !self.reduced_motion {
                if let Some(cur) = self.shown {
                    self.anim = Some((cur, Instant::now()));
                }
            }
            self.last_target = Some(target);
        }
        self.animate_next = false;
        self.shown = Some(match self.anim {
            Some((from, t0)) => {
                let t = t0.elapsed().as_secs_f32() / VIEW_ANIM.as_secs_f32();
                if t >= 1.0 {
                    self.anim = None;
                    target
                } else {
                    // Ease-out cubic: quick start, soft landing.
                    from.lerp(target, 1.0 - (1.0 - t).powi(3))
                }
            }
            None => target,
        });
    }

    /// Keyboard open and following a click: the picture at its normal (keyboard-less) size,
    /// moved just enough that the clicked spot sits in the visible area above the keyboard.
    fn follow_click_rect(&self, focus: (i32, i32), osk_h: i32) -> Option<RectF> {
        let m = self.monitor()?;
        let (sw, sh) = self.stream_size();
        let full = RectF::new(0.0, 0.0, W as f32, H as f32);
        let v = view::view_rect(full, sw, sh, &self.view, self.px_per_logical);
        let (fx, fy) = view::from_host(v, m, focus.0, focus.1);
        let visible_bottom = (H - osk_h) as f32;
        let mut dy = 0.0;
        if fy > visible_bottom - 140.0 {
            // Below or close to the keyboard: lift it to a bit above the middle of what is left,
            // never so far that a gap opens between the picture and the keyboard.
            dy = (visible_bottom * 0.55 - fy).max((visible_bottom - (v.y + v.h)).min(0.0));
        }
        let mut dx = 0.0;
        if fx < W as f32 * 0.1 || fx > W as f32 * 0.9 {
            // Zoomed in with the spot off to a side: bring it in, within the picture's range.
            let lo = (W as f32 - (v.x + v.w)).min(0.0);
            let hi = (-v.x).max(0.0);
            dx = (W as f32 * 0.35 - fx).clamp(lo, hi);
        }
        Some(RectF::new(v.x + dx, v.y + dy, v.w, v.h))
    }

    /// Where the picture should be: the area it may use and `V` within it.
    fn target_view_rect(&self) -> RectF {
        let osk_h = self.osk.as_ref().map(|o| o.height()).unwrap_or(0);
        if let (Some(_), Some(focus)) = (self.osk.as_ref(), self.osk_focus) {
            if !self.hw_fit_only() {
                if let Some(r) = self.follow_click_rect(focus, osk_h) {
                    return r;
                }
            }
        }
        let shrink = self.osk.is_some()
            && self.settings.osk_presentation == OskPresentation::Shrink
            && !self.hw_fullscreen();
        let area = if shrink {
            RectF::new(0.0, 0.0, W as f32, (H - osk_h) as f32)
        } else {
            RectF::new(0.0, 0.0, W as f32, H as f32)
        };
        let (sw, sh) = self.stream_size();
        let st = if self.hw_fit_only() {
            ViewState::default()
        } else {
            self.view
        };
        view::view_rect(area, sw, sh, &st, self.px_per_logical)
    }

    fn pointer_host(&self, x: i32, y: i32) -> Option<(i32, i32)> {
        let m = self.monitor()?;
        if self.osk.as_ref().is_some_and(|o| y >= H - o.height()) {
            return None;
        }
        if self.toolbar && y < TOOLBAR_H + 20 {
            return None;
        }
        view::to_host(self.view_rect(), m, x as f32, y as f32)
    }

    fn mods_none() -> Mods {
        Mods::default()
    }

    fn click_pos(&self) -> (i32, i32) {
        self.vmouse
    }

    fn send_button(&mut self, b: MouseButton, down: bool) {
        let (x, y) = self.click_pos();
        if down {
            self.last_click = Some((Instant::now(), (x, y)));
        }
        self.held.note_button(b, down, x, y);
        self.send(input::mouse_button(b, down, x, y, Self::mods_none()));
    }

    fn click(&mut self, b: MouseButton) {
        self.send_button(b, true);
        self.send_button(b, false);
    }

    fn move_to(&mut self, x: i32, y: i32) {
        self.vmouse = (x, y);
        self.remote_cursor = Some((x, y));
        self.held.note_pos(x, y);
        if (x, y) != self.last_move_sent {
            self.last_move_sent = (x, y);
            self.send(input::mouse_move(x, y));
        }
    }

    fn open_keyboard(&mut self) {
        let mut o = Osk::new(OskMode::Remote, self.settings.keyboard_layout);
        o.mac = self
            .peer
            .as_ref()
            .is_some_and(|p| p.platform.eq_ignore_ascii_case("Mac OS"));
        o.shortcuts = self.settings.shortcuts.clone().unwrap_or_default();
        self.view_before_osk = Some(self.view);
        self.osk_focus = self
            .last_click
            .filter(|(t, _)| self.settings.osk_follow_click && t.elapsed() < FOLLOW_CLICK_MAX_AGE)
            .map(|(_, p)| p);
        self.animate_next = true;
        self.osk = Some(o);
        self.toolbar = false;
        self.menu = Menu::None;
        // Keyboard owns the D-pad while open; release anything the D-pad was holding.
        self.dpad = [false; 4];
        if self.hw_fullscreen()
            && self.settings.osk_presentation == OskPresentation::Shrink
            && self.osk_focus.is_none()
        {
            self.notice = Some(("With hardware decoding the TV shows the picture full-screen, so the keyboard overlays it (shrink needs software decoding).".into(), Instant::now()));
        }
    }

    fn close_keyboard(&mut self) {
        self.osk = None;
        self.osk_focus = None;
        self.animate_next = true;
        if let Some(v) = self.view_before_osk.take() {
            self.view = v;
        }
    }

    pub fn tick(&mut self) {
        if let Some(p) = self.press.as_mut() {
            if !p.fired && p.since.elapsed() >= LONG_PRESS {
                p.fired = true;
                let (x, y) = p.host;
                self.move_to(x, y);
                self.click(MouseButton::Right);
            }
        }
        if self.toolbar
            && self.menu == Menu::None
            && self.osk.is_none()
            && self.toolbar_activity.elapsed() > TOOLBAR_HIDE
            && self.connected
        {
            self.toolbar = false;
        }
        // D-pad virtual mouse movement with acceleration.
        if self.settings.dpad_mode == DpadMode::Mouse
            && self.osk.is_none()
            && self.menu == Menu::None
            && !self.toolbar
            && self.dpad.iter().any(|d| *d)
        {
            let held_for = self.dpad_since.map(|t| t.elapsed().as_secs_f32()).unwrap_or(0.0);
            let speed_ui = (4.0 + held_for * 30.0).min(30.0);
            let v = self.view_rect();
            if let Some(m) = self.monitor() {
                let sx = m.w as f32 / v.w.max(1.0);
                let sy = m.h as f32 / v.h.max(1.0);
                let dx = (self.dpad[3] as i32 - self.dpad[2] as i32) as f32 * speed_ui * sx;
                let dy = (self.dpad[1] as i32 - self.dpad[0] as i32) as f32 * speed_ui * sy;
                let (nx, ny) = view::clamp_host(
                    m,
                    self.vmouse.0 + dx.round() as i32,
                    self.vmouse.1 + dy.round() as i32,
                );
                self.move_to(nx, ny);
                if self.view.mode != ViewMode::Fit && !self.hw_fit_only() {
                    let area = RectF::new(0.0, 0.0, W as f32, H as f32);
                    let (px, py) = view::pan_to_include(&self.view, v, area, m, nx, ny);
                    self.view.pan_x = px;
                    self.view.pan_y = py;
                }
            }
        }
        let dt = self.last_tick.elapsed().as_secs_f32().min(0.1);
        self.last_tick = Instant::now();
        self.edge_pan(dt);
        let decoded = self.pipe.stats.decoded.load(Ordering::Relaxed);
        if self.fps_count.0.elapsed() >= Duration::from_secs(1) {
            let el = self.fps_count.0.elapsed().as_secs_f32();
            self.fps_count.2 = (decoded - self.fps_count.1) as f32 / el;
            self.fps_count = (Instant::now(), decoded, self.fps_count.2);
        }
    }

    /// Zoom/1:1: pan while the Magic Remote pointer rests near a screen edge, and keep the
    /// remote mouse under the pointer.
    fn edge_pan(&mut self, dt: f32) {
        if self.view.mode == ViewMode::Fit
            || self.hw_fit_only()
            || self.menu != Menu::None
            || self.press.is_some_and(|p| !p.fired)
            || !self
                .last_pointer
                .is_some_and(|t| t.elapsed() < EDGE_PAN_POINTER_IDLE)
        {
            return;
        }
        let (px, py) = (self.pointer_ui.0 as f32, self.pointer_ui.1 as f32);
        let osk_h = self.osk.as_ref().map(|o| o.height()).unwrap_or(0);
        let bottom = (H - osk_h) as f32;
        if py >= bottom {
            return;
        }
        let top = if self.toolbar {
            (TOOLBAR_H + 20) as f32
        } else {
            0.0
        };
        if py < top {
            return;
        }
        let depth = |d: f32| ((EDGE_PAN_ZONE - d) / EDGE_PAN_ZONE).clamp(0.0, 1.0);
        let dir_x = depth(W as f32 - 1.0 - px) - depth(px);
        let dir_y = depth(bottom - 1.0 - py) - depth(py - top);
        if dir_x == 0.0 && dir_y == 0.0 {
            return;
        }
        let v = self.view_rect();
        let area_w = W as f32;
        let area_h = bottom;
        let step = EDGE_PAN_SPEED * dt;
        // Pan range where the picture actually moves (view::view_rect clamps beyond it).
        let pan = |cur: f32, dir: f32, len: f32, area_len: f32| -> f32 {
            if len <= area_len {
                return cur;
            }
            let lo = area_len / 2.0 / len;
            (cur.clamp(lo, 1.0 - lo) + dir * step / len).clamp(lo, 1.0 - lo)
        };
        self.view.pan_x = pan(self.view.pan_x, dir_x, v.w, area_w);
        self.view.pan_y = pan(self.view.pan_y, dir_y, v.h, area_h);
        if let Some((hx, hy)) = self.pointer_host(self.pointer_ui.0, self.pointer_ui.1) {
            self.move_to(hx, hy);
        }
    }

    // ----- input -------------------------------------------------------------------------

    /// Returns true when consumed.
    pub fn handle_input(&mut self, i: &In, ui: &mut UiState, store: &mut Store) -> bool {
        if !self.connected || self.background {
            return false;
        }
        // Physical escape chord: Ctrl+Alt+Shift+Space opens local controls.
        if let In::Key {
            key: Keycode::Space,
            mods,
            down: true,
            ..
        } = i
        {
            if store.state.settings.escape_chord_enabled && mods.ctrl && mods.alt && mods.shift {
                self.toolbar = true;
                self.menu = Menu::None;
                self.touch_toolbar();
                return true;
            }
        }
        let local_overlay = self.osk.is_some() || self.toolbar || self.menu != Menu::None;
        match i {
            In::Remote { key, down, repeat } => {
                let (key, down, repeat) = (*key, *down, *repeat);
                if key == Remote::Back {
                    // The TV delivers a keyboard's Esc as the remote's Back (same webOS
                    // scancode and keysym), so while the keyboard is in use Back is Esc for
                    // the computer. Toolbar: Back after 10 s without typing, or the chord.
                    let kb_active = self.keyboard_active_until.is_some_and(|t| Instant::now() < t);
                    if kb_active && !local_overlay {
                        if down {
                            self.keyboard_active_until = Some(Instant::now() + KEYBOARD_ACTIVE);
                        }
                        self.physical_key(
                            Keycode::Escape,
                            Some(sdl2::keyboard::Scancode::Escape),
                            &KeyMods::default(),
                            down,
                            repeat,
                        );
                        return true;
                    }
                    if down && !repeat {
                        if self.menu != Menu::None {
                            self.menu = Menu::None;
                            self.touch_toolbar();
                        } else if self.osk.is_some() {
                            self.close_keyboard();
                        } else {
                            self.toggle_toolbar();
                        }
                    }
                    return true;
                }
                if key == Remote::Blue {
                    if down && !repeat && self.menu == Menu::None {
                        if self.osk.is_some() {
                            self.close_keyboard();
                        } else {
                            self.open_keyboard();
                        }
                    }
                    return true;
                }
                if local_overlay {
                    // Overlay owns D-pad/OK; colour shortcuts are blocked while a menu or
                    // the keyboard is open, but work over the bare toolbar.
                    if self.toolbar
                        && self.osk.is_none()
                        && self.menu == Menu::None
                        && matches!(key, Remote::Red | Remote::Green | Remote::Yellow)
                    {
                        self.toolbar = false;
                        return self.handle_input(i, ui, store);
                    }
                    if down {
                        self.touch_toolbar();
                        match key {
                            Remote::Up => ui.push(UiIn::Nav(Nav::Up)),
                            Remote::Down => ui.push(UiIn::Nav(Nav::Down)),
                            Remote::Left => ui.push(UiIn::Nav(Nav::Left)),
                            Remote::Right => ui.push(UiIn::Nav(Nav::Right)),
                            Remote::Ok if !repeat => ui.push(UiIn::Activate),
                            _ => {}
                        }
                    }
                    return true;
                }
                let kb_active = self.keyboard_active_until.is_some_and(|t| Instant::now() < t);
                match key {
                    Remote::Red if down && !repeat => self.click(MouseButton::Right),
                    Remote::Green if down && !repeat => self.next_monitor(store),
                    Remote::Yellow if down && !repeat => {
                        self.settings.dpad_mode = match self.settings.dpad_mode {
                            DpadMode::Mouse => DpadMode::Arrows,
                            DpadMode::Arrows => DpadMode::Mouse,
                        };
                        self.dpad = [false; 4];
                        let rel = self.held.release_all();
                        if !rel.is_empty() {
                            self.handle.send(SessionCommand::SendMany(rel));
                        }
                        self.banner = Some((
                            match self.settings.dpad_mode {
                                DpadMode::Mouse => "D-pad: Mouse mode".into(),
                                DpadMode::Arrows => "D-pad: Arrow-key mode".into(),
                            },
                            Instant::now(),
                        ));
                        self.save_settings(store);
                    }
                    Remote::ChUp if down => self.send(input::mouse_wheel(0, 3)),
                    Remote::ChDown if down => self.send(input::mouse_wheel(0, -3)),
                    Remote::Up | Remote::Down | Remote::Left | Remote::Right | Remote::Ok => {
                        let arrows = self.settings.dpad_mode == DpadMode::Arrows || kb_active;
                        if arrows {
                            let ck = match key {
                                Remote::Up => ControlKey::UpArrow,
                                Remote::Down => ControlKey::DownArrow,
                                Remote::Left => ControlKey::LeftArrow,
                                Remote::Right => ControlKey::RightArrow,
                                _ => ControlKey::Return,
                            };
                            if down && repeat {
                                self.send(input::control_key(ck, true, false, Mods::default()));
                            } else {
                                self.held.note_control_key(ck, down);
                                self.send(input::control_key(ck, down, false, Mods::default()));
                            }
                        } else {
                            let d = match key {
                                Remote::Up => Some(0),
                                Remote::Down => Some(1),
                                Remote::Left => Some(2),
                                Remote::Right => Some(3),
                                _ => None,
                            };
                            if let Some(d) = d {
                                if down && !self.dpad.iter().any(|x| *x) {
                                    self.dpad_since = Some(Instant::now());
                                }
                                self.dpad[d] = down;
                            } else if !repeat {
                                // OK: left click; with drag-lock the button stays down
                                // until the next OK.
                                if self.drag_lock {
                                    if down {
                                        let held = self.held.is_button_down(MouseButton::Left);
                                        self.send_button(MouseButton::Left, !held);
                                        if held {
                                            self.drag_lock = false;
                                            self.banner = Some(("Drag lock released".into(), Instant::now()));
                                        }
                                    }
                                } else if self
                                    .last_ptr_button
                                    .is_some_and(|t| t.elapsed() < Duration::from_millis(400))
                                {
                                    // The same wheel click already arrived as a mouse button.
                                } else if down != self.ok_down {
                                    // Short press = left click, long press = right click.
                                    self.ok_down = down;
                                    if down {
                                        self.press = Some(PendingPress {
                                            since: Instant::now(),
                                            ui: self.pointer_ui,
                                            host: self.vmouse,
                                            fired: false,
                                        });
                                    } else if let Some(p) = self.press.take() {
                                        if !p.fired {
                                            self.move_to(p.host.0, p.host.1);
                                            self.click(MouseButton::Left);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
                true
            }
            In::PointerMove { x, y } => {
                self.grab_pointer = false;
                self.pointer_ui = (*x, *y);
                self.last_pointer = Some(Instant::now());
                if local_overlay {
                    let over_ui = (self.toolbar && *y < TOOLBAR_H + 20)
                        || self.menu != Menu::None
                        || self.osk.as_ref().is_some_and(|o| *y >= H - o.height());
                    if over_ui {
                        ui.push(UiIn::PointerMove(*x, *y));
                        self.touch_toolbar();
                        return true;
                    }
                }
                if let Some(p) = self.press {
                    let moved = (x - p.ui.0).abs().max((y - p.ui.1).abs());
                    if !p.fired && moved > DRAG_SLOP {
                        // It is a drag: press at the original point, then follow the pointer.
                        self.press = None;
                        self.move_to(p.host.0, p.host.1);
                        self.send_button(MouseButton::Left, true);
                    }
                }
                if let Some((hx, hy)) = self.pointer_host(*x, *y) {
                    self.move_to(hx, hy);
                }
                true
            }
            In::PointerButton { button, down, x, y } => {
                let over_ui = (self.toolbar && *y < TOOLBAR_H + 20)
                    || self.menu != Menu::None
                    || self.osk.as_ref().is_some_and(|o| *y >= H - o.height());
                if over_ui {
                    if !*down && *button == PtrButton::Left {
                        ui.push(UiIn::Click(*x, *y));
                    }
                    self.touch_toolbar();
                    return true;
                }
                self.last_ptr_button = Some(Instant::now());
                // Releases always go through (no stuck buttons), presses only on the picture.
                let b = match button {
                    PtrButton::Left => MouseButton::Left,
                    PtrButton::Right => MouseButton::Right,
                    PtrButton::Middle => MouseButton::Middle,
                };
                if *down && b == MouseButton::Left && !self.drag_lock {
                    // Magic Remote wheel click: decided on release / movement / long press.
                    if let Some((hx, hy)) = self.pointer_host(*x, *y) {
                        self.move_to(hx, hy);
                        self.press = Some(PendingPress {
                            since: Instant::now(),
                            ui: (*x, *y),
                            host: (hx, hy),
                            fired: false,
                        });
                    }
                } else if !*down && b == MouseButton::Left && self.press.is_some() {
                    if let Some(p) = self.press.take() {
                        if !p.fired {
                            self.move_to(p.host.0, p.host.1);
                            self.click(MouseButton::Left);
                        }
                    }
                } else if *down {
                    if let Some((hx, hy)) = self.pointer_host(*x, *y) {
                        self.move_to(hx, hy);
                        self.send_button(b, true);
                    }
                } else if self.held.is_button_down(b) {
                    if let Some((hx, hy)) = self.pointer_host(*x, *y) {
                        self.move_to(hx, hy);
                    }
                    if !(self.drag_lock && b == MouseButton::Left) {
                        self.send_button(b, false);
                    }
                }
                true
            }
            In::Wheel { dx, dy } => {
                if self.menu != Menu::None
                    || (self.osk.is_some()
                        && self.pointer_ui.1 >= H - self.osk.as_ref().map(|o| o.height()).unwrap_or(0))
                {
                    ui.push(UiIn::Wheel(*dy));
                } else {
                    self.send(input::mouse_wheel(*dx, *dy));
                }
                true
            }
            In::Key {
                key,
                scancode,
                mods,
                down,
                repeat,
            } => {
                // Remote number buttons look like keyboard digits; they must not flip the
                // D-pad into keyboard-arrow mode.
                if crate::keys::digit_of(*key).is_none() {
                    self.keyboard_active_until = Some(Instant::now() + KEYBOARD_ACTIVE);
                }
                if self.menu != Menu::None {
                    return false;
                }
                // Remote number buttons pick the computer's monitor directly (1 = first) when
                // it has several. Digits typed on a keyboard are told apart by recent typing:
                // a captured keyboard never arrives here, an uncaptured one sets
                // `keyboard_active_until` with its other keys.
                let typing = self.keyboard_active_until.is_some_and(|t| Instant::now() < t);
                let n = self.displays.len();
                if let Some(d) = crate::keys::digit_of(*key).and_then(|c| c.to_digit(10)) {
                    let plain = !(mods.ctrl || mods.alt || mods.gui || mods.shift);
                    if n > 1 && plain && !typing && (1..=n as u32).contains(&d) {
                        if *down && !*repeat {
                            self.switch_monitor(d as usize - 1, store);
                        }
                        return true;
                    }
                }
                self.physical_key(*key, *scancode, mods, *down, *repeat);
                true
            }
            In::Text(_) => true,
            _ => false,
        }
    }

    /// A key from a keyboard grabbed away from the TV (see `evgrab`): sent by position in
    /// map mode, so modifiers, F-keys and Esc all reach the computer as pressed.
    pub fn grabbed_key(&mut self, k: crate::evgrab::EvKey, store: &Store) {
        if !self.connected || self.background {
            return;
        }
        const MODS: [(u16, u8); 8] = [
            (29, 1),
            (97, 1), // Ctrl
            (56, 2),
            (100, 2), // Alt
            (42, 4),
            (54, 4), // Shift
            (125, 8),
            (126, 8), // Win
        ];
        if let Some(&(_, m)) = MODS.iter().find(|(c, _)| *c == k.code) {
            if k.down {
                self.grab_mods |= m;
            } else {
                self.grab_mods &= !m;
            }
        }
        // No `keyboard_active_until` here: that rule (remote Back counts as Esc for 10 s
        // after typing) exists because the TV reports an uncaptured keyboard's Esc as Back.
        // A captured keyboard sends its own Esc, so Back always stays the remote's Back.
        let usb = keymap::usb_from_evdev(k.code);
        if !k.repeat && k.code != 28 && !(103..=108).contains(&k.code) {
            let name = usb
                .map(|u| crate::keys::scancode_name(u as i32))
                .unwrap_or_default();
            crate::keys::push_log(format!(
                "{}{} ev{} (grabbed)",
                if k.down { "+" } else { "-" },
                if name.is_empty() { "key".into() } else { name },
                k.code
            ));
        }
        // Physical escape chord: Ctrl+Alt+Shift+Space opens local controls.
        if k.down
            && !k.repeat
            && k.code == 57
            && self.grab_mods & 7 == 7
            && store.state.settings.escape_chord_enabled
        {
            self.toolbar = true;
            self.menu = Menu::None;
            self.touch_toolbar();
            return;
        }
        let host = self
            .peer
            .as_ref()
            .and_then(|p| HostPlatform::from_peer(&p.platform));
        // Caps Lock / Num Lock of the captured keyboard, toggled by its own lock keys (the
        // TV does not see the keyboard, so this is the only record of it).
        if k.down && !k.repeat {
            match k.code {
                58 => self.caps_lock = !self.caps_lock,
                69 => self.num_lock = !self.num_lock,
                _ => {}
            }
        }
        if let Some((h, code)) = host.and_then(|h| Some((h, keymap::map_evdev(k.code, h)?))) {
            self.win_alone = false;
            let (caps, num) = keymap::lock_flags(k.code, h, self.caps_lock, self.num_lock);
            self.held.note_map_key(code, k.down);
            self.send(input::map_key_locked(code, k.down, caps, num));
        } else if let Some(sc) = usb.and_then(|u| sdl2::keyboard::Scancode::from_i32(u as i32)) {
            // Host platform unknown: the legacy path, as for keys arriving through SDL.
            if let Some(key) = Keycode::from_scancode(sc) {
                let m = self.grab_mods;
                let mods = KeyMods {
                    ctrl: m & 1 != 0,
                    alt: m & 2 != 0,
                    shift: m & 4 != 0,
                    gui: m & 8 != 0,
                    ..KeyMods::default()
                };
                self.physical_key(key, Some(sc), &mods, k.down, k.repeat);
            }
        }
    }

    /// Relative movement from a captured mouse: moves a pointer over the picture (the TV's
    /// own pointer is hidden meanwhile) and the computer's cursor with it.
    pub fn grabbed_motion(&mut self, dx: i32, dy: i32, speed: f32, accel: bool) {
        if !self.connected || self.background {
            return;
        }
        // Pointer acceleration like Windows' "Enhance pointer precision": the computer gets
        // absolute positions, which it never accelerates, so the curve is applied here.
        let now = Instant::now();
        let speed = if accel {
            let dt_ms = self
                .last_grab_motion
                .map_or(40.0, |t| (now - t).as_secs_f32() * 1000.0)
                .clamp(8.0, 40.0);
            let counts = ((dx * dx + dy * dy) as f32).sqrt();
            speed * accel_gain(counts / dt_ms)
        } else {
            speed
        };
        self.last_grab_motion = Some(now);
        if !self.grab_pointer {
            self.grab_pointer = true;
            self.grab_pos = if self.pointer_ui == (0, 0) {
                (W as f32 / 2.0, H as f32 / 2.0)
            } else {
                (self.pointer_ui.0 as f32, self.pointer_ui.1 as f32)
            };
        }
        let v = self.view_rect();
        let (x0, x1) = (v.x.max(0.0), (v.x + v.w).min(W as f32) - 1.0);
        let (y0, y1) = (v.y.max(0.0), (v.y + v.h).min(H as f32) - 1.0);
        let x = (self.grab_pos.0 + dx as f32 * speed).clamp(x0, x1.max(x0));
        let y = (self.grab_pos.1 + dy as f32 * speed).clamp(y0, y1.max(y0));
        self.grab_pos = (x, y);
        self.pointer_ui = (x as i32, y as i32);
        self.last_pointer = Some(Instant::now());
        if let Some((hx, hy)) = self.pointer_host(x as i32, y as i32) {
            self.move_to(hx, hy);
        }
    }

    pub fn grabbed_button(&mut self, b: crate::evgrab::EvButton, down: bool) {
        if !self.connected || self.background {
            return;
        }
        let b = match b {
            crate::evgrab::EvButton::Left => MouseButton::Left,
            crate::evgrab::EvButton::Right => MouseButton::Right,
            crate::evgrab::EvButton::Middle => MouseButton::Middle,
        };
        // Releases only for buttons we pressed (no stray ups after a grab change).
        if down || self.held.is_button_down(b) {
            self.last_ptr_button = Some(Instant::now());
            self.send_button(b, down);
        }
    }

    pub fn grabbed_wheel(&mut self, dx: i32, dy: i32) {
        if self.connected && !self.background {
            self.send(input::mouse_wheel(dx, dy));
        }
    }

    /// Release everything held from a grabbed keyboard (the grab is ending).
    pub fn grab_ended(&mut self) {
        self.grab_mods = 0;
        self.grab_pointer = false;
        self.pause_input();
    }

    /// Host code of a physical key in map mode, when the host platform is known.
    fn map_code(&self, scancode: Option<sdl2::keyboard::Scancode>) -> Option<u32> {
        let host = HostPlatform::from_peer(&self.peer.as_ref()?.platform)?;
        keymap::map_code(scancode? as i32, host)
    }

    fn send_map_key(&mut self, code: u32, down: bool) {
        self.held.note_map_key(code, down);
        self.send(input::map_key(code, down));
    }

    fn physical_key(
        &mut self,
        key: Keycode,
        scancode: Option<sdl2::keyboard::Scancode>,
        mods: &KeyMods,
        down: bool,
        repeat: bool,
    ) {
        // Map mode (physical key positions with real press/release, as the RustDesk desktop
        // client sends) for modifiers, shortcuts and non-text keys: the host then holds Alt
        // across Tab presses, Shift across arrows, etc. Plain typing stays text so it comes
        // out right whatever layout the host uses; AltGr (Hungarian symbols) stays on the
        // legacy path, which types the resulting character.
        if let Some(code) = self.map_code(scancode) {
            let is_mod = matches!(
                key,
                Keycode::LCtrl
                    | Keycode::RCtrl
                    | Keycode::LShift
                    | Keycode::RShift
                    | Keycode::LAlt
                    | Keycode::LGui
                    | Keycode::RGui
            );
            let hotkey = mods.ctrl || mods.alt || mods.gui;
            let text = !hotkey && keycode_char(key, mods).is_some();
            if is_mod || (!text && !mods.altgr) {
                self.win_alone = false;
                self.send_map_key(code, down);
                return;
            }
        }
        let m = Mods {
            ctrl: mods.ctrl,
            alt: mods.alt,
            shift: mods.shift,
            meta: mods.gui,
            altgr: false,
        };
        // Bare modifiers are not sent on their own (legacy mode attaches modifiers to each
        // key), except a lone Win/Command press, which opens the Start menu.
        match key {
            Keycode::LGui | Keycode::RGui => {
                if down && !repeat {
                    self.win_alone = true;
                } else if !down && self.win_alone {
                    self.win_alone = false;
                    self.send(input::control_key(ControlKey::Meta, true, true, Mods::default()));
                }
                return;
            }
            Keycode::LCtrl
            | Keycode::RCtrl
            | Keycode::LShift
            | Keycode::RShift
            | Keycode::LAlt
            | Keycode::RAlt => return,
            _ => {}
        }
        if down {
            self.win_alone = false;
        }
        if !m.any_hotkey() {
            if let Some(c) = keycode_char(key, mods) {
                if down {
                    self.send(input::text(&c.to_string()));
                }
                return;
            }
        }
        match physical_to_remote(key, mods) {
            // Shortcuts (Alt+Tab, Ctrl+Esc, Win+E…) go as one press carrying the modifiers,
            // the way the on-screen keyboard sends them; separate down/up events made the
            // host release the modifier between them.
            Some(RemoteKey::Control(ck)) if m.any_hotkey() => {
                if down {
                    self.send(input::control_key(ck, true, true, m));
                }
            }
            Some(RemoteKey::Control(ck)) => {
                if repeat && down {
                    self.send(input::control_key(ck, true, false, m));
                } else {
                    self.held.note_control_key(ck, down);
                    self.send(input::control_key(ck, down, false, m));
                }
            }
            Some(RemoteKey::Char(c)) if down => self.send(input::chr_key(c, true, true, m)),
            Some(RemoteKey::Char(_)) => {}
            None => {}
        }
    }

    pub fn osk_actions(&mut self, acts: Vec<OskAction>, store: &mut Store) {
        let linux = self.peer.as_ref().is_some_and(|p| p.platform == "Linux");
        let _ = linux;
        for a in acts {
            match a {
                OskAction::Text(t) => self.send(input::text(&t)),
                OskAction::Chord(c) => {
                    for m in input::chord_messages(&c) {
                        self.send(m);
                    }
                }
                OskAction::CtrlAltDel => self.send(input::ctrl_alt_del()),
                OskAction::Close => self.close_keyboard(),
                OskAction::LayoutChanged(l) => {
                    self.settings.keyboard_layout = l;
                    self.save_settings(store);
                }
                OskAction::ShortcutsChanged(s) => {
                    self.settings.shortcuts = Some(s);
                    self.save_settings(store);
                }
                OskAction::Backspace | OskAction::Submit => {}
            }
        }
    }

    fn upload_video(&mut self, g: &mut Gfx) {
        if self.hardware() {
            return;
        }
        let pic = self.pipe.mailbox.lock().ok().and_then(|mut m| m.take());
        let Some(pic) = pic else { return };
        let needs_new = self
            .video_tex
            .as_ref()
            .is_none_or(|(_, w, h)| *w != pic.width || *h != pic.height);
        if needs_new {
            match g
                .texture_creator()
                .create_texture_streaming(PixelFormatEnum::IYUV, pic.width, pic.height)
            {
                Ok(t) => self.video_tex = Some((t, pic.width, pic.height)),
                Err(e) => {
                    log::error!("video texture: {e}");
                    return;
                }
            }
        }
        if let Some((t, _, _)) = self.video_tex.as_mut() {
            let _ = t.update_yuv(
                None,
                &pic.y,
                pic.y_stride,
                &pic.u,
                pic.uv_stride,
                &pic.v,
                pic.uv_stride,
            );
        }
    }

    fn upload_cursor(&mut self, g: &mut Gfx) {
        for c in std::mem::take(&mut self.pending_cursors) {
            if let Ok(mut t) = g.texture_creator().create_texture_static(
                PixelFormatEnum::ABGR8888,
                c.width as u32,
                c.height as u32,
            ) {
                let _ = t.update(None, &c.rgba, (c.width * 4) as usize);
                t.set_blend_mode(sdl2::render::BlendMode::Blend);
                self.cursors.insert(
                    c.id,
                    CursorTex {
                        tex: t,
                        hotx: c.hotx,
                        hoty: c.hoty,
                        w: c.width as u32,
                        h: c.height as u32,
                    },
                );
                self.cursor_id = c.id;
            }
        }
    }
}

/// Draw the session screen and its overlays.
/// Pointer gain for a mouse moving at `v` counts per millisecond (1 ≈ one inch per second on
/// a 1000 DPI mouse): half speed for slow, precise moves, normal at a brisk speed, up to
/// 1.5x for fast sweeps, linear in between (the shape of Windows' default curve, toned down
/// after testing on a TV: the first, steeper curve felt too fast).
pub fn accel_gain(v: f32) -> f32 {
    const CURVE: [(f32, f32); 3] = [(0.0, 0.5), (1.5, 1.0), (6.0, 1.5)];
    let v = v.max(0.0);
    for w in CURVE.windows(2) {
        let ((v0, g0), (v1, g1)) = (w[0], w[1]);
        if v <= v1 {
            return g0 + (g1 - g0) * (v - v0) / (v1 - v0);
        }
    }
    CURVE[CURVE.len() - 1].1
}

pub fn draw(app: &mut App, f: &mut Frame, overlay: bool) {
    let Some(a) = app.active.as_mut() else {
        f.g.clear(theme::BG);
        return;
    };
    a.px_per_logical = f.g.raster_scale;
    a.reduced_motion = app.store.state.settings.reduced_motion;
    a.placement = app.hwplane.is_some() && rdtv_media::ndl::window_bound();
    a.crop = app.hwplane.as_ref().is_some_and(|p| p.can_crop());
    a.update_view_anim();
    if a.placement && a.hardware() {
        if let Some(p) = app.hwplane.as_mut() {
            p.note_generation(rdtv_media::ndl::window_generation());
        }
        let v = a.view_rect();
        let stream = a.stream_size();
        let ok = match crate::hwplane::crop_for(v, stream, (W as f32, H as f32), f.g.raster_scale) {
            Some((src, dst)) => {
                let org = crate::hwplane::SdlRect {
                    x: 0,
                    y: 0,
                    w: stream.0 as i32,
                    h: stream.1 as i32,
                };
                app.hwplane.as_mut().is_some_and(|p| p.place(org, src, dst))
            }
            None => true,
        };
        if !ok && app.hwplane.as_ref().is_some_and(|p| p.failures >= 3) {
            // The compositor keeps refusing: stop pretending placement works.
            a.placement = false;
            app.hwplane_error = Some("SDL_webOSSetExportedWindow keeps failing".into());
        }
    }
    a.upload_video(f.g);
    a.upload_cursor(f.g);
    let hw = a.hardware();
    if hw {
        // The decoded picture is on the hardware plane below: punch through.
        f.g.canvas.set_blend_mode(sdl2::render::BlendMode::None);
        if a.placement {
            // Placed picture: opaque black around it, transparent only over it.
            f.g.clear(Color::RGB(0, 0, 0));
            let v = a.view_rect();
            let x0 = v.x.max(0.0);
            let y0 = v.y.max(0.0);
            let x1 = (v.x + v.w).min(W as f32);
            let y1 = (v.y + v.h).min(H as f32);
            if x1 > x0 && y1 > y0 {
                f.g.fill(
                    Rect::new(x0 as i32, y0 as i32, (x1 - x0) as u32, (y1 - y0) as u32),
                    Color::RGBA(0, 0, 0, 0),
                );
            }
        } else {
            f.g.clear(Color::RGBA(0, 0, 0, 0));
        }
        f.g.canvas.set_blend_mode(sdl2::render::BlendMode::Blend);
    } else {
        f.g.clear(Color::RGB(0, 0, 0));
        let v = a.view_rect();
        if let Some((t, _, _)) = a.video_tex.as_ref() {
            let _ = f.g.canvas.copy(t, None, v.to_sdl());
        } else if a.connected {
            f.g.text_centered(
                "Waiting for the first picture…",
                Rect::new(0, 0, W as u32, H as u32),
                size::LARGE,
                false,
                theme::TEXT_DIM,
            );
        }
    }
    // Remote cursor for D-pad mouse use (the Magic Remote pointer is drawn by the TV).
    let pointer_recent = a
        .last_pointer
        .is_some_and(|t| t.elapsed() < Duration::from_secs(3));
    if a.settings.show_remote_cursor || a.grab_pointer {
        // The host does not draw its cursor into the video; draw it where the host says it is.
        let v = a.view_rect();
        if let (Some(m), Some(c)) = (a.monitor(), a.cursors.get(&a.cursor_id)) {
            let (hx, hy) = a.remote_cursor.unwrap_or(a.vmouse);
            let (ux, uy) = view::from_host(v, m, hx, hy);
            let scale = (v.w / m.w as f32).clamp(0.5, 2.0);
            let dst = Rect::new(
                (ux - c.hotx as f32 * scale) as i32,
                (uy - c.hoty as f32 * scale) as i32,
                ((c.w as f32 * scale) as u32).max(1),
                ((c.h as f32 * scale) as u32).max(1),
            );
            let _ = f.g.canvas.copy(&c.tex, None, dst);
        } else if let (true, Some(m)) = (a.grab_pointer, a.monitor()) {
            // No cursor image from the computer yet: a dot, so the mouse is never invisible.
            let (ux, uy) = view::from_host(v, m, a.vmouse.0, a.vmouse.1);
            f.g.round(Rect::new(ux as i32 - 8, uy as i32 - 8, 16, 16), 8, theme::ACCENT2);
        }
    } else if a.settings.dpad_mode == DpadMode::Mouse && !pointer_recent && a.osk.is_none() {
        let v = a.view_rect();
        if let (Some(m), Some(c)) = (a.monitor(), a.cursors.get(&a.cursor_id)) {
            let (ux, uy) = view::from_host(v, m, a.vmouse.0, a.vmouse.1);
            let scale = (v.w / m.w as f32).clamp(0.5, 2.0);
            let dst = Rect::new(
                (ux - c.hotx as f32 * scale) as i32,
                (uy - c.hoty as f32 * scale) as i32,
                ((c.w as f32 * scale) as u32).max(1),
                ((c.h as f32 * scale) as u32).max(1),
            );
            let _ = f.g.canvas.copy(&c.tex, None, dst);
        } else if let Some(m) = a.monitor() {
            let v = a.view_rect();
            let (ux, uy) = view::from_host(v, m, a.vmouse.0, a.vmouse.1);
            f.g.round(Rect::new(ux as i32 - 8, uy as i32 - 8, 16, 16), 8, theme::ACCENT2);
        }
    }
    let inert = overlay;
    f.set_inert(inert);
    // Banner (monitor switch / mode change).
    if let Some((txt, t)) = a.banner.clone() {
        if t.elapsed() < Duration::from_millis(2500) {
            let w = f.g.text_width(&txt, size::LARGE, true) + 60;
            let r = Rect::new((W - w) / 2, H / 2 - 50, w as u32, 100);
            f.g.round(r, 24, Color::RGBA(10, 18, 34, 220));
            f.g.text_centered(&txt, r, size::LARGE, true, theme::TEXT);
        } else {
            a.banner = None;
        }
    }
    if let Some((txt, t)) = a.notice.clone() {
        if t.elapsed() < Duration::from_secs(7) {
            let w = (f.g.text_width(&txt, size::BODY, false) + 60).min(W - 120);
            let r = Rect::new(
                (W - w) / 2,
                H - 140 - a.osk.as_ref().map(|o| o.height()).unwrap_or(0),
                w as u32,
                70,
            );
            f.g.round(r, 18, Color::RGBA(60, 40, 10, 230));
            f.g.text_fit(
                &txt,
                r.x() + 30,
                r.y() + 18,
                size::BODY,
                false,
                theme::TEXT,
                w - 60,
            );
        } else {
            a.notice = None;
        }
    }
    if a.toolbar {
        draw_toolbar(app, f);
    }
    let Some(a) = app.active.as_mut() else { return };
    if a.menu != Menu::None {
        draw_menu(app, f);
    }
    let Some(a) = app.active.as_mut() else { return };
    if let Some(mut o) = a.osk.take() {
        let acts = o.draw(f);
        a.osk = Some(o);
        a.osk_actions(acts, &mut app.store);
    }
}

fn draw_toolbar(app: &mut App, f: &mut Frame) {
    let Some(a) = app.active.as_mut() else { return };
    f.g.fill(
        Rect::new(0, 0, W as u32, TOOLBAR_H as u32),
        Color::RGBA(10, 18, 34, 235),
    );
    let host = a
        .peer
        .as_ref()
        .map(|p| {
            if p.hostname.is_empty() {
                a.peer_id.clone()
            } else {
                p.hostname.clone()
            }
        })
        .unwrap_or_default();
    let status = format!(
        "{}{}",
        a.route.map(|r| r.label()).unwrap_or(""),
        if a.secured { " · encrypted" } else { "" }
    );
    let y = 18;
    let h = 68u32;
    let mon_label = a
        .current
        .as_ref()
        .map(|d| format!("Monitor {}/{}", d.index + 1, a.displays.len().max(1)))
        .unwrap_or_else(|| "Monitor".into());
    let mode_label = match a.settings.dpad_mode {
        DpadMode::Mouse => "Mouse",
        DpadMode::Arrows => "Arrows",
    };
    let items: Vec<(&str, String, Option<Color>, &str)> = vec![
        ("tb-kbd", "Keyboard".into(), Some(theme::BLUE_KEY), "Blue"),
        ("tb-mon", mon_label, Some(theme::GREEN_KEY), "Green"),
        ("tb-mode", mode_label.into(), Some(theme::YELLOW_KEY), "Yellow"),
        ("tb-view", "View".into(), None, ""),
        ("tb-keys", "Keys".into(), None, ""),
        (
            "tb-audio",
            if a.settings.muted {
                "Unmute".into()
            } else {
                "Mute".into()
            },
            None,
            "",
        ),
        ("tb-quality", "Quality".into(), None, ""),
        ("tb-info", "Info".into(), None, ""),
        ("tb-disc", "Disconnect".into(), None, ""),
    ];
    // Buttons are right-aligned; the connection name and status get the rest of the width.
    let widths: Vec<i32> = items
        .iter()
        .map(|(_, label, col, _)| {
            f.g.text_width(label, size::BODY, true) + if col.is_some() { 66 } else { 36 }
        })
        .collect();
    let buttons_w: i32 = widths.iter().map(|w| w + 10).sum::<i32>() - 10;
    let mut x = (W - 24 - buttons_w).max(310);
    let left_w = x - 30 - 20;
    f.g.text_fit(&host, 30, 14, size::BODY, true, theme::TEXT, left_w);
    f.g.text_fit(&status, 30, 56, size::SMALL, false, theme::TEXT_DIM, left_w);
    let mut clicked = None;
    for ((key, label, col, kn), w) in items.iter().zip(widths) {
        let _ = kn;
        let r = Rect::new(x, y, w as u32, h);
        if f.key_button(id(key), r, label, *col, "") {
            clicked = Some(*key);
        }
        x += w + 10;
    }
    let Some(c) = clicked else { return };
    let store = &mut app.store;
    let a = app.active.as_mut().unwrap();
    a.touch_toolbar();
    match c {
        "tb-kbd" => a.open_keyboard(),
        "tb-mon" => a.menu = Menu::Monitors,
        "tb-mode" => {
            a.settings.dpad_mode = match a.settings.dpad_mode {
                DpadMode::Mouse => DpadMode::Arrows,
                DpadMode::Arrows => DpadMode::Mouse,
            };
            a.save_settings(store);
        }
        "tb-view" => a.menu = Menu::View,
        "tb-keys" => a.menu = Menu::Keys,
        "tb-audio" => {
            a.settings.muted = !a.settings.muted;
            a.ring.set_muted(a.settings.muted);
            a.save_settings(store);
        }
        "tb-quality" => a.menu = Menu::Quality,
        "tb-info" => a.menu = Menu::Info,
        "tb-disc" => {
            let lock = a.settings.lock_on_disconnect;
            app.end_session(lock, "user disconnected");
        }
        _ => {}
    }
}

fn draw_menu(app: &mut App, f: &mut Frame) {
    let Some(a) = app.active.as_mut() else { return };
    let menu = a.menu;
    let w = 760;
    let x = (W - w) / 2;
    let top = TOOLBAR_H + 30;
    let row_h = 76;
    let gap = 12;
    enum Act {
        SmoothMotion,
        Monitor(usize),
        View(ViewMode),
        ZoomIn,
        ZoomOut,
        Cad,
        Lock,
        Chord(&'static [&'static str]),
        DoubleClick,
        DragLock,
        Refresh,
        Release,
        Quality(Quality),
        Fps(u32),
        OskPresentation,
        OskFollow,
        LockOnDisconnect,
        PeerSettings,
        Close,
    }
    let mut rows: Vec<(String, Act)> = Vec::new();
    let title;
    match menu {
        Menu::Monitors => {
            title = "Monitors".to_owned();
            for (i, d) in a.displays.iter().enumerate() {
                let cur = a.current.as_ref().is_some_and(|c| c.index == d.index);
                let name = if d.name.is_empty() {
                    format!("Monitor {}", i + 1)
                } else {
                    d.name.clone()
                };
                rows.push((
                    format!(
                        "{}{} · {}x{}",
                        if cur { "● " } else { "" },
                        name,
                        d.width,
                        d.height
                    ),
                    Act::Monitor(i),
                ));
            }
        }
        Menu::View => {
            title = "View (on the TV only)".to_owned();
            let hw = a.hw_fit_only();
            rows.push(("Fit to screen".into(), Act::View(ViewMode::Fit)));
            if hw {
                rows.push((
                    "1:1 and zoom need software decoding (this TV cannot crop the hardware picture)".into(),
                    Act::Close,
                ));
            } else {
                rows.push(("Original size (1:1 pixels)".into(), Act::View(ViewMode::Original)));
                rows.push((
                    format!(
                        "Zoom in (now {:.1}x)",
                        if a.view.mode == ViewMode::Zoom {
                            a.view.zoom
                        } else {
                            1.0
                        }
                    ),
                    Act::ZoomIn,
                ));
                rows.push(("Zoom out".into(), Act::ZoomOut));
            }
            rows.push((
                format!(
                    "Keyboard follows last click: {}",
                    if a.settings.osk_follow_click { "on" } else { "off" }
                ),
                Act::OskFollow,
            ));
            rows.push((
                format!(
                    "Keyboard: {}",
                    match a.settings.osk_presentation {
                        OskPresentation::Shrink => "shrink picture above keyboard",
                        OskPresentation::Overlay => "overlay lower picture",
                    }
                ),
                Act::OskPresentation,
            ));
        }
        Menu::Keys => {
            title = "Keys & actions".to_owned();
            rows.push(("Send Ctrl+Alt+Del".into(), Act::Cad));
            rows.push(("Lock remote computer".into(), Act::Lock));
            rows.push(("Escape".into(), Act::Chord(&["Esc"])));
            rows.push(("Windows / Super key".into(), Act::Chord(&["Meta"])));
            rows.push(("Alt+Tab".into(), Act::Chord(&["Alt", "Tab"])));
            rows.push(("Alt+F4".into(), Act::Chord(&["Alt", "F4"])));
            rows.push(("Double-click".into(), Act::DoubleClick));
            rows.push((
                if a.drag_lock {
                    "Drag lock: on (OK releases)".into()
                } else {
                    "Drag lock (hold left button)".into()
                },
                Act::DragLock,
            ));
            rows.push(("Refresh video".into(), Act::Refresh));
            rows.push(("Release stuck keys and buttons".into(), Act::Release));
            rows.push((
                format!(
                    "Lock on disconnect: {}",
                    if a.settings.lock_on_disconnect {
                        "on"
                    } else {
                        "off"
                    }
                ),
                Act::LockOnDisconnect,
            ));
            rows.push(("Computer settings…".into(), Act::PeerSettings));
        }
        Menu::Quality => {
            title = "Picture quality".to_owned();
            rows.push((
                format!(
                    "{}Balanced (default)",
                    if a.settings.quality == Quality::Balanced {
                        "● "
                    } else {
                        ""
                    }
                ),
                Act::Quality(Quality::Balanced),
            ));
            rows.push((
                format!(
                    "{}Best (sharpest text)",
                    if a.settings.quality == Quality::Best {
                        "● "
                    } else {
                        ""
                    }
                ),
                Act::Quality(Quality::Best),
            ));
            rows.push((
                format!(
                    "{}Low (fast)",
                    if a.settings.quality == Quality::Low {
                        "● "
                    } else {
                        ""
                    }
                ),
                Act::Quality(Quality::Low),
            ));
            // Higher levels like the official client's custom quality; the public server's
            // relay allows at most 100% (upstream `allow_more`), so they are offered only on
            // an own server or a direct connection.
            let public_relay = a.profile_id == "public" && a.route == Some(Route::Relay);
            if !public_relay {
                for q in Quality::HIGH {
                    rows.push((
                        format!("{}{}", if a.settings.quality == q { "● " } else { "" }, q.label()),
                        Act::Quality(q),
                    ));
                }
            }
            for fps in [30u32, 60, 120] {
                rows.push((
                    format!(
                        "{}Frame rate {fps}{}",
                        if a.settings.effective_fps() == fps {
                            "● "
                        } else {
                            ""
                        },
                        if fps == 120 { " (experimental)" } else { "" }
                    ),
                    Act::Fps(fps),
                ));
            }
            rows.push((
                format!(
                    "Smooth motion: {}",
                    if a.settings.smooth_motion { "on" } else { "off" }
                ),
                Act::SmoothMotion,
            ));
        }
        Menu::Info => {
            title = "Session info".to_owned();
            let p = a
                .presenting
                .map(|(c, hw, w, h)| {
                    format!(
                        "{} {}x{} · {}",
                        c.name(),
                        w,
                        h,
                        if hw {
                            "hardware decoder"
                        } else {
                            "software decoder"
                        }
                    )
                })
                .unwrap_or_else(|| "no picture yet".into());
            let st = &a.pipe.stats;
            rows.push((format!("Video: {p}"), Act::Close));
            rows.push((
                format!(
                    "Decoded {:.0} fps · received {} · dropped {}",
                    a.fps_count.2,
                    st.received.load(Ordering::Relaxed),
                    st.dropped.load(Ordering::Relaxed)
                ),
                Act::Close,
            ));
            rows.push((
                if a.settings.smooth_motion {
                    format!(
                        "Smooth motion: on, {} ms buffer",
                        st.pacing_delay_ms.load(Ordering::Relaxed)
                    )
                } else {
                    "Smooth motion: off".to_owned()
                },
                Act::Close,
            ));
            rows.push((
                format!(
                    "Audio queue {} ms{}",
                    a.ring.queued_ms(),
                    if a.settings.muted { " (muted)" } else { "" }
                ),
                Act::Close,
            ));
            let peer = a
                .peer
                .as_ref()
                .map(|p| format!("{} · {} · RustDesk {}", p.hostname, p.platform, p.version))
                .unwrap_or_default();
            rows.push((format!("Host: {peer}"), Act::Close));
            rows.push((
                format!(
                    "Route: {} · {}",
                    a.route.map(|r| r.label()).unwrap_or("?"),
                    if a.secured {
                        "end-to-end key negotiated"
                    } else {
                        "not end-to-end encrypted (no verified peer key)"
                    }
                ),
                Act::Close,
            ));
            if a.uac {
                rows.push((
                    "The remote side shows an elevated (UAC) window".into(),
                    Act::Close,
                ));
            }
        }
        Menu::None => return,
    }
    let n = rows.len() as i32;
    let h = 100 + n * (row_h + gap);
    let panel = Rect::new(x, top, w as u32, h.min(H - top - 20) as u32);
    f.g.round(panel, 24, Color::RGBA(22, 33, 56, 248));
    f.g.text_fit(&title, x + 30, top + 26, size::LARGE, true, theme::TEXT, w - 60);
    let visible = ((H - top - 140) / (row_h + gap)).max(1) as usize;
    let focused_index = rows
        .iter()
        .enumerate()
        .position(|(i, _)| f.is_focused(idx("menu-row", i)));
    let first = f.list_scroll(id("menu-list"), focused_index, visible, rows.len());
    let mut picked = None;
    for (i, (label, _)) in rows.iter().enumerate().skip(first).take(visible) {
        let ry = top + 90 + (i - first) as i32 * (row_h + gap);
        let r = Rect::new(x + 24, ry, (w - 48) as u32, row_h as u32);
        let (foc, act) = f.register(idx("menu-row", i), r);
        f.g.round(r, 14, if foc { theme::PANEL_HI } else { theme::ROW });
        if foc {
            f.focus_ring(r, 14);
        }
        f.g.text_fit(
            label,
            r.x() + 24,
            r.y() + 20,
            size::BODY,
            false,
            theme::TEXT,
            w - 100,
        );
        if act {
            picked = Some(i);
        }
    }
    let Some(i) = picked else { return };
    let act = rows.swap_remove(i).1;
    let store = &mut app.store;
    let a = app.active.as_mut().unwrap();
    a.touch_toolbar();
    match act {
        Act::Monitor(i) => {
            a.switch_monitor(i, store);
            a.menu = Menu::None;
        }
        Act::View(m) => {
            a.animate_next = true;
            a.view.mode = m;
            if m == ViewMode::Fit {
                a.view.zoom = 1.0;
            }
            a.save_settings(store);
        }
        Act::ZoomIn => {
            a.animate_next = true;
            if a.view.mode != ViewMode::Zoom {
                a.view.mode = ViewMode::Zoom;
                a.view.zoom = 1.0;
            }
            a.view.zoom = (a.view.zoom * 1.5).min(view::MAX_ZOOM);
            if let Some(m) = a.monitor() {
                a.view.pan_x = (a.vmouse.0 - m.x) as f32 / m.w as f32;
                a.view.pan_y = (a.vmouse.1 - m.y) as f32 / m.h as f32;
            }
            a.save_settings(store);
        }
        Act::ZoomOut => {
            a.animate_next = true;
            a.view.zoom = (a.view.zoom / 1.5).max(1.0);
            if a.view.zoom <= 1.0 {
                a.view.mode = ViewMode::Fit;
            }
            a.save_settings(store);
        }
        Act::Cad => {
            a.send(input::ctrl_alt_del());
            a.menu = Menu::None;
        }
        Act::Lock => {
            a.send(input::lock_screen());
            a.notice = Some(("Lock request sent to the remote computer".into(), Instant::now()));
            a.menu = Menu::None;
        }
        Act::Chord(keys) => {
            let ks: Vec<String> = keys.iter().map(|s| s.to_string()).collect();
            if let Some(c) = input::parse_chord(&ks) {
                for m in input::chord_messages(&c) {
                    a.send(m);
                }
            }
            a.menu = Menu::None;
        }
        Act::DoubleClick => {
            a.click(MouseButton::Left);
            a.click(MouseButton::Left);
            a.menu = Menu::None;
        }
        Act::DragLock => {
            a.drag_lock = !a.drag_lock;
            if !a.drag_lock && a.held.is_button_down(MouseButton::Left) {
                a.send_button(MouseButton::Left, false);
            }
            a.menu = Menu::None;
            a.toolbar = false;
        }
        Act::Refresh => {
            a.pipe.reset();
            if let Some(d) = &a.current {
                a.handle.send(SessionCommand::RefreshVideo(d.index));
            }
            a.menu = Menu::None;
        }
        Act::Release => {
            let rel = a.held.release_all();
            a.handle.send(SessionCommand::SendMany(rel));
            for ck in [
                ControlKey::Control,
                ControlKey::Shift,
                ControlKey::Alt,
                ControlKey::Meta,
                ControlKey::RAlt,
            ] {
                a.send(input::control_key(ck, false, false, Mods::default()));
            }
            for b in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
                let (x, y) = a.vmouse;
                a.send(input::mouse_button(b, false, x, y, Mods::default()));
            }
            a.drag_lock = false;
            a.notice = Some(("Released all keys and buttons".into(), Instant::now()));
            a.menu = Menu::None;
        }
        Act::Quality(q) => {
            a.settings.quality = q;
            a.handle.send(SessionCommand::SetQuality(q));
            a.save_settings(store);
        }
        Act::SmoothMotion => {
            a.settings.smooth_motion = !a.settings.smooth_motion;
            a.apply_pacing();
            a.save_settings(store);
        }
        Act::Fps(fps) => {
            a.settings.fps = fps;
            a.apply_pacing();
            a.handle.send(SessionCommand::SetFps(fps));
            a.save_settings(store);
        }
        Act::OskFollow => {
            a.settings.osk_follow_click = !a.settings.osk_follow_click;
            a.save_settings(store);
        }
        Act::OskPresentation => {
            a.animate_next = true;
            a.settings.osk_presentation = match a.settings.osk_presentation {
                OskPresentation::Shrink => OskPresentation::Overlay,
                OskPresentation::Overlay => OskPresentation::Shrink,
            };
            a.save_settings(store);
        }
        Act::LockOnDisconnect => {
            a.settings.lock_on_disconnect = !a.settings.lock_on_disconnect;
            a.save_settings(store);
        }
        Act::PeerSettings => {
            let peer = a.peer_id.clone();
            a.menu = Menu::None;
            app.go(Screen::PeerSettings(peer));
        }
        Act::Close => {}
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn acceleration_curve() {
        assert_eq!(super::accel_gain(0.0), 0.5);
        assert_eq!(super::accel_gain(1.5), 1.0);
        assert_eq!(super::accel_gain(3.75), 1.25);
        assert_eq!(super::accel_gain(6.0), 1.5);
        assert_eq!(super::accel_gain(50.0), 1.5);
        assert!(super::accel_gain(0.75) > 0.5 && super::accel_gain(0.75) < 1.0);
    }

    use super::*;

    #[test]
    fn keycode_chars() {
        let none = KeyMods::default();
        let shift = KeyMods {
            shift: true,
            ..Default::default()
        };
        assert_eq!(keycode_char(Keycode::A, &none), Some('a'));
        assert_eq!(keycode_char(Keycode::A, &shift), Some('A'));
        assert_eq!(keycode_char(Keycode::Num1, &shift), Some('!'));
        assert_eq!(keycode_char(Keycode::F1, &none), None);
        assert_eq!(keycode_char(Keycode::Kp5, &shift), Some('5'));
        assert_eq!(keycode_char(Keycode::Num5, &none), Some('5'));
    }
}
