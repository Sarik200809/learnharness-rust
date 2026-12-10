//! Shared pan/zoom stage: the GPUI host for the session-overlay focus
//! view (mermaid diagram focus, submitted-image focus, plan popup —
//! one geometry for all of them, `spec/spikes/mermaid-gpui.md` §7).
//!
//! Two layers:
//! - [`StageViewport`] — the pure state machine mirroring the wiring in
//!   `learnharness/components/session-overlay.tsx:150-234` (size via
//!   ResizeObserver, `userAdjusted` ref reset at the fit floor, refit
//!   on size change unless user-adjusted, wheel zoom-to-cursor, drag
//!   pan locked at the floor, step buttons ×/÷1.25, fit button) over
//!   the shared math in `lh_core::pan_zoom` (port of
//!   `components/pan-zoom.ts`).
//! - [`stage_element`] — the presentation shell (header, letterboxed
//!   viewport with the child positioned at `view.x/y` sized
//!   `box × zoom`, hint + step/fit chrome) with the oracle's exact
//!   strings. Handlers are plain callbacks ([`StageCallbacks`]) so the
//!   future app wiring supplies `cx.listener`-backed closures.
//!
//! Wired live (batch PZWIRE):
//! - Opening: `MarkdownPlugin::render` receives `&mut App`, not a view
//!   `Context` (deviation D105 seam), so the mermaid plugin carries an
//!   injected [`StageOpenCallback`] (builder: `with_stage_open`) wired
//!   at every transcript/question construction site from the view's
//!   `WeakEntity`. The plugin wraps the diagram in a click target only
//!   when a callback is present and the replay plan's box is valid;
//!   with no callback the rendered element is unchanged. Only the
//!   DrawList route can open the stage today (it is the only route
//!   carrying a [`ReplayPlan`]); the outlined-SVG route stays inert —
//!   oracle parity gap recorded for the orchestrator.
//! - Wheel/drag: attached in [`stage_element`] over plain callbacks
//!   that receive `&mut App` (app_view backs them with WeakEntity
//!   updates). Container origin+size come from a measuring `canvas`
//!   inside the viewport whose prepaint records bounds into a shared
//!   [`StageBoundsSlot`] and fires `on_measure_changed` ONLY when the
//!   bounds changed; app_view turns that into one deferred
//!   `on_next_frame` notify, so the feedback converges in one extra
//!   frame instead of looping. gpui-pre 0.3.15 `div` has no
//!   `on_prepaint` bounds hook (verified in registry sources).
//! - Still NOT ported: the oracle's 180ms transform settle
//!   (`session-overlay.tsx:294-297`, suppressed while panning /
//!   before first fit) has no GPUI transition here — deviation
//!   candidate, not silently folded in.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex, Icon};
use gpui_kit::{prelude::FluentBuilder as _, *};
use lh_core::pan_zoom::{fit_graph_view, fit_zoom_for, zoomed_graph_view, Point, Size, Viewport};

use crate::mermaid_plugin::ReplayPlan;
use crate::theme::{LhTheme, TEXT_BASE, TEXT_SM, TEXT_XS};

/// Step-button zoom factor (in and out by reciprocal).
/// TS: `stepZoom(1.25)` / `stepZoom(1 / 1.25)`
/// (`components/session-overlay.tsx:330,350`; same in
/// `components/plan-block.tsx:792,813`).
pub const STEP_FACTOR: f64 = 1.25;

/// Wheel zoom rate: `factor = exp(-dy * 0.0015)`.
/// TS: `components/session-overlay.tsx:188` (same in `plan-block.tsx`).
pub const WHEEL_ZOOM_RATE: f64 = 0.0015;

/// Line-mode wheel deltas are scaled to px by this factor first
/// (`deltaMode === 1` → `deltaY * 16`).
/// TS: `components/session-overlay.tsx:187`.
pub const WHEEL_LINE_MODE_SCALE: f64 = 16.0;

/// `atFloor` epsilon: `view.zoom <= fitZoom + 1e-9`.
/// TS: `components/session-overlay.tsx:168` (same in `plan-block.tsx:632`).
pub const FLOOR_EPSILON: f64 = 1e-9;

/// Subtitle next to the media name in the stage header.
/// TS: `components/session-overlay.tsx:253`.
pub const STAGE_SUBTITLE: &str = "from this lesson";

/// Bottom-left hint inside the viewport chrome.
/// TS: `components/session-overlay.tsx:324` (same in `plan-block.tsx:786`).
pub const STAGE_HINT: &str = "Drag to pan · scroll to zoom";

/// Wheel factor for a raw wheel delta (line-mode already normalized
/// by the caller when `line_mode` is false; pass the DOM
/// `deltaMode === 1` flag when true).
/// TS: `components/session-overlay.tsx:187-188`.
pub fn wheel_factor(delta_y: f64, line_mode: bool) -> f64 {
    let dy = if line_mode {
        delta_y * WHEEL_LINE_MODE_SCALE
    } else {
        delta_y
    };
    (-dy * WHEEL_ZOOM_RATE).exp()
}

/// Map a GPUI scroll delta to the oracle wheel inputs `(delta_y,
/// line_mode)`: `Pixels` is exact (DOM `deltaMode === 0`), `Lines`
/// is the line-mode case (DOM `deltaMode === 1`, scaled by 16 inside
/// [`wheel_factor`]). TS: `session-overlay.tsx:187`.
/// parity: learnharness/components/session-overlay.tsx:187-188
pub fn scroll_delta_y_line(delta: &ScrollDelta) -> (f64, bool) {
    match delta {
        ScrollDelta::Pixels(p) => (f64::from(f32::from(p.y)), false),
        ScrollDelta::Lines(p) => (f64::from(p.y), true),
    }
}

/// Measured stage-viewport bounds in window coordinates, written by
/// the measuring canvas prepaint and read by wheel-focus conversion
/// and size sync. The ResizeObserver pair (`clientWidth/Height` at
/// `session-overlay.tsx:156`, rect origin at `:189-191`) in one slot.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StageBounds {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl StageBounds {
    /// Record new bounds; returns true only when they changed — the
    /// repaint-loop guard: the measuring canvas fires its change
    /// callback (and thus the deferred view notify) exclusively on
    /// `true`, so a stable size converges after one extra frame.
    pub fn record(&mut self, x: f64, y: f64, w: f64, h: f64) -> bool {
        let next = Self { x, y, w, h };
        if next == *self {
            return false;
        }
        *self = next;
        true
    }
}

/// Shared bounds slot between the measuring canvas, the wheel/drag
/// handlers, and app_view's size sync (poison-tolerant reads).
pub type StageBoundsSlot = Arc<Mutex<StageBounds>>;

pub fn new_bounds_slot() -> StageBoundsSlot {
    Arc::new(Mutex::new(StageBounds::default()))
}

/// Snapshot the shared bounds (poison falls back to the inner value;
/// bounds are recomputed every prepaint, so a poison is self-healing).
pub fn bounds_snapshot(slot: &StageBoundsSlot) -> StageBounds {
    slot.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Window point → viewport-local focus point (oracle
/// `e.clientX - rect.left` / `e.clientY - rect.top`,
/// `session-overlay.tsx:191`).
pub fn viewport_focus(bounds: &StageBounds, window_x: f64, window_y: f64) -> (f64, f64) {
    (window_x - bounds.x, window_y - bounds.y)
}

/// Which media the stage is focusing — selects the oracle's exact
/// header/fit strings. TS: `components/session-overlay.tsx:162-163`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageKind {
    /// A rendered diagram (mermaid / plan): "Diagram", "Fit diagram to view".
    Diagram,
    /// A submitted raster image: "Image", "Fit image to view".
    Image,
}

impl StageKind {
    /// Header media name. TS: `image ? "Image" : "Diagram"`
    /// (`components/session-overlay.tsx:162`).
    pub fn media_name(self) -> &'static str {
        match self {
            StageKind::Diagram => "Diagram",
            StageKind::Image => "Image",
        }
    }

    /// Fit button tooltip. TS: `image ? "Fit image to view" :
    /// "Fit diagram to view"` (`components/session-overlay.tsx:163`).
    pub fn fit_label(self) -> &'static str {
        match self {
            StageKind::Diagram => "Fit diagram to view",
            StageKind::Image => "Fit image to view",
        }
    }
}

/// In-progress drag pan (pointer capture state).
/// TS: `dragRef` (`components/session-overlay.tsx:199`): start
/// pointer + view origin + moved flag. The button-0 and
/// not-on-a-button guards (TS lines 201–202) are the caller's;
/// the floor guard (TS line 203) lives here instead.
#[derive(Debug, Clone, Copy, PartialEq)]
struct DragState {
    start_x: f64,
    start_y: f64,
    origin_x: f64,
    origin_y: f64,
    moved: bool,
}

/// Pan/zoom stage state machine (pure; no GPUI types).
///
/// Mirrors `session-overlay.tsx:150-234` transition-for-transition:
/// initial view `{x: 0, y: 0, zoom: 1}` (`:166`), `userAdjusted`
/// cleared whenever the view sits at the fit floor (`:172-174`),
/// refit on size/box change unless user-adjusted (`:175-180`), wheel
/// marks user-adjusted unconditionally (`:193`), step zoom marks it
/// before applying (`:227`), fit clears it before its size guard
/// (`:231-232`), drag pan locked at the floor (`:203`, rechecked per
/// move at `:214`) and marks user-adjusted only if the drag moved
/// (`:221`).
#[derive(Debug, Clone, PartialEq)]
pub struct StageViewport {
    /// Viewport size in px (TS `size` state from ResizeObserver, `:152`).
    size: Size,
    /// Natural content size (TS `box`, `:161`).
    box_size: Size,
    /// Current translate+scale (TS `view` state, `:166`).
    view: Viewport,
    /// TS `userAdjustedRef` (`:167`).
    user_adjusted: bool,
    /// First fit has applied (TS `settled` state, `:169`, set by the
    /// rAF after the first fit at `:178`). Gates the child's opacity
    /// in [`stage_element`] exactly like the oracle (`:293`).
    settled: bool,
    /// Active drag pan, if any (TS `dragRef`, `:199`).
    drag: Option<DragState>,
}

impl StageViewport {
    /// A stage for content of the given natural size, before its
    /// viewport size is known (view starts at `{0, 0, zoom: 1}`).
    /// TS: `useState<Viewport>({x: 0, y: 0, zoom: 1})` (`:166`).
    pub fn new(box_size: Size) -> Self {
        Self {
            size: Size { w: 0.0, h: 0.0 },
            box_size,
            view: Viewport {
                zoom: 1.0,
                x: 0.0,
                y: 0.0,
            },
            user_adjusted: false,
            settled: false,
            drag: None,
        }
    }

    pub fn view(&self) -> Viewport {
        self.view
    }

    pub fn size(&self) -> Size {
        self.size
    }

    pub fn box_size(&self) -> Size {
        self.box_size
    }

    pub fn user_adjusted(&self) -> bool {
        self.user_adjusted
    }

    pub fn settled(&self) -> bool {
        self.settled
    }

    pub fn is_panning(&self) -> bool {
        self.drag.is_some()
    }

    /// The fit zoom for the current box/size pair.
    /// TS: `fitZoom` memo (`components/session-overlay.tsx:164`).
    pub fn fit_zoom(&self) -> f64 {
        fit_zoom_for(self.box_size, self.size)
    }

    /// Fully zoomed out IS the fit: `view.zoom <= fitZoom + 1e-9`.
    /// TS: `atFloor` (`components/session-overlay.tsx:168`).
    pub fn at_floor(&self) -> bool {
        self.view.zoom <= self.fit_zoom() + FLOOR_EPSILON
    }

    /// The `atFloor` effect (`session-overlay.tsx:172-174`): landing
    /// on the fit floor clears user-adjusted, re-enabling refits.
    fn sync_floor(&mut self) {
        if self.at_floor() {
            self.user_adjusted = false;
        }
    }

    /// Apply the current fit (the shared body of the refit effect).
    fn apply_fit(&mut self) {
        self.view = fit_graph_view(self.box_size, self.size, self.fit_zoom());
        self.settled = true;
    }

    /// Viewport resized (TS ResizeObserver, `session-overlay.tsx:153-159`
    /// feeding the refit effect at `:175-180`): refit unless
    /// user-adjusted (or the size is degenerate / no media yet — TS
    /// guards `!size.w || !size.h || (!svg && !image)`; the no-media
    /// arm is approximated by a zero-width box, whose fit zoom is the
    /// degenerate 1 anyway).
    pub fn on_resize(&mut self, w: f64, h: f64) {
        self.size = Size { w, h };
        if self.user_adjusted || w == 0.0 || h == 0.0 || self.box_size.w == 0.0 {
            return;
        }
        self.apply_fit();
    }

    /// Content box changed (TS `box` memo, `session-overlay.tsx:161`,
    /// a dep of the refit effect at `:180`): refit under the same
    /// guards as [`Self::on_resize`].
    pub fn set_box(&mut self, box_size: Size) {
        self.box_size = box_size;
        if self.user_adjusted || self.size.w == 0.0 || self.size.h == 0.0 || box_size.w == 0.0 {
            return;
        }
        self.apply_fit();
    }

    /// Wheel zoom by an explicit `factor` toward a viewport-space
    /// focus point. TS: the wheel handler body
    /// (`session-overlay.tsx:190-193`) minus the DOM listener; the
    /// delta→factor conversion lives in [`wheel_factor`] (line-mode
    /// `deltaY * 16` at `:187`, `exp(-dy * 0.0015)` at `:188`).
    pub fn wheel(&mut self, factor: f64, focus_x: f64, focus_y: f64) {
        self.view = zoomed_graph_view(
            self.view,
            factor,
            self.fit_zoom(),
            Point {
                x: focus_x,
                y: focus_y,
            },
            self.box_size,
            self.size,
        );
        // TS sets userAdjusted unconditionally (`:193`), even when
        // the zoom clamped to a no-op; the at-floor effect then
        // clears it again if the view landed on the fit.
        self.user_adjusted = true;
        self.sync_floor();
    }

    /// Wheel zoom from a raw delta. `line_mode` = DOM `deltaMode === 1`.
    pub fn on_wheel_delta(&mut self, focus_x: f64, focus_y: f64, delta_y: f64, line_mode: bool) {
        let factor = wheel_factor(delta_y, line_mode);
        self.wheel(factor, focus_x, focus_y);
    }

    /// Begin a drag pan. Returns false (no drag) at the fit floor —
    /// panning locks there (TS `:203`; the button-0 and
    /// not-on-a-button guards at `:201-202` belong to the DOM/GPUI
    /// event layer, which only calls this for primary-button
    /// presses outside the chrome buttons).
    pub fn drag_start(&mut self, x: f64, y: f64) -> bool {
        if self.at_floor() {
            return false;
        }
        self.drag = Some(DragState {
            start_x: x,
            start_y: y,
            origin_x: self.view.x,
            origin_y: self.view.y,
            moved: false,
        });
        true
    }

    /// Move an active drag pan (TS `:209-216`): marks the drag moved,
    /// then applies the delta unless the view has since reached the
    /// floor (TS rechecks `v.zoom <= fitZoom + 1e-9` per move).
    pub fn drag_move(&mut self, x: f64, y: f64) {
        let Some(d) = self.drag else { return };
        if let Some(active) = self.drag.as_mut() {
            active.moved = true;
        }
        if self.at_floor() {
            return;
        }
        self.view.x = d.origin_x + (x - d.start_x);
        self.view.y = d.origin_y + (y - d.start_y);
    }

    /// End a drag pan (TS `:217-225`): user-adjusted only when the
    /// drag actually moved.
    pub fn drag_end(&mut self) {
        if let Some(d) = self.drag.take() {
            if d.moved {
                self.user_adjusted = true;
            }
        }
        self.sync_floor();
    }

    /// Step zoom about the viewport center.
    /// TS: `stepZoom` (`components/session-overlay.tsx:226-229`).
    pub fn step_zoom(&mut self, factor: f64) {
        self.user_adjusted = true;
        self.view = zoomed_graph_view(
            self.view,
            factor,
            self.fit_zoom(),
            Point {
                x: self.size.w / 2.0,
                y: self.size.h / 2.0,
            },
            self.box_size,
            self.size,
        );
        self.sync_floor();
    }

    /// Zoom in one step (×1.25 about center). TS: `:350`.
    pub fn zoom_in(&mut self) {
        self.step_zoom(STEP_FACTOR);
    }

    /// Zoom out one step (÷1.25 about center). TS: `:330`.
    pub fn zoom_out(&mut self) {
        self.step_zoom(1.0 / STEP_FACTOR);
    }

    /// Fit button: clear user-adjusted, then refit if sized.
    /// TS: `fitView` (`components/session-overlay.tsx:230-234`) —
    /// note the flag clears before the size guard, exactly as here.
    pub fn fit(&mut self) {
        self.user_adjusted = false;
        if self.size.w == 0.0 || self.size.h == 0.0 {
            return;
        }
        self.view = fit_graph_view(self.box_size, self.size, self.fit_zoom());
    }
}

/// Payload an open request carries into the stage. Diagram mode is
/// the only wired content today (the mermaid plugin's replay plan);
/// image/figure modes join when their producers land. TS:
/// `MermaidOverlay` props (`components/session-overlay.tsx:118-130`).
#[derive(Debug, Clone)]
pub enum StageContent {
    /// A mermaid diagram: replay plan + prose font for text shaping.
    Diagram {
        plan: Arc<ReplayPlan>,
        prose_font: SharedString,
    },
}

/// Injection channel from a markdown plugin (which only sees
/// `&mut App`, deviation D105) to the view that owns the stage:
/// app_view builds one from its `WeakEntity` and hands it to every
/// mermaid plugin construction. The plugin invokes it from its
/// `on_click` with the `&mut App` already in hand.
pub type StageOpenCallback = Arc<dyn Fn(StageOpenRequest, &mut App) + Send + Sync>;

/// "Open this content in the stage" — content plus its natural box
/// (TS `box`, `session-overlay.tsx:161`). Construct via
/// [`StageOpenRequest::diagram`], which refuses degenerate boxes so
/// the stage never opens on a zero-size fit.
#[derive(Debug, Clone)]
pub struct StageOpenRequest {
    pub content: StageContent,
    pub box_size: Size,
}

impl StageOpenRequest {
    /// Diagram request from a replay plan; `None` when the plan's
    /// viewBox carries no usable size (`replay_box_size` == (0, 0)).
    pub fn diagram(plan: Arc<ReplayPlan>, prose_font: SharedString) -> Option<Self> {
        let (w, h) = crate::mermaid_plugin::replay_box_size(&plan);
        if w > 0.0 && h > 0.0 {
            Some(Self {
                content: StageContent::Diagram { plan, prose_font },
                box_size: Size { w, h },
            })
        } else {
            None
        }
    }
}

/// Live stage state owned by app_view: viewport machine + content +
/// the measuring-canvas bounds slot feeding size into the machine
/// (TS ResizeObserver, `session-overlay.tsx:153-159`).
#[derive(Debug, Clone)]
pub struct StageOpen {
    pub viewport: StageViewport,
    pub content: StageContent,
    pub bounds: StageBoundsSlot,
}

impl StageOpen {
    /// Open from a request; `None` for a degenerate box (defense in
    /// depth — [`StageOpenRequest::diagram`] already refuses them).
    pub fn from_request(request: StageOpenRequest) -> Option<Self> {
        let b = request.box_size;
        if !(b.w.is_finite() && b.h.is_finite() && b.w > 0.0 && b.h > 0.0) {
            return None;
        }
        Some(Self {
            viewport: StageViewport::new(b),
            content: request.content,
            bounds: new_bounds_slot(),
        })
    }

    /// Feed the latest measured size into the viewport (refits
    /// unless user-adjusted, per TS `:175-180`). Returns true when a
    /// new nonzero size was applied.
    pub fn sync_size(&mut self) -> bool {
        let b = bounds_snapshot(&self.bounds);
        if b.w > 0.0
            && b.h > 0.0
            && (b.w != self.viewport.size().w || b.h != self.viewport.size().h)
        {
            self.viewport.on_resize(b.w, b.h);
            return true;
        }
        false
    }
}

/// Callbacks the stage element invokes. App_view wiring backs these
/// with `WeakEntity` updates over its [`StageOpen`]; the `&mut App`
/// parameter is what the GPUI `div` handlers already receive, so a
/// plain `Fn` suffices without a view `Context` (see module docs).
#[derive(Clone)]
pub struct StageCallbacks {
    /// Close (X) button. TS: `onClose` (`session-overlay.tsx:257`).
    pub on_close: Arc<dyn Fn(&mut App) + Send + Sync>,
    /// Step buttons: `1.25` in, `1.0 / 1.25` out. TS: `stepZoom` (`:226`).
    pub on_step: Arc<dyn Fn(f64, &mut App) + Send + Sync>,
    /// Fit (maximize) button. TS: `fitView` (`:230`).
    pub on_fit: Arc<dyn Fn(&mut App) + Send + Sync>,
    /// Wheel zoom: viewport-local focus `(x, y)`, raw `delta_y`,
    /// line-mode flag (already mapped from GPUI `ScrollDelta`).
    /// TS: the wheel handler (`session-overlay.tsx:185-194`).
    pub on_wheel: Arc<dyn Fn(f64, f64, f64, bool, &mut App) + Send + Sync>,
    /// Drag pan start at a WINDOW point (deltas only — the machine
    /// applies start-relative movement, TS `:204`). The button-0 and
    /// not-on-a-button guards (`:201-202`) are enforced by the
    /// handler wiring in [`stage_element`]; the floor guard lives in
    /// `StageViewport::drag_start`.
    pub on_drag_start: Arc<dyn Fn(f64, f64, &mut App) + Send + Sync>,
    /// Drag pan move at a window point. TS: `:209-216`.
    pub on_drag_move: Arc<dyn Fn(f64, f64, &mut App) + Send + Sync>,
    /// Drag pan end (mouse-up / release outside). TS: `:217-225`.
    pub on_drag_end: Arc<dyn Fn(&mut App) + Send + Sync>,
    /// Measuring-canvas slot: when `Some`, [`stage_element`] mounts
    /// the canvas that records viewport bounds here on every
    /// prepaint. `None` keeps the element handler-free (tests).
    pub measure_bounds: Option<StageBoundsSlot>,
    /// Fired from the measuring canvas prepaint ONLY when the bounds
    /// changed (state mutated during paint; deferred notify is the
    /// caller's job — app_view schedules `on_next_frame`).
    pub on_measure_changed: Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>,
}

impl StageCallbacks {
    /// Inert callbacks (preview/tests before wiring).
    pub fn noop() -> Self {
        Self {
            on_close: Arc::new(|_| {}),
            on_step: Arc::new(|_, _| {}),
            on_fit: Arc::new(|_| {}),
            on_wheel: Arc::new(|_, _, _, _, _| {}),
            on_drag_start: Arc::new(|_, _, _| {}),
            on_drag_move: Arc::new(|_, _, _| {}),
            on_drag_end: Arc::new(|_| {}),
            measure_bounds: None,
            on_measure_changed: Arc::new(|_, _| {}),
        }
    }
}

/// One chrome icon button (28px, oracle `size-7` at
/// `session-overlay.tsx:331,341,351`, icon `size-3.5` = 14px).
fn chrome_button(
    lh: &LhTheme,
    id: &'static str,
    icon: LucideIcon,
    tooltip: &'static str,
    on_click: Arc<dyn Fn(&mut App) + Send + Sync>,
) -> impl IntoElement {
    let muted = lh.text_muted;
    let fg = lh.text;
    let hover_bg = lh.hover_surface;
    div()
        .id(id)
        .flex()
        .size(px(28.0))
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(lh.border.opacity(0.7))
        .bg(lh.surface.opacity(0.8))
        .text_color(muted)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(fg))
        .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
        // Oracle drag guard (`session-overlay.tsx:202`,
        // `closest("button")`): a press starting on a chrome button
        // must never begin a pan — stop the bubble here (plan-popup
        // card precedent, `transcript.rs` on_any_mouse_down).
        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| on_click(cx))
        .child(Icon::new(icon).size(px(14.0)))
}

/// The shared stage shell plus its wheel/drag listeners and the
/// measuring canvas (see module docs for the PZWIRE wiring).
///
/// Structure mirrors `session-overlay.tsx:236-367`: header row
/// (media name, "from this lesson", close), the bordered viewport
/// (`:266-276`) holding the child absolutely positioned at
/// `(view.x, view.y)` sized `box × zoom` — the GPUI equivalent of the
/// oracle's `translate(...) scale(...)` transform (`:287`) with
/// `transform-origin: top-left` — hidden until the first fit applies
/// (`settled`, `:293`), and the bottom chrome (`:323-357`): hint text
/// left, zoom-out / fit / zoom-in buttons right. There is NO zoom %
/// readout in either oracle overlay (`session-overlay.tsx:323-357`,
/// `plan-block.tsx:786-813`), so none is rendered here.
///
/// The child must fill its wrapper (`w_full`/`h_full`): the mermaid
/// replay canvas does (bounds become scale via
/// `HolderTransform::from_bounds`), as does an `img` given
/// `w_full().h_full()`.
pub fn stage_element(
    child: AnyElement,
    stage: &StageViewport,
    kind: StageKind,
    lh: &LhTheme,
    callbacks: &StageCallbacks,
) -> AnyElement {
    let view = stage.view();
    let box_size = stage.box_size();
    let at_floor = stage.at_floor();
    let panning = stage.is_panning();
    let fit_label = kind.fit_label();

    let fg = lh.text;
    let on_close = callbacks.on_close.clone();
    let on_fit = callbacks.on_fit.clone();
    let on_step_in = callbacks.on_step.clone();
    let on_step_out = callbacks.on_step.clone();
    let on_wheel = callbacks.on_wheel.clone();
    let wheel_slot = callbacks.measure_bounds.clone();
    let drag_start = callbacks.on_drag_start.clone();
    let drag_move = callbacks.on_drag_move.clone();
    let drag_end = callbacks.on_drag_end.clone();
    let drag_end_out = callbacks.on_drag_end.clone();

    // Measuring canvas (PZWIRE size feedback): absolute inset-0 in
    // the viewport, paints nothing; its prepaint records bounds into
    // the shared slot and fires `on_measure_changed` only on change
    // (ResizeObserver equivalent, `session-overlay.tsx:153-159`).
    let measure_el = callbacks.measure_bounds.as_ref().map(|slot| {
        let slot = slot.clone();
        let on_changed = callbacks.on_measure_changed.clone();
        div()
            .absolute()
            .left(px(0.0))
            .top(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let changed = {
                            let mut guard =
                                slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                            guard.record(
                                f32::from(bounds.origin.x) as f64,
                                f32::from(bounds.origin.y) as f64,
                                f32::from(bounds.size.width) as f64,
                                f32::from(bounds.size.height) as f64,
                            )
                        };
                        if changed {
                            on_changed(window, cx);
                        }
                    },
                    |_, _, _, _| {},
                )
                .w_full()
                .h_full(),
            )
            .into_any_element()
    });

    // Positioned content: box × zoom at the view offset. A degenerate
    // box (content not loaded yet) fills the viewport instead — the
    // oracle renders its loading spinner there (`:359-364`); the
    // caller supplies that child.
    let content = if box_size.w > 0.0 && box_size.h > 0.0 {
        let w = (box_size.w * view.zoom) as f32;
        let h = (box_size.h * view.zoom) as f32;
        div()
            .absolute()
            .left(px(view.x as f32))
            .top(px(view.y as f32))
            .w(px(w.max(0.0)))
            .h(px(h.max(0.0)))
            .opacity(if stage.settled() { 1.0 } else { 0.0 })
            .child(child)
            .into_any_element()
    } else {
        div()
            .absolute()
            .left(px(0.0))
            .top(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .child(child)
            .into_any_element()
    };

    v_flex()
        .relative()
        .size_full()
        .bg(lh.background.opacity(0.80))
        .p_4()
        .gap_2()
        // Header row (TS `:251-265`).
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .font_family(lh.prose_font.clone())
                        .text_size(px(TEXT_BASE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(lh.text)
                        .child(kind.media_name()),
                )
                .child(
                    div()
                        .font_family(lh.prose_font.clone())
                        .text_size(px(TEXT_SM))
                        .text_color(lh.text_muted)
                        .child(STAGE_SUBTITLE),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .id("stage-close")
                        .flex()
                        .size(px(28.0))
                        .items_center()
                        .justify_center()
                        .rounded(px(6.0))
                        .text_color(lh.text_muted)
                        .cursor_pointer()
                        .hover(move |s| s.text_color(fg))
                        .tooltip(|window, cx| Tooltip::new("Close").build(window, cx))
                        .on_click(move |_, _, cx| on_close(cx))
                        .child(Icon::new(LucideIcon::X).size(px(16.0))),
                ),
        )
        // Viewport (TS `:266-276`): cursor-default at the floor,
        // cursor-grab above it, grabbing mid-pan.
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .rounded(px(12.0))
                .border_1()
                .border_color(lh.border)
                .when(panning, |el| el.cursor_grabbing())
                .when(!panning && !at_floor, |el| el.cursor_grab())
                // Wheel zoom-to-cursor (TS `:185-194`): focus is the
                // pointer in viewport-local coords via the measured
                // origin; delta mapping lives in `scroll_delta_y_line`.
                .on_scroll(move |event, _, cx| {
                    let (dy, line_mode) = scroll_delta_y_line(&event.delta);
                    let bounds = wheel_slot
                        .as_ref()
                        .map(|slot| bounds_snapshot(slot))
                        .unwrap_or_default();
                    let (fx, fy) = viewport_focus(
                        &bounds,
                        f32::from(event.position.x) as f64,
                        f32::from(event.position.y) as f64,
                    );
                    on_wheel(fx, fy, dy, line_mode, cx);
                })
                // Drag pan (TS `:200-225`): primary button only here;
                // the not-on-a-button guard is the chrome buttons'
                // mouse-down stop-propagation (oracle `:202`); the
                // floor guard lives in `drag_start`. Positions are
                // window coords — the machine only uses deltas.
                // Move/up ride the viewport; release outside ends via
                // `on_mouse_up_out` (oracle pointer capture `:207` is
                // approximated: re-entering resumes at the absolute
                // delta, so no drift accumulates).
                .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                    drag_start(
                        f32::from(event.position.x) as f64,
                        f32::from(event.position.y) as f64,
                        cx,
                    );
                })
                .on_mouse_move(move |event, _, cx| {
                    drag_move(
                        f32::from(event.position.x) as f64,
                        f32::from(event.position.y) as f64,
                        cx,
                    );
                })
                .on_mouse_up(MouseButton::Left, move |_, _, cx| drag_end(cx))
                .on_mouse_up_out(MouseButton::Left, move |_, _, cx| drag_end_out(cx))
                .when_some(measure_el, |el, m| el.child(m))
                .child(content)
                // Bottom chrome (TS `:323-357`).
                .child(
                    div()
                        .absolute()
                        .left(px(0.0))
                        .right(px(0.0))
                        .bottom(px(0.0))
                        .flex()
                        .items_end()
                        .justify_between()
                        .p_2()
                        .child(
                            div()
                                .font_family(lh.prose_font.clone())
                                .text_size(px(TEXT_XS))
                                .text_color(lh.text_muted.opacity(0.6))
                                .child(STAGE_HINT),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .child(chrome_button(
                                    lh,
                                    "stage-zoom-out",
                                    LucideIcon::Minus,
                                    "Zoom out",
                                    Arc::new(move |cx| on_step_out(1.0 / STEP_FACTOR, cx)),
                                ))
                                .child(chrome_button(
                                    lh,
                                    "stage-fit",
                                    LucideIcon::Maximize,
                                    fit_label,
                                    on_fit,
                                ))
                                .child(chrome_button(
                                    lh,
                                    "stage-zoom-in",
                                    LucideIcon::Plus,
                                    "Zoom in",
                                    Arc::new(move |cx| on_step_in(STEP_FACTOR, cx)),
                                )),
                        ),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    // Explicit imports only: `use super::*` would pull the `gpui_kit::*`
    // glob (incl. GPUI's `#[test]` macro) into scope and shadow std's
    // (mermaid_plugin tests precedent).
    use super::{wheel_factor, StageViewport, STEP_FACTOR};
    use lh_core::pan_zoom::{fit_graph_view, fit_zoom_for, Size, Viewport};

    fn content() -> Size {
        Size { w: 800.0, h: 400.0 }
    }

    fn viewport() -> Size {
        Size { w: 400.0, h: 300.0 }
    }

    /// A stage that has received its first size and fitted.
    fn fitted() -> StageViewport {
        let mut stage = StageViewport::new(content());
        stage.on_resize(400.0, 300.0);
        stage
    }

    // parity: session-overlay.tsx:153-180 — first size fits (the
    // ResizeObserver effect + refit effect, userAdjusted=false).
    #[test]
    fn first_size_fits_and_settles() {
        let mut stage = StageViewport::new(content());
        assert_eq!(
            stage.view(),
            Viewport {
                zoom: 1.0,
                x: 0.0,
                y: 0.0
            }
        );
        assert!(!stage.settled());
        stage.on_resize(400.0, 300.0);
        let fit = stage.fit_zoom();
        assert_eq!(fit, 384.0 / 800.0);
        assert_eq!(stage.view(), fit_graph_view(content(), viewport(), fit));
        assert!(stage.settled());
        assert!(stage.at_floor());
        assert!(!stage.user_adjusted());
    }

    // parity: session-overlay.tsx:175-180 — after a user wheel
    // adjustment, a resize must NOT refit.
    #[test]
    fn resize_does_not_refit_after_user_adjust() {
        let mut stage = fitted();
        stage.on_wheel_delta(200.0, 150.0, -120.0, false);
        assert!(stage.user_adjusted());
        assert!(!stage.at_floor());
        let zoomed = stage.view();
        stage.on_resize(800.0, 600.0);
        assert_eq!(stage.size(), Size { w: 800.0, h: 600.0 });
        assert_eq!(stage.view(), zoomed);
    }

    // parity: session-overlay.tsx:172-174 + 175-180 — wheeling back
    // out to the floor clears userAdjusted (zoomedGraphView re-fits
    // there), so the next resize refits again.
    #[test]
    fn resize_refits_after_returning_to_floor() {
        let mut stage = fitted();
        stage.zoom_in();
        assert!(stage.user_adjusted());
        stage.zoom_out();
        stage.zoom_out();
        assert!(stage.at_floor());
        assert!(!stage.user_adjusted());
        stage.on_resize(800.0, 600.0);
        let fit = fit_zoom_for(content(), Size { w: 800.0, h: 600.0 });
        assert_eq!(
            stage.view(),
            fit_graph_view(content(), Size { w: 800.0, h: 600.0 }, fit)
        );
    }

    // parity: session-overlay.tsx:201-203,209-216 — pan locks at the
    // floor (drag_start refused, moves are no-ops there), and above
    // the floor a drag translates the view and marks user-adjusted
    // only when it moved (`:221`).
    #[test]
    fn pan_locked_at_floor_and_drags_above_it() {
        let mut stage = fitted();
        assert!(!stage.drag_start(10.0, 10.0));
        let floored = stage.view();
        stage.drag_move(60.0, 40.0);
        stage.drag_end();
        assert_eq!(stage.view(), floored);
        assert!(!stage.is_panning());

        stage.zoom_in();
        // Above the floor: drag applies the pointer delta 1:1.
        assert!(stage.drag_start(100.0, 100.0));
        assert!(stage.is_panning());
        let before = stage.view();
        stage.drag_move(130.0, 90.0);
        assert_eq!(stage.view().x, before.x + 30.0);
        assert_eq!(stage.view().y, before.y - 10.0);
        stage.drag_end();
        assert!(!stage.is_panning());

        // A press that never moves does not mark user-adjusted
        // (white-box: clear the flag step_zoom set, to isolate
        // drag_end's moved check — in TS the same separation is
        // just unobservable because every zoom-in path sets it too).
        stage.user_adjusted = false;
        assert!(stage.drag_start(0.0, 0.0));
        stage.drag_end();
        assert!(!stage.user_adjusted());
    }

    // parity: session-overlay.tsx:226-234 — step buttons zoom about
    // the center by ×/÷1.25; the fit button clears user-adjusted and
    // restores the fit view; fit on an unsized stage is a no-op view
    // change (flag still cleared first, `:231-232`).
    #[test]
    fn step_zoom_and_fit_button() {
        let mut stage = StageViewport::new(content());
        stage.fit();
        assert_eq!(
            stage.view(),
            Viewport {
                zoom: 1.0,
                x: 0.0,
                y: 0.0
            }
        );
        assert!(!stage.user_adjusted());

        stage.on_resize(400.0, 300.0);
        let fit_view = stage.view();
        stage.zoom_in();
        assert_eq!(stage.view().zoom, fit_view.zoom * STEP_FACTOR);
        assert!(stage.user_adjusted());
        stage.fit();
        assert_eq!(stage.view(), fit_view);
        assert!(!stage.user_adjusted());
        assert!(stage.at_floor());

        // Zooming back out past the floor re-fits (zoomedGraphView).
        stage.zoom_in();
        stage.zoom_out();
        assert!(stage.at_floor());
        assert_eq!(stage.view(), fit_view);
    }

    // parity: session-overlay.tsx:187-188 — line-mode deltas scale
    // by 16 before exp(-dy*0.0015); scroll-down (dy>0) zooms out.
    #[test]
    fn wheel_factor_line_mode_and_direction() {
        assert_eq!(wheel_factor(1.0, true), (-16.0f64 * 0.0015).exp());
        assert_eq!(wheel_factor(120.0, false), (-120.0f64 * 0.0015).exp());
        assert!(wheel_factor(120.0, false) < 1.0);
        assert!(wheel_factor(-120.0, false) > 1.0);

        let mut stage = fitted();
        let before = stage.view().zoom;
        stage.on_wheel_delta(200.0, 150.0, -120.0, false);
        assert!(stage.view().zoom > before);
    }

    // parity: session-overlay.tsx:168 — at_floor is
    // `zoom <= fitZoom + 1e-9`, inclusive at the epsilon.
    #[test]
    fn at_floor_epsilon_boundary() {
        let mut stage = fitted();
        let fit = stage.fit_zoom();
        stage.view.zoom = fit + 5e-10;
        assert!(stage.at_floor());
        stage.view.zoom = fit + 2e-9;
        assert!(!stage.at_floor());
    }

    // parity: session-overlay.tsx:187-188 — GPUI scroll deltas map
    // to (delta_y, line_mode): Pixels is exact, Lines is DOM
    // deltaMode===1 (scaled ×16 inside wheel_factor).
    #[test]
    fn scroll_delta_maps_pixels_and_lines() {
        use gpui_kit::{point, px, ScrollDelta as GPScrollDelta};

        use super::scroll_delta_y_line;

        let (dy, line) = scroll_delta_y_line(&GPScrollDelta::Pixels(point(px(0.0), px(-120.0))));
        assert_eq!((dy, line), (-120.0, false));
        assert_eq!(wheel_factor(dy, line), wheel_factor(-120.0, false));

        let (dy, line) = scroll_delta_y_line(&GPScrollDelta::Lines(point(0.0f32, 2.0f32)));
        assert_eq!((dy, line), (2.0, true));
        assert_eq!(wheel_factor(dy, line), (-32.0f64 * 0.0015).exp());
    }

    // parity: session-overlay.tsx:153-159 + 189-191 — measured
    // bounds feed focus conversion; recording identical bounds is
    // NOT a change (the repaint-loop guard for notify-on-change).
    #[test]
    fn bounds_record_reports_change_only() {
        use super::{bounds_snapshot, new_bounds_slot, viewport_focus, StageBounds};

        let slot = new_bounds_slot();
        let mut guard = slot.lock().unwrap();
        assert!(guard.record(10.0, 20.0, 400.0, 300.0));
        assert!(!guard.record(10.0, 20.0, 400.0, 300.0));
        assert!(guard.record(10.0, 20.0, 401.0, 300.0));
        drop(guard);

        let snap = bounds_snapshot(&slot);
        assert_eq!(
            snap,
            StageBounds {
                x: 10.0,
                y: 20.0,
                w: 401.0,
                h: 300.0
            }
        );
        assert_eq!(viewport_focus(&snap, 110.0, 70.0), (100.0, 50.0));
    }

    // parity: session-overlay.tsx:161,175-180 — a box change refits
    // while unadjusted, and is ignored (view kept) once adjusted.
    #[test]
    fn set_box_refits_unless_user_adjusted() {
        let mut stage = fitted();
        stage.set_box(Size { w: 400.0, h: 400.0 });
        let fit = stage.fit_zoom();
        assert_eq!(
            stage.view(),
            fit_graph_view(Size { w: 400.0, h: 400.0 }, viewport(), fit)
        );

        stage.zoom_in();
        let zoomed = stage.view();
        stage.set_box(content());
        assert_eq!(stage.view(), zoomed);
        assert_eq!(stage.box_size(), content());
    }
}
