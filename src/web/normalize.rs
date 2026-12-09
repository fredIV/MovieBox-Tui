//! Turns the provider payloads (MovieBox-shaped JSON) into the small, flat
//! shapes the web frontend consumes.

use crate::providers::models::ProviderKind;
use serde_json::{Value, json};

fn text<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(|x| x.as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn id_of(v: &Value) -> Option<String> {
    ["subjectId", "id"]
        .iter()
        .find_map(|k| {
            v.get(*k).and_then(|x| {
                x.as_str()
                    .map(str::to_string)
                    .or_else(|| x.as_i64().map(|n| n.to_string()))
            })
        })
        .filter(|s| !s.is_empty())
}

fn cover_of(v: &Value) -> Option<String> {
    ["cover", "poster", "pic", "image"].iter().find_map(|k| {
        v.get(*k).and_then(|c| {
            c.as_str()
                .or_else(|| c.get("url").and_then(|u| u.as_str()))
                .map(str::to_string)
        })
    })
}

fn year_of(v: &Value) -> String {
    text(v, &["releaseDate", "year", "releaseYear", "releaseInfo"])
        .and_then(|s| s.split('-').next())
        .unwrap_or("")
        .chars()
        .take(4)
        .collect()
}

/// One poster card, or `None` when the subject has no usable id.
pub fn card(subject: &Value, provider: ProviderKind) -> Option<Value> {
    let id = id_of(subject)?;
    let raw = text(subject, &["title", "name"]).unwrap_or("Unknown");
    Some(json!({
        "provider": provider.cache_key(),
        "id": id,
        "title": crate::providers::moviebox::clean_moviebox_title(raw),
        "stype": crate::service::stype(subject),
        "year": year_of(subject),
        "cover": cover_of(subject),
        "rating": text(subject, &["imdbRatingValue", "rating"]),
    }))
}

fn subjects_of_group(group: &Value, out: &mut Vec<Value>) {
    if let Some(list) = group.get("subjects").and_then(|s| s.as_array()) {
        out.extend(list.iter().cloned());
    }
}

/// Subjects from a search payload, deduped by id and in provider order.
pub fn search_cards(payload: &Value, provider: ProviderKind) -> Vec<Value> {
    let mut subjects = Vec::new();
    if let Some(groups) = payload.get("results").and_then(|r| r.as_array()) {
        groups
            .iter()
            .for_each(|g| subjects_of_group(g, &mut subjects));
    }
    if subjects.is_empty() {
        if let Some(groups) = payload.get("items").and_then(|r| r.as_array()) {
            groups
                .iter()
                .for_each(|g| subjects_of_group(g, &mut subjects));
        }
    }
    if subjects.is_empty() {
        if let Some(list) = payload.as_array() {
            subjects.extend(list.iter().cloned());
        }
    }
    let mut seen = std::collections::HashSet::new();
    subjects
        .iter()
        .filter_map(|s| card(s, provider))
        .filter(|c| seen.insert(c["id"].as_str().unwrap_or_default().to_string()))
        .collect()
}

/// Homepage rows: `[{title, items:[card]}]`, skipping empty rows.
pub fn home_shelves(payload: &Value) -> Vec<Value> {
    let Some(rows) = payload.get("items").and_then(|i| i.as_array()) else {
        return Vec::new();
    };
    let mut shelves = Vec::new();
    for row in rows {
        let Some(title) = row
            .get("title")
            .and_then(|t| t.as_str())
            .filter(|t| !t.is_empty())
        else {
            continue;
        };
        let mut subjects = Vec::new();
        subjects_of_group(row, &mut subjects);
        let mut seen = std::collections::HashSet::new();
        let items: Vec<Value> = subjects
            .iter()
            .filter_map(|s| card(s, ProviderKind::MovieBox))
            .filter(|c| seen.insert(c["id"].as_str().unwrap_or_default().to_string()))
            .collect();
        if !items.is_empty() {
            shelves.push(json!({ "title": title, "items": items }));
        }
    }
    shelves
}

/// Whether a shelf title is about anime or animation.
pub fn is_anime_title(title: &str) -> bool {
    let t = title.to_ascii_lowercase();
    t.contains("anime") || t.contains("animation") || t.contains("cartoon")
}

/// The anime-related shelves of a homepage, leaving out ones that came from another
/// source's fallback.
pub fn anime_shelves(shelves: Vec<Value>) -> Vec<Value> {
    shelves
        .into_iter()
        .filter(|s| {
            let title = s["title"].as_str().unwrap_or("");
            is_anime_title(title) && !title.starts_with("4KHDHub")
        })
        .collect()
}

/// Drops titles that already appeared in an earlier shelf (same source and id), and any
/// shelf left empty.
pub fn dedupe_shelves(shelves: Vec<Value>) -> Vec<Value> {
    let mut seen = std::collections::HashSet::new();
    shelves
        .into_iter()
        .filter_map(|mut shelf| {
            let items: Vec<Value> = shelf["items"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|c| {
                    seen.insert((
                        c["provider"].as_str().unwrap_or("").to_string(),
                        c["id"].as_str().unwrap_or("").to_string(),
                    ))
                })
                .collect();
            (!items.is_empty()).then(|| {
                shelf["items"] = Value::Array(items);
                shelf
            })
        })
        .collect()
}

/// A shelf built from a 4KHDHub category page, or `None` if it has no titles.
pub fn category_shelf(title: &str, payload: &Value) -> Option<Value> {
    let items: Vec<Value> = search_cards(payload, ProviderKind::FourKHdHub)
        .into_iter()
        .take(24)
        .collect();
    (!items.is_empty()).then(|| json!({ "title": format!("4KHDHub · {title}"), "items": items }))
}

/// `[{season, episodes:[n..]}]`; empty for movies.
fn seasons_of(payload: &Value, stype: i64) -> Vec<Value> {
    let from_payload = payload
        .get("seasons")
        .and_then(|s| s.get("seasons"))
        .and_then(|s| s.as_array())
        .filter(|a| !a.is_empty());
    if let Some(list) = from_payload {
        return list
            .iter()
            .filter_map(|s| {
                let se = s.get("se").and_then(|v| v.as_i64())?;
                let episodes: Vec<i64> = match s.get("episodeNumbers").and_then(|e| e.as_array()) {
                    Some(nums) if !nums.is_empty() => {
                        nums.iter().filter_map(|n| n.as_i64()).collect()
                    }
                    _ => {
                        (1..=s.get("maxEp").and_then(|v| v.as_i64()).unwrap_or(1).max(1)).collect()
                    }
                };
                Some(json!({ "season": se, "episodes": episodes }))
            })
            .collect();
    }
    if stype == 2 {
        let max = payload
            .get("resourceDetectors")
            .and_then(|r| r.as_array())
            .and_then(|a| a.first())
            .and_then(|r| r.get("totalEpisode"))
            .and_then(|t| t.as_i64())
            .unwrap_or(1)
            .max(1);
        return vec![json!({ "season": 1, "episodes": (1..=max).collect::<Vec<_>>() })];
    }
    Vec::new()
}

pub fn details_view(provider: ProviderKind, id: &str, payload: &Value) -> Value {
    // Some providers nest the subject under `subject`.
    let subject = payload.get("subject").unwrap_or(payload);
    let stype = crate::service::stype(subject).max(crate::service::stype(payload));
    let raw = text(subject, &["title", "name"]).unwrap_or("Unknown");
    let genres = text(subject, &["genre", "genres"])
        .map(|g| {
            g.split(',')
                .map(|s| s.trim().to_string())
                .collect::<Vec<_>>()
        })
        .or_else(|| {
            subject.get("genres").and_then(|g| g.as_array()).map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
        })
        .unwrap_or_default();
    json!({
        "provider": provider.cache_key(),
        "id": id,
        "title": crate::providers::moviebox::clean_moviebox_title(raw),
        "stype": stype,
        "year": year_of(subject),
        "cover": cover_of(subject),
        "rating": text(subject, &["imdbRatingValue", "rating"]),
        "overview": text(subject, &["description", "intro", "synopsis", "overview", "tagline"]),
        "genres": genres,
        "seasons": seasons_of(payload, stype),
    })
}

/// Playable choices from a stream-item list, keeping each item's position so
/// the choice can be resolved later.
pub fn stream_options(items: &[Value]) -> Vec<Value> {
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            json!({
                "index": index,
                "resolution": item.get("resolution").and_then(|r| r.as_i64()).unwrap_or(0),
                "size": item.get("size").and_then(|s| s.as_str().map(str::to_string)
                    .or_else(|| s.as_u64().map(|n| n.to_string()))),
                "filename": text(item, &["fileName", "title"]),
                "language": text(item, &["language", "lanName"]),
                "codec": text(item, &["codecName"]),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_cleans_title_and_reads_cover() {
        let s = json!({"subjectId":"42","title":"Arrival [Hindi]","subjectType":1,
            "releaseDate":"2016-11-11","cover":{"url":"http://x/p.jpg"},"imdbRatingValue":"7.9"});
        let c = card(&s, ProviderKind::MovieBox).unwrap();
        assert_eq!(c["id"], "42");
        assert_eq!(c["year"], "2016");
        assert_eq!(c["cover"], "http://x/p.jpg");
        assert_eq!(c["provider"], "moviebox");
        assert!(!c["title"].as_str().unwrap().contains("[Hindi]"));
    }

    #[test]
    fn card_needs_an_id() {
        assert!(card(&json!({"title":"x"}), ProviderKind::MovieBox).is_none());
    }

    #[test]
    fn search_dedupes_and_handles_shapes() {
        let p = json!({"results":[{"subjects":[
            {"subjectId":"1","title":"A"},{"subjectId":"1","title":"A"},{"subjectId":"2","title":"B"}]}]});
        assert_eq!(search_cards(&p, ProviderKind::MovieBox).len(), 2);
        let arr = json!([{"id":7,"title":"C"}]);
        assert_eq!(search_cards(&arr, ProviderKind::FourKHdHub)[0]["id"], "7");
    }

    #[test]
    fn home_skips_empty_rows() {
        let p = json!({"items":[
            {"title":"Trending","subjects":[{"subjectId":"1","title":"A"}]},
            {"title":"Empty","subjects":[]},
            {"subjects":[{"subjectId":"3","title":"C"}]}]});
        let shelves = home_shelves(&p);
        assert_eq!(shelves.len(), 1);
        assert_eq!(shelves[0]["title"], "Trending");
    }

    #[test]
    fn recognises_anime_shelf_titles() {
        for yes in [
            "Trending Anime",
            "Top animation",
            "Cartoons for kids",
            "ANIME Picks",
        ] {
            assert!(is_anime_title(yes), "{yes}");
        }
        for no in ["Trending Now", "Animal Planet", "Action"] {
            assert!(!is_anime_title(no), "{no}");
        }
    }

    #[test]
    fn anime_shelves_skip_other_sources_fallbacks() {
        let shelves = vec![
            json!({"title":"Trending Now","items":[]}),
            json!({"title":"Popular Anime","items":[]}),
            json!({"title":"4KHDHub · Animation","items":[]}),
        ];
        let titles: Vec<String> = anime_shelves(shelves)
            .iter()
            .map(|s| s["title"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(titles, ["Popular Anime"]);
    }

    #[test]
    fn dedupe_removes_repeats_and_empty_shelves() {
        let card = |p: &str, id: &str| json!({"provider": p, "id": id, "title": id});
        let out = dedupe_shelves(vec![
            json!({"title":"A","items":[card("moviebox","1"), card("moviebox","2")]}),
            json!({"title":"B","items":[card("moviebox","2")]}),
            json!({"title":"C","items":[card("fourkhdhub","2"), card("moviebox","3")]}),
        ]);
        assert_eq!(out.len(), 2, "B had only a repeat");
        assert_eq!(out[1]["title"], "C");
        assert_eq!(
            out[1]["items"].as_array().unwrap().len(),
            2,
            "same id on another source is a different title"
        );
    }

    #[test]
    fn category_shelf_labels_the_source_and_skips_empty_pages() {
        let page = json!({"results":[{"subjects":[{"subjectId":"/a-1/","title":"A"},{"subjectId":"/b-2/","title":"B"}]}]});
        let shelf = category_shelf("Action", &page).unwrap();
        assert_eq!(shelf["title"], "4KHDHub · Action");
        assert_eq!(shelf["items"][0]["provider"], "fourkhdhub");
        assert!(category_shelf("Action", &json!({"results":[{"subjects":[]}]})).is_none());
    }

    #[test]
    fn details_builds_seasons() {
        let p = json!({"title":"Show","subjectType":2,
            "seasons":{"seasons":[{"se":1,"maxEp":3},{"se":2,"maxEp":2,"episodeNumbers":[5,6]}]}});
        let d = details_view(ProviderKind::MovieBox, "9", &p);
        assert_eq!(d["seasons"][0]["episodes"], json!([1, 2, 3]));
        assert_eq!(d["seasons"][1]["episodes"], json!([5, 6]));
    }

    #[test]
    fn series_without_seasons_falls_back() {
        let p = json!({"title":"S","subjectType":2,"resourceDetectors":[{"totalEpisode":4}]});
        let d = details_view(ProviderKind::MovieBox, "9", &p);
        assert_eq!(d["seasons"][0]["episodes"], json!([1, 2, 3, 4]));
    }

    #[test]
    fn movie_has_no_seasons() {
        let d = details_view(
            ProviderKind::MovieBox,
            "1",
            &json!({"title":"M","subjectType":1}),
        );
        assert!(d["seasons"].as_array().unwrap().is_empty());
    }

    #[test]
    fn stream_options_keep_index() {
        let items = vec![
            json!({"resolution":480,"size":"100","fileName":"a.mp4"}),
            json!({"resolution":1080,"size":200}),
        ];
        let o = stream_options(&items);
        assert_eq!(o[1]["index"], 1);
        assert_eq!(o[1]["size"], "200");
        assert_eq!(o[0]["filename"], "a.mp4");
    }
}
