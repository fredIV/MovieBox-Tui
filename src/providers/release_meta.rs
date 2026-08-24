//! Shared quality/codec/language detection for release filenames and
//! titles, used by every scraped provider (4KHDHub, the BDIX providers,
//! addon catalogs). Before this existed, each provider had its own
//! independently hand-rolled version, and they disagreed with each other on
//! output for the same input (e.g. "HEVC" vs "HEVC/x265" for the same file,
//! or "4K" vs "2160p" for the same resolution) purely as an accident of
//! which provider happened to write it.

/// Resolution tiers, checked highest-to-lowest so a filename mentioning
/// both an exact resolution and a looser synonym (e.g. "2160p HD REMUX")
/// resolves to the more specific tier rather than whichever pattern
/// happens to appear first in the checklist.
pub fn detect_quality(value: &str) -> Option<String> {
    let upper = value.to_ascii_uppercase();
    let tiers: &[(&[&str], &str)] = &[
        (&["2160P", "4K", "UHD"], "2160p"),
        (&["1080P", "FHD", "FULL HD"], "1080p"),
        (&["720P", "HD"], "720p"),
        (&["480P", "SD"], "480p"),
    ];
    tiers
        .iter()
        .find(|(patterns, _)| patterns.iter().any(|p| upper.contains(p)))
        .map(|(_, label)| label.to_string())
}

/// Codec family, using the combined "standard name/encoder name" label
/// (e.g. "HEVC/x265") since a filename might mention either alias for the
/// same underlying codec and both are worth showing.
pub fn detect_codec(value: &str) -> Option<String> {
    let upper = value.to_ascii_uppercase();
    if upper.contains("HEVC")
        || upper.contains("X265")
        || upper.contains("H.265")
        || upper.contains("H265")
    {
        Some("HEVC/x265".to_string())
    } else if upper.contains("AVC")
        || upper.contains("X264")
        || upper.contains("H.264")
        || upper.contains("H264")
    {
        Some("AVC/x264".to_string())
    } else if upper.contains("AV1") {
        Some("AV1".to_string())
    } else if upper.contains("REMUX") {
        Some("REMUX".to_string())
    } else {
        None
    }
}

const LANGUAGE_PATTERNS: &[(&[&str], &str)] = &[
    (&["hindi", "hin"], "Hindi"),
    (&["english", "eng"], "English"),
    (&["tamil", "tam"], "Tamil"),
    (&["telugu", "tel"], "Telugu"),
    (&["kannada", "kan"], "Kannada"),
    (&["malayalam", "mal"], "Malayalam"),
    (&["bengali", "ben", "bangla"], "Bengali"),
    (&["marathi", "mar"], "Marathi"),
    (&["punjabi", "pan", "pun"], "Punjabi"),
    (&["gujarati", "guj"], "Gujarati"),
    (&["urdu", "urd"], "Urdu"),
    (&["japanese", "jap", "jpn"], "Japanese"),
    (&["korean", "kor"], "Korean"),
    (&["chinese", "chi", "mandarin", "cantonese"], "Chinese"),
    (&["spanish", "spa", "esp", "castilian"], "Spanish"),
    (&["french", "fre", "fra"], "French"),
    (&["german", "ger", "deu"], "German"),
    (&["italian", "ita"], "Italian"),
    (&["portuguese", "por"], "Portuguese"),
    (&["russian", "rus"], "Russian"),
    (&["arabic", "ara"], "Arabic"),
    (&["turkish", "tur"], "Turkish"),
    (&["thai"], "Thai"),
    (&["indonesian", "ind"], "Indonesian"),
    (&["vietnamese", "vie"], "Vietnamese"),
    (&["polish", "pol"], "Polish"),
    (&["dutch", "dut", "nld"], "Dutch"),
    (&["swedish", "swe"], "Swedish"),
    (&["danish", "dan"], "Danish"),
    (&["norwegian", "nor"], "Norwegian"),
    (&["finnish", "fin"], "Finnish"),
];

/// Every language whose pattern appears as a whole word in `value`,
/// in the order they appear (not pattern-list order), joined together —
/// many releases genuinely have more than one audio track. Falls back to
/// "Multi Audio"/"Dual Audio" if no specific language matched but the text
/// says as much.
pub fn detect_language(value: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();

    let mut found_langs: Vec<(usize, &str)> = Vec::new();

    for (patterns, lang_name) in LANGUAGE_PATTERNS {
        for pattern in *patterns {
            let mut search_idx = 0;
            while let Some(pos) = lower[search_idx..].find(pattern) {
                let actual_pos = search_idx + pos;
                let end_pos = actual_pos + pattern.len();

                let prev_ok = actual_pos == 0
                    || lower
                        .get(..actual_pos)
                        .and_then(|s| s.chars().last())
                        .is_none_or(|c| !c.is_alphabetic());
                let next_ok = end_pos >= lower.len()
                    || lower
                        .get(end_pos..)
                        .and_then(|s| s.chars().next())
                        .is_none_or(|c| !c.is_alphabetic());

                if prev_ok && next_ok {
                    if !found_langs.iter().any(|(_, name)| *name == *lang_name) {
                        found_langs.push((actual_pos, lang_name));
                    }
                    break;
                }
                search_idx = actual_pos + 1;
            }
        }
    }

    if !found_langs.is_empty() {
        found_langs.sort_by_key(|(pos, _)| *pos);
        let joined = found_langs
            .into_iter()
            .map(|(_, name)| name)
            .collect::<Vec<_>>()
            .join(", ");
        return Some(joined);
    }

    if lower.contains("multi audio") || lower.contains("multi-audio") {
        Some("Multi Audio".into())
    } else if lower.contains("dual audio") || lower.contains("dual-audio") {
        Some("Dual Audio".into())
    } else {
        None
    }
}

/// A fallback for language-ish fields that don't match any known language
/// keyword but still hold a real, presentable value (e.g. a raw
/// delimiter-separated string from a provider's own metadata field, as
/// opposed to a filename this module's pattern list needs to parse).
pub fn normalize_language_label(value: &str) -> Option<String> {
    if let Some(detected) = detect_language(value) {
        return Some(detected);
    }
    // Check junk values against the original text before splitting it on
    // delimiters below -- "N/A" split on '/' becomes "N, A", which would
    // never match the "n/a" check if done afterward.
    let trimmed = value.trim();
    if trimmed.is_empty()
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "n/a" | "na" | "unknown"
        )
    {
        return None;
    }
    let joined = trimmed
        .split(['|', '/', '+', ','])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    if joined.is_empty() || joined.len() > 80 {
        None
    } else {
        Some(joined)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_quality_prefers_more_specific_tier() {
        assert_eq!(
            detect_quality("Movie.2021.2160p.HD.REMUX.mkv"),
            Some("2160p".to_string())
        );
    }

    #[test]
    fn test_detect_quality_recognizes_friendly_synonyms() {
        assert_eq!(detect_quality("Movie 4K UHD").as_deref(), Some("2160p"));
        assert_eq!(detect_quality("Movie FHD").as_deref(), Some("1080p"));
        assert_eq!(detect_quality("Movie HD Rip").as_deref(), Some("720p"));
        assert_eq!(detect_quality("Movie SD Cam").as_deref(), Some("480p"));
    }

    #[test]
    fn test_detect_quality_none_when_unknown() {
        assert_eq!(detect_quality("Movie.2021.WEB-DL"), None);
    }

    #[test]
    fn test_detect_codec_unifies_hevc_aliases() {
        assert_eq!(detect_codec("Movie.x265.mkv").as_deref(), Some("HEVC/x265"));
        assert_eq!(detect_codec("Movie.HEVC.mkv").as_deref(), Some("HEVC/x265"));
        assert_eq!(
            detect_codec("Movie.H.265.mkv").as_deref(),
            Some("HEVC/x265")
        );
    }

    #[test]
    fn test_detect_codec_unifies_avc_aliases() {
        assert_eq!(detect_codec("Movie.x264.mkv").as_deref(), Some("AVC/x264"));
        assert_eq!(detect_codec("Movie.H264.mkv").as_deref(), Some("AVC/x264"));
    }

    #[test]
    fn test_detect_codec_av1_and_remux() {
        assert_eq!(detect_codec("Movie.AV1.mkv").as_deref(), Some("AV1"));
        assert_eq!(detect_codec("Movie.REMUX.mkv").as_deref(), Some("REMUX"));
    }

    #[test]
    fn test_detect_language_combines_multiple_in_order() {
        assert_eq!(
            detect_language("Movie English Hindi Dual"),
            Some("English, Hindi".to_string())
        );
    }

    #[test]
    fn test_detect_language_word_boundary_avoids_false_positive() {
        // "kor" (Korean's short pattern) must not match inside "decor".
        assert_eq!(detect_language("A Decorated Life"), None);
    }

    #[test]
    fn test_detect_language_falls_back_to_dual_multi_audio() {
        assert_eq!(
            detect_language("Movie Dual Audio"),
            Some("Dual Audio".to_string())
        );
        assert_eq!(
            detect_language("Movie Multi Audio"),
            Some("Multi Audio".to_string())
        );
    }

    #[test]
    fn test_normalize_language_label_prefers_detection_then_falls_back() {
        assert_eq!(normalize_language_label("hindi"), Some("Hindi".to_string()));
        assert_eq!(
            normalize_language_label("Original | Commentary"),
            Some("Original, Commentary".to_string())
        );
        assert_eq!(normalize_language_label("N/A"), None);
        assert_eq!(normalize_language_label(""), None);
    }
}
