//! Native rectangular float exclusion zones for Word-compatible text wrapping
//! (`wrapSquare`, `wrapTight`, `wrapThrough`) across multiple paragraphs.

use std::cell::RefCell;

use typst_library::layout::{Abs, Rel, Sides, Size};
use typst_utils::Numeric;

/// Which side of the column/paragraph a rectangular float excludes.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub enum ExclusionSide {
    /// Text starts after `inset` from the left edge of the column.
    Left,
    /// Text ends `inset` before the right edge of the column.
    Right,
    /// An interior obstacle from this left edge to the end in "inset".
    Interior(Abs),
    /// Internal signed change of measure for a previously emitted region.
    /// Unlike an obstacle this applies to the line origin, not its extent.
    PriorRegion,
    /// Full-width vertical exclusion band (`wp:wrapTopAndBottom`): lines skip
    /// from `y_start` to `y_end` without narrowing horizontally.
    TopBottom,
}

/// Parsed specification from `#metadata("dc-float-excl:<L|R|TB>:<y_start>:<y_end>:<inset>:<need>[:<page_y>]")`.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct ExclusionSpec {
    pub side: ExclusionSide,
    pub y_start: Abs,
    pub y_end: Abs,
    pub inset: Abs,
    pub need: Abs,
    /// Physical top of a page- or margin-relative exclusion.
    pub page_y: Option<Abs>,
}

impl ExclusionSpec {
    /// Parses a `dc-float-excl:` metadata payload.
    pub fn parse(value: &str) -> Option<Self> {
        let rest = value.strip_prefix("dc-float-excl:")?;
        let mut parts = rest.split(':');
        let side = match parts.next()? {
            "L" | "left" => ExclusionSide::Left,
            "R" | "right" => ExclusionSide::Right,
            "TB" | "topBottom" => ExclusionSide::TopBottom,
            edge if edge.starts_with("I,") => {
                let left = edge[2..].parse::<f64>().ok()?;
                if !left.is_finite() || left <= 0.0 {
                    return None;
                }
                ExclusionSide::Interior(Abs::pt(left))
            }
            _ => return None,
        };
        let num = |s: Option<&str>| -> Option<f64> {
            let v = s?.parse::<f64>().ok()?;
            v.is_finite().then_some(v)
        };
        let y_start = num(parts.next())?;
        let y_end = num(parts.next())?;
        let inset = num(parts.next())?;
        let need = num(parts.next()).unwrap_or(0.0);
        let page_y = match parts.next() {
            Some(value) => Some(Abs::pt(num(Some(value))?)),
            None => None,
        };
        let invalid_inset = match side {
            ExclusionSide::PriorRegion => return None,
            ExclusionSide::TopBottom => inset < 0.0,
            ExclusionSide::Interior(left) => Abs::pt(inset) <= left,
            ExclusionSide::Left | ExclusionSide::Right => inset <= 0.0,
        };
        if parts.next().is_some() || y_end <= y_start || invalid_inset || need < 0.0 {
            return None;
        }
        Some(Self {
            side,
            y_start: Abs::pt(y_start),
            y_end: Abs::pt(y_end),
            inset: Abs::pt(inset),
            need: Abs::pt(need),
            page_y,
        })
    }
}

/// How a dynamically measured text-anchored floating table interacts with
/// subsequent paragraphs in flow layout (`dc-tbl-excl:`).
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub enum AutoTableExclusionMode {
    /// Rectangular side wrap (`Left` or `Right`) using the table's measured frame height.
    Side(ExclusionSide),
    /// Anchor-relative table followed by `skip_blocks` empty spacer paragraphs
    /// flowing beside the table; the first block after those spacers is pushed
    /// below the table's measured bottom edge if it has not already cleared it.
    SpacerBarrier { skip_blocks: usize },
}

/// Parsed specification from
/// `#metadata("dc-tbl-excl:<L|R|S>:<y_start>:<inset>:<bot_pad>:<skip_blocks>")`.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct AutoTableExclusion {
    pub mode: AutoTableExclusionMode,
    pub y_start: Abs,
    pub inset: Abs,
    pub bot_pad: Abs,
}

impl AutoTableExclusion {
    /// Parses a `dc-tbl-excl:` metadata payload.
    pub fn parse(value: &str) -> Option<Self> {
        let rest = value.strip_prefix("dc-tbl-excl:")?;
        let mut parts = rest.split(':');
        let tag = parts.next()?;
        let num = |s: Option<&str>| -> Option<f64> {
            let v = s?.parse::<f64>().ok()?;
            v.is_finite().then_some(v)
        };
        let y_start = num(parts.next())?;
        let inset = num(parts.next())?;
        let bot_pad = num(parts.next())?;
        let skip_blocks = match parts.next() {
            Some(s) => s.parse::<usize>().ok()?,
            None => 0,
        };
        if parts.next().is_some() || bot_pad < 0.0 {
            return None;
        }
        let mode = match tag {
            "L" | "left" => {
                if inset <= 0.0 {
                    return None;
                }
                AutoTableExclusionMode::Side(ExclusionSide::Left)
            }
            "R" | "right" => {
                if inset <= 0.0 {
                    return None;
                }
                AutoTableExclusionMode::Side(ExclusionSide::Right)
            }
            "S" | "spacer" => {
                if inset < 0.0 {
                    return None;
                }
                AutoTableExclusionMode::SpacerBarrier { skip_blocks }
            }
            _ => return None,
        };
        Some(Self {
            mode,
            y_start: Abs::pt(y_start),
            inset: Abs::pt(inset),
            bot_pad: Abs::pt(bot_pad),
        })
    }

    /// Returns the side-wrap exclusion side if this table narrows adjacent text lines.
    pub fn side(self) -> Option<ExclusionSide> {
        match self.mode {
            AutoTableExclusionMode::Side(side) => Some(side),
            AutoTableExclusionMode::SpacerBarrier { .. } => None,
        }
    }
}

/// Metadata for an outer `#pad(...)` wrapper around a paragraph block.
#[derive(Debug, Copy, Clone, Default, PartialEq)]
pub struct ParPad {
    pub left: Abs,
    pub right: Abs,
    pub top: Abs,
    pub pad_depth: u8,
}

/// Parses `#metadata("dc-par-pad:<left_pt>:<right_pt>[:<top_pt>[:<depth>]]")`.
pub fn parse_par_pad(value: &str) -> Option<ParPad> {
    let rest = value.strip_prefix("dc-par-pad:")?;
    let mut parts = rest.split(':');
    let l = parts.next()?.parse::<f64>().ok()?;
    let r = parts.next()?.parse::<f64>().ok()?;
    let t = match parts.next() {
        Some(s) => s.parse::<f64>().ok()?,
        None => 0.0,
    };
    let d = match parts.next() {
        Some(s) => s.parse::<u8>().ok()?,
        None => 1,
    };
    if parts.next().is_some()
        || !l.is_finite()
        || !r.is_finite()
        || !t.is_finite()
        || l < 0.0
        || r < 0.0
    {
        return None;
    }
    Some(ParPad {
        left: Abs::pt(l),
        right: Abs::pt(r),
        top: Abs::pt(t),
        pad_depth: d,
    })
}

/// An active exclusion zone in the coordinate space of the current region/flow.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct ActiveExclusion {
    pub side: ExclusionSide,
    pub y_start: Abs,
    pub y_end: Abs,
    pub inset: Abs,
}

impl ActiveExclusion {
    pub fn shifted(self, dy: Abs) -> Self {
        Self {
            side: self.side,
            y_start: self.y_start - dy,
            y_end: self.y_end - dy,
            inset: self.inset,
        }
    }
}

/// One contiguous span of a physical line. Continuation spans are shaped
/// separately, then committed together so pagination sees one baseline.
#[derive(Debug, Clone, Copy, Default)]
struct LineSpan {
    y: Abs,
    insets: (Abs, Abs),
    index: usize,
    more: bool,
}

#[derive(Debug, Clone)]
struct ScopeFrame {
    /// Active exclusions relative to the top of the current block/flow.
    exclusions: Vec<ActiveExclusion>,
    /// Fixed top offset (`pad.top` + enclosing block top insets) for nested
    /// distribution passes that maintain their own `cur_y`.
    base_y: Abs,
    /// Current vertical cursor inside a multi-paragraph nested block during collection.
    block_y: Abs,
    /// Leading of the paragraph currently being broken into lines.
    par_leading: Abs,
    /// Estimated single-line height of the paragraph currently being broken.
    par_line_height: Abs,
    /// Horizontal padding `(left, right)` already applied outside the paragraph.
    par_pad: (Abs, Abs),
    /// Extra inset `(left, right)` from an enclosing `#block(inset: ...)`.
    block_inset_lr: (Abs, Abs),
    /// Remaining `#pad(...)` multi-layouter wrappers allowed to pass exclusions through.
    allow_multi_layouter: u8,
    /// Per-line `(left, right)` insets recorded during `linebreak_simple`.
    line_insets: Vec<LineSpan>,
    /// Index of the next line to be committed in `inline::line::commit`.
    commit_idx: usize,
    /// Whether we are currently inside `layout_par` / `layout_inline` so nested
    /// inline `#box[...]` flows automatically pause outer exclusions.
    in_par: bool,
    /// Whether exclusions are paused (e.g. inside a float, box, table, or later region).
    paused: bool,
    /// Optional exclusions to activate on a specific spilled region index
    /// (`finished.len() == idx`) when re-laying out a `MultiSpill`.
    later_region: Option<(usize, Vec<ActiveExclusion>)>,
}

thread_local! {
    static STACK: RefCell<Vec<ScopeFrame>> = const { RefCell::new(Vec::new()) };
}

/// RAII guard that restores the thread-local exclusion stack on drop.
pub struct ExclusionGuard {
    pushed: bool,
}

impl Drop for ExclusionGuard {
    fn drop(&mut self) {
        if self.pushed {
            STACK.with(|stack| {
                stack.borrow_mut().pop();
            });
        }
    }
}

/// Pushes an active exclusion scope for the current block/paragraph.
#[cfg(test)]
pub fn enter(exclusions: Vec<ActiveExclusion>) -> ExclusionGuard {
    enter_with_pad(exclusions, ParPad::default())
}

/// Pushes an active exclusion scope together with outer `#pad(...)` metadata.
pub fn enter_with_pad(exclusions: Vec<ActiveExclusion>, pad: ParPad) -> ExclusionGuard {
    enter_with_spill(exclusions, None, pad)
}

/// Pushes an exclusion scope with optional exclusions for a specific spilled
/// region index (used when a breakable paragraph continues onto a page with
/// deferred `TopBottom` floats).
pub fn enter_with_spill(
    exclusions: Vec<ActiveExclusion>,
    later_region: Option<(usize, Vec<ActiveExclusion>)>,
    pad: ParPad,
) -> ExclusionGuard {
    let later = later_region.filter(|(_, ex)| !ex.is_empty());
    if exclusions.is_empty() && later.is_none() {
        return ExclusionGuard { pushed: false };
    }
    STACK.with(|stack| {
        stack.borrow_mut().push(ScopeFrame {
            exclusions,
            base_y: pad.top,
            block_y: pad.top,
            par_leading: Abs::zero(),
            par_line_height: Abs::pt(12.0),
            par_pad: (pad.left, pad.right),
            block_inset_lr: (Abs::zero(), Abs::zero()),
            allow_multi_layouter: pad.pad_depth,
            line_insets: Vec::new(),
            commit_idx: 0,
            in_par: false,
            paused: false,
            later_region: later,
        });
    });
    ExclusionGuard { pushed: true }
}

/// Transitions exclusions when entering a subsequent region (`region_idx >= 1`)
/// of a nested flow: activates targeted spill exclusions if registered for
/// `region_idx`, otherwise pauses parent exclusions as usual.
pub fn enter_later_region(region_idx: usize) -> ExclusionGuard {
    let targeted = STACK.with(|stack| {
        let borrow = stack.borrow();
        let top = borrow.last()?;
        if top.paused {
            return None;
        }
        let (idx, ex) = top.later_region.as_ref()?;
        if *idx == region_idx && !ex.is_empty() {
            Some((ex.clone(), top.par_pad, top.allow_multi_layouter))
        } else {
            None
        }
    });
    if let Some((exclusions, par_pad, allow_multi_layouter)) = targeted {
        STACK.with(|stack| {
            stack.borrow_mut().push(ScopeFrame {
                exclusions,
                base_y: Abs::zero(),
                block_y: Abs::zero(),
                par_leading: Abs::zero(),
                par_line_height: Abs::pt(12.0),
                par_pad,
                block_inset_lr: (Abs::zero(), Abs::zero()),
                allow_multi_layouter,
                line_insets: Vec::new(),
                commit_idx: 0,
                in_par: false,
                paused: false,
                later_region: None,
            });
        });
        return ExclusionGuard { pushed: true };
    }
    pause()
}

/// Temporarily disables exclusions (for nested tables, boxes, floats, or spilled regions).
pub fn pause() -> ExclusionGuard {
    let need_pause = STACK.with(|stack| {
        stack
            .borrow()
            .last()
            .is_some_and(|frame| !frame.paused && !frame.exclusions.is_empty())
    });
    if !need_pause {
        return ExclusionGuard { pushed: false };
    }
    STACK.with(|stack| {
        stack.borrow_mut().push(ScopeFrame {
            exclusions: Vec::new(),
            base_y: Abs::zero(),
            block_y: Abs::zero(),
            par_leading: Abs::zero(),
            par_line_height: Abs::pt(12.0),
            par_pad: (Abs::zero(), Abs::zero()),
            block_inset_lr: (Abs::zero(), Abs::zero()),
            allow_multi_layouter: 0,
            line_insets: Vec::new(),
            commit_idx: 0,
            in_par: false,
            paused: true,
            later_region: None,
        });
    });
    ExclusionGuard { pushed: true }
}

/// Returns `true` and decrements `allow_multi_layouter` if an outer `#pad` wrapper
/// is explicitly allowed to propagate float exclusions into its body.
pub fn consume_allow_multi_layouter() -> bool {
    STACK.with(|stack| {
        let mut borrow = stack.borrow_mut();
        let Some(top) = borrow.last_mut() else {
            return false;
        };
        if !top.paused && top.allow_multi_layouter > 0 {
            top.allow_multi_layouter -= 1;
            true
        } else {
            false
        }
    })
}

/// RAII guard that adjusts `base_y`, `block_y` and `block_inset_lr` for an enclosing `#block(inset: ...)`.
pub struct InsetGuard {
    saved: Option<(Abs, Abs, (Abs, Abs))>,
}

impl Drop for InsetGuard {
    fn drop(&mut self) {
        if let Some((prev_base, prev_y, prev_lr)) = self.saved {
            STACK.with(|stack| {
                if let Some(top) = stack.borrow_mut().last_mut() {
                    top.base_y = prev_base;
                    top.block_y = prev_y;
                    top.block_inset_lr = prev_lr;
                }
            });
        }
    }
}

/// Adjusts the active exclusion scope while laying out a `#block(inset: ...)` body.
pub fn adjust_for_inset(inset: &Sides<Rel<Abs>>, base: Size) -> InsetGuard {
    if inset.is_zero() {
        return InsetGuard { saved: None };
    }
    let saved = STACK.with(|stack| {
        let mut borrow = stack.borrow_mut();
        let top = borrow.last_mut()?;
        if top.paused || top.exclusions.is_empty() {
            return None;
        }
        let prev = (top.base_y, top.block_y, top.block_inset_lr);
        let left = inset.left.relative_to(base.x);
        let right = inset.right.relative_to(base.x);
        let top_in = if base.y.is_finite() {
            inset.top.relative_to(base.y)
        } else {
            inset.top.abs
        };
        top.base_y += top_in;
        top.block_y += top_in;
        top.block_inset_lr = (top.block_inset_lr.0 + left, top.block_inset_lr.1 + right);
        Some(prev)
    });
    InsetGuard { saved }
}

/// Returns `true` if there is at least one unpaused active exclusion overlapping `y >= block_y`.
pub fn is_active() -> bool {
    STACK.with(|stack| {
        let borrow = stack.borrow();
        let Some(top) = borrow.last() else {
            return false;
        };
        !top.paused
            && top
                .exclusions
                .iter()
                .any(|e| e.y_end > top.block_y + Abs::pt(0.1))
    })
}

/// RAII guard that clears `in_par` when leaving `layout_par` / `layout_inline`.
pub struct ParGuard {
    active: bool,
}

impl Drop for ParGuard {
    fn drop(&mut self) {
        if self.active {
            STACK.with(|stack| {
                if let Some(top) = stack.borrow_mut().last_mut() {
                    top.in_par = false;
                }
            });
        }
    }
}

/// Returns `true` if a paragraph on the active exclusion scope is currently being
/// laid out, so nested flows (such as inline `#box[...]`) must pause exclusions.
pub fn is_in_par() -> bool {
    STACK.with(|stack| {
        stack
            .borrow()
            .last()
            .is_some_and(|top| !top.paused && top.in_par)
    })
}

/// Prepares the active exclusion frame for breaking a single paragraph.
pub fn begin_par(leading: Abs, line_height_est: Abs, par_pad: Option<(Abs, Abs)>) -> ParGuard {
    let active = STACK.with(|stack| {
        let mut borrow = stack.borrow_mut();
        if let Some(top) = borrow.last_mut()
            && !top.paused
        {
            top.par_leading = leading;
            top.par_line_height = line_height_est.max(Abs::pt(4.0));
            if let Some(pad) = par_pad {
                top.par_pad = pad;
            }
            top.line_insets.clear();
            top.commit_idx = 0;
            top.in_par = true;
            true
        } else {
            false
        }
    });
    ParGuard { active }
}

/// Advances `block_y` after a paragraph or vertical spacing inside a nested block.
pub fn advance_block_y(delta: Abs) {
    STACK.with(|stack| {
        let mut borrow = stack.borrow_mut();
        if let Some(top) = borrow.last_mut()
            && !top.paused
        {
            top.block_y += delta;
        }
    });
}

/// Queries the `(left_inset, right_inset)` for line `line_idx` starting at `par_y`
/// relative to the top of the current paragraph, and records it for `commit`.
pub fn insets_for_line(
    line_idx: usize,
    par_y: Abs,
    est_line_h: Abs,
    avail_width: Abs,
) -> (Abs, Abs) {
    STACK.with(|stack| {
        let mut borrow = stack.borrow_mut();
        let Some(top) = borrow.last_mut() else {
            return (Abs::zero(), Abs::zero());
        };
        if top.paused || top.exclusions.is_empty() {
            return (Abs::zero(), Abs::zero());
        }
        let line_top = top.block_y + par_y;
        let line_h = if est_line_h > Abs::zero() {
            est_line_h
        } else {
            top.par_line_height
        };
        let eps = Abs::pt(0.5);
        // The leading edge belongs to this line. Do not remove a half
        // point from the end of a float that still intersects its ascent.
        let probe_top = line_top;
        let probe_bot = (line_top + line_h - eps).max(probe_top);

        let pad_l = top.par_pad.0 + top.block_inset_lr.0;
        let pad_r = top.par_pad.1 + top.block_inset_lr.1;
        let mut left = Abs::zero();
        let mut right = Abs::zero();
        let mut blocked = Vec::new();
        let mut prior_inset = Abs::zero();
        for excl in &top.exclusions {
            if excl.y_start < probe_bot && excl.y_end > probe_top {
                match excl.side {
                    ExclusionSide::Left => {
                        left.set_max((excl.inset - pad_l).max(Abs::zero()));
                    }
                    ExclusionSide::Right => {
                        right.set_max((excl.inset - pad_r).max(Abs::zero()));
                    }
                    ExclusionSide::Interior(x) => {
                        blocked.push((x - pad_l, excl.inset - pad_l));
                    }
                    ExclusionSide::PriorRegion => {
                        if line_top >= excl.y_start {
                            prior_inset = excl.inset;
                        }
                    }
                    ExclusionSide::TopBottom => {}
                }
            }
        }
        let avail_width = (avail_width - prior_inset).max(Abs::zero());
        // Keep a minimum usable text strip so words do not collapse to zero width.
        let min_strip = Abs::pt(24.0).min(avail_width);
        let max_total = (avail_width - min_strip).max(Abs::zero());
        if left + right > max_total {
            if left >= right {
                left = left.min(max_total);
                right = (max_total - left).max(Abs::zero());
            } else {
                right = right.min(max_total);
                left = (max_total - right).max(Abs::zero());
            }
        }
        let mut index = 0;
        let mut more = false;
        if !blocked.is_empty() {
            // Subtract the union of occupied intervals from the usable line.
            // Adjacent or overlapping obstacles cannot create phantom spans.
            blocked.sort_unstable_by_key(|pair| pair.0);
            let end = avail_width - right;
            let mut cursor = left;
            let mut spans = Vec::new();
            let mut widest = Abs::zero();
            let mut fallback = (left, right);
            for (start, stop) in blocked {
                let until = start.min(end);
                if until - cursor > widest {
                    widest = until - cursor;
                    fallback = (cursor, avail_width - until);
                }
                if until - cursor >= min_strip {
                    spans.push((cursor, avail_width - until));
                }
                cursor.set_max(stop);
            }
            if end - cursor >= min_strip {
                spans.push((cursor, right));
            }
            if spans.is_empty() {
                // A narrow positive gap is safer than painting through the
                // entire obstacle when paragraph padding consumes both sides.
                spans.push(if end - cursor > widest { (cursor, right) } else { fallback });
            }
            if let Some(previous) = line_idx.checked_sub(1).and_then(|i| top.line_insets.get(i))
                && previous.more && previous.y == par_y
            {
                index = previous.index + 1;
            }
            if let Some(&insets) = spans.get(index) {
                (left, right) = insets;
                more = index + 1 < spans.len();
            }
        }
        right += prior_inset;
        if top.line_insets.len() <= line_idx {
            top.line_insets.resize(line_idx + 1, LineSpan::default());
        }
        top.line_insets[line_idx] = LineSpan { y: par_y, insets: (left, right), index, more };
        (left, right)
    })
}

/// Returns the leading and estimated line height of the active paragraph.
pub fn par_vertical_metrics() -> (Abs, Abs) {
    STACK.with(|stack| {
        let borrow = stack.borrow();
        let Some(top) = borrow.last() else {
            return (Abs::zero(), Abs::pt(12.0));
        };
        if top.paused {
            return (Abs::zero(), Abs::pt(12.0));
        }
        (top.par_leading, top.par_line_height)
    })
}

/// Computes the vertical skip past any `TopBottom` exclusion bands overlapping
/// `[start_y, start_y + height]`.
pub fn compute_top_bottom_gap(exclusions: &[ActiveExclusion], start_y: Abs, height: Abs) -> Abs {
    let eps = Abs::pt(0.5);
    let h = height.max(Abs::pt(1.0));
    let mut cur = start_y;
    loop {
        let probe_top = cur + eps;
        let probe_bot = (cur + h - eps).max(probe_top);
        let mut next_y = cur;
        for excl in exclusions {
            if excl.side == ExclusionSide::TopBottom
                && excl.y_start < probe_bot
                && excl.y_end > probe_top
            {
                next_y.set_max(excl.y_end);
            }
        }
        if next_y <= cur + Abs::pt(0.05) {
            break;
        }
        cur = next_y;
    }
    (cur - start_y).max(Abs::zero())
}

/// Computes the vertical skip past active outer `TopBottom` exclusion bands for
/// an item at `local_y` inside a nested flow/block.
pub fn top_bottom_gap(local_y: Abs, height: Abs) -> Abs {
    STACK.with(|stack| {
        let borrow = stack.borrow();
        let Some(top) = borrow.last() else {
            return Abs::zero();
        };
        if top.paused || top.exclusions.is_empty() {
            return Abs::zero();
        }
        compute_top_bottom_gap(&top.exclusions, top.base_y + local_y, height)
    })
}

fn line_span(index: usize) -> LineSpan {
    STACK.with(|stack| stack.borrow().last().filter(|s| !s.paused)
        .and_then(|s| s.line_insets.get(index)).copied().unwrap_or_default())
}

pub fn has_next_span(index: usize) -> bool {
    line_span(index).more
}

pub fn continues_line(index: usize) -> bool {
    line_span(index).index > 0
}

/// Pops the next recorded `(left_inset, right_inset)` during `inline::line::commit`.
pub fn take_commit_insets() -> (Abs, Abs) {
    STACK.with(|stack| {
        let mut borrow = stack.borrow_mut();
        let Some(top) = borrow.last_mut() else {
            return (Abs::zero(), Abs::zero());
        };
        if top.paused || top.line_insets.is_empty() {
            return (Abs::zero(), Abs::zero());
        }
        let idx = top.commit_idx;
        top.commit_idx += 1;
        top.line_insets.get(idx).map(|span| span.insets).unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interior_obstacles_leave_ordered_spans_on_one_baseline() {
        let spec = ExclusionSpec::parse("dc-float-excl:I,100:0:45:220:0").unwrap();
        assert!(ExclusionSpec::parse("dc-float-excl:I,220:0:45:100:0").is_none());
        assert!(ExclusionSpec::parse("dc-float-excl:I,NaN:0:45:100:0").is_none());
        let band = ActiveExclusion {
            side: spec.side, y_start: spec.y_start, y_end: spec.y_end, inset: spec.inset,
        };
        let _guard = enter(vec![band, ActiveExclusion {
            side: ExclusionSide::Interior(Abs::pt(200.0)), inset: Abs::pt(240.0), ..band
        }]);
        let sample = |i, y| insets_for_line(i, Abs::pt(y), Abs::pt(12.0), Abs::pt(350.0));
        assert_eq!(sample(0, 0.0), (Abs::zero(), Abs::pt(250.0)));
        assert!(has_next_span(0));
        assert_eq!(sample(1, 0.0), (Abs::pt(240.0), Abs::zero()));
        assert!(continues_line(1) && !has_next_span(1));
        assert_eq!(sample(2, 14.0), sample(0, 0.0));
        assert_eq!(sample(3, 28.0), sample(0, 0.0));
        assert!(!continues_line(3));
        assert_eq!(sample(4, 45.0), (Abs::zero(), Abs::zero()));
    }

    #[test]
    fn replay_preserves_previous_widths_only_until_their_last_line() {
        let _guard = enter(vec![
            ActiveExclusion {
                side: ExclusionSide::PriorRegion,
                y_start: Abs::zero(), y_end: Abs::pt(36.0), inset: Abs::pt(-48.0),
            },
            ActiveExclusion {
                side: ExclusionSide::PriorRegion,
                y_start: Abs::pt(36.0), y_end: Abs::pt(64.0), inset: Abs::pt(55.0),
            },
        ]);
        let sample = |i, y| insets_for_line(i, Abs::pt(y), Abs::pt(14.0), Abs::pt(160.0));
        assert_eq!(sample(0, 30.0).1, Abs::pt(-48.0));
        assert_eq!(sample(1, 36.0).1, Abs::pt(55.0));
        assert_eq!(sample(2, 64.0).1, Abs::zero());
    }

    #[test]
    fn parses_valid_exclusion_and_pad_metadata() {
        let spec = ExclusionSpec::parse("dc-float-excl:L:10.5:120.25:150.0:125.0").unwrap();
        assert_eq!(spec.side, ExclusionSide::Left);
        assert_eq!(spec.y_start, Abs::pt(10.5));
        assert_eq!(spec.y_end, Abs::pt(120.25));
        assert_eq!(spec.inset, Abs::pt(150.0));
        assert_eq!(spec.need, Abs::pt(125.0));

        let right = ExclusionSpec::parse("dc-float-excl:R:-5.0:80.0:90.0:0").unwrap();
        assert_eq!(right.side, ExclusionSide::Right);
        assert_eq!(right.y_start, Abs::pt(-5.0));

        assert!(ExclusionSpec::parse("dc-float-excl:X:0:50:100:0").is_none());
        assert!(ExclusionSpec::parse("dc-float-excl:L:50:50:100:0").is_none());
        assert!(ExclusionSpec::parse("dc-float-excl:L:0:50:0:0").is_none());

        assert_eq!(
            parse_par_pad("dc-par-pad:18.0:6.5"),
            Some(ParPad {
                left: Abs::pt(18.0),
                right: Abs::pt(6.5),
                top: Abs::zero(),
                pad_depth: 1,
            })
        );
        assert_eq!(
            parse_par_pad("dc-par-pad:18.0:0.0:4.0:2"),
            Some(ParPad {
                left: Abs::pt(18.0),
                right: Abs::zero(),
                top: Abs::pt(4.0),
                pad_depth: 2,
            })
        );
        assert!(parse_par_pad("dc-par-pad:-1.0:0.0").is_none());
    }

    #[test]
    fn computes_line_insets_across_delayed_start_and_exit() {
        let _g = enter(vec![ActiveExclusion {
            side: ExclusionSide::Left,
            y_start: Abs::pt(15.0),
            y_end: Abs::pt(42.0),
            inset: Abs::pt(120.0),
        }]);
        let _pg = begin_par(Abs::pt(2.0), Abs::pt(12.0), Some((Abs::pt(20.0), Abs::zero())));

        // Line 0: [0..12] -> above exclusion [15..42]
        assert_eq!(
            insets_for_line(0, Abs::pt(0.0), Abs::pt(12.0), Abs::pt(400.0)),
            (Abs::zero(), Abs::zero())
        );
        // Line 1: [14..26] -> overlaps exclusion, minus par_pad.left=20 => 100pt
        assert_eq!(
            insets_for_line(1, Abs::pt(14.0), Abs::pt(12.0), Abs::pt(400.0)),
            (Abs::pt(100.0), Abs::zero())
        );
        // Line 2: [28..40] -> overlaps exclusion => 100pt
        assert_eq!(
            insets_for_line(2, Abs::pt(28.0), Abs::pt(12.0), Abs::pt(400.0)),
            (Abs::pt(100.0), Abs::zero())
        );
        // Line 3: [42..54] -> below exclusion => 0pt
        assert_eq!(
            insets_for_line(3, Abs::pt(42.0), Abs::pt(12.0), Abs::pt(400.0)),
            (Abs::zero(), Abs::zero())
        );

        assert_eq!(take_commit_insets(), (Abs::zero(), Abs::zero()));
        assert_eq!(take_commit_insets(), (Abs::pt(100.0), Abs::zero()));
        assert_eq!(take_commit_insets(), (Abs::pt(100.0), Abs::zero()));
        assert_eq!(take_commit_insets(), (Abs::zero(), Abs::zero()));
    }

    #[test]
    fn pause_hides_outer_exclusions_for_nested_content() {
        let _g = enter(vec![ActiveExclusion {
            side: ExclusionSide::Right,
            y_start: Abs::zero(),
            y_end: Abs::pt(100.0),
            inset: Abs::pt(80.0),
        }]);
        assert!(is_active());
        {
            let _p = pause();
            assert!(!is_active());
            assert_eq!(
                insets_for_line(0, Abs::zero(), Abs::pt(12.0), Abs::pt(300.0)),
                (Abs::zero(), Abs::zero())
            );
        }
        assert!(is_active());
    }

    #[test]
    fn top_bottom_exclusion_parses_and_merges_overlapping_bands() {
        let spec = ExclusionSpec::parse("dc-float-excl:TB:40.0:200.0:0.0:190.0").unwrap();
        assert_eq!(spec.side, ExclusionSide::TopBottom);
        assert_eq!(spec.y_start, Abs::pt(40.0));
        assert_eq!(spec.y_end, Abs::pt(200.0));
        assert_eq!(spec.inset, Abs::zero());
        assert_eq!(spec.need, Abs::pt(190.0));

        let zones = vec![
            ActiveExclusion {
                side: ExclusionSide::TopBottom,
                y_start: Abs::pt(40.0),
                y_end: Abs::pt(160.0),
                inset: Abs::zero(),
            },
            ActiveExclusion {
                side: ExclusionSide::TopBottom,
                y_start: Abs::pt(48.0),
                y_end: Abs::pt(185.0),
                inset: Abs::zero(),
            },
        ];
        // Line above the band does not jump.
        assert_eq!(compute_top_bottom_gap(&zones, Abs::pt(10.0), Abs::pt(14.0)), Abs::zero());
        // Line overlapping the first band jumps past both overlapping bands.
        assert_eq!(compute_top_bottom_gap(&zones, Abs::pt(35.0), Abs::pt(14.0)), Abs::pt(150.0));
        // Line below both bands does not jump.
        assert_eq!(compute_top_bottom_gap(&zones, Abs::pt(185.0), Abs::pt(14.0)), Abs::zero());
    }

    #[test]
    fn auto_table_exclusion_parses_side_wrap_and_spacer_barrier() {
        let left = AutoTableExclusion::parse("dc-tbl-excl:L:50.400:260.500:0.000:0").unwrap();
        assert_eq!(left.mode, AutoTableExclusionMode::Side(ExclusionSide::Left));
        assert_eq!(left.side(), Some(ExclusionSide::Left));
        assert_eq!(left.y_start, Abs::pt(50.4));
        assert_eq!(left.inset, Abs::pt(260.5));
        assert_eq!(left.bot_pad, Abs::zero());

        let right = AutoTableExclusion::parse("dc-tbl-excl:R:12.0:180.0:6.0:0").unwrap();
        assert_eq!(right.mode, AutoTableExclusionMode::Side(ExclusionSide::Right));
        assert_eq!(right.side(), Some(ExclusionSide::Right));
        assert_eq!(right.bot_pad, Abs::pt(6.0));

        let spacer = AutoTableExclusion::parse("dc-tbl-excl:S:9.550:0.000:0.000:6").unwrap();
        assert_eq!(spacer.mode, AutoTableExclusionMode::SpacerBarrier { skip_blocks: 6 });
        assert_eq!(spacer.side(), None);
        assert_eq!(spacer.y_start, Abs::pt(9.55));

        assert!(AutoTableExclusion::parse("dc-tbl-excl:L:0.0:0.0:0.0:0").is_none());
        assert!(AutoTableExclusion::parse("dc-tbl-excl:X:0.0:10.0:0.0:0").is_none());
        assert!(AutoTableExclusion::parse("dc-tbl-excl:S:0.0:0.0:-1.0:2").is_none());
    }
}
