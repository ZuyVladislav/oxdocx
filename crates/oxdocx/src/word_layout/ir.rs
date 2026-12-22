//! Clean typed Word Document Intermediate Representation (`WordDocIR`) for native
//! headless Word layout without intermediate `.typ` text generation.

use crate::embedded_fonts::EmbeddedFont;

/// RGB color in 8-bit sRGB space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl RgbColor {
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0 };
    pub const WHITE: Self = Self { r: 255, g: 255, b: 255 };

    pub fn parse_hex(raw: &str) -> Option<Self> {
        let s = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
        if s.eq_ignore_ascii_case("auto") || s.eq_ignore_ascii_case("none") || s.is_empty() {
            return None;
        }
        if s.len() == 6 {
            let v = u32::from_str_radix(s, 16).ok()?;
            Some(Self {
                r: ((v >> 16) & 0xFF) as u8,
                g: ((v >> 8) & 0xFF) as u8,
                b: (v & 0xFF) as u8,
            })
        } else if s.len() == 3 {
            let mut chars = s.chars();
            let r = chars.next()?.to_digit(16)? as u8 * 17;
            let g = chars.next()?.to_digit(16)? as u8 * 17;
            let b = chars.next()?.to_digit(16)? as u8 * 17;
            Some(Self { r, g, b })
        } else {
            None
        }
    }

    pub fn parse_highlight_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "yellow" => Some(Self { r: 255, g: 255, b: 0 }),
            "green" => Some(Self { r: 0, g: 255, b: 0 }),
            "cyan" => Some(Self { r: 0, g: 255, b: 255 }),
            "magenta" => Some(Self { r: 255, g: 0, b: 255 }),
            "blue" => Some(Self { r: 0, g: 0, b: 255 }),
            "red" => Some(Self { r: 255, g: 0, b: 0 }),
            "darkblue" => Some(Self { r: 0, g: 0, b: 128 }),
            "darkcyan" => Some(Self { r: 0, g: 128, b: 128 }),
            "darkgreen" => Some(Self { r: 0, g: 128, b: 0 }),
            "darkmagenta" => Some(Self { r: 128, g: 0, b: 128 }),
            "darkred" => Some(Self { r: 128, g: 0, b: 0 }),
            "darkyellow" => Some(Self { r: 128, g: 128, b: 0 }),
            "darkgray" | "darkgrey" => Some(Self { r: 128, g: 128, b: 128 }),
            "lightgray" | "lightgrey" => Some(Self { r: 192, g: 192, b: 192 }),
            "black" => Some(Self::BLACK),
            "white" => Some(Self::WHITE),
            other => Self::parse_hex(other),
        }
    }
}

/// Core document metadata from `docProps/core.xml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocCoreMeta {
    pub title: Option<String>,
    pub subject: Option<String>,
    pub authors: Vec<String>,
    pub keywords: Vec<String>,
    pub language: Option<String>,
    pub timestamp: Option<DocTimestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocTimestamp {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub offset_minutes: i16,
}

/// Document-wide Word layout settings from `word/settings.xml`.
#[derive(Debug, Clone)]
pub struct WordLayoutSettings {
    pub compatibility_mode: i64,
    pub has_settings_xml: bool,
    pub auto_hyphenation: bool,
    pub hyphenation_zone_pt: f64,
    pub default_tab_stop_pt: f64,
    pub skip_hanging_numbering_tab: bool,
    pub no_tab_hang_ind: bool,
    pub dont_use_html_autospacing: bool,
    pub even_and_odd_headers: bool,
    pub mirror_margins: bool,
    pub no_column_balance: bool,
    pub footnote_columns: Option<usize>,
    pub footnote_layout_like_ww8: bool,
    pub use_fe_layout: bool,
    pub adjust_line_height_in_table: bool,
    pub do_not_flip_mirror_indents: bool,
    pub compress_cjk_punctuation: bool,
    pub compress_cjk_kana: bool,
    pub no_punctuation_kerning: bool,
    pub theme_east_asia_is_ja: bool,
    pub borders_do_not_surround_header: bool,
    pub borders_do_not_surround_footer: bool,
    pub suppress_top_spacing: bool,
    pub suppress_bottom_spacing: bool,
}

impl Default for WordLayoutSettings {
    fn default() -> Self {
        Self {
            compatibility_mode: 15,
            has_settings_xml: true,
            auto_hyphenation: false,
            hyphenation_zone_pt: 18.0,
            default_tab_stop_pt: 35.4,
            skip_hanging_numbering_tab: false,
            no_tab_hang_ind: false,
            dont_use_html_autospacing: false,
            even_and_odd_headers: false,
            mirror_margins: false,
            no_column_balance: false,
            footnote_columns: None,
            footnote_layout_like_ww8: false,
            use_fe_layout: false,
            adjust_line_height_in_table: false,
            do_not_flip_mirror_indents: false,
            compress_cjk_punctuation: false,
            compress_cjk_kana: false,
            no_punctuation_kerning: false,
            theme_east_asia_is_ja: false,
            borders_do_not_surround_header: false,
            borders_do_not_surround_footer: false,
            suppress_top_spacing: false,
            suppress_bottom_spacing: false,
        }
    }
}

/// Raster image asset stored once per document and referenced by index.
#[derive(Debug, Clone)]
pub struct ImageAsset {
    pub bytes: Vec<u8>,
    pub mime_ext: String,
}

/// Top-level typed intermediate representation of a DOCX document.
#[derive(Debug, Clone)]
pub struct WordDocIR {
    pub metadata: DocCoreMeta,
    pub settings: WordLayoutSettings,
    pub paper_fill: Option<RgbColor>,
    pub embedded_fonts: Vec<EmbeddedFont>,
    /// Captured thread-local document font context and alternates for the layout/render phase.
    pub(crate) doc_font_snapshot: crate::metrics::DocFontSnapshot,
    /// Font-table substitution metadata `(declared_lowercase, alt_name, family_kind)` from `word/fontTable.xml`.
    pub font_table_fallbacks: Vec<(String, Option<String>, Option<String>)>,
    pub images: Vec<ImageAsset>,
    pub footnotes: std::collections::HashMap<i64, Vec<BlockIR>>,
    /// Initial formatted footnote reference marks keyed by footnote ID.
    pub footnote_marks: std::collections::HashMap<i64, String>,
    /// Measured height of the `<w:footnote w:type="separator"/>` paragraph plus clearance.
    pub footnote_sep_height_pt: f64,
    /// Vertical offset of the horizontal separator rule within `footnote_sep_height_pt`.
    pub footnote_sep_rule_offset_pt: f64,
    /// True when the footnote separator paragraph is RTL (`<w:bidi/>`), right-aligning the rule.
    pub footnote_sep_bidi: bool,
    /// Explicit left indent of the footnote separator paragraph in points.
    pub footnote_sep_indent_pt: f64,
    /// Reserved height at the bottom of the footnote area for an empty `<w:footnote w:type="continuationNotice"/>`
    /// paragraph in `compatibilityMode <= 14` with Bidi/FE layout.
    pub footnote_cont_notice_reserve_pt: f64,
    /// Continuation separator `(half_slot_pt, is_bidi)` emitted at the top of continuation pages
    /// when endnotes flow across multiple pages.
    pub endnote_cont_sep_pt: Option<(f64, bool)>,
    /// Prepared margin review comments / formatting cards from `crate::revisions::prepare_parts`.
    pub(crate) margin_comments: crate::revisions::MarginComments,
    /// Document default body font (used for comment body text inside margin balloons).
    pub default_body_font: String,
    pub sections: Vec<SectionIR>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionBreakKind {
    NextPage,
    Continuous,
    EvenPage,
    OddPage,
    NextColumn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SectionVAlign {
    #[default]
    Top,
    Center,
    Bottom,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageMargins {
    pub top_pt: f64,
    pub bottom_pt: f64,
    pub left_pt: f64,
    pub right_pt: f64,
    pub gutter_pt: f64,
    pub header_dist_pt: f64,
    pub footer_dist_pt: f64,
    pub fixed_top: bool,
    pub fixed_bottom: bool,
}

impl Default for PageMargins {
    fn default() -> Self {
        Self {
            top_pt: 72.0,
            bottom_pt: 72.0,
            left_pt: 72.0,
            right_pt: 72.0,
            gutter_pt: 0.0,
            header_dist_pt: 35.4,
            footer_dist_pt: 35.4,
            fixed_top: false,
            fixed_bottom: false,
        }
    }
}

/// Header/footer stories attached to a section.
#[derive(Debug, Clone, Default)]
pub struct HeaderFooterSet {
    pub default_header: Option<StoryIR>,
    pub first_header: Option<StoryIR>,
    pub even_header: Option<StoryIR>,
    pub default_footer: Option<StoryIR>,
    pub first_footer: Option<StoryIR>,
    pub even_footer: Option<StoryIR>,
}

/// A linear sequence of blocks (used for section body, headers/footers, and table cells).
#[derive(Debug, Clone, Default)]
pub struct StoryIR {
    pub blocks: Vec<BlockIR>,
    /// Bottom exclusion height in points imposed by page-anchored wrapping `<w:framePr>` blocks
    /// (such as ESKD title-block stamp frames) overlapping the text column from below.
    pub bottom_frame_reserve_pt: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineNumberRestart {
    Page,
    Section,
    Continuous,
}

#[derive(Debug, Clone)]
pub struct LineNumberingIR {
    pub count_by: u32,
    pub start: u32,
    pub distance_pt: Option<f64>,
    pub restart: LineNumberRestart,
    pub style: ResolvedRunStyle,
}

#[derive(Debug, Clone)]
pub struct SectionIR {
    pub page_width_pt: f64,
    pub page_height_pt: f64,
    pub margins: PageMargins,
    pub break_kind: SectionBreakKind,
    pub v_align: SectionVAlign,
    pub title_pg: bool,
    /// True when this section defines its own first-page header/footer stories distinct from the previous section.
    pub defines_own_first_hf: bool,
    pub footnote_restart_each_page: bool,
    pub footnote_num_fmt: String,
    pub footnote_num_start: usize,
    pub page_num_start: Option<i64>,
    pub page_num_format: String,
    pub cols_num: usize,
    pub cols_space_pt: f64,
    pub cols_sep: bool,
    pub cols_equal_width: bool,
    pub col_widths_pt: Vec<(f64, f64)>,
    pub doc_grid_line_pitch_pt: Option<f64>,
    pub doc_grid_char_delta_pt: Option<f64>,
    pub text_direction: CellTextDirection,
    pub line_numbering: Option<LineNumberingIR>,
    pub page_borders: Option<PageBordersIR>,
    pub headers_footers: HeaderFooterSet,
    /// Trailing `space_after_pt` carried by a bare omitted `<w:p><w:pPr><w:sectPr/></w:pPr></w:p>` carrier.
    pub trailing_carrier_after_pt: f64,
    /// True when this section was terminated by an omitted empty `<w:p><w:pPr><w:sectPr/></w:pPr></w:p>` carrier.
    pub ended_with_empty_sect_carrier: bool,
    /// Optional list `numId` carried by an omitted trailing `<w:p><w:pPr><w:sectPr/></w:pPr></w:p>` carrier.
    pub trailing_carrier_num_id: Option<i64>,
    pub blocks: Vec<BlockIR>,
}

#[derive(Debug, Clone)]
pub enum BlockIR {
    Paragraph(ParagraphIR),
    Table(TableIR),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParaAlign {
    Left,
    Center,
    Right,
    Justify,
    Distribute,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LineSpacingRule {
    /// Multiplier of Word single-line height (`1.0` = 240/240).
    Auto(f64),
    /// Exact line height in points.
    Exact(f64),
    /// Minimum line height in points.
    AtLeast(f64),
}

impl Default for LineSpacingRule {
    fn default() -> Self {
        Self::Auto(1.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DashKind {
    Solid,
    Dashed,
    Dotted,
    /// Explicit dash pattern in thousandths of a point `(on, off)` (e.g. review connector dots).
    Custom { on_milli_pt: u32, off_milli_pt: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BorderStroke {
    pub width_pt: f64,
    pub color: RgbColor,
    pub dash: DashKind,
    pub space_pt: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageBorderDisplay {
    All,
    FirstPage,
    NotFirstPage,
}

#[derive(Debug, Clone)]
pub struct PageBorderEdgeIR {
    pub color: RgbColor,
    pub dash: DashKind,
    pub space_pt: f64,
    /// `(offset_pt, band_width_pt)` strips for single/double/triple/thickThin/thinThick borders.
    pub bands: Vec<(f64, f64)>,
}

impl PageBorderEdgeIR {
    pub fn total_thickness_pt(&self) -> f64 {
        self.bands
            .last()
            .map_or(0.0, |(offset, width)| offset + width)
    }
}

#[derive(Debug, Clone)]
pub struct PageBordersIR {
    /// `[top, left, bottom, right]`
    pub edges: [Option<PageBorderEdgeIR>; 4],
    pub display: PageBorderDisplay,
    pub offset_from_page: bool,
    pub behind_doc: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BoxBorders {
    pub top: Option<BorderStroke>,
    pub bottom: Option<BorderStroke>,
    pub left: Option<BorderStroke>,
    pub right: Option<BorderStroke>,
    pub between: Option<BorderStroke>,
    pub bar: Option<BorderStroke>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabAlignKind {
    Left,
    Center,
    Right,
    Decimal,
    Clear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabLeaderKind {
    None,
    Dot,
    Hyphen,
    Underscore,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TabStopIR {
    pub pos_pt: f64,
    pub align: TabAlignKind,
    pub leader: TabLeaderKind,
    /// True when this tab stop originated from `<w:tab w:val="num"/>` in list numbering.
    pub is_num_tab: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerSuffixKind {
    Tab,
    Space,
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerAlignKind {
    Start,
    Center,
    End,
}

#[derive(Debug, Clone)]
pub struct ListMarkerIR {
    pub text: String,
    pub style: ResolvedRunStyle,
    pub suffix: MarkerSuffixKind,
    pub align: MarkerAlignKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DropCapKind {
    #[default]
    None,
    Drop,
    Margin,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FramePrIR {
    pub width_pt: Option<f64>,
    pub height_pt: Option<f64>,
    pub x_pt: Option<f64>,
    pub y_pt: Option<f64>,
    pub x_align: Option<ParaAlign>,
    pub y_align: Option<CellVAlign>,
    pub h_anchor: AnchorRelH,
    pub v_anchor: AnchorRelV,
    pub drop_cap: DropCapKind,
    pub drop_cap_lines: u32,
    pub h_space_pt: f64,
    pub v_space_pt: f64,
    pub wrap_none: bool,
}

#[derive(Debug, Clone)]
pub struct ParagraphIR {
    pub style_id: Option<String>,
    pub align: ParaAlign,
    /// Arabic kashida justification level (`0` = none, `1` = lowKashida, `2` = mediumKashida, `3` = highKashida).
    pub kashida_level: u8,
    pub bidi: bool,
    pub ind_left_pt: f64,
    pub ind_right_pt: f64,
    /// Positive for first-line indent, negative for hanging indent.
    pub ind_first_line_pt: f64,
    pub mirror_indents: bool,
    pub space_before_pt: f64,
    pub space_after_pt: f64,
    pub before_auto: bool,
    pub after_auto: bool,
    pub contextual_spacing: bool,
    /// True when `<w:contextualSpacing/>` is explicitly set in the paragraph's own `<w:pPr>`.
    pub direct_contextual_spacing: bool,
    pub line_spacing: LineSpacingRule,
    pub keep_next: bool,
    pub keep_lines: bool,
    pub page_break_before: bool,
    pub widow_control: bool,
    pub suppress_hyphens: bool,
    pub suppress_line_numbers: bool,
    pub word_wrap: bool,
    pub overflow_punct: bool,
    pub kinsoku: bool,
    pub top_line_punct: bool,
    pub thai_distribute: bool,
    pub snap_to_grid: bool,
    pub adjust_right_ind: bool,
    pub auto_space_de: bool,
    pub auto_space_dn: bool,
    /// Active section `<w:docGrid w:linePitch="..."/>` in points when snapping applies to this paragraph.
    pub doc_grid_line_pitch_pt: Option<f64>,
    /// Extra per-character delta in points from `<w:docGrid w:type="linesAndChars" w:charSpace="..."/>`.
    pub doc_grid_char_delta_pt: f64,
    /// Character grid cell pitch (`normal_font_size + char_delta`) when `<w:docGrid>` snaps characters.
    pub character_grid_pitch_pt: Option<f64>,
    pub in_table: bool,
    pub outline_level: Option<u8>,
    pub num_id: Option<i64>,
    pub bg_color: Option<RgbColor>,
    pub borders: BoxBorders,
    pub tabs: Vec<TabStopIR>,
    /// True when `<w:tab w:val="clear"/>` explicitly clears the implicit hanging tab stop at `ind_left_pt`.
    pub hanging_tab_cleared: bool,
    pub list_marker: Option<ListMarkerIR>,
    pub frame_pr: Option<FramePrIR>,
    pub p_mark_style: ResolvedRunStyle,
    /// True when `<w:pPr><w:rPr><w:rFonts w:hint="eastAsia"/>` explicitly targets the East Asian slot.
    pub p_mark_hint_east_asia: bool,
    pub inlines: Vec<InlineIR>,
    pub anchored_images: Vec<AnchoredImageIR>,
    pub anchored_textboxes: Vec<AnchoredTextBoxIR>,
    /// Synthetic endnote separator line `(half_slot_pt, is_bidi)` prepended before a section's endnotes.
    pub endnote_separator: Option<(f64, bool)>,
    /// True when this paragraph belongs to the document's trailing endnotes story.
    pub is_endnote_body: bool,
    /// True when the paragraph mark is vanished (`<w:pPr><w:rPr><w:vanish/></w:rPr>`) and the
    /// paragraph has no visible inline or anchored content (ECMA-376 §17.3.2.41: 0pt height).
    pub is_vanished: bool,
    /// True when this empty paragraph qualifies as a collapsible compact body-tail paragraph
    /// immediately following a document-final table (ECMA-376 requires a trailing `<w:p/>`
    /// after `<w:tbl>`, which MS Word collapses instead of spilling onto a blank extra page).
    pub is_compact_table_tail_candidate: bool,
    /// True when the source `<w:p>` carries an explicit `<w:pPr>` element.
    pub has_explicit_ppr: bool,
    /// True when the paragraph carries a tracked-changes left margin bar (`dcr:changed="1"`).
    pub has_change_bar: bool,
    /// True when the revision affects paragraph properties/mark (`dcr:pchanged="1"`), so the
    /// change bar spans every line rather than only lines containing revised runs.
    pub has_para_level_change_bar: bool,
    /// True when direct `<w:pPr><w:spacing>` sets positive `after` or `line > 240`.
    pub has_direct_spacing_expansion: bool,
    /// True when the paragraph contains `<w:lastRenderedPageBreak/>`.
    pub has_last_rendered_page_break: bool,
    /// True when `<w:pPr><w:textAlignment w:val="baseline"/>` is active (direct or inherited).
    pub text_alignment_baseline: bool,
    /// True when `<w:pPr><w:textAlignment w:val="center"/>` is active (direct or inherited).
    pub text_alignment_center: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VertAlignKind {
    Baseline,
    Superscript,
    Subscript,
}

/// East Asian emphasis mark (`<w:em w:val="..."/>`, ECMA-376 §17.3.2.12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmphasisMarkKind {
    #[default]
    None,
    Dot,
    Comma,
    Circle,
    UnderDot,
}

/// Enclosing brackets for `<w:eastAsianLayout w:combine="1" w:combineBrackets="..."/>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CombineBracketsKind {
    #[default]
    None,
    Round,
    Square,
    Angle,
    Curly,
}

/// Pre-resolved run typography with precomputed Word vertical metrics.
#[derive(Debug, Clone)]
pub struct ResolvedRunStyle {
    /// Original requested family from OOXML (for Metric-Matched Shaping).
    pub requested_family: String,
    /// Canonical normalized family name in the active profile.
    pub resolved_family: String,
    /// Optional High-ANSI (`w:hAnsi` / `w:hAnsiTheme`) family when distinct from `w:ascii`
    /// (ECMA-376 §17.3.2.26).
    pub high_ansi_family: Option<String>,
    /// Optional East Asian / Complex Script override families.
    pub east_asia_family: Option<String>,
    pub size_pt: f64,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub double_underline: bool,
    pub strike: bool,
    pub double_strike: bool,
    pub caps: bool,
    pub small_caps: bool,
    pub vert_align: VertAlignKind,
    pub color: RgbColor,
    pub highlight: Option<RgbColor>,
    pub bg_color: Option<RgbColor>,
    pub tracking_pt: f64,
    /// Additional per-character tracking applied to full-width CJK glyphs in Japanese text
    /// where MS Word applies `<w:spacing>` symmetrically on both sides of the glyph (`2x`).
    pub cjk_extra_tracking_pt: f64,
    /// When true (e.g. inside ECMA-376 `<w:fitText>`), `<w:docGrid w:charSpace>` expansion
    /// must not be added on top of the run's explicit tracking/scaling.
    pub skip_doc_grid_char_delta: bool,
    pub position_pt: f64,
    pub text_scale_pct: u16,
    /// Minimum font size in points at which Word enables OpenType `kern` (`0.0` = disabled).
    pub kern_pt: f64,
    /// Optional Latin ligatures bitmask (`standard=1, contextual=2, historical=4, discretionary=8`).
    pub ligatures_mask: u8,
    pub rtl: bool,
    pub lang: Option<String>,
    pub east_asia_lang: Option<String>,
    pub bidi_lang: Option<String>,
    pub emphasis_mark: EmphasisMarkKind,
    pub east_asian_combine: bool,
    pub east_asian_combine_brackets: CombineBracketsKind,
    pub east_asian_vert: bool,
    pub east_asian_vert_compress: bool,
    pub link_url: Option<String>,
    /// True when this run carries a tracked-changes revision (`dcr:rchanged="1"`).
    pub has_revision: bool,
    /// Cached Word vertical ratios (in em units of the paragraph line box).
    pub win_ascent_ratio: f64,
    pub win_descent_ratio: f64,
    pub word_single_ratio: f64,
    pub ext_leading_ratio: f64,
    pub typo_ascent_ratio: f64,
    pub typo_descent_ratio: f64,
}

impl ResolvedRunStyle {
    /// Effective visual glyph size after applying superscript/subscript scaling.
    pub fn render_size_pt(&self) -> f64 {
        match self.vert_align {
            VertAlignKind::Baseline => self.size_pt,
            VertAlignKind::Superscript | VertAlignKind::Subscript => self.size_pt * 0.65,
        }
    }

    /// Vertical baseline shift in points (+up, -down).
    pub fn baseline_shift_pt(&self) -> f64 {
        let script_shift = match self.vert_align {
            VertAlignKind::Baseline => 0.0,
            VertAlignKind::Superscript => self.size_pt * 0.35,
            VertAlignKind::Subscript => -self.size_pt * 0.14,
        };
        self.position_pt + script_shift
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DynamicFieldKind {
    PageNumber,
    NumPages,
    SectionPages,
}

#[derive(Debug, Clone)]
pub struct TextRunIR {
    pub text: String,
    pub style: ResolvedRunStyle,
}

#[derive(Debug, Clone, Copy)]
pub struct ImageCropRect {
    /// Fractional crop from left, top, right, bottom in `[0.0, 1.0)`.
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

#[derive(Debug, Clone)]
pub struct InlineImageIR {
    pub image_id: usize,
    /// Visual bounding-box width in points (after `<a:xfrm rot="..."/>` if rotated).
    pub width_pt: f64,
    /// Visual bounding-box height in points (after `<a:xfrm rot="..."/>` if rotated).
    pub height_pt: f64,
    /// Pre-rotation image width in points (equals `width_pt` when `rotation_deg == 0`).
    pub orig_width_pt: f64,
    /// Pre-rotation image height in points (equals `height_pt` when `rotation_deg == 0`).
    pub orig_height_pt: f64,
    /// Clockwise rotation in degrees around the image center (`<a:xfrm rot="..."/>`).
    pub rotation_deg: f64,
    pub flip_h: bool,
    pub flip_v: bool,
    pub opacity: f32,
    pub crop: Option<ImageCropRect>,
    /// Vertical `<wp:effectExtent t="..." b="..."/>` padding in points (ECMA-376 §20.4.2.6).
    pub effect_top_pt: f64,
    pub effect_bottom_pt: f64,
    /// Run-level `<w:position w:val="..."/>` baseline shift in points (positive raises, negative
    /// lowers — standard for inline OLE Equation 3.0 objects aligned to the math axis).
    pub position_pt: f64,
    /// Optional host `<w:rPr>` vertical line metrics `(win_ascent_pt, win_descent_pt, single_pt)`
    /// so tiny inline graphics/icons respect the host run's minimum line-box height in MS Word.
    pub run_line_metrics: Option<(f64, f64, f64)>,
}

/// Inline composite drawing box (e.g. inline `<wpg:wgp>` group, inline `<wps:wsp>` textbox/shape,
/// or inline `<v:group>`) whose child images and textboxes are positioned relative to `(0, 0)`.
#[derive(Debug, Clone)]
pub struct InlineCompositeIR {
    pub width_pt: f64,
    pub height_pt: f64,
    pub images: Vec<AnchoredImageIR>,
    pub textboxes: Vec<AnchoredTextBoxIR>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorRelH {
    Page,
    Margin,
    LeftMargin,
    RightMargin,
    InsideMargin,
    OutsideMargin,
    Column,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorRelV {
    Page,
    Margin,
    TopMargin,
    BottomMargin,
    Paragraph,
    Line,
}

/// Horizontal text wrapping side policy for `wrapSquare`, `wrapTight`, and `wrapThrough`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrapSide {
    BothSides,
    Left,
    Right,
    Largest,
}

/// Text wrapping mode of a floating drawing, textbox, or floating table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrapMode {
    None,
    Square(WrapSide),
    Tight(WrapSide),
    Through(WrapSide),
    TopAndBottom,
}

#[derive(Debug, Clone)]
pub struct AnchoredImageIR {
    pub image_id: usize,
    pub width_pt: f64,
    pub height_pt: f64,
    pub offset_x_pt: f64,
    pub offset_y_pt: f64,
    pub h_align: Option<ParaAlign>,
    pub v_align: Option<CellVAlign>,
    pub rel_h: AnchorRelH,
    pub rel_v: AnchorRelV,
    pub behind_doc: bool,
    pub relative_height: u32,
    pub allow_overlap: bool,
    pub wrap_mode: WrapMode,
    pub dist_left_pt: f64,
    pub dist_right_pt: f64,
    pub dist_top_pt: f64,
    pub dist_bottom_pt: f64,
    /// Normalized `<wp:wrapPolygon>` vertices `(x / 21600, y / 21600)` for non-rectangular
    /// `WrapMode::Tight` / `WrapMode::Through` floats (empty for standard bounding-box wrapping).
    pub wrap_polygon: Vec<(f64, f64)>,
    pub crop: Option<ImageCropRect>,
    /// Clockwise rotation in degrees around the image center (`<a:xfrm rot="..."/>`).
    pub rotation_deg: f64,
    pub flip_h: bool,
    pub flip_v: bool,
    pub opacity: f32,
    /// Symmetric visual-only SVG padding (for stroke overhangs, arrowheads, and root rotation)
    /// applied solely at draw time without expanding logical anchor alignment or text-wrap bounds.
    pub svg_pad_x_pt: f64,
    pub svg_pad_y_pt: f64,
    /// True when this anchor follows an inline `<w:br w:type="page"/>` inside the same paragraph.
    pub after_page_break: bool,
    /// Index into `ParagraphIR::inlines` at the point where this anchor appeared in the run stream.
    pub anchor_inline_idx: usize,
}

#[derive(Debug, Clone)]
pub struct AnchoredTextBoxIR {
    pub width_pt: f64,
    pub height_pt: f64,
    pub offset_x_pt: f64,
    pub offset_y_pt: f64,
    pub h_align: Option<ParaAlign>,
    pub v_anchor_align: Option<CellVAlign>,
    pub rel_h: AnchorRelH,
    pub rel_v: AnchorRelV,
    pub behind_doc: bool,
    pub relative_height: u32,
    pub allow_overlap: bool,
    pub wrap_mode: WrapMode,
    pub dist_left_pt: f64,
    pub dist_right_pt: f64,
    pub dist_top_pt: f64,
    pub dist_bottom_pt: f64,
    /// Normalized `<wp:wrapPolygon>` vertices `(x / 21600, y / 21600)` for non-rectangular
    /// `WrapMode::Tight` / `WrapMode::Through` floats (empty for standard bounding-box wrapping).
    pub wrap_polygon: Vec<(f64, f64)>,
    pub inset_left_pt: f64,
    pub inset_right_pt: f64,
    pub inset_top_pt: f64,
    pub inset_bottom_pt: f64,
    pub v_align: CellVAlign,
    pub auto_fit_height: bool,
    pub clip_vert_overflow: bool,
    pub rotation_deg: f64,
    pub fill_color: Option<RgbColor>,
    pub border: Option<BorderStroke>,
    pub blocks: Vec<BlockIR>,
    /// True when this anchor follows an inline `<w:br w:type="page"/>` inside the same paragraph.
    pub after_page_break: bool,
    /// Index into `ParagraphIR::inlines` at the point where this anchor appeared in the run stream.
    pub anchor_inline_idx: usize,
}

/// Float-clearing mode for `<w:br w:type="textWrapping" w:clear="..."/>` (ECMA-376 §17.3.3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineBreakClear {
    #[default]
    None,
    Left,
    Right,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RubyAlignKind {
    Center,
    Left,
    Right,
    DistributeLetter,
    DistributeSpace,
}

#[derive(Debug, Clone)]
pub struct RubyInlineIR {
    pub base: Vec<TextRunIR>,
    pub guide: Vec<TextRunIR>,
    pub raise_pt: Option<f64>,
    pub align: RubyAlignKind,
}

/// Inline East Asian two-lines-in-one (`<w:eastAsianLayout w:combine="1"/>`, warichu) block.
#[derive(Debug, Clone)]
pub struct CombinedTextInlineIR {
    pub top: Vec<TextRunIR>,
    pub bottom: Vec<TextRunIR>,
    pub brackets: CombineBracketsKind,
    pub base_style: ResolvedRunStyle,
}

#[derive(Debug, Clone)]
pub struct MathFallbackIR {
    pub typst_code: String,
    pub display: bool,
    pub size_pt: f64,
    pub color: RgbColor,
}

#[derive(Debug, Clone)]
pub enum InlineIR {
    Text(TextRunIR),
    BorderedText {
        run: TextRunIR,
        border: BorderStroke,
    },
    Tab(ResolvedRunStyle),
    PositionalTab {
        align: TabAlignKind,
        leader: TabLeaderKind,
        relative_to_margin: bool,
        style: ResolvedRunStyle,
    },
    LineBreak,
    /// Soft line break `<w:br/>` / `<w:cr/>` whose enclosing run carries larger line metrics
    /// than the paragraph mark (ECMA-376 §17.3.3.1).
    StyledLineBreak(Box<ResolvedRunStyle>),
    ClearBreak(LineBreakClear),
    ColumnBreak,
    PageBreak,
    Field {
        kind: DynamicFieldKind,
        fallback_text: String,
        style: ResolvedRunStyle,
    },
    FootnoteRef {
        footnote_id: i64,
        mark_text: String,
        style: ResolvedRunStyle,
    },
    InlineImage(InlineImageIR),
    InlineComposite(InlineCompositeIR),
    Ruby(RubyInlineIR),
    CombinedText(CombinedTextInlineIR),
    Math(super::math_layout::MathIR),
    MathFallback(MathFallbackIR),
    /// Zero-width review/comment anchor referencing a 1-based card index in `WordDocIR::margin_comments`.
    ReviewAnchor(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CellMargins {
    pub top_pt: f64,
    pub bottom_pt: f64,
    pub left_pt: f64,
    pub right_pt: f64,
}

impl Default for CellMargins {
    fn default() -> Self {
        Self {
            top_pt: 0.0,
            bottom_pt: 0.0,
            left_pt: 5.4,
            right_pt: 5.4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RowHeightRule {
    Auto,
    AtLeast(f64),
    Exact(f64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VMergeKind {
    None,
    Restart,
    Continue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellVAlign {
    Top,
    Center,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TableWidthSpec {
    Auto,
    Dxa(f64),
    /// Fraction of reference width (`1.0` = 100%, i.e. `5000` in OOXML fiftieths of a percent).
    Pct(f64),
}

impl Default for TableWidthSpec {
    fn default() -> Self {
        Self::Auto
    }
}

impl TableWidthSpec {
    /// Resolves this width specification against `ref_width_pt`, returning `None` for `Auto`.
    pub fn resolve(self, ref_width_pt: f64) -> Option<f64> {
        match self {
            Self::Auto => None,
            Self::Dxa(pt) => (pt.is_finite() && pt > 0.0).then_some(pt),
            Self::Pct(frac) => {
                let w = ref_width_pt * frac;
                (w.is_finite() && w > 0.0).then_some(w)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CellTextDirection {
    #[default]
    LrTb,
    TbRl,
    BtLr,
    LrTbV,
}

impl CellTextDirection {
    /// Returns true for vertically rotated column flows (`tbRl`/`tbRlV`/`btLr`).
    pub fn is_vertical(self) -> bool {
        matches!(self, Self::TbRl | Self::BtLr)
    }
}

/// Floating table positioning properties from `<w:tblPr><w:tblpPr/>` (ECMA-376 §17.4.57).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloatingTablePrIR {
    pub horz_anchor: AnchorRelH,
    pub vert_anchor: AnchorRelV,
    pub tblp_x_pt: Option<f64>,
    pub tblp_y_pt: Option<f64>,
    pub x_spec: Option<ParaAlign>,
    pub y_spec: Option<CellVAlign>,
    pub left_from_text_pt: f64,
    pub right_from_text_pt: f64,
    pub top_from_text_pt: f64,
    pub bottom_from_text_pt: f64,
    /// False when `<w:tblOverlap w:val="never"/>` forbids overlapping other floating tables.
    pub allow_overlap: bool,
}

#[derive(Debug, Clone)]
pub struct TableIR {
    pub align: TableAlign,
    pub bidi_visual: bool,
    pub indent_pt: f64,
    pub floating: Option<FloatingTablePrIR>,
    /// True when any descendant paragraph inside the table carries `<w:framePr>` (e.g. title-block stamp frames).
    pub has_cell_frame_pr: bool,
    /// First active `<w:framePr>` declared on a cell paragraph inside the table (outside `<w:pPrChange>`).
    pub cell_frame_pr: Option<FramePrIR>,
    pub tbl_width: TableWidthSpec,
    /// Raw `<w:tblGrid><w:gridCol>` widths in points (`0.0` where absent or unspecified).
    pub grid_cols_pt: Vec<f64>,
    /// Preliminary column widths in points (re-resolved with full font metrics during layout).
    pub col_widths_pt: Vec<f64>,
    pub is_fixed_layout: bool,
    /// True for a body table without explicit `<w:tblCellMar><w:left|start>` whose opening
    /// cell specifies a `<w:tcMar><w:start>` override without `<w:left>`: under Word 2007/2010
    /// (`compatibilityMode <= 14`), the table left overhang stays anchored to the table default
    /// margin (`5.4pt`) rather than shrinking to the logical `start` override.
    pub legacy_start_only_left_overhang: bool,
    /// Table-level `<w:tblCellSpacing>` half-gap in points (`0.0` when absent).
    pub cell_spacing_pt: f64,
    /// True when `<w:tblCellSpacing>` is explicitly present on `<w:tblPr>` (even `w="0"`),
    /// activating Word's separated (non-collapsed) horizontal border height model.
    pub has_explicit_cell_spacing: bool,
    pub default_cell_margins: CellMargins,
    pub tbl_borders: BoxBorders,
    /// Maximum effective width of compound (`double`/`triple`/`thickThin*`/`thinThick*`) outer
    /// top/bottom borders on the first/last table row (used for header/footer flow clearance).
    pub outer_top_compound_bdr_pt: f64,
    pub outer_bottom_compound_bdr_pt: f64,
    pub inside_h: Option<BorderStroke>,
    pub inside_v: Option<BorderStroke>,
    pub rows: Vec<TableRowIR>,
}

#[derive(Debug, Clone)]
pub struct TableRowIR {
    pub is_header: bool,
    pub cant_split: bool,
    pub height_rule: RowHeightRule,
    pub grid_before: usize,
    pub grid_after: usize,
    pub w_before: TableWidthSpec,
    pub w_after: TableWidthSpec,
    pub cell_spacing_pt: Option<f64>,
    pub row_align: Option<TableAlign>,
    /// True when this body table row carries a tracked-changes left margin bar (`dcr:changed="1"`).
    pub has_change_bar: bool,
    /// True when the revision affects the row/cell structure (`dcr:trchanged="1"`).
    pub has_row_level_change_bar: bool,
    pub cells: Vec<TableCellIR>,
}

#[derive(Debug, Clone)]
pub struct TableCellIR {
    pub grid_col: usize,
    pub col_span: usize,
    pub v_merge: VMergeKind,
    pub tc_width: TableWidthSpec,
    pub width_pt: f64,
    pub no_wrap: bool,
    pub hide_mark: bool,
    pub has_explicit_v_mar: bool,
    pub has_direct_tc_v_mar: bool,
    pub has_direct_tc_top_mar: bool,
    pub has_direct_tc_bottom_mar: bool,
    pub text_direction: CellTextDirection,
    pub margins: CellMargins,
    pub v_align: CellVAlign,
    pub bg_color: Option<RgbColor>,
    pub borders: BoxBorders,
    /// Bottom border width explicitly authored on a `vMerge="restart"` cell before merging
    /// continuation borders into the vertical span.
    pub own_bottom_border_pt: f64,
    pub blocks: Vec<BlockIR>,
}
