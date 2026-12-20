// Arabic combined GPOS kern + GSUB contextual advance deltas across 7 Arabic typefaces.
// Binary format: sorted 6-byte little-endian records (first_form: u16, second_form: u16, delta_2048: i16).
// Profiles:
//   0: Simplified Arabic Regular   1: Simplified Arabic Bold
//   2: Traditional Arabic Regular  3: Traditional Arabic Bold
//   4: Arabic Typesetting Regular
//   5: Sakkal Majalla Regular      6: Sakkal Majalla Bold

pub const ARABIC_KERN_BYTES: &[u8] = include_bytes!("rtl_arabic_kern.bin");

pub const ARABIC_KERN_RANGES: [(usize, usize); 7] = [
    (0, 5385),
    (5385, 5448),
    (10833, 3547),
    (14380, 3546),
    (17926, 4638),
    (22564, 4054),
    (26618, 4042),
];
