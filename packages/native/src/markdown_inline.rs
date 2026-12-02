// Mixed-size inline flow. Measurement retains ranges and advances, never a
// flex node for every word. Only viewport-intersecting fragments get GPUI text
// elements. Original bytes, selection groups, links and paragraph-wide search
// are shared across fragments; geometry never enters the copied text.
use gpui::{App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement, LayoutId, Pixels};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone)]
struct InlineToken {
    range: Range<usize>,
    code: bool,
    /// A link icon's slot: it breaks to the next line together with the link's first piece.
    slot: bool,
}
struct InlineData {
    flat: FlatText,
    tokens: Vec<InlineToken>,
    run_offsets: Vec<usize>,
    font_sans: String,
    size: f32,
    line: f32,
    padding: f32,
    inset: f32,
    ratio: f32,
    radius: f32,
    wash: Hsla,
    align: TableAlign,
    element_id: u64,
    base: usize,
    group: u64,
    icons: Vec<(usize, Arc<gpui::RenderImage>)>,
}
impl InlineData {
    fn runs(&self, range: &Range<usize>) -> Vec<TextRun> {
        let mut out = Vec::new();
        let first=self.run_offsets.partition_point(|end|*end<=range.start);
        let mut offset=if first==0 {0}else{self.run_offsets[first-1]};
        for run in self.flat.runs.iter().skip(first) {
            let a = range.start.max(offset);
            let b = range.end.min(offset + run.len);
            if a < b {
                let mut clipped = run.clone();
                clipped.len = b - a;
                out.push(clipped);
            }
            offset += run.len;
            if offset >= range.end {
                break;
            }
        }
        out
    }
    /// A one-line piece's width in the flow: its text plus code padding, at most the flow's width.
    fn piece_width(&self, token: &InlineToken, width: f32, window: &Window) -> f32 {
        let range = token.range.start..token.range.end - usize::from(self.flat.text[token.range.clone()].ends_with('\n'));
        let size = if token.code { self.size * self.ratio } else { self.size };
        let pad = if token.code { self.padding } else { 0.0 };
        let text: SharedString = self.flat.text[range.clone()].to_string().into();
        let natural = f32::from(window.text_system().shape_line(text, px(size), &self.runs(&range), None).width());
        (natural + 2.0 * pad).min(width).max(0.0)
    }
    fn layout(&self, width: f32, window: &Window) -> InlineLayout {
        let mut positions: Vec<InlinePosition> = Vec::with_capacity(self.tokens.len());
        let (mut x, mut y) = (0.0, 0.0);
        let mut line_start = 0;
        let strut = window.text_system().shape_line(
            "M".into(),
            px(self.size),
            &[TextRun {
                len: 1,
                font: font(self.font_sans.clone()),
                color: self.wash,
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        );
        let base_baseline = (self.line + f32::from(strut.ascent) - f32::from(strut.descent)) / 2.0;
        let align_line = |positions: &mut [InlinePosition], used: f32| {
            let baseline = positions.iter().map(|p| p.baseline).fold(base_baseline, f32::max);
            let descent = positions.iter().map(|p| p.height - p.baseline).fold(self.line - base_baseline, f32::max);
            let offset = match self.align {
                TableAlign::Left => 0.0,
                TableAlign::Center => (width - used).max(0.0) / 2.0,
                TableAlign::Right => (width - used).max(0.0),
            };
            for position in positions {
                // Every piece of the line gets the same value, computed the same way, so its link underline lands on
                // the same device row whatever the piece's own font and offset.
                position.line_baseline = position.y + baseline;
                position.x += offset;
                position.y += baseline - position.baseline;
            }
            baseline + descent
        };
        for (index, token) in self.tokens.iter().enumerate() {
            let forced = self.flat.text[token.range.clone()].ends_with('\n');
            let measure_range = token.range.start..token.range.end - usize::from(forced);
            let runs = self.runs(&measure_range);
            let text: SharedString = self.flat.text[measure_range].to_string().into();
            let size = if token.code { self.size * self.ratio } else { self.size };
            let pad = if token.code { self.padding } else { 0.0 };
            let shaped = window.text_system().shape_line(text.clone(), px(size), &runs, None);
            let natural = f32::from(shaped.width());
            let baseline = (self.line + f32::from(shaped.ascent) - f32::from(shaped.descent)) / 2.0;
            let token_width = (natural + 2.0 * pad).min(width).max(0.0);
            // A link icon's slot needs room for the link's first piece too, so the icon never ends a line on its own
            // (unless that piece is wider than a whole line, which breaks anyway).
            let keep = if token.slot { self.tokens.get(index + 1).map_or(0.0, |next| self.piece_width(next, width, window)) } else { 0.0 };
            let keep = if token_width + keep <= width + 0.01 { keep } else { 0.0 };
            if x > 0.0 && x + token_width + keep > width + 0.01 {
                y += align_line(&mut positions[line_start..], x);
                line_start = positions.len();
                x = 0.0;
            }
            let inner_width = (token_width - 2.0 * pad).max(1.0);
            let height = if natural > inner_width + 0.01 {
                window
                    .text_system()
                    .shape_text(text, px(size), &runs, Some(px(inner_width)), None)
                    .map(|lines| lines.iter().map(|line| f32::from(line.size(px(self.line)).height)).sum::<f32>())
                    .unwrap_or(self.line)
            } else {
                self.line
            };
            positions.push(InlinePosition { index, x, y, width: token_width, height, baseline, line_baseline: 0.0 });
            x += token_width;

            if forced {
                y += align_line(&mut positions[line_start..], x);
                line_start = positions.len();
                x = 0.0;
            }
        }
        y += align_line(&mut positions[line_start..], x);
        // A link's underline sits where a prose line puts it (2 px above the line box's bottom), measured from the
        // baseline every fragment of the line shares: code and bold pieces underline at the same height.
        InlineLayout { width, height: y, positions, underline_drop: self.line - base_baseline - 2.0 }
    }
}
struct InlinePosition {
    baseline: f32,
    /// The baseline every piece of this visual line shares, from the flow's top.
    line_baseline: f32,
    index: usize,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}
struct InlineLayout {
    width: f32,
    height: f32,
    positions: Vec<InlinePosition>,
    /// Underline offset below a line's baseline.
    underline_drop: f32,
}
impl InlineLayout {
    /// Whether two pieces share a visual line (same aligned baseline).
    fn same_line(&self, a: &InlinePosition, b: Option<usize>, line: f32) -> bool {
        b.and_then(|index| self.positions.get(index)).is_some_and(|b| {
            a.height <= line + 0.01 && b.height <= line + 0.01 && ((a.y + a.baseline) - (b.y + b.baseline)).abs() < 0.5
        })
    }
}
struct InlineInteraction {
    selection: SharedSelection,
    selectable: bool,
    selection_wash: Hsla,
    /// The link underline's colour, and whether every link shows it or only the hovered one.
    link_line: Option<(Hsla, bool)>,
    on_link: Option<Arc<dyn Fn(&str, Option<(f64, f64)>)>>,
    highlight: Option<Arc<crate::text::HighlightContext>>,
    caret: Option<Hsla>,
}
struct InlineFlow {
    data: Rc<InlineData>,
    layout: Rc<RefCell<Option<InlineLayout>>>,
    interaction: InlineInteraction,
    /// The link under the pointer at prepaint.
    hovered: Option<usize>,
    /// Kybern: the flow's hitbox, inserted at prepaint when it has links. A link takes clicks and shows its hover
    /// underline only while this is under the pointer, so a card painted over the flow (the composer over the
    /// transcript) keeps the clicks and hovers it receives.
    hitbox: Option<gpui::Hitbox>,
}

/// Index of the link under `mouse` in the whole flow. A word wholly inside one
/// link needs no shaping; a partly linked word is shaped once to find the byte.
fn flow_link_at(data: &InlineData, layout: &InlineLayout, bounds: Bounds<Pixels>, mouse: gpui::Point<Pixels>, window: &Window) -> Option<usize> {
    let links = &data.flat.links;
    if links.is_empty() || !bounds.contains(&mouse) {
        return None;
    }
    let (x, y) = (f32::from(mouse.x - bounds.origin.x), f32::from(mouse.y - bounds.origin.y));
    // Positions run in line order: skip to the pointer's line.
    let first_on_line = layout.positions.partition_point(|p| p.y + p.height <= y);
    let position = layout.positions[first_on_line..].iter().take_while(|p| p.y <= y).find(|p| x >= p.x && x < p.x + p.width && y >= p.y && y < p.y + p.height)?;
    let token = &data.tokens[position.index];
    let first = links.partition_point(|(range, _)| range.end <= token.range.start);
    let candidates: Vec<usize> = (first..links.len()).take_while(|&i| links[i].0.start < token.range.end).collect();
    match candidates.as_slice() {
        [] => None,
        [only] if links[*only].0.start <= token.range.start && links[*only].0.end >= token.range.end => Some(*only),
        // A word wrapped inside its own piece: take its link without shaping.
        _ if position.height > data.line + 0.01 => candidates.first().copied(),
        _ => {
            let forced = data.flat.text[token.range.clone()].ends_with('\n');
            let range = token.range.start..token.range.end - usize::from(forced);
            let size = if token.code { data.size * data.ratio } else { data.size };
            let pad = if token.code { data.padding } else { 0.0 };
            let text: SharedString = data.flat.text[range.clone()].to_string().into();
            let shaped = window.text_system().shape_line(text, px(size), &data.runs(&range), None);
            let ix = range.start + shaped.index_for_x(px(x - position.x - pad))?;
            candidates.into_iter().find(|&i| links[i].0.contains(&ix))
        }
    }
}
/// The part of one link's underline a piece draws: under its slice of the link (`underline`, the link without a
/// leading icon's slot), at the line's shared height, reaching across code padding into the neighbouring piece where
/// the link goes on along the same line, and stopping before trailing spaces where it goes on to the next line.
fn fragment_underline(data: &InlineData, layout: &InlineLayout, position: &InlinePosition, top: Pixels, underline: &Range<usize>, color: Hsla, pad: f32) -> Option<crate::text::FragmentUnderline> {
    let range = &data.tokens[position.index].range;
    let a = range.start.max(underline.start);
    let mut b = range.end.min(underline.end);
    let before = underline.start < range.start && layout.same_line(position, position.index.checked_sub(1), data.line);
    let after = underline.end > range.end && layout.same_line(position, Some(position.index + 1), data.line);
    if underline.end > range.end && !after {
        while b > a && data.flat.text.as_bytes()[b - 1].is_ascii_whitespace() {
            b -= 1;
        }
    }
    (a < b).then(|| crate::text::FragmentUnderline {
        range: a - range.start..b - range.start,
        color,
        below: position.baseline + layout.underline_drop,
        // A one-line piece draws at its line's shared height; a word wrapped inside its own piece, row by row.
        line_y: (position.height <= data.line + 0.01).then(|| top + px(position.line_baseline + layout.underline_drop)),
        lead: if before { pad } else { 0.0 },
        // Into the next piece's first pixel: no hairline seam between pieces.
        trail: if after { pad + 1.0 } else { 0.0 },
    })
}

impl IntoElement for InlineFlow {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}
impl Element for InlineFlow {
    type RequestLayoutState = Rc<RefCell<Option<InlineLayout>>>;
    type PrepaintState = Vec<AnyElement>;
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let data = self.data.clone();
        let state = self.layout.clone();
        let output = state.clone();
        let mut style = gpui::Style::default();
        style.size.width = gpui::relative(1.0).into();
        let layout = window.request_measured_layout(style, move |known, available, window, _| {
            let width = f32::from(known.width.unwrap_or(match available.width {
                AvailableSpace::Definite(w) => w,
                _ => px(320.0),
            }))
            .max(1.0);
            let mut cache=output.borrow_mut();
            if cache.as_ref().is_none_or(|layout|layout.width!=width) { *cache=Some(data.layout(width,window)); }
            let height=cache.as_ref().unwrap().height;
            gpui::size(px(width), px(height))
        });
        (layout, state)
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        use gpui::prelude::*;
        let data = &self.data;
        let interaction = &self.interaction;
        let width = f32::from(bounds.size.width);
        let mut layout = state.borrow_mut();
        if layout.as_ref().is_none_or(|l| (l.width - width).abs() > 0.1) {
            *layout = Some(data.layout(width, window));
        }
        let layout = layout.as_ref().unwrap();
        let hover = interaction.link_line.is_some_and(|(_, always)| !always);
        self.hitbox = (!data.flat.links.is_empty() && (hover || interaction.on_link.is_some()))
            .then(|| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal));
        self.hovered = if hover { flow_link_at(data, layout, bounds, window.mouse_position(), window) } else { None };
        let clip = window.content_mask().bounds;
        let washes = Rc::new(RefCell::new(None));
        let search_key = crate::text::selection_key(data.element_id, data.base);
        let mut children = Vec::new();
        let top=f32::from(clip.top()-bounds.top())-data.line;
        let bottom=f32::from(clip.bottom()-bounds.top())+data.line;
        let start=layout.positions.partition_point(|p|p.y+p.height<top);
        let end=layout.positions.partition_point(|p|p.y<=bottom);
        for position in &layout.positions[start..end] {
            let token = &data.tokens[position.index];
            let origin = bounds.origin + gpui::point(px(position.x), px(position.y));
            let piece = Bounds { origin, size: gpui::size(px(position.width), px(position.height)) };
            if piece.bottom() < clip.top() || piece.top() > clip.bottom() || piece.right() < clip.left() || piece.left() > clip.right() {
                continue;
            }
            let pad = if token.code { data.padding } else { 0.0 };
            let range = &token.range;
            let len = range.len();
            let wash = data.wash;
            let radius = data.radius;
            let inset = data.inset;
            let is_code = token.code;
            let icon_here: Vec<(usize, Arc<gpui::RenderImage>)> = data.icons.iter().filter(|(at, _)| *at == range.start).map(|(_, image)| (0, image.clone())).collect();
            let caret_here = if position.index + 1 == data.tokens.len() { interaction.caret } else { None };
            let size_here = data.size;
            let fades_here: Vec<(Range<usize>, f64, f32)> = data.flat.fades.iter().filter_map(|(r, born, ms)| {
                let a = range.start.max(r.start);
                let b = range.end.min(r.end);
                (a < b).then(|| (a - range.start..b - range.start, *born, *ms))
            }).collect();
            let extra_wash: Option<Box<dyn Fn(&gpui::TextLayout, &mut Window)>> = if is_code || !icon_here.is_empty() || caret_here.is_some() || !fades_here.is_empty() {
                Some(Box::new(move |layout, window| {
                    if is_code {
                        for rect in range_rects(layout, &(0..len), pad, inset) {
                            window.paint_quad(gpui::quad(rect, px(radius), wash, px(0.0), gpui::transparent_black(), BorderStyle::default()));
                        }
                    }
                    paint_decorations(layout, window, &icon_here, len.min(2), caret_here, len, size_here);
                    push_fade_words(layout, window, &fades_here);
                }))
            } else {
                None
            };
            let links = data
                .flat
                .links
                .iter().skip(data.flat.links.partition_point(|(range,_)|range.end<=token.range.start)).take_while(|(range,_)|range.start<token.range.end)
                .filter_map(|(r, url)| {
                    let a = range.start.max(r.start);
                    let b = range.end.min(r.end);
                    (a < b).then(|| (a - range.start..b - range.start, url.clone()))
                })
                .collect();
            let underlines = interaction.link_line.map(|(color, always)| {
                let first = data.flat.links.partition_point(|(link, _)| link.end <= range.start);
                data.flat.links[first..]
                    .iter()
                    .enumerate()
                    .take_while(|(_, (link, _))| link.start < range.end)
                    .filter(|(index, _)| always || self.hovered == Some(first + index))
                    .filter_map(|(_, (link, _))| fragment_underline(data, layout, position, bounds.top(), &underline_range(link, &data.flat.icons), color, pad))
                    .collect()
            });
            let text = crate::text::selectable_text(crate::text::SelectableText {
                selectable: interaction.selectable,
                group: Some(data.group),
                links,
                underlines: underlines.unwrap_or_default(),
                on_link: interaction.on_link.clone(),
                link_gate: self.hitbox.clone(),
                hover_underlines: hover,
                extra_wash,
                highlight: interaction.highlight.clone().map(|context| crate::text::HighlightSource::NativeFragment {
                    context,
                    key: search_key.clone(),
                    text: data.flat.text.clone(),
                    range: range.clone(),
                    washes: washes.clone(),
                }),
                ..crate::text::SelectableText::new(
                    data.element_id,
                    data.base + 1 + range.start,
                    data.flat.text[range.clone()].to_string().into(),
                    Some(data.runs(range)),
                    interaction.selection.clone(),
                    interaction.selection_wash,
                )
            });
            let mut child = div()
                .w(px((position.width - 2.0 * pad).max(1.0)))
                .h(px(position.height))
                .text_size(px(if token.code { data.size * data.ratio } else { data.size }))
                .line_height(px(data.line))
                .when(position.height > data.line + 0.01, |el| el.whitespace_normal())
                .when(position.height <= data.line + 0.01, |el| el.whitespace_nowrap())
                .child(text)
                .into_any_element();
            child.prepaint_as_root(
                origin + gpui::point(px(pad), px(0.0)),
                gpui::size(
                    AvailableSpace::Definite(px((position.width - 2.0 * pad).max(1.0))),
                    AvailableSpace::Definite(px(position.height)),
                ),
                window,
                cx,
            );
            children.push(child);
        }
        children
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        children: &mut Vec<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        for child in children {
            child.paint(window, cx)
        }
        if self.interaction.link_line.is_some_and(|(_, always)| !always) && !self.data.flat.links.is_empty() {
            let (data, layout, hitbox) = (self.data.clone(), state.clone(), self.hitbox.clone());
            let open = move |window: &Window| hitbox.as_ref().is_none_or(|hitbox| hitbox.is_under_pointer(window));
            // The underline this frame painted: none while something in front has the pointer.
            let hovered = if open(window) { self.hovered } else { None };
            window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, window, _cx| {
                if phase != gpui::DispatchPhase::Bubble {
                    return;
                }
                let next = if open(window) { layout.borrow().as_ref().and_then(|layout| flow_link_at(&data, layout, bounds, event.position, window)) } else { None };
                if next != hovered {
                    window.refresh();
                }
            });
        }
    }
}
/// The flow's pieces: a word with its trailing whitespace, a whole inline-code span, or a link icon's two-space slot.
/// The slot is a piece of its own, so the piece that paints the icon always starts at the icon's byte: a word right
/// before it (an opening parenthesis, as in `([`file.rs`](path))`) used to take the slot's first space into its own
/// piece, and the icon, painted only by a piece starting at its byte, was never drawn.
fn flow_tokens(text: &str, code_ranges: &[Range<usize>], icons: &[usize]) -> Vec<InlineToken> {
    let mut tokens = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let code = code_ranges.iter().find(|r| r.contains(&start));
        let end = if let Some(code) = code {
            code.end
        } else if icons.contains(&start) {
            (start + 2).min(text.len())
        } else {
            let next_code = code_ranges.iter().find(|r| r.start > start).map_or(text.len(), |r| r.start);
            let limit = icons.iter().copied().filter(|at| *at > start).fold(next_code, usize::min);
            text[start..limit].char_indices().find(|(_, c)| c.is_whitespace()).map_or(limit, |(i, c)| start + i + c.len_utf8())
        };
        tokens.push(InlineToken { range: start..end, code: code.is_some(), slot: code.is_none() && icons.contains(&start) });
        start = end;
    }
    tokens
}

fn inline_element(flat: &FlatText, size: f32, line: f32, align: Option<TableAlign>, ctx: &mut MdContext) -> AnyElement {
    let style = &ctx.theme.markdown;
    let padding = number(style.inline_code_padding_x, 0.0);
    let ratio = number(style.inline_code_size_ratio, 1.0).max(0.01);
    // Preserve GPUI's whole-paragraph bidirectional shaping until inline flow
    // has a bidi-aware visual-order map; never reverse RTL text word-by-word.
    let check=||flat.text.chars().any(|c| matches!(c as u32,0x0590..=0x08ff|0xfb1d..=0xfdff|0xfe70..=0xfefc|0x202a..=0x202e|0x2066..=0x2069));
    let bidi=if let Some(cache)=&ctx.viewport {*crate::markdown_view::cached(cache,ctx.next_sub,check)}else{check()};
    if bidi || flat.code_ranges.is_empty() || (padding == 0.0 && ratio == 1.0) {
        return flat_text_element(flat, size, ctx);
    }
    let base=ctx.next_sub;
    ctx.next_sub+=flat.text.len()+2;
    let viewport=ctx.viewport.clone();
    let interaction=InlineInteraction {
            selection: ctx.selection.clone(),
            selectable: ctx.selectable,
            selection_wash: ctx.selection_wash,
            link_line: link_line(&ctx.theme),
            on_link: ctx.on_link.clone(),
            highlight: ctx.highlight_set.clone(),
            caret: ctx.caret.take(),
    }; 
    let create=|| {
    let tokens = flow_tokens(&flat.text, &flat.code_ranges, &flat.icons.iter().map(|(at, _)| *at).collect::<Vec<_>>());

        for token in &tokens { if let Some(cache)=&ctx.viewport {crate::markdown_view::record(cache,ctx.element_id,base+1+token.range.start,flat.text.clone(),token.range.clone(),Some(ctx.element_id.rotate_left(32)^base as u64));} }
        InlineData {
            flat: FlatText {
                text: flat.text.clone(),
                runs: flat.runs.clone(),
                links: flat.links.clone(),
                code_ranges: flat.code_ranges.clone(),
                icons: flat.icons.clone(),
                fades: flat.fades.clone(),
            },
            tokens,
            run_offsets: {let mut end=0;flat.runs.iter().map(|run|{end+=run.len;end}).collect()},
            font_sans: ctx.theme.font_sans.clone(),
            size,
            line,
            padding,
            ratio,
            inset: ((line - size * ratio * 1.2) / 2.0 - number(style.inline_code_padding_y, 0.0)).max(0.0),
            radius: ctx.theme.metrics.md_inline_code_radius,
            wash: ctx.theme.code_wash,
            align: align.unwrap_or_default(),
            element_id: ctx.element_id,
            base,
            group: ctx.element_id.rotate_left(32) ^ base as u64,
            icons: flat.icons.clone(),

        }
    };
    let data=if let Some(cache)=&viewport {crate::markdown_view::cached(cache,base,create)}else{Rc::new(create())};
    let layout=if let Some(cache)=&viewport {crate::markdown_view::cached(cache,base,||RefCell::new(None))}else{Rc::new(RefCell::new(None))};
    InlineFlow {data,layout,interaction,hovered:None,hitbox:None}.into_any_element()
}
