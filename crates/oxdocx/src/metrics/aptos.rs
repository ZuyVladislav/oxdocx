//! Font identities and metrics shared by Aptos and the OFL Intos family.
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Family {
    Text,
    Display,
    Narrow,
    Serif,
}

impl Family {
    pub(super) fn parse(low: &str) -> Option<Self> {
        match low {
            "aptos"
            | "aptos (body)"
            | "aptos regular"
            | "aptos-regular"
            | "aptos light"
            | "aptos-light"
            | "aptoslight"
            | "aptos semibold"
            | "aptos-semibold"
            | "aptossemibold"
            | "aptos extrabold"
            | "aptos-extrabold"
            | "aptosextrabold"
            | "aptos black"
            | "aptos-black"
            | "aptosblack" => Some(Self::Text),
            "aptos display" | "aptosdisplay" | "aptos (headings)" | "aptosdisplay-regular" => {
                Some(Self::Display)
            }
            "aptos narrow" | "aptosnarrow" | "aptosnarrow-regular" => Some(Self::Narrow),
            "aptos serif" | "aptosserif" | "aptosserif-regular" => Some(Self::Serif),
            _ => None,
        }
    }

    pub(super) fn is_weight_subfamily(low: &str) -> bool {
        matches!(
            low,
            "aptos light"
                | "aptos-light"
                | "aptoslight"
                | "aptos semibold"
                | "aptos-semibold"
                | "aptossemibold"
                | "aptos extrabold"
                | "aptos-extrabold"
                | "aptosextrabold"
                | "aptos black"
                | "aptos-black"
                | "aptosblack"
        )
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Text => "Aptos",
            Self::Display => "Aptos Display",
            Self::Narrow => "Aptos Narrow",
            Self::Serif => "Aptos Serif",
        }
    }

    pub(super) fn ms_files(self) -> &'static [&'static str] {
        match self {
            Self::Text => &[
                "aptos.ttf",
                "aptos-bold.ttf",
                "aptos-italic.ttf",
                "aptos-bolditalic.ttf",
                "aptos-regular.ttf",
            ],
            Self::Display => &[
                "aptos-display.ttf",
                "aptos-display-bold.ttf",
                "aptos-display-italic.ttf",
                "aptos-display-bolditalic.ttf",
                "aptosdisplay-regular.ttf",
            ],
            Self::Narrow => &[
                "aptos-narrow.ttf",
                "aptos-narrow-bold.ttf",
                "aptos-narrow-italic.ttf",
                "aptos-narrow-bolditalic.ttf",
                "aptosnarrow-regular.ttf",
            ],
            Self::Serif => &[
                "aptos-serif.ttf",
                "aptos-serif-bold.ttf",
                "aptos-serif-italic.ttf",
                "aptos-serif-bolditalic.ttf",
                "aptosserif-regular.ttf",
            ],
        }
    }

    pub(super) fn alternatives(self) -> &'static [&'static str] {
        match self {
            Self::Text => &[
                "Intos",
                "Calibri",
                "Carlito OpenText",
                "Carlito",
                "Liberation Sans",
                "DejaVu Sans",
            ],
            Self::Display => &[
                "Intos Display",
                "Calibri",
                "Carlito OpenDisplay",
                "Carlito",
                "Liberation Sans",
                "DejaVu Sans",
            ],
            Self::Narrow => &[
                "Intos Narrow",
                "Carlito OpenNarrow",
                "Liberation Sans Narrow",
                "Carlito",
                "Liberation Sans",
                "DejaVu Sans",
            ],
            Self::Serif => &[
                "Caladea OpenSerif",
                "Caladea",
                "Liberation Serif",
                "DejaVu Serif",
                "Cambria",
            ],
        }
    }
}

pub(super) fn open_files(low: &str) -> Option<&'static [&'static str]> {
    match low {
        "intos" => Some(&[
            "intos-regular.ttf",
            "intos-bold.ttf",
            "intos-italic.ttf",
            "intos-bolditalic.ttf",
        ]),
        "intos display" => Some(&[
            "intosdisplay-regular.ttf",
            "intosdisplay-bold.ttf",
            "intosdisplay-italic.ttf",
            "intosdisplay-bolditalic.ttf",
        ]),
        "intos narrow" => Some(&[
            "intosnarrow-regular.ttf",
            "intosnarrow-bold.ttf",
            "intosnarrow-italic.ttf",
            "intosnarrow-bolditalic.ttf",
        ]),
        "liberation sans narrow" => Some(&[
            "liberationsansnarrow-regular.ttf",
            "liberationsansnarrow-bold.ttf",
            "liberationsansnarrow-italic.ttf",
            "liberationsansnarrow-bolditalic.ttf",
        ]),
        _ => None,
    }
}

// Aptos Text, Display and Narrow use a 2048 UPM design grid with this OS/2
// typographic line box. This step still applies when the requested face and
// its matching Intos face are both absent.
pub(super) const WORD_LINE_RATIO: f64 = (1923.0 + 577.0) / 2048.0;

#[cfg(windows)]
pub(super) fn office_cloud_root() -> Option<&'static std::path::Path> {
    use std::sync::OnceLock;
    static CLOUD: OnceLock<Option<PathBuf>> = OnceLock::new();
    const OFFICE_CACHE: &str = r"Microsoft\FontCache\4\CloudFonts";
    CLOUD
        .get_or_init(|| {
            let current = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
            // Sandboxed runs virtualize LOCALAPPDATA. Read Aptos from the existing
            // Word cache in the user's actual profile when that cache is present.
            let profile = std::env::var_os("USERPROFILE")
                .map(|home| PathBuf::from(home).join(r"AppData\Local"));
            current
                .into_iter()
                .chain(profile)
                .map(|root| root.join(OFFICE_CACHE))
                .find(|root| root.is_dir())
        })
        .as_deref()
}

pub(super) fn native_cloud_dirs() -> Vec<PathBuf> {
    #[cfg(windows)]
    if let Some(root) = office_cloud_root() {
        return [Family::Text, Family::Display, Family::Narrow, Family::Serif]
            .into_iter()
            .map(|family| root.join(family.name()))
            .filter(|family| family.is_dir())
            .collect();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_styles_have_distinct_open_equivalents_and_same_line_box() {
        for (alias, name, open) in [
            ("aptos (body)", "Aptos", "Intos"),
            ("aptosdisplay", "Aptos Display", "Intos Display"),
            ("aptos narrow", "Aptos Narrow", "Intos Narrow"),
        ] {
            let family = Family::parse(alias).unwrap();
            assert_eq!((family.name(), family.alternatives()[0]), (name, open));
            assert_eq!(open_files(&open.to_ascii_lowercase()).unwrap().len(), 4);
        }
        assert!((WORD_LINE_RATIO - 1.220703125).abs() < f64::EPSILON);
    }

    #[test]
    fn weight_subfamilies_map_to_aptos_text_metrics_and_open_equivalents() {
        for alias in [
            "aptos light",
            "aptos semibold",
            "aptos extrabold",
            "aptos black",
        ] {
            let family = Family::parse(alias).expect("weight subfamily must parse");
            assert_eq!(family, Family::Text);
            assert!(Family::is_weight_subfamily(alias));
            assert_eq!(family.name(), "Aptos");
            assert_eq!(family.alternatives()[0], "Intos");
        }
        assert!(!Family::is_weight_subfamily("aptos"));
        assert!(!Family::is_weight_subfamily("aptos display"));
    }
}
