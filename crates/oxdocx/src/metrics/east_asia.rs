//! Script-aware fallback for the optional open CJK font collection.
use super::{has_exact_font, is_pure_rust};

pub(crate) const CHINESE_CLOUD_FAMILIES: &[(&str, &[&str])] = &[
    ("STZhongsong", &["stzhongsong", "华文中宋", "華文中宋"]),
    ("STKaiti", &["stkaiti", "华文楷体", "華文楷體"]),
];

pub(crate) fn chinese_cloud_aliases(family: &str) -> impl Iterator<Item = &'static str> {
    CHINESE_CLOUD_FAMILIES
        .iter()
        .filter(move |(name, _)| family.eq_ignore_ascii_case(name))
        .flat_map(|(_, aliases)| aliases.iter().copied())
        .filter(move |alias| !family.eq_ignore_ascii_case(alias))
}

pub(crate) fn world_cjk_font(
    text: &str,
    language: Option<&str>,
    preferred: Option<&str>,
) -> Option<&'static str> {
    if !is_pure_rust() {
        return None;
    }
    let has_cjk_text = text.chars().any(world_cjk_character);
    if !has_cjk_text && !text.chars().any(|ch| ('\u{2460}'..='\u{2473}').contains(&ch)) {
        return None;
    }
    let name = family(text, language, preferred);
    // Standalone Japanese circled numbers use the full-width CJK face.
    if !has_cjk_text && name != "Noto Sans JP" {
        return None;
    }
    if name == "Noto Sans TC"
        && preferred.is_some_and(is_mingliu)
        && has_exact_font("Noto Serif TC")
    {
        return Some("Noto Serif TC");
    }
    if has_exact_font(name) {
        return Some(name);
    }
    if name == "Noto Sans TC" {
        return ["Noto Sans SC", "Noto Sans JP"]
            .into_iter()
            .find(|&cand| has_exact_font(cand));
    }
    None
}

fn is_mingliu(face: &str) -> bool {
    face.to_ascii_lowercase().contains("mingliu")
        || matches!(face.trim(), "新細明體" | "新细明体" | "細明體")
}

fn family(text: &str, language: Option<&str>, preferred: Option<&str>) -> &'static str {
    let language = language.unwrap_or_default();
    let locale = language
        .split(['-', '_'])
        .next()
        .unwrap_or_default();
    let preferred = preferred.unwrap_or_default().to_ascii_lowercase();
    if text
        .chars()
        .any(|ch| matches!(ch as u32, 0xac00..=0xd7af | 0x1100..=0x11ff | 0x3130..=0x318f))
    {
        return "Noto Sans KR";
    }
    if text
        .chars()
        .any(|ch| matches!(ch as u32, 0x3040..=0x30ff | 0x31f0..=0x31ff | 0xff66..=0xff9f))
    {
        return "Noto Sans JP";
    }

    // Han glyphs follow the visual family or East Asian locale. A Latin
    // document language does not determine the regional form of a Han glyph.
    if ["gulim", "batang", "gungsuh", "malgun", "noto sans kr", "바탕", "굴림", "궁서", "맑은"]
        .iter()
        .any(|name| preferred.contains(name))
    {
        "Noto Sans KR"
    } else if [
            "mincho",
            "meiryo",
            "ms gothic",
            "ms-gothic",
            "ms pgothic",
            "ms-pgothic",
            "ms ui gothic",
            "yu gothic",
            "yugothic",
            "noto sans jp",
            "\u{660e}\u{671d}",
            "ゴシック",
            "メイリオ",
        ]
        .iter()
        .any(|name| preferred.contains(name))
    {
        "Noto Sans JP"
    } else if [
            "jhenghei",
            "dfkai",
            "細明體",
            "正黑體",
            "標楷體",
            "noto sans tc",
        ]
        .iter().any(|name| preferred.contains(name))
        || is_mingliu(&preferred)
        || (locale.eq_ignore_ascii_case("zh") && language.split(['-', '_']).any(|subtag|
            ["Hant", "TW", "HK", "MO"].iter().any(|s| subtag.eq_ignore_ascii_case(s))))
    {
        "Noto Sans TC"
    } else if [
        "simsun", "simhei", "yahei", "dengxian", "kaiti", "fangsong",
        "宋体", "黑体", "微软雅黑", "等线", "楷体", "仿宋", "noto sans sc",
    ]
    .iter()
    .any(|name| preferred.contains(name))
    {
        "Noto Sans SC"
    } else if locale.eq_ignore_ascii_case("ko") {
        "Noto Sans KR"
    } else if locale.eq_ignore_ascii_case("ja") {
        "Noto Sans JP"
    } else {
        "Noto Sans SC"
    }
}

pub(crate) fn world_cjk_character(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x11ff | 0x203b | 0x2474..=0x2487 | 0x3000..=0x318f | 0x31a0..=0x31ff
            | 0x3400..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff | 0xff01..=0xff9f
            | 0x20000..=0x2fa1f
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_and_east_asia_preferences_select_the_open_family() {
        assert_eq!(family("\u{6f22}", Some("ja-JP"), None), "Noto Sans JP");
        assert_eq!(
            family("\u{6f22}", None, Some("Malgun Gothic")),
            "Noto Sans KR"
        );
        assert_eq!(family("\u{6f22}", Some("zh-CN"), None), "Noto Sans SC");
        assert_eq!(family("\u{6f22}", Some("zh-TW"), Some("新細明體")), "Noto Sans TC");
        assert_eq!(family("\u{6f22}", None, Some("PMingLiU-ExtB")), "Noto Sans TC");
        assert_eq!(family("\u{6f22}", Some("ja-JP"), Some("SimSun")), "Noto Sans SC");
        assert_eq!(family("\u{6f22}", Some("en-US"), Some("MS PGothic")), "Noto Sans JP");
        assert_eq!(family("\u{304b}", None, None), "Noto Sans JP");
        assert_eq!(family("\u{ac00}", None, None), "Noto Sans KR");
        assert!(world_cjk_character('\u{20000}'));
        assert!(!world_cjk_character('A'));
    }
}
