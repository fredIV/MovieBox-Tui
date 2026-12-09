//! Subtitle conversion. Browsers only play WebVTT, but providers serve SRT.

/// Converts SRT (or already-WebVTT) subtitle text to WebVTT.
pub fn to_vtt(input: &str) -> String {
    let text = input
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if text.trim_start().starts_with("WEBVTT") {
        return text;
    }
    let mut out = String::with_capacity(text.len() + 16);
    out.push_str("WEBVTT\n\n");
    for line in text.lines() {
        if line.contains("-->") {
            out.push_str(&line.replace(',', "."));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_srt_timestamps() {
        let srt = "1\r\n00:00:01,500 --> 00:00:03,250\r\nHello, world\r\n\r\n";
        let vtt = to_vtt(srt);
        assert!(vtt.starts_with("WEBVTT\n\n"));
        assert!(vtt.contains("00:00:01.500 --> 00:00:03.250"));
        // Commas in dialogue are untouched.
        assert!(vtt.contains("Hello, world"));
    }

    #[test]
    fn leaves_vtt_alone() {
        let vtt = "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nHi\n";
        assert_eq!(to_vtt(vtt), vtt);
    }

    #[test]
    fn strips_bom() {
        let vtt = to_vtt("\u{feff}1\n00:00:00,000 --> 00:00:01,000\nx\n");
        assert!(vtt.starts_with("WEBVTT"));
        assert!(!vtt.contains('\u{feff}'));
    }
}
