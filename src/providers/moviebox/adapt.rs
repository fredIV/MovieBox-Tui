use crate::providers::models::SubtitleOption;

pub fn captions_json_to_options(payload: &serde_json::Value) -> Vec<SubtitleOption> {
    let Some(captions) = payload.get("extCaptions").and_then(|c| c.as_array()) else {
        return Vec::new();
    };
    captions
        .iter()
        .filter_map(|cap| {
            let url = cap.get("url").and_then(|u| u.as_str())?;
            if url.is_empty() {
                return None;
            }
            let name = cap
                .get("lanName")
                .and_then(|n| n.as_str())
                .unwrap_or("Unknown")
                .to_string();
            Some(SubtitleOption {
                name,
                url: url.to_string(),
            })
        })
        .collect()
}

/// True for the short "update the app" clip MovieBox serves in place of the
/// real file when it won't hand out a stream. Every title gets the same
/// handful of files, so it's recognizable by name and by the CDN folder they
/// live in.
pub fn is_deprecation_notice_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("1c7de0bd3393702d9191801f15f88f8d")
        || lower.contains("9a0461bc39da389663bf3dbb17091d3f")
        || lower.contains("b164fbfb4347792950bdfbfb563d39d9")
        || lower.contains("/notice.mp4")
        || (lower.contains("macdn.aoneroom.com") && lower.contains("/other/"))
}

/// Guesses a resolution (e.g. 1080) from a page/file link such as
/// `.../Movie.2010.1080p.BluRay`, used when a detector carries no explicit
/// resolution. Needs 3 or 4 digits directly before a `p`.
fn resolution_from_source_link(link: &str) -> Option<u64> {
    let upper = link.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    upper.match_indices('P').find_map(|(idx, _)| {
        let start = bytes[..idx]
            .iter()
            .rposition(|byte| !byte.is_ascii_digit())
            .map_or(0, |pos| pos + 1);
        let digits = &upper[start..idx];
        (3..=4)
            .contains(&digits.len())
            .then(|| digits.parse().ok())
            .flatten()
    })
}

fn item_number(item: &serde_json::Value, key: &str) -> usize {
    item.get(key)
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
        .unwrap_or(0) as usize
}

/// While MovieBox answers its resource listing with the placeholder clip,
/// subject details still list the real signed CDN files under
/// `resourceDetectors[]`: one entry per resolution in `resolutionList`, or a
/// single `downloadUrl`/`firstSize` pair when a detector has no resolution
/// list. Returns them as resource-list items (the same shape the rest of the
/// app already consumes) for the requested season/episode. Series detectors
/// carry no files, so this is effectively movies-only.
pub fn detector_items_from_details(
    details: &serde_json::Value,
    season: usize,
    episode: usize,
) -> Vec<serde_json::Value> {
    let data = details.get("data").unwrap_or(details);
    let Some(detectors) = data.get("resourceDetectors").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let title = data.get("title").and_then(|v| v.as_str()).unwrap_or("");

    let mut items = Vec::new();
    for detector in detectors {
        let list = detector
            .get("resolutionList")
            .and_then(|v| v.as_array())
            .filter(|list| !list.is_empty());
        if let Some(list) = list {
            items.extend(list.iter().cloned());
            continue;
        }
        let Some(download_url) = detector
            .get("downloadUrl")
            .and_then(|v| v.as_str())
            .filter(|url| !url.is_empty())
        else {
            continue;
        };
        let source = detector
            .get("resourceLink")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let mut item = serde_json::json!({
            "title": title,
            "resourceLink": download_url,
            "se": 0,
            "ep": 0,
        });
        for (from, to) in [
            ("firstSize", "size"),
            ("codecName", "codecName"),
            ("resourceId", "resourceId"),
            ("uploadBy", "uploadBy"),
        ] {
            if let Some(value) = detector.get(from) {
                item[to] = value.clone();
            }
        }
        if let Some(resolution) = resolution_from_source_link(source) {
            item["resolution"] = resolution.into();
        }
        items.push(item);
    }

    items
        .into_iter()
        .filter(|item| item_number(item, "se") == season && item_number(item, "ep") == episode)
        .filter(|item| {
            item.get("resourceLink")
                .and_then(|v| v.as_str())
                .is_some_and(|link| link.starts_with("https://") || link.starts_with("http://"))
        })
        .collect()
}

/// Combines the real files from subject details with the resource listing's
/// items: placeholder clips are dropped (and counted, so the caller can say
/// why nothing is playable), the detector files come first, and anything
/// pointing at a file already listed is skipped. The resource listing stays
/// as the fallback for titles whose details carry no files.
pub fn merge_stream_items(
    detector_items: Vec<serde_json::Value>,
    resource_items: Vec<serde_json::Value>,
) -> (Vec<serde_json::Value>, usize) {
    let mut placeholders = 0;
    let mut seen = std::collections::HashSet::new();
    let mut merged = Vec::new();
    for item in detector_items.into_iter().chain(resource_items) {
        let link = item
            .get("resourceLink")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if is_deprecation_notice_url(link) {
            placeholders += 1;
            continue;
        }
        let base = link.split('?').next().unwrap_or(link).to_string();
        if !base.is_empty() && !seen.insert(base) {
            continue;
        }
        merged.push(item);
    }
    (merged, placeholders)
}

/// Language tags MovieBox appends to titles it dubs into Indian languages,
/// e.g. "Black Torch [Hindi]".
const INDIAN_LANGUAGE_TAGS: &[&str] = &[
    "hindi",
    "punjabi",
    "tamil",
    "telugu",
    "malayalam",
    "kannada",
    "bengali",
    "marathi",
    "gujarati",
    "urdu",
    "bhojpuri",
];

/// True when a bracketed tag in the title names an Indian language, such as
/// `[Hindi]`, `[Hindi][CAM]` or `[Tamil + Telugu]`. Only bracketed text
/// counts, so a title that merely contains the word is left alone.
fn has_indian_language_tag(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    let mut rest = lower.as_str();
    while let Some(start) = rest.find('[') {
        let after = &rest[start + 1..];
        let Some(end) = after.find(']') else {
            break;
        };
        if after[..end]
            .split(|c: char| !c.is_ascii_alphabetic())
            .any(|word| INDIAN_LANGUAGE_TAGS.contains(&word))
        {
            return true;
        }
        rest = &after[end + 1..];
    }
    false
}

/// True for a homepage subject made in India or dubbed into an Indian language.
fn is_indian_subject(subject: &serde_json::Value) -> bool {
    let made_in_india = subject
        .get("countryName")
        .and_then(|v| v.as_str())
        .is_some_and(|country| country.trim().eq_ignore_ascii_case("india"));
    made_in_india
        || subject
            .get("title")
            .and_then(|v| v.as_str())
            .is_some_and(has_indian_language_tag)
}

fn prune_indian_subjects(value: &mut serde_json::Value) -> usize {
    match value {
        serde_json::Value::Object(map) => {
            let mut dropped = 0;
            for (key, child) in map.iter_mut() {
                if key == "subjects"
                    && let serde_json::Value::Array(subjects) = child
                {
                    let before = subjects.len();
                    subjects.retain(|subject| !is_indian_subject(subject));
                    dropped += before - subjects.len();
                }
                dropped += prune_indian_subjects(child);
            }
            dropped
        }
        serde_json::Value::Array(entries) => {
            // Banner and custom-data rows wrap one subject each.
            let before = entries.len();
            entries.retain(|entry| {
                entry
                    .get("subject")
                    .is_none_or(|subject| !is_indian_subject(subject))
            });
            let mut dropped = before - entries.len();
            for entry in entries.iter_mut() {
                dropped += prune_indian_subjects(entry);
            }
            dropped
        }
        _ => 0,
    }
}

/// Removes India-made and Indian-language-dubbed titles from a homepage
/// payload in place, wherever a row, banner or custom-data entry lists them,
/// and returns how many were dropped. MovieBox curates this feed for India
/// whatever region the request claims, so the filtering happens here.
pub fn drop_indian_content(payload: &mut serde_json::Value) -> usize {
    prune_indian_subjects(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PLACEHOLDER: &str =
        "https://macdn.aoneroom.com/other/2026/10/10/80da52722ee7de7a4303290af6783424.mp4";
    const REAL_480: &str = "https://bcdn.hakunaymatata.com/resource/aaaa.mp4?sign=abc";
    const REAL_1080: &str = "https://bcdn.hakunaymatata.com/resource/bbbb.mp4?sign=def";

    #[test]
    fn test_is_deprecation_notice_url_detects_the_placeholder_clip() {
        assert!(is_deprecation_notice_url(PLACEHOLDER));
        assert!(is_deprecation_notice_url(
            "https://cdn.example.com/x/notice.mp4"
        ));
        assert!(is_deprecation_notice_url(
            "https://cdn.example.com/1C7DE0BD3393702D9191801F15F88F8D.mp4"
        ));
    }

    #[test]
    fn test_is_deprecation_notice_url_leaves_real_files_alone() {
        assert!(!is_deprecation_notice_url(REAL_1080));
        assert!(!is_deprecation_notice_url(
            "https://macdn.aoneroom.com/resource/real-movie.mp4"
        ));
        assert!(!is_deprecation_notice_url(""));
    }

    #[test]
    fn test_resolution_from_source_link() {
        assert_eq!(
            resolution_from_source_link("https://x.example/Movie.2010.1080p.BluRay"),
            Some(1080)
        );
        assert_eq!(resolution_from_source_link("clip_720P_final"), Some(720));
        assert_eq!(
            resolution_from_source_link("https://x.example/no-res"),
            None
        );
        assert_eq!(resolution_from_source_link("x264 and 5p"), None);
    }

    fn details_with_resolution_list() -> serde_json::Value {
        json!({
            "title": "Arrival",
            "resourceDetectors": [{
                "downloadUrl": REAL_1080,
                "firstSize": "1147534097",
                "resolutionList": [
                    {"resolution": 480, "size": "662706588", "se": 0, "ep": 0,
                     "resourceLink": REAL_480, "resourceId": "r480"},
                    {"resolution": 1080, "size": "1147534097", "se": 0, "ep": 0,
                     "resourceLink": REAL_1080, "resourceId": "r1080"},
                ]
            }]
        })
    }

    #[test]
    fn test_detector_items_uses_the_resolution_list() {
        let items = detector_items_from_details(&details_with_resolution_list(), 0, 0);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["resolution"], 480);
        assert_eq!(items[1]["resourceLink"], REAL_1080);
    }

    #[test]
    fn test_detector_items_falls_back_to_the_single_download_url() {
        let details = json!({
            "title": "Spirited Away",
            "resourceDetectors": [{
                "downloadUrl": REAL_1080,
                "firstSize": "1384026424",
                "codecName": "h264",
                "resourceId": "rid1",
                "resourceLink": "https://example.com/Spirited.Away.720p.WEB",
                "resolutionList": []
            }]
        });
        let items = detector_items_from_details(&details, 0, 0);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["resourceLink"], REAL_1080);
        assert_eq!(items[0]["size"], "1384026424");
        assert_eq!(items[0]["resourceId"], "rid1");
        assert_eq!(items[0]["resolution"], 720);
        assert_eq!(items[0]["title"], "Spirited Away");
    }

    #[test]
    fn test_detector_items_reads_through_a_data_wrapper() {
        let wrapped = json!({"data": details_with_resolution_list()});
        assert_eq!(detector_items_from_details(&wrapped, 0, 0).len(), 2);
    }

    #[test]
    fn test_detector_items_empty_when_the_title_has_no_files() {
        assert!(detector_items_from_details(&json!({"title": "X"}), 0, 0).is_empty());
        assert!(detector_items_from_details(&json!({"resourceDetectors": []}), 0, 0).is_empty());
        // A series detector with neither a resolution list nor a download link.
        let series = json!({"resourceDetectors": [{"firstSize": "1", "resolutionList": []}]});
        assert!(detector_items_from_details(&series, 1, 1).is_empty());
    }

    #[test]
    fn test_detector_items_only_match_the_requested_episode() {
        // Movie files are se=0/ep=0 and must not show up for an episode.
        assert!(detector_items_from_details(&details_with_resolution_list(), 1, 1).is_empty());
    }

    #[test]
    fn test_detector_items_skip_non_http_links() {
        let details = json!({"resourceDetectors": [{
            "resolutionList": [
                {"resolution": 480, "se": 0, "ep": 0, "resourceLink": "ftp://x/y.mp4"},
                {"resolution": 720, "se": 0, "ep": 0, "resourceLink": ""},
            ]
        }]});
        assert!(detector_items_from_details(&details, 0, 0).is_empty());
    }

    #[test]
    fn test_merge_stream_items_drops_and_counts_placeholders() {
        let resource = vec![
            json!({"resolution": 480, "resourceLink": PLACEHOLDER}),
            json!({"resolution": 1080, "resourceLink": PLACEHOLDER}),
        ];
        let (merged, placeholders) = merge_stream_items(Vec::new(), resource);
        assert!(merged.is_empty());
        assert_eq!(placeholders, 2);
    }

    #[test]
    fn test_merge_stream_items_prefers_detector_files_and_dedupes() {
        let detector = vec![json!({"resolution": 1080, "resourceLink": REAL_1080})];
        let resource = vec![
            json!({"resolution": 480, "resourceLink": PLACEHOLDER}),
            // Same file as the detector item, with a different signature.
            json!({"resolution": 1080, "resourceLink":
                "https://bcdn.hakunaymatata.com/resource/bbbb.mp4?sign=other"}),
            json!({"resolution": 720, "resourceLink":
                "https://bcdn.hakunaymatata.com/resource/cccc.mp4"}),
        ];
        let (merged, placeholders) = merge_stream_items(detector, resource);
        assert_eq!(placeholders, 1);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0]["resourceLink"], REAL_1080);
        assert_eq!(merged[1]["resolution"], 720);
    }

    #[test]
    fn test_merge_stream_items_keeps_resource_items_when_details_have_no_files() {
        let resource = vec![json!({"resolution": 720, "resourceLink": REAL_480})];
        let (merged, placeholders) = merge_stream_items(Vec::new(), resource);
        assert_eq!(placeholders, 0);
        assert_eq!(merged.len(), 1);
    }

    #[test]
    fn test_has_indian_language_tag_matches_bracketed_tags_only() {
        assert!(has_indian_language_tag("Black Torch [Hindi]"));
        assert!(has_indian_language_tag("Godzilla Minus Zero [Hindi][CAM]"));
        assert!(has_indian_language_tag("Pushpa [Tamil + Telugu]"));
        assert!(has_indian_language_tag("Pushpa [TELUGU]"));
        assert!(!has_indian_language_tag("Hindi Medium"));
        assert!(!has_indian_language_tag("The Hindi Chronicles"));
        assert!(!has_indian_language_tag("Dune [English]"));
        assert!(!has_indian_language_tag("Dune [CAM]"));
        assert!(!has_indian_language_tag("Broken [Hindi"));
    }

    #[test]
    fn test_drop_indian_content_removes_indian_titles_from_every_shape() {
        let mut payload = json!({
            "items": [
                { "title": "Top", "subjects": [
                    { "subjectId": "1", "title": "Local Film", "countryName": "India" },
                    { "subjectId": "2", "title": "Black Torch [Hindi]", "countryName": "Japan" },
                    { "subjectId": "3", "title": "The Gilded Age", "countryName": "United States" },
                ]},
                { "banner": { "banners": [
                    { "subject": { "subjectId": "4", "title": "Raj Tilak", "countryName": " india " } },
                    { "subject": { "subjectId": "5", "title": "Rivals", "countryName": "United States" } },
                ]}},
                { "customData": { "items": [
                    { "subject": { "subjectId": "6", "title": "Overgeared [Hindi]" } },
                    { "subject": { "subjectId": "7", "title": "Crash", "countryName": "Korea" } },
                ]}},
            ]
        });
        assert_eq!(drop_indian_content(&mut payload), 4);
        let remaining = payload.to_string();
        for kept in ["The Gilded Age", "Rivals", "Crash"] {
            assert!(remaining.contains(kept), "{kept} should stay");
        }
        for gone in ["Local Film", "Black Torch", "Raj Tilak", "Overgeared"] {
            assert!(!remaining.contains(gone), "{gone} should be dropped");
        }
    }

    #[test]
    fn test_drop_indian_content_leaves_other_payloads_alone() {
        let mut unrelated = json!({ "foo": 1, "bar": [1, 2, 3] });
        assert_eq!(drop_indian_content(&mut unrelated), 0);
        assert_eq!(unrelated, json!({ "foo": 1, "bar": [1, 2, 3] }));
        let mut null = json!(null);
        assert_eq!(drop_indian_content(&mut null), 0);
    }
}
