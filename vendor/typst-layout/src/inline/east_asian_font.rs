/// Resolve the English and Japanese names of the legacy MS Japanese families.
pub(crate) fn ms_japanese_family(name: &str) -> Option<&'static str> {
    let name = name.trim();
    let mut chars = name.chars();
    if !matches!(chars.next(), Some('M' | 'm' | 'Ｍ' | 'ｍ'))
        || !matches!(chars.next(), Some('S' | 's' | 'Ｓ' | 'ｓ'))
    {
        return None;
    }
    let suffix: String = chars
        .filter(|ch| !ch.is_whitespace() && *ch != '-')
        .map(|ch| match ch {
            'Ａ'..='Ｚ' | 'ａ'..='ｚ' => ((ch as u32 - 0xfee0) as u8 as char).to_ascii_lowercase(),
            _ => ch.to_ascii_lowercase(),
        })
        .collect();
    match suffix.as_str() {
        "gothic" | "ゴシック" => Some("MS Gothic"),
        "pgothic" | "pゴシック" => Some("MS PGothic"),
        "uigothic" => Some("MS UI Gothic"),
        "mincho" | "明朝" => Some("MS Mincho"),
        "pmincho" | "p明朝" => Some("MS PMincho"),
        _ => None,
    }
}
