//! Vector math snippet bank for the direct native Word layout pipeline.
//!
//! All `<m:oMath>` / `<m:oMathPara>` nodes are laid out natively via
//! OpenType MATH metrics and `rustybuzz` (`math_layout.rs`).

use std::collections::HashMap;
use std::marker::PhantomData;
use std::ops::Range;

use krilla::text::Font as KrillaFont;

use super::font_pool::FontPool;
use super::ir::{MathFallbackIR, RgbColor};
use super::linebreak::{MathMeasurer, MeasuredMathBox};
use super::math_layout::{MathIR, layout_math_ir};

#[derive(Clone, Debug)]
pub struct MathGlyph {
    pub glyph_id: u32,
    pub text_range: Range<usize>,
    pub x_advance_em: f32,
    pub x_offset_em: f32,
    pub y_offset_em: f32,
}

#[derive(Clone, Debug)]
pub enum MathCurveOp {
    Move(f32, f32),
    Line(f32, f32),
    Cubic(f32, f32, f32, f32, f32, f32),
    Close,
}

#[derive(Clone)]
pub enum MathVectorPrim {
    GlyphRun {
        x: f32,
        y: f32,
        font: KrillaFont,
        size_pt: f32,
        color: RgbColor,
        text: String,
        glyphs: Vec<MathGlyph>,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        width_pt: f32,
        color: RgbColor,
    },
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        fill: Option<RgbColor>,
        stroke: Option<(f32, RgbColor)>,
    },
    Curve {
        ops: Vec<MathCurveOp>,
        fill: Option<RgbColor>,
        stroke: Option<(f32, RgbColor)>,
    },
}

#[derive(Clone)]
pub struct CompiledMathSnippet {
    pub width_pt: f64,
    pub height_pt: f64,
    pub baseline_pt: f64,
    pub display: bool,
    pub prims: Vec<MathVectorPrim>,
}

pub struct MathFallbackBank<'a> {
    snippets: Vec<CompiledMathSnippet>,
    native_dedup: HashMap<u64, usize>,
    native_count: usize,
    _marker: PhantomData<&'a ()>,
}

impl<'a> MathFallbackBank<'a> {
    /// Creates a purely native OpenType MATH snippet bank.
    pub fn new_native(compat_mode: i64) -> Self {
        let _ = compat_mode;
        Self {
            snippets: Vec::new(),
            native_dedup: HashMap::new(),
            native_count: 0,
            _marker: PhantomData,
        }
    }

    pub fn get(&self, id: usize) -> Option<&CompiledMathSnippet> {
        self.snippets.get(id)
    }

    pub fn native_math_count(&self) -> usize {
        self.native_count
    }

    pub fn used_fallback_count(&self) -> usize {
        0
    }
}

impl MathMeasurer for MathFallbackBank<'_> {
    fn measure_native_math(&mut self, math: &MathIR, pool: &mut FontPool) -> Option<MeasuredMathBox> {
        let key = math.cache_key();
        if let Some(&id) = self.native_dedup.get(&key) {
            let s = &self.snippets[id];
            return Some(MeasuredMathBox {
                math_id: id,
                width_pt: s.width_pt,
                height_pt: s.height_pt,
                baseline_pt: s.baseline_pt,
                display: s.display,
                has_revision: math.has_revision,
            });
        }
        let snippet = layout_math_ir(math, pool)?;
        let out = MeasuredMathBox {
            math_id: self.snippets.len(),
            width_pt: snippet.width_pt,
            height_pt: snippet.height_pt,
            baseline_pt: snippet.baseline_pt,
            display: snippet.display,
            has_revision: math.has_revision,
        };
        self.native_dedup.insert(key, out.math_id);
        self.snippets.push(snippet);
        self.native_count += 1;
        Some(out)
    }

    fn measure_math(&mut self, math: &MathFallbackIR) -> Option<MeasuredMathBox> {
        let _ = math;
        None
    }
}
