//! Встроенный in-memory мир Typst 0.15.1 с единым прогретым FontStore и прямым экспортом в PDF.
use std::collections::HashMap;

fn find_balanced_end(s: &str, open_pos: usize, open_ch: u8, close_ch: u8) -> Option<usize> {
    let b = s.as_bytes();
    if b.get(open_pos) != Some(&open_ch) {
        return None;
    }
    let mut depth = 0i32;
    let mut in_str = false;
    let mut i = open_pos;
    while i < b.len() {
        let c = b[i];
        if in_str {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == b'"' {
                in_str = false;
            }
        } else if c == b'"' {
            in_str = true;
        } else if c == open_ch {
            depth += 1;
        } else if c == close_ch {
            depth -= 1;
            if depth == 0 {
                return Some(i + 1);
            }
        }
        i += 1;
    }
    None
}

/// Deduplicates repeated boilerplate (font tuples, identical static table cells,
/// cell wrapper headers, and layout blocks) in very large generated Typst sources
/// to reduce syntax-tree peak RSS without changing layout output.
fn compact_large_typst(src: String) -> String {
    if src.len() < 400_000 {
        return src;
    }
    let mut preamble = String::new();
    let mut out = src;

    // 1. Hoist repeated font: (...) tuples.
    {
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut pos = 0usize;
        while let Some(rel) = out[pos..].find("font: (\"") {
            let start = pos + rel + 6;
            if let Some(end) = find_balanced_end(&out, start, b'(', b')') {
                let tup = &out[start..end];
                if tup.len() >= 25 && tup.len() <= 240 && !tup.contains('\n') {
                    *counts.entry(tup.to_string()).or_insert(0) += 1;
                }
                pos = end;
            } else {
                break;
            }
        }
        let mut hot: Vec<(String, usize)> = counts.into_iter().filter(|(_, c)| *c >= 20).collect();
        hot.sort_by(|a, b| (b.0.len() * b.1).cmp(&(a.0.len() * a.1)));
        hot.truncate(32);
        for (i, (tup, _)) in hot.iter().enumerate() {
            let name = format!("_dc_f{i}");
            preamble.push_str(&format!("#let {name} = {tup}\n"));
            out = out.replace(&format!("font: {tup}"), &format!("font: {name}"));
        }
    }

    // 2. Hoist repeated identical static table.cell(...)[...] entries.
    {
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut pos = 0usize;
        while let Some(rel) = out[pos..].find("  table.cell(") {
            let start = pos + rel + 2;
            let paren_pos = start + "table.cell".len();
            if let Some(p_end) = find_balanced_end(&out, paren_pos, b'(', b')') {
                if out.as_bytes().get(p_end) == Some(&b'[')
                    && let Some(b_end) = find_balanced_end(&out, p_end, b'[', b']')
                {
                    let chunk = &out[start..b_end];
                    if chunk.len() >= 90
                        && chunk.len() <= 1200
                        && !chunk.contains("context")
                        && !chunk.contains("metadata")
                        && !chunk.contains("footnote")
                        && !chunk.contains("label")
                        && !chunk.contains("counter(")
                    {
                        *counts.entry(chunk.to_string()).or_insert(0) += 1;
                    }
                    pos = b_end;
                    continue;
                }
                pos = p_end;
            } else {
                break;
            }
        }
        let mut hot: Vec<(String, usize)> = counts
            .into_iter()
            .filter(|(k, c)| *c >= 8 && k.len() * (*c) >= 4096)
            .collect();
        hot.sort_by(|a, b| (b.0.len() * b.1).cmp(&(a.0.len() * a.1)));
        hot.truncate(48);
        for (i, (cell_code, _)) in hot.iter().enumerate() {
            let name = format!("_dc_c{i}");
            preamble.push_str(&format!("#let {name} = {cell_code}\n"));
            out = out.replace(cell_code.as_str(), &name);
        }
    }

    // 3. Hoist repeated table.cell(...) argument headers into short helpers.
    {
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut pos = 0usize;
        while let Some(rel) = out[pos..].find("  table.cell(") {
            let start = pos + rel + 2;
            let paren_pos = start + "table.cell".len();
            if let Some(p_end) = find_balanced_end(&out, paren_pos, b'(', b')') {
                if out.as_bytes().get(p_end) == Some(&b'[') {
                    let hdr = &out[start..p_end];
                    if hdr.len() >= 45 && hdr.len() <= 300 && !hdr.contains('\n') {
                        *counts.entry(hdr.to_string()).or_insert(0) += 1;
                    }
                }
                pos = p_end;
            } else {
                break;
            }
        }
        let mut hot: Vec<(String, usize)> = counts
            .into_iter()
            .filter(|(k, c)| *c >= 15 && k.len() * (*c) >= 4096)
            .collect();
        hot.sort_by(|a, b| (b.0.len() * b.1).cmp(&(a.0.len() * a.1)));
        hot.truncate(48);
        for (i, (hdr, _)) in hot.iter().enumerate() {
            let name = format!("_dc_t{i}");
            preamble.push_str(&format!("#let {name}(b) = {hdr}[#b]\n"));
            out = out.replace(&format!("{hdr}["), &format!("{name}["));
        }
    }

    // 4. Hoist repeated full-width zero-margin blocks and justification tuples.
    if out.matches("#block(width: 100%, above: 0pt, below: 0pt)[").count() >= 50 {
        preamble.push_str("#let _dc_b(c) = block(width: 100%, above: 0pt, below: 0pt, c)\n");
        out = out.replace("#block(width: 100%, above: 0pt, below: 0pt)[", "#_dc_b[");
    }
    for (i, pat) in [
        "(spacing: (min: 75%, max: 10000%), tracking: (min: 0em, max: 0em))",
        "(spacing: (min: 100%, max: 10000%), tracking: (min: 0em, max: 0em))",
        "(widow: 0%, orphan: 0%)",
    ]
    .iter()
    .enumerate()
    {
        if out.matches(pat).count() >= 20 {
            let name = format!("_dc_p{i}");
            preamble.push_str(&format!("#let {name} = {pat}\n"));
            out = out.replace(pat, &name);
        }
    }

    if preamble.is_empty() {
        return out;
    }
    format!("{preamble}{out}")
}
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use typst::diag::{FileError, FileResult};
use typst::foundations::{Bytes, Datetime, Duration, Smart};
use typst::syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
#[cfg(not(target_arch = "wasm32"))]
use typst_kit::fonts::FontPath;
use typst::utils::LazyHash;
use typst::{Library, LibraryExt, World};
#[cfg(not(target_arch = "wasm32"))]
use typst_kit::fonts::FontStore;
use typst_layout::{PagedDocument, WordGdiGuard};
use typst_pdf::PdfOptions;

#[cfg(not(target_arch = "wasm32"))]
type ActiveFontStore = FontStore;

#[cfg(target_arch = "wasm32")]
pub struct ActiveFontStore {
    book: LazyHash<FontBook>,
    fonts: Vec<Font>,
}

#[cfg(target_arch = "wasm32")]
impl ActiveFontStore {
    fn from_fonts(fonts: Vec<Font>) -> Self {
        let mut book = FontBook::new();
        for f in &fonts {
            book.push(f.info().clone());
        }
        Self {
            book: LazyHash::new(book),
            fonts,
        }
    }

    fn book(&self) -> &LazyHash<FontBook> {
        &self.book
    }

    fn font(&self, index: usize) -> Option<Font> {
        self.fonts.get(index).cloned()
    }
}

fn now_utc_safe() -> time::OffsetDateTime {
    #[cfg(not(target_arch = "wasm32"))]
    {
        time::OffsetDateTime::now_utc()
    }
    #[cfg(target_arch = "wasm32")]
    {
        time::OffsetDateTime::from_unix_timestamp(1_767_225_600)
            .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
    }
}

#[derive(Debug, Clone, Default)]
pub struct EnvOptions {
    pub font_dirs: Vec<PathBuf>,
    pub pure_rust: bool,
    pub gdi_mode: Option<String>,
}

type ExtraFontEntry = Option<(Arc<LazyHash<FontBook>>, Arc<Vec<Font>>)>;
type ExtraFontKey = (u64, u64, usize);

fn hash_embedded_fonts(embedded_fonts: &[Vec<u8>]) -> ExtraFontKey {
    let mut h1 = std::collections::hash_map::DefaultHasher::new();
    let mut h2: u64 = 0xcbf29ce484222325;
    let mut total_bytes = 0usize;
    embedded_fonts.len().hash(&mut h1);
    for raw in embedded_fonts {
        raw.len().hash(&mut h1);
        raw.hash(&mut h1);
        total_bytes = total_bytes.saturating_add(raw.len());
        h2 ^= raw.len() as u64;
        h2 = h2.wrapping_mul(0x100000001b3);
        let step = (raw.len() / 64).max(1);
        for &b in raw.iter().step_by(step) {
            h2 ^= u64::from(b);
            h2 = h2.wrapping_mul(0x100000001b3);
        }
    }
    (h1.finish(), h2, total_bytes)
}

pub struct SharedTypstEnv {
    pub library: Arc<LazyHash<Library>>,
    pub fonts: Arc<ActiveFontStore>,
    pub pure_rust: bool,
    pub gdi_mode: Option<String>,
    base_font_count: usize,
    extra_font_cache: RwLock<HashMap<ExtraFontKey, ExtraFontEntry>>,
}

/// Cross-platform serif/sans font fallback chain for unit tests compiled with
/// `--no-default-features` (where bundled Typst `Libertinus Serif` is absent).
#[cfg(test)]
pub(crate) const TEST_PORTABLE_FONT: &str =
    r#"("Libertinus Serif", "Liberation Serif", "DejaVu Serif", "Times New Roman", "Times", "Georgia", "Liberation Sans", "DejaVu Sans", "Arial")"#;

impl SharedTypstEnv {
    #[cfg(test)]
    pub fn init() -> Self {
        Self::init_with_options(EnvOptions::default())
    }

    #[cfg(target_arch = "wasm32")]
    pub fn init_with_options(opts: EnvOptions) -> Self {
        crate::metrics::configure_fonts(true, opts.font_dirs);
        Self::init_from_memory_fonts(Vec::new()).0
    }

    /// Initializes a self-contained pure-Rust engine from in-memory font buffers
    /// (used in WebAssembly and embedded hosts without filesystem access).
    pub fn init_from_memory_fonts(font_blobs: Vec<(String, Vec<u8>)>) -> (Self, usize) {
        crate::metrics::register_memory_fonts(&font_blobs);
        let library = Arc::new(LazyHash::new(Library::default()));
        let mut loaded: Vec<Font> = Vec::new();
        for (_name, bytes) in font_blobs {
            let buf = Bytes::new(bytes);
            for font in Font::iter(buf) {
                loaded.push(font);
            }
        }
        let face_count = loaded.len();
        #[cfg(target_arch = "wasm32")]
        let fonts = Arc::new(ActiveFontStore::from_fonts(loaded));
        #[cfg(not(target_arch = "wasm32"))]
        let fonts = {
            let mut store = FontStore::new();
            for font in loaded {
                let info = font.info().clone();
                store.push((font, info));
            }
            Arc::new(store)
        };
        let env = Self {
            library,
            fonts,
            pure_rust: true,
            gdi_mode: Some("off".to_string()),
            base_font_count: face_count,
            extra_font_cache: RwLock::new(HashMap::new()),
        };
        (env, face_count)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn init_with_options(opts: EnvOptions) -> Self {
        crate::metrics::configure_fonts(opts.pure_rust, opts.font_dirs.clone());
        let skip_os_fonts = opts.pure_rust && !opts.font_dirs.is_empty();

        let (library, fonts) = rayon::join(
            || Arc::new(LazyHash::new(Library::default())),
            || {
                let mut fonts = FontStore::new();
                if skip_os_fonts {
                    // Single parallel pass builds both Typst's FontStore and metrics::FontIndex.
                    for (path, index, info) in
                        crate::metrics::scan_pure_rust_font_dirs(&opts.font_dirs)
                    {
                        fonts.push((FontPath { path, index }, info));
                    }
                } else {
                    // Overlap metrics::FontIndex prewarm with OS font discovery so parallel
                    // batch workers never block on a single-threaded scan during parse.
                    let (_, mut scanned) = rayon::join(
                        || crate::metrics::prewarm_file_index(),
                        || {
                            let mut entries = Vec::new();
                            for cdir in &opts.font_dirs {
                                entries.extend(typst_kit::fonts::scan(cdir));
                            }
                            let fdir = crate::metrics::fonts_dir();
                            if fdir.is_dir() {
                                entries.extend(typst_kit::fonts::scan(&fdir));
                            } else {
                                entries.extend(typst_kit::fonts::system());
                            }
                            if !opts.pure_rust {
                                for aptos_dir in crate::metrics::aptos_cloud_dirs() {
                                    entries.extend(typst_kit::fonts::scan(&aptos_dir));
                                }
                                for extra_dir in crate::metrics::extra_font_dirs() {
                                    entries.extend(typst_kit::fonts::scan(&extra_dir));
                                }
                            }
                            entries
                        },
                    );
                    // Typst's `FontInfo::new` strips `" Variable"` from Name ID 16/1 (e.g.
                    // `SegUIVar.ttf`: `"Segoe UI Variable"` -> `"Segoe UI"`) and `FontBook::select`
                    // prefers variable fonts over static faces of the same family, hijacking
                    // classic static Windows families like `Segoe UI`. Restore the explicit
                    // `"<Family> Variable"` name whenever static faces exist for the base family.
                    let static_families: std::collections::HashSet<String> = scanned
                        .iter()
                        .filter(|(_, info)| {
                            !info.flags.contains(typst::text::FontFlags::VARIABLE)
                        })
                        .map(|(_, info)| info.family.to_ascii_lowercase())
                        .collect();
                    for (fp, info) in &mut scanned {
                        if info.flags.contains(typst::text::FontFlags::VARIABLE)
                            && static_families.contains(&info.family.to_ascii_lowercase())
                        {
                            if let Some(var_family) = crate::metrics::legacy_variable_family_name(
                                &fp.path,
                                fp.index,
                                &info.family,
                            ) {
                                info.family = var_family;
                            }
                        }
                    }
                    let mut legacy_aliases = Vec::new();
                    for (fp, info) in &scanned {
                        for family in crate::metrics::chinese_cloud_aliases(&info.family) {
                            let mut alias = info.clone();
                            alias.family = family.into();
                            legacy_aliases.push((
                                FontPath { path: fp.path.clone(), index: fp.index },
                                alias,
                            ));
                        }
                        if info.variant.stretch != typst::text::FontStretch::NORMAL {
                            if let Some(narrow_family) =
                                crate::metrics::legacy_narrow_family_name(
                                    &fp.path,
                                    fp.index,
                                    &info.family,
                                )
                            {
                                let mut alias = info.clone();
                                alias.family = narrow_family;
                                alias.variant.stretch = typst::text::FontStretch::NORMAL;
                                legacy_aliases.push((
                                    FontPath {
                                        path: fp.path.clone(),
                                        index: fp.index,
                                    },
                                    alias,
                                ));
                            }
                        }
                        if !info.flags.contains(typst::text::FontFlags::VARIABLE) {
                            if let Some(sub_family) = crate::metrics::legacy_weight_subfamily_name(
                                &fp.path,
                                fp.index,
                                &info.family,
                            ) {
                                let mut alias = info.clone();
                                alias.family = sub_family;
                                alias.variant.weight = typst::text::FontWeight::REGULAR;
                                legacy_aliases.push((
                                    FontPath {
                                        path: fp.path.clone(),
                                        index: fp.index,
                                    },
                                    alias,
                                ));
                            }
                        }
                    }
                    fonts.extend(scanned);
                    fonts.extend(legacy_aliases);
                }
                #[cfg(feature = "embedded-fonts")]
                fonts.extend(typst_kit::fonts::embedded());
                fonts
            },
        );

        let mut base_font_count = 0usize;
        let book = fonts.book();
        while book.info(base_font_count).is_some() {
            base_font_count += 1;
        }

        Self {
            library,
            fonts: Arc::new(fonts),
            pure_rust: opts.pure_rust,
            gdi_mode: opts.gdi_mode,
            base_font_count,
            extra_font_cache: RwLock::new(HashMap::new()),
        }
    }

    #[allow(dead_code)]
    pub fn compile_to_pdf(
        &self,
        typst_source: String,
        virtual_files: HashMap<String, Vec<u8>>,
        compat_mode: i64,
    ) -> Result<Vec<u8>, String> {
        self.compile_to_pdf_with_stats(typst_source, virtual_files, compat_mode)
            .map(|(pdf, _)| pdf)
    }

    pub fn compile_to_pdf_with_stats(
        &self,
        typst_source: String,
        virtual_files: HashMap<String, Vec<u8>>,
        compat_mode: i64,
    ) -> Result<(Vec<u8>, usize), String> {
        self.compile_to_pdf_with_options(typst_source, virtual_files, compat_mode, 17.85)
    }

    pub fn compile_to_pdf_with_options(
        &self,
        typst_source: String,
        virtual_files: HashMap<String, Vec<u8>>,
        compat_mode: i64,
        hyph_zone_pt: f64,
    ) -> Result<(Vec<u8>, usize), String> {
        self.compile_to_pdf_full(
            typst_source,
            virtual_files,
            &[],
            compat_mode,
            hyph_zone_pt,
            false,
        )
    }

    pub fn compile_to_document(
        &self,
        typst_source: String,
        virtual_files: HashMap<String, Vec<u8>>,
        embedded_fonts: &[Vec<u8>],
        compat_mode: i64,
        hyph_zone_pt: f64,
    ) -> Result<PagedDocument, String> {
        let gdi_guard = WordGdiGuard::enter_with_options(
            compat_mode,
            self.gdi_mode.as_deref(),
            self.pure_rust,
            hyph_zone_pt,
        );
        let main_id = FileId::new(RootedPath::new(
            VirtualRoot::Project,
            VirtualPath::new("document.typ").map_err(|e| format!("vpath:{e:?}"))?,
        ));
        let has_line_numbers = crate::compiler::line_numbers::has_markers(&typst_source);
        let has_change_bars = crate::revisions::has_change_bar_strokes(&typst_source);
        let has_margin_pane = crate::revisions::has_margin_pane_markers(&typst_source);
        let typst_source = compact_large_typst(typst_source);
        let main_source = Source::new(main_id, typst_source);
        let mut files: HashMap<FileId, Bytes> = HashMap::with_capacity(virtual_files.len() + 1);
        for (rel, data) in virtual_files {
            if let Ok(vp) = VirtualPath::new(&rel) {
                let fid = FileId::new(RootedPath::new(VirtualRoot::Project, vp));
                files.insert(fid, Bytes::new(data));
            }
        }
        // Передаем WordGdiConfig (GdiEngine, dpi, blend_pct, compat_mode, hyph_zone_pt) через
        // служебный виртуальный файл в MemoryWorld (не изменяя main_source и номера строк!),
        // чтобы linebreak_simple и shaping.rs читали настройки текущего документа 100%
        // потокобезопасно при rayon work-stealing и с учетом кэша comemo.
        if let Ok(vp) = VirtualPath::new(typst_layout::WORD_CFG_VPATH) {
            let cfg_id = FileId::new(RootedPath::new(VirtualRoot::Project, vp));
            files.insert(cfg_id, Bytes::new(gdi_guard.encode_world_bytes()));
        }

        let (extra_book, extra_fonts) = if !embedded_fonts.is_empty() {
            let key = hash_embedded_fonts(embedded_fonts);
            let cached = self
                .extra_font_cache
                .read()
                .ok()
                .and_then(|g| g.get(&key).cloned());
            let entry = match cached {
                Some(hit) => hit,
                None => {
                    let mut book = (**self.fonts.book()).clone();
                    let mut parsed = Vec::new();
                    for raw in embedded_fonts {
                        if self.pure_rust
                            && !crate::embedded_fonts::open_document_font_allowed(raw)
                        {
                            continue;
                        }
                        for f in Font::iter(Bytes::new(raw.clone())) {
                            let info = f.info().clone();
                            let (legacy, localized) = crate::embedded_fonts::embedded_family_aliases(
                                raw,
                                f.index(),
                                &info.family,
                            );
                            book.push(info.clone());
                            parsed.push(f.clone());
                            if !self.pure_rust {
                                for family in crate::metrics::chinese_cloud_aliases(&info.family) {
                                    let mut alias = info.clone();
                                    alias.family = family.into();
                                    book.push(alias);
                                    parsed.push(f.clone());
                                }
                            }
                            for family in localized {
                                let mut alias = info.clone();
                                alias.family = family;
                                book.push(alias);
                                parsed.push(f.clone());
                            }
                            if let Some(legacy_family) = legacy {
                                let mut alias = info;
                                alias.family = legacy_family;
                                alias.variant.weight = typst::text::FontWeight::REGULAR;
                                book.push(alias);
                                parsed.push(f);
                            }
                        }
                    }
                    let built = if parsed.is_empty() {
                        None
                    } else {
                        Some((Arc::new(LazyHash::new(book)), Arc::new(parsed)))
                    };
                    if let Ok(mut g) = self.extra_font_cache.write() {
                        if g.len() < 32 {
                            g.insert(key, built.clone());
                        }
                    }
                    built
                }
            };
            match entry {
                Some((book, fonts)) => (Some(book), Some(fonts)),
                None => (None, None),
            }
        } else {
            (None, None)
        };

        let world = MemoryWorld {
            library: Arc::clone(&self.library),
            fonts: Arc::clone(&self.fonts),
            extra_book,
            base_font_count: self.base_font_count,
            extra_fonts,
            main_id,
            main_source,
            files,
        };

        let warned = typst::compile::<PagedDocument>(&world);
        let doc = warned.output.map_err(|errs| {
            errs.into_iter()
                .map(|e| format!("{}", e.message))
                .collect::<Vec<_>>()
                .join("; ")
        })?;
        let doc = if has_line_numbers {
            crate::compiler::line_numbers::render(doc, &world)
        } else {
            doc
        };
        let doc = if has_change_bars {
            crate::revisions::refine_change_bars(doc)
        } else {
            doc
        };
        let doc = if has_margin_pane {
            crate::revisions::scale_margin_pages(doc)
        } else {
            doc
        };
        drop(world);
        Ok(doc)
    }

    pub fn export_pdf(doc: &PagedDocument, pdf_a: bool) -> Result<Vec<u8>, String> {
        Self::export_pdf_with_timestamp(doc, pdf_a, None)
    }

    fn export_pdf_with_timestamp(
        doc: &PagedDocument,
        pdf_a: bool,
        doc_timestamp: Option<ParsedTimestamp>,
    ) -> Result<Vec<u8>, String> {
        let mut opts = PdfOptions::default();
        opts.creator = Smart::Custom(Some(format!("OxDocx {}", env!("CARGO_PKG_VERSION"))));
        if pdf_a {
            let standards = typst_pdf::PdfStandards::new(&[typst_pdf::PdfStandard::A_2b])
                .map_err(|e| format!("pdf_a_standard_error:{e:?}"))?;
            opts.standards = standards;
        }
        // Priority: deterministic env override -> DOCX core.xml (modified/created) -> current UTC.
        let chosen_ts = env_override_timestamp()
            .or(doc_timestamp)
            .or_else(current_utc_timestamp);
        opts.timestamp = chosen_ts.and_then(ParsedTimestamp::to_pdf_timestamp);
        let custom_outline = crate::pdf_outline::build_krilla_outline(doc);
        let _outline_guard = krilla::document::enter_outline_override(custom_outline);
        let res = typst_pdf::pdf(doc, &opts);
        let res = match res {
            Ok(bytes) => Ok(bytes),
            Err(errs)
                if opts.tagged
                    && errs.iter().any(|e| {
                        e.message.contains("internal error:")
                            || e.message.contains("tags")
                            || e.message.contains("parent group")
                    }) =>
            {
                let mut untagged = opts;
                untagged.tagged = false;
                typst_pdf::pdf(doc, &untagged)
            }
            Err(errs) => Err(errs),
        };
        res.map_err(|errs| {
            errs.into_iter()
                .map(|e| format!("{}", e.message))
                .collect::<Vec<_>>()
                .join("; ")
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_to_pdf_with_core_metadata(
        &self,
        core_meta: Option<&DocxCoreMetadata>,
        typst_source: String,
        virtual_files: HashMap<String, Vec<u8>>,
        embedded_fonts: &[Vec<u8>],
        compat_mode: i64,
        hyph_zone_pt: f64,
        pdf_a: bool,
    ) -> Result<(Vec<u8>, usize), String> {
        let mut doc = self.compile_to_document(
            typst_source,
            virtual_files,
            embedded_fonts,
            compat_mode,
            hyph_zone_pt,
        )?;
        // The paged document owns its resources. Release layout memoization
        // before the PDF exporter allocates its fonts, images, and output buffers.
        Self::evict_cache(0);
        let meta_ts = core_meta.and_then(|meta| apply_core_metadata(&mut doc, meta));
        let page_count = doc.pages().len();
        let pdf = Self::export_pdf_with_timestamp(&doc, pdf_a, meta_ts)?;
        drop(doc);
        Ok((pdf, page_count))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compile_to_pdf_for_docx(
        &self,
        docx_path: &Path,
        typst_source: String,
        virtual_files: HashMap<String, Vec<u8>>,
        embedded_fonts: &[Vec<u8>],
        compat_mode: i64,
        hyph_zone_pt: f64,
        pdf_a: bool,
    ) -> Result<(Vec<u8>, usize), String> {
        let core_meta = read_docx_core_metadata(docx_path);
        self.compile_to_pdf_with_core_metadata(
            core_meta.as_ref(),
            typst_source,
            virtual_files,
            embedded_fonts,
            compat_mode,
            hyph_zone_pt,
            pdf_a,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compile_to_pdf_for_docx_bytes(
        &self,
        docx_bytes: &[u8],
        typst_source: String,
        virtual_files: HashMap<String, Vec<u8>>,
        embedded_fonts: &[Vec<u8>],
        compat_mode: i64,
        hyph_zone_pt: f64,
        pdf_a: bool,
    ) -> Result<(Vec<u8>, usize), String> {
        let core_meta = read_docx_core_metadata_bytes(docx_bytes);
        self.compile_to_pdf_with_core_metadata(
            core_meta.as_ref(),
            typst_source,
            virtual_files,
            embedded_fonts,
            compat_mode,
            hyph_zone_pt,
            pdf_a,
        )
    }

    pub(crate) fn apply_docx_core_metadata_from_path(doc: &mut PagedDocument, docx_path: &Path) {
        if let Some(meta) = read_docx_core_metadata(docx_path) {
            let _ = apply_core_metadata(doc, &meta);
        }
    }

    pub(crate) fn apply_docx_core_metadata_from_bytes(doc: &mut PagedDocument, docx_bytes: &[u8]) {
        if let Some(meta) = read_docx_core_metadata_bytes(docx_bytes) {
            let _ = apply_core_metadata(doc, &meta);
        }
    }

    pub fn compile_to_pdf_full(
        &self,
        typst_source: String,
        virtual_files: HashMap<String, Vec<u8>>,
        embedded_fonts: &[Vec<u8>],
        compat_mode: i64,
        hyph_zone_pt: f64,
        pdf_a: bool,
    ) -> Result<(Vec<u8>, usize), String> {
        self.compile_to_pdf_with_core_metadata(
            None,
            typst_source,
            virtual_files,
            embedded_fonts,
            compat_mode,
            hyph_zone_pt,
            pdf_a,
        )
    }

    /// Освобождает накопленный кэш мемоизации Typst (`comemo`) между документами в пакетном режиме.
    pub fn evict_cache(max_age: usize) {
        comemo::evict(max_age);
    }
}

struct MemoryWorld {
    library: Arc<LazyHash<Library>>,
    fonts: Arc<ActiveFontStore>,
    extra_book: Option<Arc<LazyHash<FontBook>>>,
    base_font_count: usize,
    extra_fonts: Option<Arc<Vec<Font>>>,
    main_id: FileId,
    main_source: Source,
    files: HashMap<FileId, Bytes>,
}

impl World for MemoryWorld {
    fn library(&self) -> &LazyHash<Library> {
        &self.library
    }

    fn book(&self) -> &LazyHash<FontBook> {
        if let Some(ref eb) = self.extra_book {
            eb
        } else {
            self.fonts.book()
        }
    }

    fn main(&self) -> FileId {
        self.main_id
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.main_id {
            Ok(self.main_source.clone())
        } else {
            Err(FileError::NotFound(
                std::path::PathBuf::from(id.vpath().get_without_slash()),
            ))
        }
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        if id == self.main_id {
            return Ok(Bytes::from_string(self.main_source.text().to_string()));
        }
        if let Some(b) = self.files.get(&id) {
            return Ok(b.clone());
        }
        Err(FileError::NotFound(
            std::path::PathBuf::from(id.vpath().get_without_slash()),
        ))
    }

    fn font(&self, index: usize) -> Option<Font> {
        if let Some(ref ef) = self.extra_fonts
            && index >= self.base_font_count
        {
            ef.get(index - self.base_font_count).cloned()
        } else {
            self.fonts.font(index)
        }
    }

    fn today(&self, offset: Option<Duration>) -> Option<Datetime> {
        if let Some(ts) = env_override_timestamp() {
            return ts.to_typst_date();
        }
        let mut now = now_utc_safe();
        if let Some(off) = offset {
            let secs = off.seconds().round() as i64;
            if let Some(shifted) = now.checked_add(time::Duration::seconds(secs)) {
                now = shifted;
            }
        }
        Datetime::from_ymd(now.year(), now.month() as u8, now.day())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedTimestamp {
    year: i32,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    offset_minutes: i32,
}

impl ParsedTimestamp {
    fn from_offset_datetime(odt: time::OffsetDateTime) -> Self {
        Self {
            year: odt.year(),
            month: odt.month() as u8,
            day: odt.day(),
            hour: odt.hour(),
            minute: odt.minute(),
            second: odt.second(),
            offset_minutes: odt.offset().whole_seconds() / 60,
        }
    }

    fn to_typst_date(self) -> Option<Datetime> {
        Datetime::from_ymd(self.year, self.month, self.day)
    }

    fn to_pdf_timestamp(self) -> Option<typst_pdf::Timestamp> {
        let dt = Datetime::from_ymd_hms(
            self.year,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
        )?;
        if self.offset_minutes == 0 {
            Some(typst_pdf::Timestamp::new_utc(dt))
        } else {
            Some(
                typst_pdf::Timestamp::new_local(dt, self.offset_minutes)
                    .unwrap_or_else(|| typst_pdf::Timestamp::new_utc(dt)),
            )
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DocxCoreMetadata {
    title: Option<String>,
    authors: Vec<String>,
    subject: Option<String>,
    keywords: Vec<String>,
    created: Option<ParsedTimestamp>,
    modified: Option<ParsedTimestamp>,
}

fn parse_iso_timestamp(raw: &str) -> Option<ParsedTimestamp> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(odt) = time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339) {
        return Some(ParsedTimestamp::from_offset_datetime(odt));
    }

    let bytes = s.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i32 = s.get(0..4)?.parse().ok()?;
    let month: u8 = s.get(5..7)?.parse().ok()?;
    let day: u8 = s.get(8..10)?.parse().ok()?;
    // Validate calendar date through Typst's Datetime.
    Datetime::from_ymd(year, month, day)?;

    if bytes.len() == 10 {
        return Some(ParsedTimestamp {
            year,
            month,
            day,
            hour: 0,
            minute: 0,
            second: 0,
            offset_minutes: 0,
        });
    }

    if !matches!(bytes[10], b'T' | b't' | b' ') {
        return None;
    }
    let rest = s.get(11..)?;
    let (hour, minute, second, tz_rest) = if rest.len() >= 8
        && rest.as_bytes()[2] == b':'
        && rest.as_bytes()[5] == b':'
    {
        let h: u8 = rest.get(0..2)?.parse().ok()?;
        let m: u8 = rest.get(3..5)?.parse().ok()?;
        let sec: u8 = rest.get(6..8)?.parse().ok()?;
        (h, m, sec, rest.get(8..).unwrap_or(""))
    } else if rest.len() >= 5 && rest.as_bytes()[2] == b':' {
        let h: u8 = rest.get(0..2)?.parse().ok()?;
        let m: u8 = rest.get(3..5)?.parse().ok()?;
        (h, m, 0u8, rest.get(5..).unwrap_or(""))
    } else {
        return None;
    };
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    // Skip optional fractional seconds (e.g. ".123456").
    let tz = if let Some(after_dot) = tz_rest.strip_prefix('.') {
        let frac_len = after_dot
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        &after_dot[frac_len..]
    } else {
        tz_rest
    };

    let offset_minutes = if tz.is_empty() || tz.eq_ignore_ascii_case("z") {
        0
    } else {
        let sign = match tz.as_bytes().first()? {
            b'+' => 1i32,
            b'-' => -1i32,
            _ => return None,
        };
        let tz_digits = &tz[1..];
        let (oh, om) = if tz_digits.len() == 5 && tz_digits.as_bytes()[2] == b':' {
            (
                tz_digits.get(0..2)?.parse::<i32>().ok()?,
                tz_digits.get(3..5)?.parse::<i32>().ok()?,
            )
        } else if tz_digits.len() == 4 {
            (
                tz_digits.get(0..2)?.parse::<i32>().ok()?,
                tz_digits.get(2..4)?.parse::<i32>().ok()?,
            )
        } else {
            return None;
        };
        if !(0..=23).contains(&oh) || !(0..=59).contains(&om) {
            return None;
        }
        sign * (oh * 60 + om)
    };

    Some(ParsedTimestamp {
        year,
        month,
        day,
        hour,
        minute,
        second,
        offset_minutes,
    })
}

fn parse_env_override_timestamp(
    explicit_iso: Option<&str>,
    source_date_epoch: Option<&str>,
) -> Option<ParsedTimestamp> {
    if let Some(raw) = explicit_iso
        && let Some(ts) = parse_iso_timestamp(raw)
    {
        return Some(ts);
    }
    if let Some(raw_epoch) = source_date_epoch
        && let Ok(secs) = raw_epoch.trim().parse::<i64>()
        && let Ok(odt) = time::OffsetDateTime::from_unix_timestamp(secs)
    {
        return Some(ParsedTimestamp::from_offset_datetime(odt));
    }
    None
}

fn env_override_timestamp() -> Option<ParsedTimestamp> {
    let explicit = std::env::var("DIRECTCORE_PDF_TIMESTAMP").ok();
    let epoch = std::env::var("SOURCE_DATE_EPOCH").ok();
    parse_env_override_timestamp(explicit.as_deref(), epoch.as_deref())
}

fn current_utc_timestamp() -> Option<ParsedTimestamp> {
    Some(ParsedTimestamp::from_offset_datetime(now_utc_safe()))
}

fn parse_core_xml_bytes(xml: &[u8]) -> DocxCoreMetadata {
    let Ok(raw_text) = std::str::from_utf8(xml) else {
        return DocxCoreMetadata::default();
    };
    let text = raw_text.trim_start_matches('\u{FEFF}');
    let Ok(doc) = roxmltree::Document::parse(text) else {
        return DocxCoreMetadata::default();
    };

    let mut meta = DocxCoreMetadata::default();
    let mut subject_tag: Option<String> = None;
    let mut description_tag: Option<String> = None;

    for node in doc.root_element().children().filter(|n| n.is_element()) {
        let Some(val) = node.text().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        match node.tag_name().name() {
            "title" => meta.title = Some(val.to_string()),
            "creator" => {
                meta.authors = val
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "subject" => subject_tag = Some(val.to_string()),
            "description" => description_tag = Some(val.to_string()),
            "keywords" => {
                meta.keywords = val
                    .split([',', ';'])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "created" => meta.created = parse_iso_timestamp(val),
            "modified" => meta.modified = parse_iso_timestamp(val),
            _ => {}
        }
    }

    meta.subject = subject_tag.or(description_tag);
    meta
}

fn read_docx_core_metadata_from_archive<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
) -> Option<DocxCoreMetadata> {
    const MAX_CORE_XML_BYTES: u64 = 512 * 1024;
    let mut xml = Vec::new();
    if let Ok(entry) = archive.by_name("docProps/core.xml") {
        entry
            .take(MAX_CORE_XML_BYTES)
            .read_to_end(&mut xml)
            .ok()?;
        return Some(parse_core_xml_bytes(&xml));
    }

    let core_idx = (0..archive.len()).find(|&idx| {
        archive.name_for_index(idx).is_some_and(|res| {
            res.is_ok_and(|name| name.eq_ignore_ascii_case("docProps/core.xml"))
        })
    })?;
    let entry = archive.by_index(core_idx).ok()?;
    entry
        .take(MAX_CORE_XML_BYTES)
        .read_to_end(&mut xml)
        .ok()?;
    Some(parse_core_xml_bytes(&xml))
}

fn read_docx_core_metadata(docx_path: &Path) -> Option<DocxCoreMetadata> {
    let file = std::fs::File::open(docx_path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    read_docx_core_metadata_from_archive(&mut archive)
}

fn read_docx_core_metadata_bytes(docx_bytes: &[u8]) -> Option<DocxCoreMetadata> {
    let cursor = std::io::Cursor::new(docx_bytes);
    let mut archive = zip::ZipArchive::new(cursor).ok()?;
    read_docx_core_metadata_from_archive(&mut archive)
}

fn apply_core_metadata(
    doc: &mut PagedDocument,
    meta: &DocxCoreMetadata,
) -> Option<ParsedTimestamp> {
    let info = doc.info_mut();
    if info.title.is_none()
        && let Some(ref title) = meta.title
    {
        info.title = Some(title.as_str().into());
    }
    if info.author.is_empty() && !meta.authors.is_empty() {
        info.author = meta.authors.iter().map(|a| a.as_str().into()).collect();
    }
    if info.description.is_none()
        && let Some(ref subject) = meta.subject
    {
        info.description = Some(subject.as_str().into());
    }
    if info.keywords.is_empty() && !meta.keywords.is_empty() {
        info.keywords = meta.keywords.iter().map(|k| k.as_str().into()).collect();
    }
    meta.modified.or(meta.created)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_heights_follow_page_numbers_and_constrain_body_flow() {
        use typst::layout::{Frame, FrameItem};

        fn rectangles(frame: &Frame, y: f64, rows: &mut Vec<i32>) {
            for (point, item) in frame.items() {
                let top = y + point.y.to_pt();
                match item {
                    FrameItem::Group(group) => rectangles(&group.frame, top, rows),
                    FrameItem::Shape(..) => rows.push(top.round() as i32),
                    _ => {}
                }
            }
        }

        let source = r##"
#set page(width: 100pt, height: 120pt, margin: 10pt)
#let row = block(width: 20pt, height: 20pt, above: 0pt, below: 0pt, fill: red)
#counter(page).update(8)
#metadata("sec-start-0") <sec-start-0>
#metadata("dc-header-tops:50:10:8")
#metadata("dc-first-mar:30:10")
#for i in range(10) { row }
#pagebreak()
#row
#pagebreak()
#metadata("sec-start-1") <sec-start-1>
#row
"##;
        let document = SharedTypstEnv::init()
            .compile_to_document(source.into(), HashMap::new(), &[], 15, 0.0)
            .expect("layout with alternating headers");
        let observed: Vec<_> = document.pages().iter().map(|page| {
            let mut rows = Vec::new();
            rectangles(&page.frame, 0.0, &mut rows);
            (page.number, rows)
        }).collect();
        assert_eq!(observed, vec![
            (8, vec![30, 50, 70, 90]), (9, vec![50, 70, 90]),
            (10, vec![10, 30, 50]), (11, vec![50]), (12, vec![10]),
        ]);
    }

    #[test]
    fn evict_cache_allows_clean_recompilation_with_custom_hyph_zone() {
        let env = SharedTypstEnv::init();
        let src = "#set page(width: 210mm, height: 297mm)\n= Тест\nПроверка кэша и зоны переноса.".to_string();
        let (pdf1, p1) = env
            .compile_to_pdf_with_options(src.clone(), HashMap::new(), 15, 0.0)
            .expect("first compile with hyph_zone=0 must succeed");
        assert!(pdf1.starts_with(b"%PDF-1.") && p1 == 1);

        SharedTypstEnv::evict_cache(0);

        let (pdf2, p2) = env
            .compile_to_pdf_with_options(src, HashMap::new(), 12, 17.85)
            .expect("second compile after evict_cache(0) must succeed");
        assert!(pdf2.starts_with(b"%PDF-1.") && p2 == 1);
    }

    #[test]
    fn compile_to_pdf_with_options_returns_clean_error_on_invalid_typst() {
        let env = SharedTypstEnv::init();
        let res = env.compile_to_pdf_with_options(
            "#let x = (1 + ".to_string(),
            HashMap::new(),
            15,
            17.85,
        );
        assert!(res.is_err(), "broken Typst syntax must return Err, not panic");
    }

    #[test]
    fn world_word_cfg_does_not_mutate_main_source_and_overrides_comment_prefix() {
        let env = SharedTypstEnv::init();
        // Начинаем исходник с фейкового префикса // dc-word-cfg:15:17.85 —
        // реальная конфигурация из аргументов (compat=11, hz=0.0) должна читаться
        // из виртуального файла MemoryWorld и не игнорироваться.
        let src = format!(
            "// dc-word-cfg:15:17.85\n\
#set page(width: 595.3pt, height: 841.9pt, margin: (left: 85.05pt, right: 35.35pt, top: 38.2pt, bottom: 35.45pt))\n\
#set text(font: {TEST_PORTABLE_FONT}, lang: \"ru\", size: 12pt, hyphenate: true)\n\
#set par(justify: true, linebreaks: \"simple\")\n\
отклонения геометрической формы важно выявлять на ранних стадиях. Контурно-геометрические методы устойчивы к изменению освещенности. \
Статистическая оценка распределения отклонений позволяет своевременно обнаруживать нестандартные геометрические искажения на поверхностях."
        );

        let (pdf_11, p11) = env
            .compile_to_pdf_with_options(src.clone(), HashMap::new(), 11, 0.0)
            .expect("compat 11 compile must succeed");
        let (pdf_15, p15) = env
            .compile_to_pdf_with_options(src.clone(), HashMap::new(), 15, 0.0)
            .expect("compat 15 compile must succeed");
        assert_eq!(p11, 1);
        assert_eq!(p15, 1);
        assert_ne!(
            pdf_11, pdf_15,
            "virtual world config must override any user '// dc-word-cfg:' comment prefix"
        );

        // Проверяем, что main_source не сдвигает строки: sys.inputs / read("document.typ")
        // возвращает ровно переданные строки без синтетического префикса.
        let probe = "line1\nline2\n#assert.eq(read(\"document.typ\").split(\"\\n\").at(0), \"line1\")"
            .to_string();
        let (_, pages) = env
            .compile_to_pdf_with_options(probe, HashMap::new(), 15, 17.85)
            .expect("main document.typ first line must remain untouched (no +1 line shift)");
        assert_eq!(pages, 1);
    }

    #[test]
    fn gdi_quant_is_deterministic_across_parallel_rayon_threads() {
        use rayon::prelude::*;

        let env_q = SharedTypstEnv::init_with_options(EnvOptions {
            gdi_mode: Some("quant".to_string()),
            ..EnvOptions::default()
        });
        let env_off = SharedTypstEnv::init_with_options(EnvOptions {
            gdi_mode: Some("off".to_string()),
            ..EnvOptions::default()
        });
        let para = "Проверка детерминизма GDI QuantGrid на множестве строк и параллельных потоков rayon. ".repeat(35);
        let src = format!(
            "#set document(date: none)\n\
             #set page(width: 595.3pt, height: 841.9pt, margin: 56pt)\n\
             #set text(font: (\"Times New Roman\", \"Liberation Serif\"), size: 12pt, lang: \"ru\")\n\
             #set par(justify: true, linebreaks: \"simple\")\n\
             {para}"
        );

        let (single_q, _) = env_q
            .compile_to_pdf_with_options(src.clone(), HashMap::new(), 15, 17.85)
            .expect("single quant compile must succeed");
        let (single_off, _) = env_off
            .compile_to_pdf_with_options(src.clone(), HashMap::new(), 15, 17.85)
            .expect("single off compile must succeed");

        let parallel_pdfs: Vec<Vec<u8>> = (0..8)
            .into_par_iter()
            .map(|_| {
                env_q
                    .compile_to_pdf_with_options(src.clone(), HashMap::new(), 15, 17.85)
                    .expect("parallel quant compile must succeed")
                    .0
            })
            .collect();
        for (idx, pdf) in parallel_pdfs.iter().enumerate() {
            assert_eq!(
                pdf, &single_q,
                "parallel quant run #{idx} must match single-thread quant PDF byte-for-byte"
            );
        }

        // На Windows с системным Times New Roman QuantGrid обязан реально применяться
        // (не откатываться к Off на worker-потоках Typst).
        #[cfg(windows)]
        assert_ne!(
            single_q, single_off,
            "QuantGrid must actually affect Times New Roman glyph advances even across Typst worker threads"
        );
        #[cfg(not(windows))]
        let _ = single_off;
    }

    #[cfg(windows)]
    #[test]
    fn windows_static_segoe_and_fallback_metrics_match_word() {
        let env = SharedTypstEnv::init();
        let book = env.fonts.book();
        if let Some(id) = book.select("Segoe UI", typst::text::FontVariant::default()) {
            let info = book.info(id).expect("selected Segoe UI info");
            assert!(
                !info.flags.contains(typst::text::FontFlags::VARIABLE),
                "Segoe UI must resolve to static segoeui.ttf, not variable SegUIVar.ttf"
            );
        }
        // U+2011 non-breaking hyphen in Arial must not inflate line height via Libertinus fallback.
        let measure_src = |line: &str| {
            format!(
                "#set page(width: 400pt, height: 200pt, margin: 20pt)\n\
                 #set par(leading: 2pt, spacing: 2pt)\n\
                 #text(font: \"Arial\", size: 12pt)[{line}]\n\
                 #context {{ let y = here().position().y; [#metadata(str(y.pt()))<y-end>] }}"
            )
        };
        let y_of = |src: String| -> f64 {
            fn max_text_y(frame: &typst::layout::Frame) -> f64 {
                let mut m = 0.0_f64;
                for (p, item) in frame.items() {
                    match item {
                        typst::layout::FrameItem::Text(_) => {
                            m = m.max(p.y.to_pt());
                        }
                        typst::layout::FrameItem::Group(g) => {
                            let sub = max_text_y(&g.frame);
                            if sub > 0.0 {
                                m = m.max(p.y.to_pt() + sub);
                            }
                        }
                        _ => {}
                    }
                }
                m
            }
            let doc = env
                .compile_to_document(src, HashMap::new(), &[], 15, 17.85)
                .expect("compile probe");
            max_text_y(&doc.pages()[0].frame)
        };
        let y_ascii = y_of(measure_src("IMPORTANT - NOTICE"));
        let y_nbh = y_of(measure_src("IMPORTANT \u{2011} NOTICE"));
        assert!(
            (y_nbh - y_ascii).abs() < 0.05,
            "U+2011 line height diverged from ASCII hyphen: {y_nbh} vs {y_ascii}"
        );
        // Missing U+2217 in Calibri superscript must not inflate height via Libertinus Serif.
        let y_plain = y_of(
            "#set page(width: 400pt, height: 200pt, margin: 20pt)\n\
             #text(font: \"Cambria\", size: 14pt, weight: \"bold\")[Title ]#super(baseline: -0.26em, size: 0.65em)[#text(font: \"Calibri\", size: 14pt, weight: \"bold\", \"*\")]"
                .to_string(),
        );
        let y_ast = y_of(
            "#set page(width: 400pt, height: 200pt, margin: 20pt)\n\
             #text(font: \"Cambria\", size: 14pt, weight: \"bold\")[Title ]#super(baseline: -0.26em, size: 0.65em)[#text(font: \"Calibri\", size: 14pt, weight: \"bold\", \"\u{2217}\")]"
                .to_string(),
        );
        assert!(
            (y_ast - y_plain).abs() < 0.05,
            "U+2217 superscript inflated line height: {y_ast} vs {y_plain}"
        );
        // PUA codepoint U+F035 in Times New Roman must not pull random user icon fonts (Phosphor).
        let y_tnr = y_of(
            "#set page(width: 400pt, height: 200pt, margin: 20pt)\n\
             #text(font: \"Times New Roman\", size: 11pt)[Normal text]"
                .to_string(),
        );
        let y_pua = y_of(
            "#set page(width: 400pt, height: 200pt, margin: 20pt)\n\
             #text(font: \"Times New Roman\", size: 11pt)[Normal \u{F035} text]"
                .to_string(),
        );
        assert!(
            (y_pua - y_tnr).abs() < 0.1,
            "PUA fallback inflated Times New Roman line height: {y_pua} vs {y_tnr}"
        );
    }

    #[test]
    fn parses_docx_core_xml_metadata_and_timestamps() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
  xmlns:dc="http://purl.org/dc/elements/1.1/"
  xmlns:dcterms="http://purl.org/dc/terms/"
  xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dc:title>  Annual Technical Report  </dc:title>
  <dc:subject>Systems Architecture</dc:subject>
  <dc:description>Fallback description</dc:description>
  <dc:creator>Alice Smith; Bob Jones</dc:creator>
  <cp:keywords>rust, pdf; layout</cp:keywords>
  <dcterms:created xsi:type="dcterms:W3CDTF">2024-03-10T08:15:30Z</dcterms:created>
  <dcterms:modified xsi:type="dcterms:W3CDTF">2025-07-19T14:22:05+03:00</dcterms:modified>
</cp:coreProperties>"#;
        let meta = parse_core_xml_bytes(xml);
        assert_eq!(meta.title.as_deref(), Some("Annual Technical Report"));
        assert_eq!(meta.authors, vec!["Alice Smith", "Bob Jones"]);
        assert_eq!(meta.subject.as_deref(), Some("Systems Architecture"));
        assert_eq!(meta.keywords, vec!["rust", "pdf", "layout"]);
        assert_eq!(
            meta.created,
            Some(ParsedTimestamp {
                year: 2024,
                month: 3,
                day: 10,
                hour: 8,
                minute: 15,
                second: 30,
                offset_minutes: 0,
            })
        );
        assert_eq!(
            meta.modified,
            Some(ParsedTimestamp {
                year: 2025,
                month: 7,
                day: 19,
                hour: 14,
                minute: 22,
                second: 5,
                offset_minutes: 180,
            })
        );

        let fallback_desc = br#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:subject>  </dc:subject><dc:description>Only Description</dc:description></cp:coreProperties>"#;
        let meta2 = parse_core_xml_bytes(fallback_desc);
        assert_eq!(meta2.subject.as_deref(), Some("Only Description"));

        assert_eq!(
            parse_env_override_timestamp(None, Some("1700000000")),
            Some(ParsedTimestamp {
                year: 2023,
                month: 11,
                day: 14,
                hour: 22,
                minute: 13,
                second: 20,
                offset_minutes: 0,
            })
        );
        assert_eq!(
            parse_env_override_timestamp(Some("2025-01-02"), Some("1700000000")),
            Some(ParsedTimestamp {
                year: 2025,
                month: 1,
                day: 2,
                hour: 0,
                minute: 0,
                second: 0,
                offset_minutes: 0,
            })
        );
    }

    #[test]
    fn compile_to_pdf_for_docx_embeds_core_xml_metadata_and_pdf_a_xmp() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let tmp_docx = std::env::temp_dir().join(format!(
            "directcore_core_meta_test_{}.docx",
            std::process::id()
        ));
        {
            let f = std::fs::File::create(&tmp_docx).expect("create temp docx");
            let mut z = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            z.start_file("docProps/core.xml", opts).unwrap();
            z.write_all(
                br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
  xmlns:dc="http://purl.org/dc/elements/1.1/"
  xmlns:dcterms="http://purl.org/dc/terms/"
  xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dc:title>Quarterly Review 2025</dc:title>
  <dc:subject>Financial Summary</dc:subject>
  <dc:creator>Elena Petrova</dc:creator>
  <cp:keywords>finance, audit</cp:keywords>
  <dcterms:created xsi:type="dcterms:W3CDTF">2025-04-01T09:00:00Z</dcterms:created>
  <dcterms:modified xsi:type="dcterms:W3CDTF">2025-05-12T16:30:45Z</dcterms:modified>
</cp:coreProperties>"#,
            )
            .unwrap();
            z.finish().unwrap();
        }

        let env = SharedTypstEnv::init();
        let src = "#set page(width: 210mm, height: 297mm)\nHello metadata test.".to_string();
        for pdf_a in [false, true] {
            let (pdf, pages) = env
                .compile_to_pdf_for_docx(
                    &tmp_docx,
                    src.clone(),
                    HashMap::new(),
                    &[],
                    15,
                    17.85,
                    pdf_a,
                )
                .expect("compile_to_pdf_for_docx must succeed");
            assert_eq!(pages, 1);
            let lossy = String::from_utf8_lossy(&pdf);
            assert!(lossy.contains("Quarterly Review 2025"), "missing Title (pdf_a={pdf_a})");
            assert!(lossy.contains("Elena Petrova"), "missing Author (pdf_a={pdf_a})");
            assert!(lossy.contains("Financial Summary"), "missing Subject (pdf_a={pdf_a})");
            assert!(lossy.contains("finance, audit"), "missing Keywords (pdf_a={pdf_a})");
            assert!(
                lossy.contains("D:20250512163045Z") || lossy.contains("2025-05-12T16:30:45Z"),
                "missing real core.xml date (pdf_a={pdf_a})"
            );
            assert!(
                !lossy.contains("D:20261128"),
                "hardcoded 2026-11-28 date leaked (pdf_a={pdf_a})"
            );
        }
        let _ = std::fs::remove_file(&tmp_docx);
    }

    #[test]
    fn pdf_text_layer_strips_synthetic_zwsp_and_wj_without_shifting_layout() {
        let env = SharedTypstEnv::init();
        let header = format!(
            "#set document(date: datetime(year: 2025, month: 6, day: 1))\n\
            #set page(width: 210mm, height: 297mm, margin: 20mm)\n\
            #set text(font: {TEST_PORTABLE_FONT}, kerning: false, ligatures: false)\n"
        );
        let clean_src = format!(
            "{header}#\"Phone: 918-555-0133, Law: 152-FZ, Protocol: IPsec/IKEv2, URL: https://example.org/data/file/report.pdf\""
        );
        let dirty_src = format!(
            "{header}#\"Phone: 918-\u{200B}555-\u{200B}0133, Law: 152-\u{200B}FZ, Protocol: IPsec/\u{2060}IKEv2, URL: https://example.org/d\u{200B}a\u{200B}t\u{200B}a\u{200B}/\u{200B}f\u{200B}i\u{200B}l\u{200B}e/report.pdf\""
        );

        for pdf_a in [false, true] {
            let (pdf_clean, p1) = env
                .compile_to_pdf_full(clean_src.clone(), HashMap::new(), &[], 15, 17.85, pdf_a)
                .expect("clean compile");
            let (pdf_dirty, p2) = env
                .compile_to_pdf_full(dirty_src.clone(), HashMap::new(), &[], 15, 17.85, pdf_a)
                .expect("dirty compile must succeed with zero NoCodepointMapping errors");
            assert_eq!(p1, 1);
            assert_eq!(p2, 1);
            assert_eq!(
                pdf_dirty, pdf_clean,
                "PDF with synthetic U+200B/U+2060 must match clean PDF byte-for-byte (pdf_a={pdf_a})"
            );
        }
    }

    /// Декодирует PDF-строку из literal `(...)` или hex `<...>` (ASCII / PDFDocEncoding / UTF-16BE BOM).
    fn decode_pdf_string_at(pdf: &[u8], start: usize) -> Option<(String, usize)> {
        let mut i = start;
        while i < pdf.len() && pdf[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= pdf.len() {
            return None;
        }
        let raw_bytes: Vec<u8>;
        let end_idx: usize;
        if pdf[i] == b'<' {
            i += 1;
            let mut hex = Vec::new();
            while i < pdf.len() && pdf[i] != b'>' {
                if !pdf[i].is_ascii_whitespace() {
                    hex.push(pdf[i]);
                }
                i += 1;
            }
            if hex.len() % 2 == 1 {
                hex.push(b'0');
            }
            let mut out = Vec::with_capacity(hex.len() / 2);
            for pair in hex.chunks_exact(2) {
                let s = std::str::from_utf8(pair).ok()?;
                out.push(u8::from_str_radix(s, 16).ok()?);
            }
            raw_bytes = out;
            end_idx = (i + 1).min(pdf.len());
        } else if pdf[i] == b'(' {
            i += 1;
            let mut out = Vec::new();
            let mut depth = 1usize;
            while i < pdf.len() && depth > 0 {
                let b = pdf[i];
                if b == b'\\' {
                    i += 1;
                    if i >= pdf.len() {
                        break;
                    }
                    let esc = pdf[i];
                    match esc {
                        b'n' => {
                            out.push(b'\n');
                            i += 1;
                        }
                        b'r' => {
                            out.push(b'\r');
                            i += 1;
                        }
                        b't' => {
                            out.push(b'\t');
                            i += 1;
                        }
                        b'b' => {
                            out.push(0x08);
                            i += 1;
                        }
                        b'f' => {
                            out.push(0x0C);
                            i += 1;
                        }
                        b'(' | b')' | b'\\' => {
                            out.push(esc);
                            i += 1;
                        }
                        b'\r' => {
                            i += 1;
                            if i < pdf.len() && pdf[i] == b'\n' {
                                i += 1;
                            }
                        }
                        b'\n' => {
                            i += 1;
                        }
                        b'0'..=b'7' => {
                            let mut val = (esc - b'0') as u32;
                            i += 1;
                            for _ in 0..2 {
                                if i < pdf.len() && (b'0'..=b'7').contains(&pdf[i]) {
                                    val = (val << 3) | ((pdf[i] - b'0') as u32);
                                    i += 1;
                                } else {
                                    break;
                                }
                            }
                            out.push((val & 0xFF) as u8);
                        }
                        _ => {
                            out.push(esc);
                            i += 1;
                        }
                    }
                } else if b == b'(' {
                    depth += 1;
                    out.push(b);
                    i += 1;
                } else if b == b')' {
                    depth -= 1;
                    if depth > 0 {
                        out.push(b);
                    }
                    i += 1;
                } else {
                    out.push(b);
                    i += 1;
                }
            }
            raw_bytes = out;
            end_idx = i;
        } else {
            return None;
        }

        let decoded = if raw_bytes.len() >= 2 && raw_bytes[0] == 0xFE && raw_bytes[1] == 0xFF {
            let units: Vec<u16> = raw_bytes[2..]
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        } else {
            String::from_utf8_lossy(&raw_bytes).into_owned()
        };
        Some((decoded, end_idx))
    }

    #[derive(Debug, PartialEq)]
    struct ParsedOutlineItem {
        title: String,
        count: Option<i32>,
        xyz: (f32, f32),
        children: Vec<ParsedOutlineItem>,
    }

    fn find_pdf_object<'a>(pdf: &'a [u8], obj_num: u32) -> Option<&'a [u8]> {
        let header = format!("{obj_num} 0 obj");
        let needle = header.as_bytes();
        let mut pos = 0usize;
        while let Some(rel) = pdf[pos..].windows(needle.len()).position(|w| w == needle) {
            let start = pos + rel;
            let boundary_ok = start == 0 || matches!(pdf[start - 1], b'\n' | b'\r' | b' ');
            let after = start + needle.len();
            let after_ok = after < pdf.len() && pdf[after].is_ascii_whitespace();
            if boundary_ok && after_ok {
                let end_needle = b"endobj";
                let end_rel = pdf[after..]
                    .windows(end_needle.len())
                    .position(|w| w == end_needle)?;
                return Some(&pdf[after..after + end_rel]);
            }
            pos = after;
        }
        None
    }

    fn parse_ref_field(obj: &[u8], key: &str) -> Option<u32> {
        let text = String::from_utf8_lossy(obj);
        let re = regex::Regex::new(&format!(r"{key}\s+(\d+)\s+0\s+R")).ok()?;
        re.captures(&text)?.get(1)?.as_str().parse().ok()
    }

    fn parse_i32_field(obj: &[u8], key: &str) -> Option<i32> {
        let text = String::from_utf8_lossy(obj);
        let re = regex::Regex::new(&format!(r"{key}\s+(-?\d+)")).ok()?;
        re.captures(&text)?.get(1)?.as_str().parse().ok()
    }

    fn parse_outline_title(obj: &[u8]) -> Option<String> {
        let needle = b"/Title";
        let pos = obj.windows(needle.len()).position(|w| w == needle)?;
        decode_pdf_string_at(obj, pos + needle.len()).map(|(s, _)| s)
    }

    fn parse_outline_chain(pdf: &[u8], first_id: u32) -> Vec<ParsedOutlineItem> {
        let xyz_re = regex::Regex::new(r"/XYZ\s+([0-9.\-]+)\s+([0-9.\-]+)\s+(?:null|[0-9.\-]+)").unwrap();
        let mut items = Vec::new();
        let mut cur = Some(first_id);
        let mut guard = 0usize;
        while let Some(id) = cur {
            guard += 1;
            assert!(guard < 1024, "cycle detected in PDF /Outlines chain");
            let obj = find_pdf_object(pdf, id).expect("outline item object must exist");
            let title = parse_outline_title(obj).expect("outline item must have /Title");
            let count = parse_i32_field(obj, "/Count");
            let dest_id = parse_ref_field(obj, "/Dest").expect("outline item must have /Dest");
            let dest_obj = find_pdf_object(pdf, dest_id).expect("destination object must exist");
            let dest_str = String::from_utf8_lossy(dest_obj);
            let caps = xyz_re
                .captures(&dest_str)
                .unwrap_or_else(|| panic!("expected /XYZ destination in {dest_str}"));
            let xyz = (
                caps[1].parse::<f32>().expect("xyz x"),
                caps[2].parse::<f32>().expect("xyz y"),
            );
            let children = parse_ref_field(obj, "/First")
                .map(|child_first| parse_outline_chain(pdf, child_first))
                .unwrap_or_default();
            items.push(ParsedOutlineItem {
                title,
                count,
                xyz,
                children,
            });
            cur = parse_ref_field(obj, "/Next");
        }
        items
    }

    fn parse_pdf_outline_tree(pdf: &[u8]) -> Option<(i32, Vec<ParsedOutlineItem>)> {
        let lossy = String::from_utf8_lossy(pdf);
        let re = regex::Regex::new(r"/Outlines\s+(\d+)\s+0\s+R").ok()?;
        let root_id: u32 = re.captures(&lossy)?.get(1)?.as_str().parse().ok()?;
        let root_obj = find_pdf_object(pdf, root_id)?;
        let root_count = parse_i32_field(root_obj, "/Count").unwrap_or(0);
        let children = parse_ref_field(root_obj, "/First")
            .map(|first_id| parse_outline_chain(pdf, first_id))
            .unwrap_or_default();
        Some((root_count, children))
    }

    fn flatten_outline_titles(items: &[ParsedOutlineItem], out: &mut Vec<String>) {
        for item in items {
            out.push(item.title.clone());
            flatten_outline_titles(&item.children, out);
        }
    }

    fn collect_outline_xyz(items: &[ParsedOutlineItem], out: &mut Vec<(f32, f32)>) {
        for item in items {
            out.push(item.xyz);
            collect_outline_xyz(&item.children, out);
        }
    }

    #[test]
    fn pdf_outline_markers_produce_valid_hierarchy_unicode_xyz_and_pdf_a2b() {
        let env = SharedTypstEnv::init();
        let src = r##"
#set document(date: datetime(year: 2025, month: 6, day: 1))
#set page(width: 595.3pt, height: 841.9pt, margin: 56pt)
#set text(size: 12pt)

#align(center)[#metadata(("dc-pdf-outline", 1, 1, "Глава 1. Введение"))<dc-pdf-outline>Глава 1. Введение]
Вводный текст первой главы.

#metadata(("dc-pdf-outline", 2, 2, "Раздел 1.1: Архитектура"))<dc-pdf-outline>Раздел 1.1: Архитектура
Описание архитектуры.

#metadata(("dc-pdf-outline", 3, 3, "Подраздел 1.1.1 — Детали"))<dc-pdf-outline>Подраздел 1.1.1 — Детали
#metadata(("dc-pdf-outline", 1, 1, "ДУБЛЬ из table.header"))<dc-pdf-outline>Повторный заголовок.

#pagebreak()

#metadata(("dc-pdf-outline", 4, 2, "Раздел 1.2 (возврат L3->L2)"))<dc-pdf-outline>Раздел 1.2
Текст второго раздела.

#align(right)[#metadata(("dc-pdf-outline", 5, 1, "第2章 中文标题"))<dc-pdf-outline>Chapter 2]
#metadata(("dc-pdf-outline", 6, 3, "الفصل الثالث (пропуск L1->L3)"))<dc-pdf-outline>RTL skipped level
#metadata(("dc-pdf-outline", 7, 1, "   "))<dc-pdf-outline>
"##
        .to_string();

        for pdf_a in [false, true] {
            let (pdf, pages) = env
                .compile_to_pdf_full(src.clone(), HashMap::new(), &[], 15, 17.85, pdf_a)
                .expect("PDF with dc-pdf-outline markers must compile cleanly");
            assert_eq!(pages, 2);
            assert!(pdf.starts_with(b"%PDF-1."));

            let (root_count, roots) = parse_pdf_outline_tree(&pdf)
                .unwrap_or_else(|| panic!("PDF must contain valid /Outlines tree (pdf_a={pdf_a})"));

            // Корень /Outlines: Глава 1 (open: 1 + 2 = 3) + 第2章 (open: 1 + 1 = 2) = 5.
            assert_eq!(root_count, 5, "root /Count mismatch (pdf_a={pdf_a})");
            assert_eq!(roots.len(), 2, "expected 2 top-level L1 chapters (pdf_a={pdf_a})");

            // Глава 1 (open, /Count 2) -> [Раздел 1.1 (closed, /Count -1) -> [Подраздел 1.1.1], Раздел 1.2]
            assert_eq!(roots[0].title, "Глава 1. Введение");
            assert_eq!(roots[0].count, Some(2));
            assert_eq!(roots[0].children.len(), 2);
            assert_eq!(roots[0].children[0].title, "Раздел 1.1: Архитектура");
            assert_eq!(roots[0].children[0].count, Some(-1));
            assert_eq!(roots[0].children[0].children.len(), 1);
            assert_eq!(roots[0].children[0].children[0].title, "Подраздел 1.1.1 — Детали");
            assert_eq!(roots[0].children[0].children[0].count, None);
            assert_eq!(roots[0].children[1].title, "Раздел 1.2 (возврат L3->L2)");
            assert_eq!(roots[0].children[1].count, None);

            // 第2章 (open, /Count 1) -> [الفصل الثالث (пропуск L1->L3)]
            assert_eq!(roots[1].title, "第2章 中文标题");
            assert_eq!(roots[1].count, Some(1));
            assert_eq!(roots[1].children.len(), 1);
            assert_eq!(roots[1].children[0].title, "الفصل الثالث (пропуск L1->L3)");
            assert_eq!(roots[1].children[0].count, None);

            // Проверка полного плоского порядка (дубль seq=1 и пустой seq=7 отброшены).
            let mut flat_titles = Vec::new();
            flatten_outline_titles(&roots, &mut flat_titles);
            assert_eq!(
                flat_titles,
                vec![
                    "Глава 1. Введение",
                    "Раздел 1.1: Архитектура",
                    "Подраздел 1.1.1 — Детали",
                    "Раздел 1.2 (возврат L3->L2)",
                    "第2章 中文标题",
                    "الفصل الثالث (пропуск L1->L3)",
                ],
                "outline traversal order mismatch (pdf_a={pdf_a})"
            );

            // Проверка всех XYZ destinations: строго x == 0 даже для align(center) и align(right).
            let mut xyzs = Vec::new();
            collect_outline_xyz(&roots, &mut xyzs);
            assert_eq!(xyzs.len(), 6);
            for (x, y) in &xyzs {
                assert!(
                    x.abs() < 1e-3,
                    "XYZ destination x must be 0.0 (got x={x}, y={y}, pdf_a={pdf_a})"
                );
                assert!(
                    *y >= 0.0 && *y <= 842.0,
                    "XYZ destination y out of page bounds (got y={y}, pdf_a={pdf_a})"
                );
            }

            if pdf_a {
                let lossy = String::from_utf8_lossy(&pdf);
                assert!(
                    lossy.contains("pdfaid:part") && lossy.contains("pdfaid:conformance"),
                    "PDF/A-2b XMP identification must remain intact with /Outlines"
                );
            }
        }
    }

    #[test]
    fn pdf_outline_markers_cause_zero_layout_shift() {
        use typst::layout::{Frame, FrameItem};

        fn collect_visual_boxes(frame: &Frame, ox: f64, oy: f64, out: &mut Vec<(i64, i64, i64, i64)>) {
            for (pt, item) in frame.items() {
                let x = ox + pt.x.to_pt();
                let y = oy + pt.y.to_pt();
                match item {
                    FrameItem::Group(g) => collect_visual_boxes(&g.frame, x, y, out),
                    FrameItem::Text(t) => {
                        out.push((
                            (x * 1000.0).round() as i64,
                            (y * 1000.0).round() as i64,
                            (t.width().to_pt() * 1000.0).round() as i64,
                            (t.size.to_pt() * 1000.0).round() as i64,
                        ));
                    }
                    FrameItem::Shape(_, _) => {
                        out.push(((x * 1000.0).round() as i64, (y * 1000.0).round() as i64, 0, 0));
                    }
                    _ => {}
                }
            }
        }

        let env = SharedTypstEnv::init();
        let plain_src = r##"
#set page(width: 595.3pt, height: 841.9pt, margin: 56pt)
#set text(size: 12pt)
#align(center)[Глава 1. Заголовок без маркера]
Обычный абзац текста с переносами и несколькими словами для точной проверки геометрии.
#table(columns: 2, [Заголовок таблицы], [Значение])
"##
        .to_string();
        let marked_src = r##"
#set page(width: 595.3pt, height: 841.9pt, margin: 56pt)
#set text(size: 12pt)
#align(center)[#metadata(("dc-pdf-outline", 1, 1, "Глава 1. Заголовок без маркера"))<dc-pdf-outline>Глава 1. Заголовок без маркера]
Обычный абзац текста с переносами и несколькими словами для точной проверки геометрии.
#table(columns: 2, [#metadata(("dc-pdf-outline", 2, 2, "Заголовок таблицы"))<dc-pdf-outline>Заголовок таблицы], [Значение])
"##
        .to_string();

        let doc_plain = env
            .compile_to_document(plain_src, HashMap::new(), &[], 15, 17.85)
            .expect("plain doc");
        let doc_marked = env
            .compile_to_document(marked_src, HashMap::new(), &[], 15, 17.85)
            .expect("marked doc");

        assert_eq!(doc_plain.pages().len(), doc_marked.pages().len());
        let mut boxes_plain = Vec::new();
        let mut boxes_marked = Vec::new();
        collect_visual_boxes(&doc_plain.pages()[0].frame, 0.0, 0.0, &mut boxes_plain);
        collect_visual_boxes(&doc_marked.pages()[0].frame, 0.0, 0.0, &mut boxes_marked);
        assert_eq!(
            boxes_plain, boxes_marked,
            "outline metadata markers must cause strictly 0.00 pt layout shift"
        );
    }

    #[test]
    fn clean_typst_without_dc_outline_markers_preserves_native_headings() {
        let env = SharedTypstEnv::init();
        let src = "#set page(width: 210mm, height: 297mm)\n= Native Heading One\nBody\n== Native Subheading\nMore text.".to_string();
        let (pdf, pages) = env
            .compile_to_pdf_full(src, HashMap::new(), &[], 15, 17.85, false)
            .expect("clean Typst PDF export");
        assert_eq!(pages, 1);
        let (_, roots) = parse_pdf_outline_tree(&pdf).expect("clean Typst must preserve /Outlines");
        let mut titles = Vec::new();
        flatten_outline_titles(&roots, &mut titles);
        assert_eq!(titles, vec!["Native Heading One", "Native Subheading"]);
    }

    #[test]
    fn parallel_rayon_pdf_export_isolates_thread_local_outline_override() {
        use rayon::prelude::*;

        let env = SharedTypstEnv::init();
        let cases: Vec<(String, Vec<String>)> = (0..8)
            .map(|idx| match idx % 3 {
                0 => {
                    let t1 = format!("Custom Alpha Doc {idx}");
                    let t2 = format!("Custom Beta Sub {idx}");
                    let src = format!(
                        "#set page(width: 210mm, height: 297mm)\n\
                         #metadata((\"dc-pdf-outline\", 1, 1, \"{t1}\"))<dc-pdf-outline>Heading {idx}\n\
                         #metadata((\"dc-pdf-outline\", 2, 2, \"{t2}\"))<dc-pdf-outline>Sub {idx}\n"
                    );
                    (src, vec![t1, t2])
                }
                1 => {
                    let t1 = format!("Native Typst Doc {idx}");
                    let src = format!("#set page(width: 210mm, height: 297mm)\n= {t1}\nBody {idx}.");
                    (src, vec![t1])
                }
                _ => {
                    let src = format!("#set page(width: 210mm, height: 297mm)\nPlain doc {idx} without headings.");
                    (src, Vec::new())
                }
            })
            .collect();

        // 24 параллельных экспорта на общем пуле rayon (8 документов x 3 повтора).
        let results: Vec<(usize, Vec<String>, bool)> = (0..24)
            .into_par_iter()
            .map(|run| {
                let idx = run % cases.len();
                let (pdf, _) = env
                    .compile_to_pdf_full(cases[idx].0.clone(), HashMap::new(), &[], 15, 17.85, false)
                    .expect("parallel export ok");
                match parse_pdf_outline_tree(&pdf) {
                    Some((_, roots)) => {
                        let mut titles = Vec::new();
                        flatten_outline_titles(&roots, &mut titles);
                        (idx, titles, true)
                    }
                    None => (idx, Vec::new(), false),
                }
            })
            .collect();

        for (idx, titles, has_outlines) in results {
            assert_eq!(
                titles, cases[idx].1,
                "parallel rayon outline leaked across threads for case #{idx}"
            );
            assert_eq!(
                has_outlines,
                !cases[idx].1.is_empty(),
                "unexpected /Outlines presence for case #{idx}"
            );
        }
    }
}
