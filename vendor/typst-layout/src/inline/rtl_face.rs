/// Windows line metrics from the typeface's OS/2 table, in design units.
/// The listed faces have zero external leading in the GDI line metric.
pub(crate) fn line_metrics(family: &str, bold: bool) -> Option<(f64, f64)> {
    let (ascent, descent) = if family.eq_ignore_ascii_case("Simplified Arabic") {
        (2416, if bold { 989 } else { 979 })
    } else if family.eq_ignore_ascii_case("Traditional Arabic") {
        if bold { (2095, 1044) } else { (2036, 1025) }
    } else if family.eq_ignore_ascii_case("Arabic Typesetting") {
        (1435, 899)
    } else if family.eq_ignore_ascii_case("Sakkal Majalla") {
        (1810, 1050)
    } else if family.eq_ignore_ascii_case("David") {
        (1505, 510)
    } else if family.eq_ignore_ascii_case("FrankRuehl") || family.eq_ignore_ascii_case("Frank Ruehl") {
        (1462, 442)
    } else {
        return None;
    };
    Some((f64::from(ascent) / 2048.0, f64::from(descent) / 2048.0))
}

/// Typographic OS/2 ascent/descent (in em) matching `read_face_metrics` on Windows.
#[allow(dead_code)]
pub(crate) fn typo_metrics(family: &str, bold: bool) -> Option<(f64, f64)> {
    let (ascent, descent) = if family.eq_ignore_ascii_case("Simplified Arabic") {
        (2416, if bold { 989 } else { 979 })
    } else if family.eq_ignore_ascii_case("Traditional Arabic") {
        if bold { (2095, 1044) } else { (2036, 1025) }
    } else if family.eq_ignore_ascii_case("Arabic Typesetting") {
        (1081, 700)
    } else if family.eq_ignore_ascii_case("Sakkal Majalla") {
        (1395, 653)
    } else if family.eq_ignore_ascii_case("David")
        || family.eq_ignore_ascii_case("FrankRuehl")
        || family.eq_ignore_ascii_case("Frank Ruehl")
    {
        (1505, 543)
    } else {
        return None;
    };
    Some((f64::from(ascent) / 2048.0, f64::from(descent) / 2048.0))
}
