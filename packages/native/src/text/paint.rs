//! The gpui half of text selection: the per-frame registry, the wash geometry,
//! and the window-level mouse and key listeners.
//!
//! Ported from Comet, MIT.
//! Upstream: https://github.com/zeronsh/comet/blob/main/crates/ui/src/markdown/render.rs
//! Reviewed fixes:
//! - https://github.com/zeronsh/comet/commit/f6911c311dc654734d31bc3097a84fb73659939f
//! - https://github.com/zeronsh/comet/commit/3536a3702ca405fec1321e95f54e280240c5d38f
//!
//! Why the registry is rebuilt during **paint** rather than during build:
//! paint order is the only place where document order is guaranteed, because a
//! `list()` or `uniform_list()` decides at paint time which rows exist. Comet
//! learned this the hard way; do not move registration into `build_element`.

use std::cell::RefCell;
use std::ops::Range;
use std::sync::Arc;

use parking_lot::Mutex;

use gpui::{
    canvas, div, point, prelude::*, px, quad, size, BorderStyle, Bounds, Hsla, SharedString,
    StyledText, TextLayout, TextRun, Window,
};

use super::selection::{self, SelectionState};

/// Shared selection state. `GpuixView` and `GpuixRenderer` both hold clones, and
/// so does every paint closure.
///
/// `Arc<Mutex<..>>` rather than `Rc<RefCell<..>>`: napi requires `GpuixRenderer`
/// to be `Send`, and the renderer needs a handle so `getSelectedText()` works
/// without an App context. All real access is single-threaded, so the mutex is
/// always uncontended.
pub type SharedSelection = Arc<Mutex<SelectionState>>;
include!("../selection_cache.rs");

/// One painted text element, registered per frame in document order.
#[derive(Clone)]
struct RegEntry {
    key: Arc<str>,
    text: SharedString,
    layout: TextLayout,
    /// See [`selection::RegisteredText::group`].
    group: Option<u64>,
}

/// Full element box that owns whether a press may start a selection.
///
/// `userSelect: "none"` chrome and native inputs register `selectable: false`
/// so a same-row nearest-text clamp cannot steal their press. An explicit
/// `userSelect: "text"` island registers `true` and can override an ancestor.
#[derive(Clone)]
struct StartRegion {
    bounds: Bounds<gpui::Pixels>,
    selectable: bool,
    geometry: Option<gpui::SubtreeGeometry>,
}

/// One highlight wash painted this frame, with the boxes it actually drew.
///
/// The rects are the point: a quad is invisible to `getPaintedText()`, and a
/// match that soft-wraps must produce two boxes. Without the geometry the only
/// way to assert that is a screenshot.
#[derive(Clone, Debug)]
pub struct PaintedHighlight {
    pub element_id: u64,
    pub sub: usize,
    pub text: SharedString,
    /// UTF-16 code-unit offsets, so JS can slice `text` directly.
    pub start: usize,
    pub end: usize,
    pub active: bool,
    /// `(x, y, width, height)` per visual row.
    pub rects: Vec<(f32, f32, f32, f32)>,
}

thread_local! {
    static REGISTRY: RefCell<Vec<RegEntry>> = const { RefCell::new(Vec::new()) };
    static START_REGIONS: RefCell<Vec<StartRegion>> = const { RefCell::new(Vec::new()) };
    /// Every string painted this frame, selectable or not, in paint order.
    ///
    /// Native elements draw their text inside gpui, so it never appears in the
    /// retained tree and `getAllText()` cannot see it. Without this log the only
    /// way to assert what `<code>` or `<diff>` rendered is a screenshot, which
    /// tells you something changed but never what.
    static PAINTED: RefCell<Vec<SharedString>> = const { RefCell::new(Vec::new()) };
    /// Same idea for highlight washes. See [`PaintedHighlight`].
    static HIGHLIGHTS: RefCell<Vec<PaintedHighlight>> = const { RefCell::new(Vec::new()) };
}

/// A zero-size canvas that clears the per-frame registries and installs the
/// frame's copy and mouse-down listeners. Paint it FIRST in the root, before
/// any text, so each frame holds exactly that frame's visible text elements
/// in paint order.
pub fn selection_frame_reset(
    selection: SharedSelection,
    on_drag_move: impl Fn(gpui::Point<gpui::Pixels>, &mut gpui::App) + 'static,
    on_drag_end: impl Fn(&mut gpui::App) + 'static,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            REGISTRY.with(|r| r.borrow_mut().clear());
            START_REGIONS.with(|r| r.borrow_mut().clear());
            PAINTED.with(|p| p.borrow_mut().clear());
            HIGHLIGHTS.with(|h| h.borrow_mut().clear());
            super::search::ordinal_frame_reset();
            register_copy_listener(window, &selection);
            register_down_listener(window, &selection);
            register_drag_listeners(window, &selection, on_drag_move, on_drag_end);
        },
    )
    .absolute()
    .w(px(0.0))
    .h(px(0.0))
}

/// Record a selection-start region from an element's painted box.
///
/// Only `track_host_bounds` and `bounds_tracker` call this, so a start region is
/// always the same box automation already uses. Last painted region that contains the point wins.
pub fn record_start_region(bounds: Bounds<gpui::Pixels>, selectable: bool,geometry:Option<gpui::SubtreeGeometry>) {
    START_REGIONS.with(|r| r.borrow_mut().push(StartRegion { bounds, selectable,geometry }));
}

/// Last painted start region that contains `position`.
fn start_region_at(position: gpui::Point<gpui::Pixels>) -> Option<bool> {
    START_REGIONS.with(|r| {
        r.borrow()
            .iter()
            .rev()
            .find(|region| region.bounds.contains(&position))
            .map(|region| region.selectable)
    })
}

/// Every string painted in the last frame, in paint order. Test-facing.
pub fn painted_text() -> Vec<String> {
    PAINTED.with(|p| p.borrow().iter().map(|s| s.to_string()).collect())
}

/// Every highlight wash painted in the last frame, in paint order. Test-facing.
pub fn painted_highlights() -> Vec<PaintedHighlight> {
    HIGHLIGHTS.with(|h| h.borrow().clone())
}

/// Byte offset to UTF-16 code-unit offset, so the log speaks JS's units.
fn utf16_offset(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())]
        .chars()
        .map(char::len_utf16)
        .sum()
}

/// Record text painted by a custom element that owns its text layout.
pub fn log_painted_text(text: SharedString) {
    PAINTED.with(|painted| painted.borrow_mut().push(text));
}

/// Text that is deliberately NOT selectable: line-number gutters, language
/// tags, diff file headers. It still lands in the paint log so tests can assert
/// on it, but a drag across the block never copies it.
pub fn chrome_text(text: SharedString, runs: Option<Vec<TextRun>>) -> gpui::AnyElement {
    let styled = match runs {
        Some(runs) => StyledText::new(text.clone()).with_runs(runs),
        None => StyledText::new(text.clone()),
    };
    let log = canvas(
        |_, _, _| (),
        move |_, _, _, _| PAINTED.with(|p| p.borrow_mut().push(text.clone())),
    )
    .absolute()
    .w(px(0.0))
    .h(px(0.0));
    div().relative().child(log).child(styled).into_any_element()
}

/// Selection key for an element. `sub` distinguishes multiple text runs painted
/// by one element, such as the lines of a code block.
pub fn selection_key(element_id: u64, sub: usize) -> Arc<str> {
    format!("{element_id}:{sub}").into()
}

/// Inputs for [`selectable_text`].
/// Where a run's highlight washes come from. Never both: retained text is
/// located once for the whole subtree, while a string generated inside
/// `render()` is matched against itself.
#[derive(Clone)]
pub enum HighlightSource {
    /// Retained `<text>`. A match can span the several host nodes React makes
    /// for one interpolated line, because they were merged before matching.
    Resolved(Arc<super::search::HighlightContext>),
    /// `<code>`, `<markdown>`, `<diff>`: text the retained tree never sees.
    Native(Arc<super::search::HighlightContext>),
    NativeFragment {
        context: Arc<super::search::HighlightContext>, key: Arc<str>, text: SharedString,
        range: Range<usize>,
        washes: std::rc::Rc<std::cell::RefCell<Option<Vec<super::search::Wash>>>>,
    },
}

pub struct SelectableText {
    /// Element that owns the run, and the run's index within it. The selection
    /// key is derived from these, so nothing has to parse it back apart.
    pub element_id: u64,
    pub sub: usize,
    pub text: SharedString,
    /// `None` is the important case for plain `<text>` nodes: gpui then derives
    /// one run from `window.text_style()`, so colour, weight and family keep
    /// inheriting from ancestor `style` props. Pass `Some(..)` only when the
    /// element owns its own colours, as `<code>` and `<diff>` do.
    pub runs: Option<Vec<TextRun>>,
    pub selection: SharedSelection,
    pub wash_color: Hsla,
    /// Paints additional quads under the glyphs before the selection wash:
    /// inline-code pills, word-diff highlights. Receives the laid-out text so
    /// it can turn byte ranges into rects with [`range_rects`].
    pub retained_layout: Option<TextLayout>,
    pub run_provider: Option<std::rc::Rc<dyn Fn()->Vec<TextRun>>>,
    pub extra_wash: Option<Box<dyn Fn(&TextLayout, &mut Window)>>,
    /// Single-run text: how its links are underlined (always, or the one under the pointer).
    pub link_underline: Option<LinkUnderline>,
    /// One fragment of a wider inline flow (`markdown_inline.rs`): the link underlines it draws, placed by the flow.
    pub underlines: Vec<FragmentUnderline>,
    /// Clickable byte ranges and their payloads, typically link URLs.
    pub shared_links: Option<Arc<Vec<(Range<usize>, String)>>>,
    pub links: Vec<(Range<usize>, String)>,
    /// Called with the payload of the range under a click.
    pub on_link: Option<Arc<dyn Fn(&str, Option<(f64, f64)>)>>,
    /// Kybern: the hitbox that must be under the pointer (nothing painted in front of it) for a link to take a
    /// click or show its hover underline. An inline flow passes its own, which spans all its pieces; `None` makes
    /// the text insert one for itself when it has links.
    pub link_gate: Option<gpui::Hitbox>,
    /// `underlines` are the hovered link's (not every link's): painted only while `link_gate` is under the pointer.
    pub hover_underlines: bool,
    /// False under `userSelect: "none"`: the text is still painted, logged and
    /// clickable, but it does not join the selection registry.
    pub selectable: bool,
    /// See [`crate::text::selection::RegisteredText::group`]. `None` for a run
    /// that must never merge with its neighbour, which is every custom element.
    pub group: Option<u64>,
    pub highlight: Option<HighlightSource>,
}

impl SelectableText {
    pub fn new(
        element_id: u64,
        sub: usize,
        text: SharedString,
        runs: Option<Vec<TextRun>>,
        selection: SharedSelection,
        wash_color: Hsla,
    ) -> Self {
        Self {
            element_id,
            sub,
            text,
            runs,
            selection,
            wash_color,
            retained_layout: None,
            run_provider: None,
            extra_wash: None,
            link_underline: None,
            underlines: Vec::new(),
            shared_links: None,
            links: Vec::new(),
            on_link: None,
            link_gate: None,
            hover_underlines: false,
            selectable: true,
            group: None,
            highlight: None,
        }
    }
}

/// How single-run text underlines its links.
#[derive(Clone)]
pub struct LinkUnderline {
    pub color: Hsla,
    /// Every link, or only the one under the pointer.
    pub always: bool,
    /// One entry per link: the bytes to underline. A link that leads with an icon is clickable on the icon, but only
    /// its text is underlined.
    pub ranges: Arc<Vec<Range<usize>>>,
}

/// A link underline drawn by one fragment of an inline flow: a 1 px line under each visual line of `range`, `below`
/// px under that line's top (the flow's prose baseline plus a fixed drop, the same for every fragment whatever its
/// font), reaching `lead` px left of the first line and `trail` px right of the last where the link continues into
/// the neighbouring fragment on the same line.
#[derive(Clone, Debug, PartialEq)]
pub struct FragmentUnderline {
    pub range: Range<usize>,
    pub color: Hsla,
    pub below: f32,
    /// The line's own height in the window, shared by every piece on it; `below` places the rows of a piece that wraps.
    pub line_y: Option<gpui::Pixels>,
    pub lead: f32,
    pub trail: f32,
}

/// One straight 1 px link line, snapped to device pixels so every piece of a link lands on the same row.
fn paint_link_line(window: &mut Window, left: gpui::Pixels, right: gpui::Pixels, y: gpui::Pixels, color: Hsla) {
    let scale = window.scale_factor();
    let snap = |value: gpui::Pixels| gpui::px((f32::from(value) * scale).round() / scale);
    let (left, right, y) = (snap(left), snap(right), snap(y));
    if right <= left {
        return;
    }
    let rect = Bounds { origin: point(left, y), size: gpui::size(right - left, gpui::px(1.0)) };
    window.paint_quad(quad(rect, gpui::px(0.0), color, gpui::px(0.0), gpui::transparent_black(), Default::default()));
}

/// A selectable text element: `StyledText` with a canvas underlay that paints
/// the selection wash and registers into the frame registry.
pub fn selectable_text(opts: SelectableText) -> gpui::AnyElement {
    let SelectableText {
        element_id,
        sub,
        text,
        runs,
        selection,
        wash_color,
        extra_wash,
        retained_layout,
        run_provider,
        links,
        shared_links,
        link_underline,
        underlines,
        on_link,
        link_gate,
        hover_underlines,
        selectable,
        group,
        highlight,
    } = opts;
    let links=shared_links.unwrap_or_else(||Arc::new(links));
    let key = selection_key(element_id, sub);

    let styled = match runs {
        Some(runs) => StyledText::new(text.clone()).with_runs(runs),
        None => StyledText::new(text.clone()),
    };
    let styled=if let Some(provider)=run_provider {styled.with_runs_provider(provider)}else{styled};
    let styled=if let Some(layout)=retained_layout {styled.with_layout(layout)}else{styled};
    let layout = styled.layout().clone();

    // A link takes a click, and shows its hover underline, only while nothing painted in front of the text (the
    // floating composer over the transcript) has the pointer: the links are hit-tested here by position, so
    // without a hitbox in GPUI's hit test a click on that card would open the link underneath it.
    let own_gate = link_gate.is_none()
        && !links.is_empty()
        && (on_link.is_some() || link_underline.as_ref().is_some_and(|line| !line.always));
    let underlay = canvas(
        move |bounds, window, _| {
            link_gate.or_else(|| own_gate.then(|| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal)))
        },
        move |_, gate: Option<gpui::Hitbox>, window, _| {
            let gate_open = |window: &Window| gate.as_ref().is_none_or(|gate| gate.is_under_pointer(window));
            if let Some(paint) = &extra_wash {
                paint(&layout, window);
            }
            // Search washes sit UNDER the selection wash, so a selection over a
            // match still reads as a selection.
            let washes = match &highlight {
                Some(HighlightSource::Resolved(ctx)) => {
                    super::search::washes_for_retained_run(ctx, &key)
                }
                Some(HighlightSource::Native(ctx)) => {
                    super::search::washes_for_native_run(ctx, &key, &text)
                }
                Some(HighlightSource::NativeFragment { context, key, text, range, washes }) => {
                    let mut cache = washes.borrow_mut();
                    let all = cache.get_or_insert_with(|| super::search::washes_for_native_run(context, key, text));
                    all.iter().filter_map(|wash| {
                        let a=range.start.max(wash.range.start); let b=range.end.min(wash.range.end);
                        (a<b).then(|| { let mut wash=wash.clone(); wash.range=a-range.start..b-range.start; wash })
                    }).collect()
                },
                None => Vec::new(),
            };
            paint_highlight_washes(&layout, element_id, sub, &text, &washes, window);
            if let Some(range) = selectable
                .then(|| selection.lock().wash_range(&key))
                .flatten()
            {
                for rect in range_rects(&layout, &range, 0.0, 0.0) {
                    window.paint_quad(quad(
                        rect,
                        px(0.0),
                        wash_color,
                        px(0.0),
                        gpui::transparent_black(),
                        BorderStyle::default(),
                    ));
                }
            }
            if selectable {
                REGISTRY.with(|r| {
                    r.borrow_mut().push(RegEntry {
                        key: key.clone(),
                        text: text.clone(),
                        layout: layout.clone(),
                        group,
                    })
                });
            }
            PAINTED.with(|p| p.borrow_mut().push(text.clone()));
            let underlines_shown = !hover_underlines || gate_open(window);
            for underline in underlines.iter().filter(|_| underlines_shown) {
                let rects = range_rects(&layout, &underline.range, 0.0, 0.0);
                let last = rects.len().saturating_sub(1);
                for (index, rect) in rects.into_iter().enumerate() {
                    let left = rect.left() - if index == 0 { gpui::px(underline.lead) } else { gpui::px(0.0) };
                    let right = rect.right() + if index == last { gpui::px(underline.trail) } else { gpui::px(0.0) };
                    let y = underline.line_y.unwrap_or(rect.top() + gpui::px(underline.below));
                    paint_link_line(window, left, right, y, underline.color);
                }
            }
            if let Some(line) = &link_underline {
                let hit = |position| layout.index_for_position(position).ok().and_then(|ix| links.iter().position(|(r,_)|r.contains(&ix)));
                let hovered = if line.always || !gate_open(window) { None } else { hit(window.mouse_position()) };
                let ranges: Vec<&Range<usize>> = if line.always { line.ranges.iter().collect() } else { hovered.and_then(|index| line.ranges.get(index)).into_iter().collect() };
                for range in ranges {
                    for rect in link_line_rects(&layout, &text, range) {
                        paint_link_line(window, rect.left(), rect.right(), rect.bottom() - gpui::px(2.0), line.color);
                    }
                }
                if !line.always {
                    let layout=layout.clone(); let links=links.clone(); let gate=gate.clone();
                    window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, window, _cx| {
                        if phase != gpui::DispatchPhase::Bubble { return; }
                        if gate.as_ref().is_some_and(|gate| !gate.is_under_pointer(window)) { if hovered.is_some() { window.refresh(); } return; }
                        let next=layout.index_for_position(event.position).ok().and_then(|ix|links.iter().position(|(r,_)|r.contains(&ix)));
                        if next != hovered { window.refresh(); }
                    });
                }
            }
            if let Some(on_link) = &on_link {
                register_link_listener(window, &layout, &links, on_link, &selection, gate.clone());
            }
        },
    )
    .absolute()
    .size_full();

    div()
        .relative()
        .child(underlay)
        .child(styled)
        .into_any_element()
}

/// Paint one run's highlight washes and log their geometry.
fn paint_highlight_washes(
    layout: &TextLayout,
    element_id: u64,
    sub: usize,
    text: &SharedString,
    washes: &[super::search::Wash],
    window: &mut Window,
) {
    for wash in washes {
        let rects = range_rects(layout, &wash.range, 0.0, 0.0);
        if rects.is_empty() {
            continue;
        }
        for rect in &rects {
            window.paint_quad(quad(
                *rect,
                px(wash.radius),
                wash.color,
                px(0.0),
                gpui::transparent_black(),
                BorderStyle::default(),
            ));
        }
        HIGHLIGHTS.with(|h| {
            h.borrow_mut().push(PaintedHighlight {
                element_id,
                sub,
                text: text.clone(),
                start: utf16_offset(text, wash.range.start),
                end: utf16_offset(text, wash.range.end),
                active: wash.active,
                rects: rects
                    .iter()
                    .map(|r| {
                        (
                            f32::from(r.origin.x),
                            f32::from(r.origin.y),
                            f32::from(r.size.width),
                            f32::from(r.size.height),
                        )
                    })
                    .collect(),
            })
        });
    }
}

/// Fire `on_link` for the range under a click.
///
/// Registered on mouse UP and skipped when a selection exists, so a drag that
/// happens to end on a link selects text instead of navigating. gpui's
/// `InteractiveText` does per-range hit testing too, but it owns the
/// `StyledText` and would displace the selection underlay.
fn register_link_listener(
    window: &mut Window,
    layout: &TextLayout,
    links: &[(Range<usize>, String)],
    on_link: &Arc<dyn Fn(&str, Option<(f64, f64)>)>,
    selection: &SharedSelection,
    gate: Option<gpui::Hitbox>,
) {
    use gpui::{DispatchPhase, MouseButton, MouseUpEvent};

    if links.is_empty() {
        return;
    }
    let (layout, links, on_link, selection) = (
        layout.clone(),
        links.to_vec(),
        on_link.clone(),
        selection.clone(),
    );
    window.on_mouse_event(move |e: &MouseUpEvent, phase, window, _cx| {
        if phase != DispatchPhase::Bubble || !matches!(e.button, MouseButton::Left | MouseButton::Right) {
            return;
        }
        if !layout.bounds().contains(&e.position) {
            return;
        }
        // Something painted in front of the text has the pointer (the composer over the transcript).
        if gate.as_ref().is_some_and(|gate| !gate.is_under_pointer(window)) {
            return;
        }
        // A drag that ends on a link is a selection, not a navigation. gpui
        // dispatches bubble listeners in reverse registration order, so the
        // spans from the drag's mouse-moves are already resolved here.
        if e.button == MouseButton::Left && selection.lock().selected_text().is_some() {
            return;
        }
        // `index_for_position` returns Err with the nearest index when the
        // point is past the end of a line. Only an exact hit counts, otherwise
        // clicking the empty space after a paragraph would open its last link.
        let Ok(ix) = layout.index_for_position(e.position) else {
            return;
        };
        if let Some((_, payload)) = links.iter().find(|(range, _)| range.contains(&ix)) {
            on_link(payload, (e.button == MouseButton::Right).then(|| (f32::from(e.position.x) as f64, f32::from(e.position.y) as f64)));
        }
    });
}

/// `(element index, byte offset)` for a window position.
///
/// Prefers the element whose full bounds contain the point, taking the LAST
/// such element in paint order so an overlay wins over what it covers. Only
/// when the point is outside every text does it fall back to the nearest by
/// vertical then horizontal distance. `index_for_position` then clamps: left
/// of a line is the line start, right of a line is the line end.
///
/// Mouse-down uses [`registry_point_on_line`] so a press in a composer or
/// titlebar does not start a selection on the nearest paragraph. The drag
/// head keeps the unbounded clamp so a selection that already started can
/// still run into the gutter or past the last line.
///
/// Comet compares Y only, because its transcript is a single column where two
/// texts never share a vertical band. GPUIX lays out arbitrary React trees: a
/// Y-only match picks the leftmost text in a flex row no matter where the
/// pointer actually is.
fn registry_point(position: gpui::Point<gpui::Pixels>) -> Option<(usize, usize)> {
    REGISTRY.with(|r| {
        let reg = r.borrow();
        let mut contained: Option<usize> = None;
        let mut nearest: Option<(usize, (f32, f32))> = None;

        for (ei, entry) in reg.iter().enumerate() {
            let b = entry.layout.bounds();
            if b.contains(&position) {
                contained = Some(ei);
                continue;
            }
            let dy = if position.y < b.top() {
                f32::from(b.top() - position.y)
            } else if position.y > b.bottom() {
                f32::from(position.y - b.bottom())
            } else {
                0.0
            };
            // Within a shared band, break the tie on horizontal distance so a
            // drag in the right-hand column does not snap to the left one.
            // Compared lexicographically: vertical distance dominates outright,
            // because a weighted sum lets a huge dx beat a 1px dy.
            let dx = if position.x < b.left() {
                f32::from(b.left() - position.x)
            } else if position.x > b.right() {
                f32::from(position.x - b.right())
            } else {
                0.0
            };
            let distance = (dy, dx);
            if nearest.is_none_or(|(_, best): (usize, (f32, f32))| {
                (distance.0, distance.1) < (best.0, best.1)
            }) {
                nearest = Some((ei, distance));
            }
        }

        let ei = contained.or(nearest.map(|(ei, _)| ei))?;
        let ix = match reg[ei].layout.index_for_position(position) {
            Ok(ix) | Err(ix) => ix,
        };
        Some((ei, ix))
    })
}

/// Like [`registry_point`], but only when the pointer shares a text's vertical
/// band. That is the empty start or end of the line, a gutter, or parent
/// padding on that row. A press above or below every line is chrome.
fn registry_point_on_line(position: gpui::Point<gpui::Pixels>) -> Option<(usize, usize)> {
    let (ei, ix) = registry_point(position)?;
    REGISTRY.with(|r| {
        let b = r.borrow().get(ei)?.layout.bounds();
        (position.y >= b.top() && position.y <= b.bottom()).then_some((ei, ix))
    })
}

/// Resolve the drag head against the frame's registry.
fn resolve_drag(selection: &SharedSelection, head: (usize, usize)) -> bool {
    REGISTRY.with(|r| {
        let reg = r.borrow();
        if let Some(result)=crate::markdown_view::resolve_drag(selection,reg[head.0].key.as_ref(),head.1) {return result;}
        let elements: Vec<selection::RegisteredText> = reg
            .iter()
            .map(|e| selection::RegisteredText {
                key: e.key.as_ref(),
                text: e.text.as_ref(),
                group: e.group,
            })
            .collect();
        selection.lock().update_drag(&elements, head)
    })
}

/// Continue an active drag at a window position.
pub(crate) fn update_drag_at(
    selection: &SharedSelection,
    position: gpui::Point<gpui::Pixels>,
) -> bool {
    let Some(head) = registry_point(position) else {
        return false;
    };
    resolve_drag(selection, head)
}

/// One window-level mouse-down for the whole frame.
///
/// Per-element downs required the press to land inside a `TextLayout` box,
/// which is the glyph bounds, not the parent padding. A single listener
/// clamps with [`registry_point_on_line`].
fn register_down_listener(window: &mut Window, selection: &SharedSelection) {
    use gpui::{DispatchPhase, MouseButton, MouseDownEvent};

    let selection = selection.clone();
    window.on_mouse_event(move |e: &MouseDownEvent, phase, window, _cx| {
        if phase != DispatchPhase::Bubble || e.button != MouseButton::Left {
            return;
        }
        if start_region_at(e.position) == Some(false) {
            let mut sel = selection.lock();
            if !sel.is_active() {
                return;
            }
            sel.clear();
            drop(sel);
            window.refresh();
            return;
        }
        let hit = registry_point_on_line(e.position).and_then(|(ei, ix)| {
            REGISTRY.with(|r| {
                r.borrow()
                    .get(ei)
                    .map(|entry| (entry.key.clone(), entry.text.clone(), ix))
            })
        });
        let mut sel = selection.lock();
        let was_active = sel.is_active();
        if let Some((key, text, ix)) = hit {
            match e.click_count {
                2 => {
                    window.blur();
                    let range = selection::word_range(&text, ix);
                    sel.begin_with_span(&key, &text, range);
                }
                n if n >= 3 => {
                    window.blur();
                    sel.begin_with_span(&key, &text, 0..text.len());
                }
                // A tap must not select or blur. iOS uses that gesture to
                // scroll or to focus an input; the first dragging move
                // promotes this press into a real selection.
                _ => sel.arm(&key, ix),
            }
        } else if sel.is_active() || sel.is_pending() {
            sel.clear();
        } else {
            return;
        }
        let needs_refresh = was_active || sel.is_active();
        drop(sel);
        if needs_refresh {
            window.refresh();
        }
    });
}

/// One window-level move and up listener for the frame.
///
/// These are independent of the anchor run, so virtualization cannot remove
/// the listener that owns the active drag. The reset canvas is the first root
/// child, so gpui's reverse bubble order runs these last. Do not stop
/// propagation on mouse-up elsewhere, or a drag and its edge-scroll timer
/// stay armed.
fn register_drag_listeners(
    window: &mut Window,
    selection: &SharedSelection,
    on_drag_move: impl Fn(gpui::Point<gpui::Pixels>, &mut gpui::App) + 'static,
    on_drag_end: impl Fn(&mut gpui::App) + 'static,
) {
    use gpui::{DispatchPhase, MouseButton, MouseMoveEvent, MouseUpEvent};

    let move_selection = selection.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || !event.dragging() {
            return;
        }
        if move_selection.lock().promote_pending() {
            window.blur();
        }
        if update_drag_at(&move_selection, event.position) {
            window.refresh();
        }
        if move_selection.lock().is_dragging() {
            on_drag_move(event.position, cx);
        }
    });

    let up_selection = selection.clone();
    window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
        if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
            return;
        }
        let mut selection = up_selection.lock();
        let was_dragging = selection.is_dragging();
        selection.cancel_pending();
        selection.end_active_drag();
        drop(selection);
        // A tap never started a drag. Calling on_drag_end anyway nested-updates
        // GpuixView while GPUI still holds the root lease for this mouse-up.
        if was_dragging {
            on_drag_end(cx);
        }
    });
}

fn register_copy_listener(window: &mut Window, selection: &SharedSelection) {
    use gpui::{ClipboardItem, DispatchPhase, KeyDownEvent};

    let selection = selection.clone();
    window.on_root_key_event(move |e: &KeyDownEvent, phase, _window, cx| {
        if phase != DispatchPhase::Bubble {
            return;
        }
        let modifiers = &e.keystroke.modifiers;
        if e.keystroke.key != "c" || !(modifiers.platform || modifiers.control) {
            return;
        }
        // Release the selection lock before entering the platform clipboard.
        let text = selection.lock().selected_text();
        if let Some(text) = text {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            cx.stop_propagation();
        }
    });
}

/// The wash boxes for one byte range: one box per visual line the range covers,
/// since soft wraps split it, in window coordinates from the laid-out text's own
/// geometry.
///
/// `pad_x` overhangs the box horizontally (inline code); `inset_y` shrinks it
/// vertically. Both are 0 for a selection wash, which wants full-line-height
/// boxes that tile seamlessly across wrapped rows.
pub fn range_rects(
    layout: &TextLayout,
    range: &Range<usize>,
    pad_x: f32,
    inset_y: f32,
) -> Vec<Bounds<gpui::Pixels>> {
    range_rects_with_positions(
        layout.bounds(),
        layout.line_height(),
        range,
        pad_x,
        inset_y,
        |index| layout.position_for_index(index),
    )
}

fn range_rects_with_positions(
    bounds: Bounds<gpui::Pixels>,
    line_height: gpui::Pixels,
    range: &Range<usize>,
    pad_x: f32,
    inset_y: f32,
    position_for_index: impl Fn(usize) -> Option<gpui::Point<gpui::Pixels>>,
) -> Vec<Bounds<gpui::Pixels>> {
    range_rows_with_positions(bounds, line_height, range, pad_x, inset_y, position_for_index).into_iter().map(|(rect, _)| rect).collect()
}

/// The rows of a link's underline in single-run text: `range_rects`, except that a row the link wraps from stops at
/// its last glyph instead of running under the trailing space.
pub fn link_line_rects(layout: &TextLayout, text: &str, range: &Range<usize>) -> Vec<Bounds<gpui::Pixels>> {
    link_line_rects_with_positions(layout.bounds(), layout.line_height(), text, range, |index| layout.position_for_index(index))
}

fn link_line_rects_with_positions(
    bounds: Bounds<gpui::Pixels>,
    line_height: gpui::Pixels,
    text: &str,
    range: &Range<usize>,
    position_for_index: impl Fn(usize) -> Option<gpui::Point<gpui::Pixels>>,
) -> Vec<Bounds<gpui::Pixels>> {
    let mut rows = range_rows_with_positions(bounds, line_height, range, 0.0, 0.0, &position_for_index);
    let last = rows.len().saturating_sub(1);
    for (rect, row) in rows.iter_mut().take(last) {
        let mut end = row.end;
        while end > row.start && text.as_bytes().get(end - 1).is_some_and(u8::is_ascii_whitespace) {
            end -= 1;
        }
        if end < row.end {
            if let Some(at) = position_for_index(end).filter(|at| at.y == rect.origin.y && at.x > rect.origin.x) {
                rect.size.width = at.x - rect.origin.x;
            }
        }
    }
    rows.into_iter().map(|(rect, _)| rect).collect()
}

/// `range_rects` with the bytes each row covers.
fn range_rows_with_positions(
    bounds: Bounds<gpui::Pixels>,
    line_height: gpui::Pixels,
    range: &Range<usize>,
    pad_x: f32,
    inset_y: f32,
    position_for_index: impl Fn(usize) -> Option<gpui::Point<gpui::Pixels>>,
) -> Vec<(Bounds<gpui::Pixels>, Range<usize>)> {
    let mut rects = Vec::new();
    let mut cur = range.start;
    // Walk the range one visual row at a time: binary search for the furthest
    // index that still sits on the current row.
    let mut guard = 0;
    while cur < range.end && guard < 256 {
        guard += 1;
        let Some(mut p1) = position_for_index(cur) else {
            break;
        };
        if let Some(after) = position_for_index(cur.saturating_add(1)) {
            if after.y > p1.y {
                p1 = point(bounds.left(), after.y);
            }
        }
        // A soft-wrap boundary closes one row with upstream affinity and starts
        // the next row with the downstream correction above.
        let (seg_end, next) = match position_for_index(range.end) {
            Some(pe) if pe.y == p1.y => (range.end, range.end),
            _ => {
                let (mut lo, mut hi) = (cur, range.end);
                while hi - lo > 1 {
                    let mid = lo + (hi - lo) / 2;
                    match position_for_index(mid) {
                        Some(pm) if pm.y == p1.y => lo = mid,
                        _ => hi = mid,
                    }
                }
                (lo, lo)
            }
        };
        if let Some(p2) = position_for_index(seg_end) {
            if p2.x > p1.x {
                rects.push((
                    Bounds::new(
                        point(p1.x - px(pad_x), p1.y + px(inset_y)),
                        size(p2.x - p1.x + px(2.0 * pad_x), line_height - px(2.0 * inset_y)),
                    ),
                    cur..seg_end,
                ));
            }
        }
        if next <= cur {
            break;
        }
        cur = next;
    }
    rects
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Model GPUI's upstream affinity at a soft-wrap boundary: byte 5 is
    /// reported at the end of row 0, while byte 6 is after the first glyph on
    /// row 1.
    fn wrapped_position(ix: usize) -> Option<gpui::Point<gpui::Pixels>> {
        (ix <= 9).then(|| {
            if ix <= 5 {
                point(px(ix as f32 * 10.0), px(0.0))
            } else {
                point(px((ix - 5) as f32 * 10.0), px(22.0))
            }
        })
    }

    fn wrapped_range_rects(range: Range<usize>) -> Vec<Bounds<gpui::Pixels>> {
        range_rects_with_positions(
            Bounds::new(point(px(0.0), px(0.0)), size(px(50.0), px(44.0))),
            px(22.0),
            &range,
            0.0,
            0.0,
            wrapped_position,
        )
    }

    #[test]
    fn range_starting_at_soft_wrap_includes_first_glyph() {
        let rects = wrapped_range_rects(5..9);
        assert_eq!(rects.len(), 1);
        assert_eq!(rects[0].origin, point(px(0.0), px(22.0)));
        assert_eq!(rects[0].size, size(px(40.0), px(22.0)));
    }

    #[test]
    fn link_line_stops_before_the_space_it_wraps_at() {
        // "abcd efgh": the soft wrap after the space at byte 4 (byte 5 starts row 1).
        let rects = link_line_rects_with_positions(Bounds::new(point(px(0.0), px(0.0)), size(px(50.0), px(44.0))), px(22.0), "abcd efgh", &(1..9), wrapped_position);
        assert_eq!(rects.len(), 2);
        assert_eq!((rects[0].origin.x, rects[0].size.width), (px(10.0), px(30.0)), "row 0 ends after 'd', not after the space");
        assert_eq!((rects[1].origin.x, rects[1].size.width), (px(0.0), px(40.0)));
        // Without a wrap the range keeps its own spaces.
        let rects = link_line_rects_with_positions(Bounds::new(point(px(0.0), px(0.0)), size(px(50.0), px(44.0))), px(22.0), "abcd efgh", &(1..4), wrapped_position);
        assert_eq!(rects[0].size.width, px(30.0));
    }

    #[test]
    fn range_crossing_soft_wrap_includes_first_continuation_glyph() {
        let rects = wrapped_range_rects(2..9);
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0].origin, point(px(20.0), px(0.0)));
        assert_eq!(rects[0].size, size(px(30.0), px(22.0)));
        assert_eq!(rects[1].origin, point(px(0.0), px(22.0)));
        assert_eq!(rects[1].size, size(px(40.0), px(22.0)));
    }
}

pub(crate) fn translate_subtree_selection(values:&std::collections::HashMap<u64,gpui::Point<gpui::Pixels>>,deltas:&std::collections::HashMap<u64,gpui::Point<gpui::Pixels>>) {
    REGISTRY.with(|r|for run in r.borrow_mut().iter_mut(){if let Some(delta)=run.key.split_once(':').and_then(|(id,_)|id.parse().ok()).and_then(|id|deltas.get(&id)){run.layout.translate(*delta);}});
    START_REGIONS.with(|r|for region in r.borrow_mut().iter_mut(){if let Some(geometry)=&mut region.geometry{region.bounds.origin+=geometry.translate(values);}});
    HIGHLIGHTS.with(|r|for highlight in r.borrow_mut().iter_mut(){if let Some(delta)=deltas.get(&highlight.element_id){for rect in &mut highlight.rects{rect.0+=delta.x.as_f32();rect.1+=delta.y.as_f32();}}});
}
