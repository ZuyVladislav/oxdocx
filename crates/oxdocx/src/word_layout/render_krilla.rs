//! Direct PDF / PDF/A-2b serializer powered directly by `vendor/krilla` (zero `typst-pdf` dependency).

use std::sync::{Arc, OnceLock};

use krilla::Data;
use krilla::Document as KrillaDocument;
use krilla::SerializeSettings;
use krilla::color::rgb;
use krilla::configure::{Archival, ConfigurationBuilder};
use krilla::destination::XyzDestination;
use krilla::geom::{PathBuilder, Point, Rect, Size, Transform};
use krilla::image::Image as KrillaImage;
use krilla::metadata::{DateTime as KrillaDateTime, Metadata};
use krilla::num::NormalizedF32;
use krilla::outline::{Outline, OutlineNode};
use krilla::page::PageSettings;
use krilla::paint::{Fill, FillRule, LineCap, LineJoin, Stroke, StrokeDash};
use krilla::surface::Surface;
use krilla::text::{GlyphId, KrillaGlyph};
use krilla_svg::{SurfaceExt, SvgSettings};

enum DecodedAsset {
    Raster(KrillaImage),
    Svg(Arc<usvg::Tree>),
}

static USVG_FONTDB: OnceLock<std::sync::RwLock<Option<Arc<usvg::fontdb::Database>>>> =
    OnceLock::new();

pub(crate) fn reset_usvg_fontdb() {
    if let Some(lock) = USVG_FONTDB.get() {
        if let Ok(mut g) = lock.write() {
            *g = None;
        }
    }
}

fn shared_usvg_fontdb() -> Arc<usvg::fontdb::Database> {
    let lock = USVG_FONTDB.get_or_init(|| std::sync::RwLock::new(None));
    if let Ok(g) = lock.read() {
        if let Some(db) = g.as_ref() {
            return Arc::clone(db);
        }
    }
    let mut db = usvg::fontdb::Database::new();
    for buf in crate::metrics::memory_font_buffers() {
        db.load_font_data(buf.as_ref().clone());
    }
    #[cfg(not(target_arch = "wasm32"))]
    if db.is_empty() {
        for dir in crate::metrics::active_search_dirs() {
            if dir.is_dir() {
                db.load_fonts_dir(&dir);
            }
        }
        if db.is_empty() && !crate::metrics::is_pure_rust() {
            db.load_system_fonts();
        }
    }
    let arc = Arc::new(db);
    if let Ok(mut g) = lock.write() {
        *g = Some(Arc::clone(&arc));
    }
    arc
}

use crate::CompileOptions;

use super::font_pool::FontPool;
use super::ir::{DashKind, DocCoreMeta, ImageAsset, RgbColor, WordDocIR};
use super::math_fallback::{MathCurveOp, MathFallbackBank, MathVectorPrim};
use super::paginator::{DrawCmd, PaginatedDocument, PlacedOutlineEntry};

/// Renders a [`PaginatedDocument`] directly into PDF bytes via `vendor/krilla`.
pub fn render_paginated_to_pdf(
    ir: &WordDocIR,
    paginated: &PaginatedDocument,
    pool: &FontPool,
    math_bank: &MathFallbackBank<'_>,
    opts: &CompileOptions,
) -> Result<Vec<u8>, String> {
    let mut settings = SerializeSettings::default();
    settings.enable_tagging = false;
    settings.xmp_metadata = true;
    // Match Word's PDF exporter and Typst PDF output by tagging RGB colors with sRGB ICC
    // (`no_device_cs = true`) rather than uncalibrated `DeviceRGB`, preventing light-gray
    // rounding shifts during PDF rasterization.
    settings.no_device_cs = true;

    if opts.is_pdf_a() {
        let cfg = ConfigurationBuilder::new()
            .with_archival_validator(Archival::A2_B)
            .finish()
            .map_err(|e| format!("krilla_pdf_a2b_config:{e:?}"))?;
        settings.configuration = cfg;
    }

    let mut document = KrillaDocument::new_with(settings);
    document.set_metadata(build_krilla_metadata(&ir.metadata));

    if let Some(outline) = build_krilla_outline(&paginated.outlines) {
        document.set_outline(outline);
    }

    // Pre-convert document images (raster & vector SVG) into drawable assets once.
    let decoded_images: Vec<Option<DecodedAsset>> = ir
        .images
        .iter()
        .map(decode_asset)
        .collect();

    let mut valid_bar_xs: Vec<f64> = Vec::with_capacity(ir.sections.len() * 2);
    for s in &ir.sections {
        let ml = s.margins.left_pt;
        valid_bar_xs.push(ml - (ml * 0.5).clamp(8.0, 42.0) - 0.375);
        if ir.settings.mirror_margins {
            let mr = s.margins.right_pt;
            valid_bar_xs.push(mr - (mr * 0.5).clamp(8.0, 42.0) - 0.375);
            valid_bar_xs.push(s.page_width_pt - mr + (mr * 0.5).clamp(8.0, 42.0) - 0.375);
            if ir.margin_comments.enabled() {
                valid_bar_xs.push(s.page_width_pt - mr + 3.0 - 0.375);
            }
        }
    }

    for page_ir in &paginated.pages {
        let w = (page_ir.width_pt as f32).max(10.0);
        let h = (page_ir.height_pt as f32).max(10.0);
        let page_settings = PageSettings::from_wh(w, h)
            .ok_or_else(|| format!("invalid_page_dimensions:{w}x{h}"))?;
        let mut page = document.start_page_with(page_settings);
        let mut surface = page.surface();

        if let Some(tr) = page_ir.page_transform {
            surface.push_transform(&Transform::from_translate(
                tr.offset_x_pt as f32,
                tr.offset_y_pt as f32,
            ));
            surface.push_transform(&Transform::from_scale(
                tr.scale as f32,
                tr.scale as f32,
            ));
        }

        if let Some(paper_bg) = page_ir.paper_fill {
            draw_filled_rect(&mut surface, 0.0, 0.0, w, h, paper_bg);
        }

        for cmd in &page_ir.bg_ops {
            execute_draw_cmd(&mut surface, cmd, pool, &decoded_images, math_bank, &valid_bar_xs);
        }
        for cmd in &page_ir.ops {
            execute_draw_cmd(&mut surface, cmd, pool, &decoded_images, math_bank, &valid_bar_xs);
        }
        for cmd in &page_ir.fg_ops {
            execute_draw_cmd(&mut surface, cmd, pool, &decoded_images, math_bank, &valid_bar_xs);
        }

        if page_ir.page_transform.is_some() {
            surface.pop();
            surface.pop();
        }

        surface.finish();
        page.finish();
    }

    document
        .finish()
        .map_err(|e| format!("krilla_finish_failed:{e:?}"))
}

fn execute_draw_cmd(
    surface: &mut Surface<'_>,
    cmd: &DrawCmd,
    pool: &FontPool,
    images: &[Option<DecodedAsset>],
    math_bank: &MathFallbackBank<'_>,
    valid_bar_xs: &[f64],
) {
    match cmd {
        DrawCmd::FillRect { x, y, w, h, color } => {
            if *w > 0.05 && *h > 0.05 {
                let is_change_bar = *color == RgbColor::BLACK
                    && (*w - 0.75).abs() < 0.005
                    && *h > 3.0
                    && valid_bar_xs.iter().any(|&bx| (*x - bx).abs() < 2.0);
                let (rx, rw) = if is_change_bar {
                    (*x - 0.1875, 1.125)
                } else {
                    (*x, *w)
                };
                draw_filled_rect(surface, rx as f32, *y as f32, rw as f32, *h as f32, *color);
            }
        }
        DrawCmd::StrokeLine {
            x1,
            y1,
            x2,
            y2,
            stroke,
        } => {
            if stroke.width_pt <= 0.01 {
                return;
            }
            let mut pb = PathBuilder::new();
            pb.move_to(*x1 as f32, *y1 as f32);
            pb.line_to(*x2 as f32, *y2 as f32);
            let Some(path) = pb.finish() else {
                return;
            };
            let dash = match stroke.dash {
                DashKind::Solid => None,
                DashKind::Dashed => {
                    let w = (stroke.width_pt as f32).max(0.5);
                    Some(StrokeDash {
                        array: vec![w * 3.0, w * 2.0],
                        offset: 0.0,
                    })
                }
                DashKind::Dotted => {
                    let w = (stroke.width_pt as f32).max(0.5);
                    Some(StrokeDash {
                        array: vec![w, w * 1.5],
                        offset: 0.0,
                    })
                }
                DashKind::Custom {
                    on_milli_pt,
                    off_milli_pt,
                } => Some(StrokeDash {
                    array: vec![
                        (on_milli_pt as f32 / 1000.0).max(0.1),
                        (off_milli_pt as f32 / 1000.0).max(0.1),
                    ],
                    offset: 0.0,
                }),
            };
            surface.set_fill(None);
            surface.set_stroke(Some(Stroke {
                paint: rgb::Color::new(stroke.color.r, stroke.color.g, stroke.color.b).into(),
                width: stroke.width_pt as f32,
                miter_limit: 4.0,
                line_cap: LineCap::Butt,
                line_join: LineJoin::Miter,
                opacity: NormalizedF32::ONE,
                dash,
            }));
            surface.draw_path(&path);
            surface.set_stroke(None);
        }
        DrawCmd::TextSegment { x, baseline_y, seg } => {
            if seg.glyphs.is_empty() {
                return;
            }
            let loaded = pool.get(seg.face.font_id);
            let c = seg.style.color;
            let fill = Fill {
                paint: rgb::Color::new(c.r, c.g, c.b).into(),
                opacity: NormalizedF32::ONE,
                rule: FillRule::NonZero,
            };
            surface.set_fill(Some(fill));

            if seg.face.fake_bold {
                surface.set_stroke(Some(Stroke {
                    paint: rgb::Color::new(c.r, c.g, c.b).into(),
                    width: (seg.render_size_pt as f32 * 0.028).max(0.2),
                    miter_limit: 4.0,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    opacity: NormalizedF32::ONE,
                    dash: None,
                }));
            } else {
                surface.set_stroke(None);
            }

            let kglyphs: Vec<KrillaGlyph> = seg
                .glyphs
                .iter()
                .map(|g| {
                    KrillaGlyph::new(
                        GlyphId::new(g.glyph_id),
                        g.x_advance_em as f32,
                        g.x_offset_em as f32,
                        g.y_offset_em as f32,
                        0.0,
                        g.text_range.clone(),
                        None,
                    )
                })
                .collect();

            let px = *x as f32;
            let py = *baseline_y as f32;

            if seg.face.fake_italic {
                // Synthetic oblique shear anchored at `(px, py)`.
                let t1 = Transform::from_translate(px, py);
                let skew = Transform::from_skew(-0.22, 0.0);
                surface.push_transform(&t1);
                surface.push_transform(&skew);
                surface.draw_glyphs(
                    Point::from_xy(0.0, 0.0),
                    &kglyphs,
                    loaded.krilla_font.clone(),
                    &seg.text,
                    seg.render_size_pt as f32,
                    false,
                );
                surface.pop();
                surface.pop();
            } else {
                surface.draw_glyphs(
                    Point::from_xy(px, py),
                    &kglyphs,
                    loaded.krilla_font.clone(),
                    &seg.text,
                    seg.render_size_pt as f32,
                    false,
                );
            }
            surface.set_stroke(None);

            // ECMA-376 §17.3.2.12 (`<w:em w:val="dot|comma|circle|underDot"/>`): draw East Asian
            // emphasis marks centered above (or below for `underDot`) each non-whitespace cluster.
            if seg.style.emphasis_mark != super::ir::EmphasisMarkKind::None {
                let sz = seg.render_size_pt as f32;
                let mark_fill = Fill {
                    paint: rgb::Color::new(c.r, c.g, c.b).into(),
                    opacity: NormalizedF32::ONE,
                    rule: FillRule::NonZero,
                };
                let mark_stroke = Stroke {
                    paint: rgb::Color::new(c.r, c.g, c.b).into(),
                    width: (sz * 0.032).clamp(0.25, 1.2),
                    miter_limit: 4.0,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    opacity: NormalizedF32::ONE,
                    dash: None,
                };
                let mut pen_x = px;
                for g in &seg.glyphs {
                    let adv = (g.x_advance_em as f32) * sz;
                    let is_vis = seg
                        .text
                        .get(g.text_range.clone())
                        .is_some_and(|s| s.chars().any(|ch| !ch.is_whitespace()));
                    if is_vis && adv > 0.2 {
                        let cx = pen_x + adv * 0.5;
                        match seg.style.emphasis_mark {
                            super::ir::EmphasisMarkKind::Dot => {
                                let cy = py - sz * 0.96;
                                let r = (sz * 0.085).clamp(0.55, 2.2);
                                if let Some(path) = circle_path(cx, cy, r) {
                                    surface.set_fill(Some(mark_fill.clone()));
                                    surface.set_stroke(None);
                                    surface.draw_path(&path);
                                }
                            }
                            super::ir::EmphasisMarkKind::UnderDot => {
                                let cy = py + sz * 0.24;
                                let r = (sz * 0.085).clamp(0.55, 2.2);
                                if let Some(path) = circle_path(cx, cy, r) {
                                    surface.set_fill(Some(mark_fill.clone()));
                                    surface.set_stroke(None);
                                    surface.draw_path(&path);
                                }
                            }
                            super::ir::EmphasisMarkKind::Circle => {
                                let cy = py - sz * 0.96;
                                let r = (sz * 0.095).clamp(0.65, 2.4);
                                if let Some(path) = circle_path(cx, cy, r) {
                                    surface.set_fill(None);
                                    surface.set_stroke(Some(mark_stroke.clone()));
                                    surface.draw_path(&path);
                                }
                            }
                            super::ir::EmphasisMarkKind::Comma => {
                                let cy = py - sz * 0.96;
                                let rx = (sz * 0.075).clamp(0.5, 2.0);
                                let ry = (sz * 0.115).clamp(0.75, 2.8);
                                let mut pb = PathBuilder::new();
                                pb.move_to(cx - rx * 0.6, cy - ry);
                                pb.line_to(cx + rx, cy + ry * 0.7);
                                pb.line_to(cx - rx * 0.3, cy + ry);
                                pb.close();
                                if let Some(path) = pb.finish() {
                                    surface.set_fill(Some(mark_fill.clone()));
                                    surface.set_stroke(None);
                                    surface.draw_path(&path);
                                }
                            }
                            super::ir::EmphasisMarkKind::None => {}
                        }
                    }
                    pen_x += adv;
                }
                surface.set_stroke(None);
            }
        }
        DrawCmd::StretchedGlyph {
            x,
            baseline_y,
            font_id,
            glyph_id,
            render_size_pt,
            scale_x_per_unit,
            x_shift_pt,
            color,
        } => {
            let loaded = pool.get(*font_id);
            let Ok(face) = ttf_parser::Face::parse(&loaded.bytes, loaded.face_index) else {
                return;
            };
            let upem = f64::from(loaded.upem.max(1));
            struct StretchedOutline {
                pb: PathBuilder,
                ox: f64,
                oy: f64,
                sx: f64,
                sy: f64,
            }
            impl ttf_parser::OutlineBuilder for StretchedOutline {
                fn move_to(&mut self, x: f32, y: f32) {
                    self.pb.move_to(
                        (self.ox + f64::from(x) * self.sx) as f32,
                        (self.oy - f64::from(y) * self.sy) as f32,
                    );
                }
                fn line_to(&mut self, x: f32, y: f32) {
                    self.pb.line_to(
                        (self.ox + f64::from(x) * self.sx) as f32,
                        (self.oy - f64::from(y) * self.sy) as f32,
                    );
                }
                fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
                    self.pb.quad_to(
                        (self.ox + f64::from(x1) * self.sx) as f32,
                        (self.oy - f64::from(y1) * self.sy) as f32,
                        (self.ox + f64::from(x) * self.sx) as f32,
                        (self.oy - f64::from(y) * self.sy) as f32,
                    );
                }
                fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
                    self.pb.cubic_to(
                        (self.ox + f64::from(x1) * self.sx) as f32,
                        (self.oy - f64::from(y1) * self.sy) as f32,
                        (self.ox + f64::from(x2) * self.sx) as f32,
                        (self.oy - f64::from(y2) * self.sy) as f32,
                        (self.ox + f64::from(x) * self.sx) as f32,
                        (self.oy - f64::from(y) * self.sy) as f32,
                    );
                }
                fn close(&mut self) {
                    self.pb.close();
                }
            }
            let mut builder = StretchedOutline {
                pb: PathBuilder::new(),
                ox: *x + *x_shift_pt,
                oy: *baseline_y,
                sx: *scale_x_per_unit,
                sy: *render_size_pt / upem,
            };
            if face
                .outline_glyph(ttf_parser::GlyphId(*glyph_id), &mut builder)
                .is_some()
            {
                if let Some(path) = builder.pb.finish() {
                    surface.set_stroke(None);
                    surface.set_fill(Some(Fill {
                        paint: rgb::Color::new(color.r, color.g, color.b).into(),
                        opacity: NormalizedF32::ONE,
                        rule: FillRule::NonZero,
                    }));
                    surface.draw_path(&path);
                }
            }
        }
        DrawCmd::Image {
            x,
            y,
            w,
            h,
            image_id,
            crop,
            flip_h,
            flip_v,
            opacity,
        } => {
            let Some(Some(asset)) = images.get(*image_id) else {
                return;
            };
            if *w <= 0.05 || *h <= 0.05 || *opacity <= 0.001 {
                return;
            }
            let draw_asset = |surf: &mut Surface<'_>, sz: Size| match asset {
                DecodedAsset::Raster(kimg) => {
                    surf.draw_image(kimg.clone(), sz);
                }
                DecodedAsset::Svg(tree) => {
                    let _ = surf.draw_svg(tree, sz, SvgSettings::default());
                }
            };
            let use_opacity = *opacity < 0.999;
            if use_opacity {
                let op = NormalizedF32::new(opacity.clamp(0.0, 1.0)).unwrap_or(NormalizedF32::ONE);
                surface.push_opacity(op);
            }
            let use_flip = *flip_h || *flip_v;
            if use_flip {
                let cx = (*x + *w * 0.5) as f32;
                let cy = (*y + *h * 0.5) as f32;
                let sx = if *flip_h { -1.0f32 } else { 1.0f32 };
                let sy = if *flip_v { -1.0f32 } else { 1.0f32 };
                surface.push_transform(&Transform::from_translate(cx, cy));
                surface.push_transform(&Transform::from_scale(sx, sy));
                surface.push_transform(&Transform::from_translate(-cx, -cy));
            }
            if let Some(cr) = crop {
                let vis_x_frac = (1.0 - cr.left - cr.right).max(0.01);
                let vis_y_frac = (1.0 - cr.top - cr.bottom).max(0.01);
                let full_w = (*w / vis_x_frac) as f32;
                let full_h = (*h / vis_y_frac) as f32;
                let draw_x = (*x - (*w / vis_x_frac) * cr.left) as f32;
                let draw_y = (*y - (*h / vis_y_frac) * cr.top) as f32;

                if let Some(clip_rect) = Rect::from_xywh(*x as f32, *y as f32, *w as f32, *h as f32) {
                    let mut pb = PathBuilder::new();
                    pb.push_rect(clip_rect);
                    if let Some(clip_path) = pb.finish() {
                        if let Some(sz) = Size::from_wh(full_w, full_h) {
                            surface.push_clip_path(&clip_path, &FillRule::NonZero);
                            surface.push_transform(&Transform::from_translate(draw_x, draw_y));
                            draw_asset(surface, sz);
                            surface.pop();
                            surface.pop();
                        }
                    }
                }
            } else if let Some(sz) = Size::from_wh(*w as f32, *h as f32) {
                surface.push_transform(&Transform::from_translate(*x as f32, *y as f32));
                draw_asset(surface, sz);
                surface.pop();
            }
            if use_flip {
                surface.pop();
                surface.pop();
                surface.pop();
            }
            if use_opacity {
                surface.pop();
            }
        }
        DrawCmd::MathBox { x, y, math_id } => {
            if let Some(snippet) = math_bank.get(*math_id) {
                render_math_snippet(surface, *x as f32, *y as f32, &snippet.prims);
            }
        }
        DrawCmd::RotatedGroup {
            pivot_x,
            pivot_y,
            angle_deg,
            ops,
        } => {
            if ops.is_empty() {
                return;
            }
            surface.push_transform(&Transform::from_translate(*pivot_x as f32, *pivot_y as f32));
            surface.push_transform(&Transform::from_rotate(*angle_deg as f32));
            for inner in ops {
                execute_draw_cmd(surface, inner, pool, images, math_bank, valid_bar_xs);
            }
            surface.pop();
            surface.pop();
        }
        DrawCmd::RoundedRect {
            x,
            y,
            w,
            h,
            radius,
            fill,
            stroke,
        } => {
            if *w <= 0.05 || *h <= 0.05 {
                return;
            }
            let Some(path) =
                build_rounded_rect_path(*x as f32, *y as f32, *w as f32, *h as f32, *radius as f32)
            else {
                return;
            };
            surface.set_fill(fill.map(|c| Fill {
                paint: rgb::Color::new(c.r, c.g, c.b).into(),
                opacity: NormalizedF32::ONE,
                rule: FillRule::NonZero,
            }));
            surface.set_stroke(stroke.filter(|s| s.width_pt > 0.01).map(|s| Stroke {
                paint: rgb::Color::new(s.color.r, s.color.g, s.color.b).into(),
                width: s.width_pt as f32,
                miter_limit: 4.0,
                line_cap: LineCap::Butt,
                line_join: LineJoin::Round,
                opacity: NormalizedF32::ONE,
                dash: None,
            }));
            surface.draw_path(&path);
            surface.set_stroke(None);
        }
        DrawCmd::ClipRect {
            x,
            y,
            w,
            h,
            radius,
            ops,
        } => {
            if ops.is_empty() || *w <= 0.05 || *h <= 0.05 {
                return;
            }
            let Some(path) =
                build_rounded_rect_path(*x as f32, *y as f32, *w as f32, *h as f32, *radius as f32)
            else {
                return;
            };
            surface.push_clip_path(&path, &FillRule::NonZero);
            for inner in ops {
                execute_draw_cmd(surface, inner, pool, images, math_bank, valid_bar_xs);
            }
            surface.pop();
        }
        DrawCmd::ReviewAnchor { .. } => {}
    }
}

fn build_rounded_rect_path(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
) -> Option<krilla::geom::Path> {
    let r = radius.max(0.0).min(w * 0.5).min(h * 0.5);
    let mut pb = PathBuilder::new();
    if r <= 0.05 {
        let rect = Rect::from_xywh(x, y, w, h)?;
        pb.push_rect(rect);
        return pb.finish();
    }
    const KAPPA: f32 = 0.552_284_8;
    let c = r * KAPPA;
    let x1 = x + w;
    let y1 = y + h;
    pb.move_to(x + r, y);
    pb.line_to(x1 - r, y);
    pb.cubic_to(x1 - r + c, y, x1, y + r - c, x1, y + r);
    pb.line_to(x1, y1 - r);
    pb.cubic_to(x1, y1 - r + c, x1 - r + c, y1, x1 - r, y1);
    pb.line_to(x + r, y1);
    pb.cubic_to(x + r - c, y1, x, y1 - r + c, x, y1 - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - c, x + r - c, y, x + r, y);
    pb.close();
    pb.finish()
}

fn circle_path(cx: f32, cy: f32, r: f32) -> Option<krilla::geom::Path> {
    if r <= 0.05 {
        return None;
    }
    const KAPPA: f32 = 0.552_284_8;
    let c = r * KAPPA;
    let mut pb = PathBuilder::new();
    pb.move_to(cx, cy - r);
    pb.cubic_to(cx + c, cy - r, cx + r, cy - c, cx + r, cy);
    pb.cubic_to(cx + r, cy + c, cx + c, cy + r, cx, cy + r);
    pb.cubic_to(cx - c, cy + r, cx - r, cy + c, cx - r, cy);
    pb.cubic_to(cx - r, cy - c, cx - c, cy - r, cx, cy - r);
    pb.close();
    pb.finish()
}

fn render_math_snippet(surface: &mut Surface<'_>, ox: f32, oy: f32, prims: &[MathVectorPrim]) {
    for prim in prims {
        match prim {
            MathVectorPrim::GlyphRun {
                x,
                y,
                font,
                size_pt,
                color,
                text,
                glyphs,
            } => {
                if glyphs.is_empty() {
                    continue;
                }
                surface.set_stroke(None);
                surface.set_fill(Some(Fill {
                    paint: rgb::Color::new(color.r, color.g, color.b).into(),
                    opacity: NormalizedF32::ONE,
                    rule: FillRule::NonZero,
                }));
                let kg: Vec<KrillaGlyph> = glyphs
                    .iter()
                    .map(|g| {
                        KrillaGlyph::new(
                            GlyphId::new(g.glyph_id),
                            g.x_advance_em,
                            g.x_offset_em,
                            g.y_offset_em,
                            0.0,
                            g.text_range.clone(),
                            None,
                        )
                    })
                    .collect();
                surface.draw_glyphs(
                    Point::from_xy(ox + *x, oy + *y),
                    &kg,
                    font.clone(),
                    text,
                    *size_pt,
                    false,
                );
            }
            MathVectorPrim::Line {
                x1,
                y1,
                x2,
                y2,
                width_pt,
                color,
            } => {
                let mut pb = PathBuilder::new();
                pb.move_to(ox + *x1, oy + *y1);
                pb.line_to(ox + *x2, oy + *y2);
                if let Some(path) = pb.finish() {
                    surface.set_fill(None);
                    surface.set_stroke(Some(Stroke {
                        paint: rgb::Color::new(color.r, color.g, color.b).into(),
                        width: *width_pt,
                        miter_limit: 4.0,
                        line_cap: LineCap::Butt,
                        line_join: LineJoin::Miter,
                        opacity: NormalizedF32::ONE,
                        dash: None,
                    }));
                    surface.draw_path(&path);
                    surface.set_stroke(None);
                }
            }
            MathVectorPrim::Rect {
                x,
                y,
                w,
                h,
                fill,
                stroke,
            } => {
                let Some(rect) = Rect::from_xywh(ox + *x, oy + *y, *w, *h) else {
                    continue;
                };
                let mut pb = PathBuilder::new();
                pb.push_rect(rect);
                let Some(path) = pb.finish() else {
                    continue;
                };
                surface.set_fill(fill.map(|c| Fill {
                    paint: rgb::Color::new(c.r, c.g, c.b).into(),
                    opacity: NormalizedF32::ONE,
                    rule: FillRule::NonZero,
                }));
                surface.set_stroke(stroke.map(|(sw, c)| Stroke {
                    paint: rgb::Color::new(c.r, c.g, c.b).into(),
                    width: sw,
                    miter_limit: 4.0,
                    line_cap: LineCap::Butt,
                    line_join: LineJoin::Miter,
                    opacity: NormalizedF32::ONE,
                    dash: None,
                }));
                surface.draw_path(&path);
                surface.set_stroke(None);
            }
            MathVectorPrim::Curve { ops, fill, stroke } => {
                let mut pb = PathBuilder::new();
                for op in ops {
                    match *op {
                        MathCurveOp::Move(px, py) => pb.move_to(ox + px, oy + py),
                        MathCurveOp::Line(px, py) => pb.line_to(ox + px, oy + py),
                        MathCurveOp::Cubic(x1, y1, x2, y2, px, py) => {
                            pb.cubic_to(ox + x1, oy + y1, ox + x2, oy + y2, ox + px, oy + py);
                        }
                        MathCurveOp::Close => pb.close(),
                    }
                }
                if let Some(path) = pb.finish() {
                    surface.set_fill(fill.map(|c| Fill {
                        paint: rgb::Color::new(c.r, c.g, c.b).into(),
                        opacity: NormalizedF32::ONE,
                        rule: FillRule::NonZero,
                    }));
                    surface.set_stroke(stroke.map(|(sw, c)| Stroke {
                        paint: rgb::Color::new(c.r, c.g, c.b).into(),
                        width: sw,
                        miter_limit: 4.0,
                        line_cap: LineCap::Round,
                        line_join: LineJoin::Round,
                        opacity: NormalizedF32::ONE,
                        dash: None,
                    }));
                    surface.draw_path(&path);
                    surface.set_stroke(None);
                }
            }
        }
    }
}

fn draw_filled_rect(surface: &mut Surface<'_>, x: f32, y: f32, w: f32, h: f32, color: RgbColor) {
    let Some(rect) = Rect::from_xywh(x, y, w, h) else {
        return;
    };
    let mut pb = PathBuilder::new();
    pb.push_rect(rect);
    let Some(path) = pb.finish() else {
        return;
    };
    surface.set_stroke(None);
    surface.set_fill(Some(Fill {
        paint: rgb::Color::new(color.r, color.g, color.b).into(),
        opacity: NormalizedF32::ONE,
        rule: FillRule::NonZero,
    }));
    surface.draw_path(&path);
}

fn decode_asset(asset: &ImageAsset) -> Option<DecodedAsset> {
    let raw = &asset.bytes;
    if raw.len() < 8 {
        return None;
    }
    let trimmed = raw
        .iter()
        .position(|&b| !b.is_ascii_whitespace())
        .map(|i| &raw[i..])
        .unwrap_or(raw);
    let looks_svg = asset.mime_ext.eq_ignore_ascii_case("svg")
        || trimmed.starts_with(b"<svg")
        || (trimmed.starts_with(b"<?xml") && raw.windows(4).any(|w| w == b"<svg"));
    if looks_svg {
        let mut opts = usvg::Options::default();
        opts.fontdb = shared_usvg_fontdb();
        if let Ok(tree) = usvg::Tree::from_data(raw, &opts) {
            return Some(DecodedAsset::Svg(Arc::new(tree)));
        }
        return None;
    }

    let data_arc = Arc::new(raw.clone());
    let make_data = || -> Data { Data::from(Arc::clone(&data_arc)) };

    if raw.starts_with(b"\x89PNG\r\n\x1a\n") {
        if let Ok(img) = KrillaImage::from_png(make_data(), true) {
            return Some(DecodedAsset::Raster(img));
        }
    } else if raw.starts_with(&[0xFF, 0xD8, 0xFF]) {
        // 4-channel CMYK/YCCK JPEGs need explicit RGB conversion via `image` crate so PDF
        // viewers do not render inverted or corrupted colors from raw JPEG passthrough.
        if !jpeg_is_four_channel(raw) {
            if let Ok(img) = KrillaImage::from_jpeg(make_data(), true) {
                return Some(DecodedAsset::Raster(img));
            }
        }
    } else if raw.starts_with(b"GIF87a") || raw.starts_with(b"GIF89a") {
        if let Ok(img) = KrillaImage::from_gif(make_data(), true) {
            return Some(DecodedAsset::Raster(img));
        }
    } else if raw.len() >= 12 && &raw[0..4] == b"RIFF" && &raw[8..12] == b"WEBP" {
        if let Ok(img) = KrillaImage::from_webp(make_data(), true) {
            return Some(DecodedAsset::Raster(img));
        }
    }

    // Fallback via `image` crate for BMP / TIFF / non-standard raster streams.
    if let Ok(decoded) = image::load_from_memory(raw) {
        let rgba = decoded.to_rgba8();
        let (w, h) = rgba.dimensions();
        if w > 0 && h > 0 {
            return Some(DecodedAsset::Raster(KrillaImage::from_rgba8(
                rgba.into_raw(),
                w,
                h,
            )));
        }
    }

    // Final fallback via WIC / palette-TIFF decoder for exotic raster formats.
    if let Some(png) = crate::wmf::decode_raster_via_wic_png(raw, 4096) {
        if let Ok(img) = KrillaImage::from_png(Data::from(Arc::new(png)), true) {
            return Some(DecodedAsset::Raster(img));
        }
    }
    None
}

fn jpeg_is_four_channel(raw: &[u8]) -> bool {
    if raw.len() < 4 || raw[0] != 0xFF || raw[1] != 0xD8 {
        return false;
    }
    let mut i = 2usize;
    while i + 1 < raw.len() {
        while i < raw.len() && raw[i] != 0xFF {
            i += 1;
        }
        while i < raw.len() && raw[i] == 0xFF {
            i += 1;
        }
        if i >= raw.len() {
            break;
        }
        let marker = raw[i];
        i += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if i + 2 > raw.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([raw[i], raw[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > raw.len() {
            break;
        }
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) && seg_len >= 8
        {
            return raw[i + 7] == 4;
        }
        i += seg_len;
    }
    false
}

fn build_krilla_metadata(core: &DocCoreMeta) -> Metadata {
    let creator_str = format!("OxDocx {}", env!("CARGO_PKG_VERSION"));
    let mut meta = Metadata::new()
        .creator(creator_str.clone())
        .producer(creator_str);

    if let Some(ref title) = core.title {
        meta = meta.title(title.clone());
    }
    if let Some(ref subj) = core.subject {
        meta = meta.description(subj.clone());
    }
    if !core.authors.is_empty() {
        meta = meta.authors(core.authors.clone());
    }
    if !core.keywords.is_empty() {
        meta = meta.keywords(core.keywords.clone());
    }
    if let Some(ref lang) = core.language {
        meta = meta.language(lang.clone());
    }
    if let Some(ts) = core.timestamp {
        let off_h = (ts.offset_minutes / 60).clamp(-23, 23) as i8;
        let off_m = (ts.offset_minutes.unsigned_abs() % 60) as u8;
        let dt = KrillaDateTime::new(ts.year)
            .month(ts.month)
            .day(ts.day)
            .hour(ts.hour)
            .minute(ts.minute)
            .second(ts.second)
            .utc_offset_hour(off_h)
            .utc_offset_minute(off_m);
        meta = meta.creation_date(dt);
    }
    meta
}

struct TempOutlineNode {
    level: u8,
    title: String,
    dest: XyzDestination,
    children: Vec<TempOutlineNode>,
}

fn build_krilla_outline(entries: &[PlacedOutlineEntry]) -> Option<Outline> {
    if entries.is_empty() {
        return None;
    }
    let mut roots: Vec<TempOutlineNode> = Vec::new();
    for e in entries {
        let dest = XyzDestination::new(e.page_index, Point::from_xy(0.0, e.y_pt as f32));
        let mut target = &mut roots;
        while target.last().is_some_and(|last| last.level < e.level) {
            target = &mut target.last_mut().unwrap().children;
        }
        target.push(TempOutlineNode {
            level: e.level,
            title: e.title.clone(),
            dest,
            children: Vec::new(),
        });
    }

    fn to_krilla_node(node: TempOutlineNode, depth: usize) -> OutlineNode {
        let mut kn = OutlineNode::new(node.title, node.dest);
        if depth == 0 {
            kn = kn.with_open(true);
        }
        for ch in node.children {
            kn.push_child(to_krilla_node(ch, depth + 1));
        }
        kn
    }

    let mut outline = Outline::new();
    for r in roots {
        outline.push_child(to_krilla_node(r, 0));
    }
    Some(outline)
}
