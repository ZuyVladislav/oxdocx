//! Built-in open-source fallback font bundle for zero-config headless execution.
//!
//! Includes metric-compatible open-source families (Liberation Serif/Sans/Mono,
//! Carlito, Caladea, and New Computer Modern Math) so standalone CLI binaries
//! render full text and OMML math out of the box even in minimal containers with
//! no system fonts installed and no `--font-dir` flag supplied.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

const BUNDLED_FONT_FILES: &[(&str, &[u8])] = &[
    ("Caladea-Regular.ttf", include_bytes!("../../../web/fonts/Caladea-Regular.ttf")),
    ("Caladea-Bold.ttf", include_bytes!("../../../web/fonts/Caladea-Bold.ttf")),
    ("Caladea-Italic.ttf", include_bytes!("../../../web/fonts/Caladea-Italic.ttf")),
    ("Caladea-BoldItalic.ttf", include_bytes!("../../../web/fonts/Caladea-BoldItalic.ttf")),
    ("Carlito-Regular.ttf", include_bytes!("../../../web/fonts/Carlito-Regular.ttf")),
    ("Carlito-Bold.ttf", include_bytes!("../../../web/fonts/Carlito-Bold.ttf")),
    ("Carlito-Italic.ttf", include_bytes!("../../../web/fonts/Carlito-Italic.ttf")),
    ("Carlito-BoldItalic.ttf", include_bytes!("../../../web/fonts/Carlito-BoldItalic.ttf")),
    ("LiberationMono-Regular.ttf", include_bytes!("../../../web/fonts/LiberationMono-Regular.ttf")),
    ("LiberationMono-Bold.ttf", include_bytes!("../../../web/fonts/LiberationMono-Bold.ttf")),
    ("LiberationMono-Italic.ttf", include_bytes!("../../../web/fonts/LiberationMono-Italic.ttf")),
    ("LiberationMono-BoldItalic.ttf", include_bytes!("../../../web/fonts/LiberationMono-BoldItalic.ttf")),
    ("LiberationSans-Regular.ttf", include_bytes!("../../../web/fonts/LiberationSans-Regular.ttf")),
    ("LiberationSans-Bold.ttf", include_bytes!("../../../web/fonts/LiberationSans-Bold.ttf")),
    ("LiberationSans-Italic.ttf", include_bytes!("../../../web/fonts/LiberationSans-Italic.ttf")),
    ("LiberationSans-BoldItalic.ttf", include_bytes!("../../../web/fonts/LiberationSans-BoldItalic.ttf")),
    ("LiberationSerif-Regular.ttf", include_bytes!("../../../web/fonts/LiberationSerif-Regular.ttf")),
    ("LiberationSerif-Bold.ttf", include_bytes!("../../../web/fonts/LiberationSerif-Bold.ttf")),
    ("LiberationSerif-Italic.ttf", include_bytes!("../../../web/fonts/LiberationSerif-Italic.ttf")),
    ("LiberationSerif-BoldItalic.ttf", include_bytes!("../../../web/fonts/LiberationSerif-BoldItalic.ttf")),
    ("NewCMMath-Regular.otf", include_bytes!("../../../web/fonts/NewCMMath-Regular.otf")),
];

static BUNDLED_FONT_PAIRS: OnceLock<Vec<(PathBuf, Arc<Vec<u8>>)>> = OnceLock::new();

pub(crate) fn bundled_font_pairs() -> &'static [(PathBuf, Arc<Vec<u8>>)] {
    BUNDLED_FONT_PAIRS.get_or_init(|| {
        BUNDLED_FONT_FILES
            .iter()
            .map(|(name, bytes)| {
                (
                    PathBuf::from(format!("mem://bundled/{name}")),
                    Arc::new(bytes.to_vec()),
                )
            })
            .collect()
    })
}
