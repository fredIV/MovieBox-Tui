use super::client::FourKHdHubError;
use reqwest::Url;
use scraper::{Html, Selector};
use std::net::IpAddr;

pub async fn resolve(
    client: &reqwest::Client,
    drive_url: &str,
) -> Result<Vec<(String, String, Vec<(String, String)>)>, FourKHdHubError> {
    validate_resolver_url(drive_url)?;
    let drive_html = client
        .get(drive_url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let resolver_url = {
        let document = Html::parse_document(&drive_html);
        let download = Selector::parse("a#download")
            .map_err(|_| FourKHdHubError::Parse("invalid resolver selector".into()))?;
        document
            .select(&download)
            .filter_map(|node| node.value().attr("href"))
            .find(|href| href.starts_with("https://"))
            .map(str::to_string)
            .ok_or_else(|| FourKHdHubError::Parse("HubCloud resolver link missing".into()))?
    };

    let resolver_html = client
        .get(&resolver_url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let resolver = Html::parse_document(&resolver_html);
    let links = Selector::parse("a[href]")
        .map_err(|_| FourKHdHubError::Parse("invalid link selector".into()))?;

    let mut candidates = extract_script_pixeldrain_urls(&resolver_html)
        .into_iter()
        .map(|url| (0, url, "PixelDrain".to_string()))
        .collect::<Vec<_>>();
    candidates.extend(
        resolver
            .select(&links)
            .filter_map(|node| {
                let href = node.value().attr("href")?;
                let label = node.text().collect::<String>();
                validate_playback_url(href).ok().map(|url| {
                    let url = pixeldrain_api_url(&url).unwrap_or(url);
                    (score(&url, &label), url, clean_label(&label))
                })
            })
            .collect::<Vec<_>>(),
    );
    candidates.sort_by_key(|candidate| candidate.0);
    let mut resolved = candidates
        .into_iter()
        .map(|(_, url, label)| (url, label, Vec::new()))
        .collect::<Vec<_>>();
    resolved.dedup_by(|left, right| left.0 == right.0);
    if resolved.is_empty() {
        Err(FourKHdHubError::NoPlayableMirror(
            "no candidates found".into(),
        ))
    } else {
        Ok(resolved)
    }
}

pub async fn resolve_hubdrive(
    client: &reqwest::Client,
    drive_url: &str,
) -> Result<Vec<(String, String, Vec<(String, String)>)>, FourKHdHubError> {
    validate_hubdrive_url(drive_url)?;
    let html = client
        .get(drive_url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let hubcloud_url = extract_hubcloud_drive_url(&html)
        .ok_or_else(|| FourKHdHubError::Parse("HubDrive HubCloud mirror missing".into()))?;
    resolve(client, &hubcloud_url).await
}

/// Tolerates padding differences, since the gateway's payload encoding isn't
/// something we control.
const LENIENT_BASE64: base64::engine::GeneralPurpose = base64::engine::GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    base64::engine::GeneralPurposeConfig::new()
        .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
);

/// A gateway page is a few KB; anything much larger isn't one.
const GATEWAY_MAX_BODY_BYTES: usize = 128 * 1024;

fn rot13(input: &str) -> String {
    input
        .chars()
        .map(|character| match character {
            'a'..='z' => ((character as u8 - b'a' + 13) % 26 + b'a') as char,
            'A'..='Z' => ((character as u8 - b'A' + 13) % 26 + b'A') as char,
            other => other,
        })
        .collect()
}

fn decode_base64_text(input: &str) -> Option<String> {
    use base64::Engine;
    String::from_utf8(LENIENT_BASE64.decode(input.trim()).ok()?).ok()
}

/// 4KHDHub links each mirror through a redirect gateway page instead of
/// pointing at HubCloud/HubDrive directly. The page's visible redirect is a
/// decoy; the real destination is hidden in an inline `s('o','<payload>')`
/// call, encoded as base64 -> base64 -> rot13 -> base64 into a small JSON
/// object whose `o` field is the base64 of the destination URL.
fn decode_gateway_target(html: &str) -> Option<String> {
    const MARKER: &str = "s('o','";
    let start = html.find(MARKER)? + MARKER.len();
    let payload = &html[start..start + html[start..].find('\'')?];

    let step1 = decode_base64_text(payload)?;
    let step2 = decode_base64_text(&step1)?;
    let json_text = decode_base64_text(&rot13(&step2))?;
    let json: serde_json::Value = serde_json::from_str(&json_text).ok()?;
    let target = decode_base64_text(json.get("o")?.as_str()?)?;

    let url = Url::parse(target.trim()).ok()?;
    (url.scheme() == "https" && url.host_str().is_some()).then(|| url.to_string())
}

/// Returns the real destination behind a 4KHDHub redirect gateway, or `None`
/// when `url` isn't one (for instance a direct media file), in which case the
/// caller should keep using it as-is. Detection is by page content rather
/// than hostname because these gateways rotate domains.
pub async fn unwrap_gateway(client: &reqwest::Client, url: &str) -> Option<String> {
    validate_playback_url(url).ok()?;
    let mut response = client.get(url).send().await.ok()?.error_for_status().ok()?;
    let is_html = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("text/html"));
    if !is_html {
        return None;
    }

    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        body.extend_from_slice(&chunk);
        if body.len() > GATEWAY_MAX_BODY_BYTES {
            return None;
        }
    }
    decode_gateway_target(&String::from_utf8_lossy(&body))
}

fn extract_hubcloud_drive_url(html: &str) -> Option<String> {
    let document = Html::parse_document(html);
    let links = Selector::parse("a[href]").ok()?;
    document.select(&links).find_map(|node| {
        let raw = node.value().attr("href")?;
        let url = Url::parse(raw).ok()?;
        let host = url.host_str()?;
        (host.contains("hubcloud.") && url.path().starts_with("/drive/")).then(|| url.to_string())
    })
}

fn extract_script_pixeldrain_urls(html: &str) -> Vec<String> {
    let mut urls = Vec::new();

    let mut search_prefix = |prefix: &str| {
        let mut remainder = html;
        while let Some(url_offset) = remainder.find(prefix) {
            let candidate = &remainder[url_offset..];
            let end = candidate
                .find(|character: char| {
                    character == '"'
                        || character == '\''
                        || character.is_whitespace()
                        || character == '<'
                        || character == '\\'
                })
                .unwrap_or(candidate.len());
            if let Some(url) = pixeldrain_api_url(&candidate[..end])
                && !urls.contains(&url)
            {
                urls.push(url);
            }
            remainder = &candidate[end..];
        }
    };

    search_prefix("https://pixeldrain.dev/u/");
    search_prefix("https://pixeldrain.com/u/");
    search_prefix("https://pixeldrain.dev/api/file/");
    search_prefix("https://pixeldrain.com/api/file/");
    urls
}

fn pixeldrain_api_url(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    let host = url.host_str()?;
    if !host.contains("pixeldrain.") {
        return None;
    }
    let id = if let Some(stripped) = url.path().strip_prefix("/u/") {
        stripped.trim_matches('/')
    } else {
        let stripped = url.path().strip_prefix("/api/file/")?;
        stripped.trim_matches('/')
    };
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return None;
    }
    Some(format!("https://{}/api/file/{}?download", host, id))
}

fn validate_resolver_url(raw: &str) -> Result<(), FourKHdHubError> {
    let url = Url::parse(raw).map_err(|_| FourKHdHubError::InvalidUrl(raw.into()))?;
    let host = url.host_str().unwrap_or_default();
    if url.scheme() != "https" || !host.contains("hubcloud.") || !url.path().starts_with("/drive/")
    {
        return Err(FourKHdHubError::InvalidUrl(raw.into()));
    }
    Ok(())
}

fn validate_hubdrive_url(raw: &str) -> Result<(), FourKHdHubError> {
    let url = Url::parse(raw).map_err(|_| FourKHdHubError::InvalidUrl(raw.into()))?;
    let host = url.host_str().unwrap_or_default();
    if url.scheme() != "https" || !host.contains("hubdrive.") || !url.path().starts_with("/file/") {
        return Err(FourKHdHubError::InvalidUrl(raw.into()));
    }
    Ok(())
}

pub fn validate_playback_url(raw: &str) -> Result<String, FourKHdHubError> {
    let url = Url::parse(raw).map_err(|_| FourKHdHubError::InvalidUrl(raw.into()))?;
    if url.scheme() != "https" || url.host_str().is_none() {
        return Err(FourKHdHubError::InvalidUrl(raw.into()));
    }
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let path = url.path().to_ascii_lowercase();
    if host == "localhost"
        || host.ends_with(".local")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|address| !is_public_ip(address))
        || path.ends_with(".zip")
        || path.contains("login.php")
        || path.contains("logout")
    {
        return Err(FourKHdHubError::InvalidUrl(raw.into()));
    }
    Ok(url.to_string())
}

fn is_public_ip(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            !(address.is_private()
                || address.is_loopback()
                || address.is_link_local()
                || address.is_broadcast()
                || address.is_documentation()
                || address.is_unspecified())
        }
        IpAddr::V6(address) => {
            !(address.is_loopback()
                || address.is_unspecified()
                || address.is_unique_local()
                || address.is_unicast_link_local())
        }
    }
}

fn score(url: &str, label: &str) -> u8 {
    let value = format!("{} {}", url, label).to_ascii_lowercase();
    if value.contains("pixeldrain") || value.contains("pixel.hubcloud") {
        0
    } else if value.contains("gpdl.") || value.contains("googleusercontent") {
        1
    } else if value.contains("workers.dev") || value.contains("r2.dev") {
        2
    } else if value.contains("latent.click") || value.contains("fsl") {
        3
    } else {
        4
    }
}

fn clean_label(label: &str) -> String {
    let clean = label.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        "Direct".into()
    } else {
        clean
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    /// A real gateway payload captured from 4KHDHub, which decodes to a
    /// HubCloud drive URL. Kept verbatim so a change to the encoding order
    /// (not just a self-consistent encode/decode pair) fails these tests.
    const REAL_PAYLOAD: &str = "Y214WE0xWjNZbXRhVUdwMmIxQldObFo2ZFRCeFZVOXRRbmxxYVV0UU9XRndla2w1YjNveGFYRlVPV3h3YkRWM1RERnFhVzVVT1dkTlNtdDFiM3BGZVhCNWFtbFdkbXAyYjJ4V05sWjZVMVpJZDA5M1JsSXdNa2RWZURWdk1rVkxSbnBqZGtWdGVHdEtlRm94Y1ZSV2JVcExUVzVHVW1OcVRWUXhTWEY2UlZaR2VqbDViMHQxYVVwNWRXSnZWRUZXUkdGUGQwcFRUV0pXWVRBOQ==";
    const REAL_TARGET: &str = "https://hubcloud.mov/drive/trhzlhexeppiqua";

    fn gateway_page(payload: &str) -> String {
        format!(
            "<html><body>Redirecting ..<script>function s(e,t,i){{}}             s('o','{payload}',180*1000);             setTimeout(()=>window.location.href='https://decoy.example/home/', 2000);             </script></body></html>"
        )
    }

    fn encode_payload(target: &str) -> String {
        let engine = base64::engine::general_purpose::STANDARD;
        let json = format!(
            r#"{{"w":10,"l":"https://decoy.example/","o":"{}"}}"#,
            engine.encode(target)
        );
        engine.encode(engine.encode(rot13(&engine.encode(json))))
    }

    #[test]
    fn test_decode_gateway_target_real_payload() {
        assert_eq!(
            decode_gateway_target(&gateway_page(REAL_PAYLOAD)).as_deref(),
            Some(REAL_TARGET)
        );
    }

    #[test]
    fn test_decode_gateway_target_ignores_the_decoy_redirect() {
        let target = decode_gateway_target(&gateway_page(REAL_PAYLOAD)).unwrap();
        assert!(!target.contains("decoy"));
    }

    #[test]
    fn test_decode_gateway_target_tolerates_missing_padding() {
        let stripped = REAL_PAYLOAD.trim_end_matches('=');
        assert_eq!(
            decode_gateway_target(&gateway_page(stripped)).as_deref(),
            Some(REAL_TARGET)
        );
    }

    #[test]
    fn test_decode_gateway_target_round_trips_synthetic_payload() {
        let payload = encode_payload("https://hubdrive.example/file/abc123");
        assert_eq!(
            decode_gateway_target(&gateway_page(&payload)).as_deref(),
            Some("https://hubdrive.example/file/abc123")
        );
    }

    #[test]
    fn test_decode_gateway_target_rejects_non_https_destination() {
        let payload = encode_payload("http://hubcloud.example/drive/abc123");
        assert_eq!(decode_gateway_target(&gateway_page(&payload)), None);
    }

    #[test]
    fn test_decode_gateway_target_rejects_non_url_destination() {
        let payload = encode_payload("not a url");
        assert_eq!(decode_gateway_target(&gateway_page(&payload)), None);
    }

    #[test]
    fn test_decode_gateway_target_none_without_payload() {
        assert_eq!(
            decode_gateway_target("<html><body>Just a normal page</body></html>"),
            None
        );
    }

    #[test]
    fn test_decode_gateway_target_none_for_garbage_payload() {
        assert_eq!(
            decode_gateway_target(&gateway_page("!!!not-base64!!!")),
            None
        );
    }

    #[test]
    fn test_decode_gateway_target_none_for_unterminated_payload() {
        assert_eq!(decode_gateway_target("s('o','QUJD"), None);
    }

    #[test]
    fn test_rot13_known_value_and_round_trip() {
        assert_eq!(rot13("Hello, World!"), "Uryyb, Jbeyq!");
        assert_eq!(rot13(&rot13("MixedCase123+/=")), "MixedCase123+/=");
    }
}
