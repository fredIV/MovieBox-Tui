//! Making the server easy to reach: a QR code for the address, and a
//! `<name>.local` name that other devices on the network can look up (mDNS/Bonjour),
//! so the address doesn't change when the PC's IP does.

use qrcode::{QrCode, render::unicode::Dense1x2};
use std::net::Ipv4Addr;

/// A QR code for `url` as terminal text, drawn so it looks black-on-white on a dark
/// terminal (scanners read either way, but this is the usual look).
pub fn qr_text(url: &str) -> Option<String> {
    let code = QrCode::new(url.as_bytes()).ok()?;
    Some(
        code.render::<Dense1x2>()
            .dark_color(Dense1x2::Light)
            .light_color(Dense1x2::Dark)
            .quiet_zone(true)
            .build(),
    )
}

/// A valid mDNS host label from a user-chosen name: lowercase letters, digits and
/// hyphens. Falls back to `moviebox`.
pub fn host_label(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "moviebox".to_string()
    } else {
        trimmed.chars().take(40).collect()
    }
}

/// Which of this computer's addresses to advertise: home-network (192.168.x.x)
/// addresses if there are any, so a VPN adapter's address isn't handed out.
pub fn addresses_to_advertise(ranked: &[(String, Ipv4Addr)]) -> Vec<Ipv4Addr> {
    let home: Vec<Ipv4Addr> = ranked
        .iter()
        .filter(|(_, ip)| ip.octets()[..2] == [192, 168])
        .map(|(_, ip)| *ip)
        .collect();
    if home.is_empty() {
        ranked.iter().map(|(_, ip)| *ip).collect()
    } else {
        home
    }
}

/// Keeps the `<name>.local` announcement alive; dropping it stops it.
pub struct Advertisement {
    daemon: mdns_sd::ServiceDaemon,
    pub host: String,
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

/// Starts answering lookups of `<name>.local` with `addrs`, and advertises the server
/// as a web service. Errors (no multicast, port in use) are returned for the caller to
/// report; the server works without it.
pub fn advertise(name: &str, addrs: &[Ipv4Addr], port: u16) -> Result<Advertisement, String> {
    if addrs.is_empty() {
        return Err("no network address to announce".into());
    }
    let label = host_label(name);
    let host = format!("{label}.local.");
    let ips = addrs
        .iter()
        .map(|a| a.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let daemon = mdns_sd::ServiceDaemon::new().map_err(|e| e.to_string())?;
    let info = mdns_sd::ServiceInfo::new(
        "_http._tcp.local.",
        &label,
        &host,
        ips.as_str(),
        port,
        &[("path", "/")][..],
    )
    .map_err(|e| e.to_string())?;
    daemon.register(info).map_err(|e| e.to_string())?;
    Ok(Advertisement {
        daemon,
        host: format!("{label}.local"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_labels_are_cleaned() {
        assert_eq!(host_label("MovieBox"), "moviebox");
        assert_eq!(host_label("  My PC!! "), "my-pc");
        assert_eq!(host_label("---"), "moviebox");
        assert_eq!(host_label(""), "moviebox");
        assert!(host_label(&"a".repeat(100)).len() <= 40);
    }

    #[test]
    fn home_addresses_are_advertised_ahead_of_vpn_ones() {
        let ip = |a, b, c, d| Ipv4Addr::new(a, b, c, d);
        let ranked = vec![
            ("Ethernet".to_string(), ip(192, 168, 1, 230)),
            ("VPN".to_string(), ip(10, 2, 0, 2)),
        ];
        assert_eq!(addresses_to_advertise(&ranked), vec![ip(192, 168, 1, 230)]);
        // No home address: offer what there is.
        let only_vpn = vec![("VPN".to_string(), ip(10, 2, 0, 2))];
        assert_eq!(addresses_to_advertise(&only_vpn), vec![ip(10, 2, 0, 2)]);
        assert!(addresses_to_advertise(&[]).is_empty());
    }

    #[test]
    fn announcing_nothing_is_an_error() {
        assert!(advertise("moviebox", &[], 8080).is_err());
    }

    /// Turns the printed QR back into an image the way a person sees it (ink where the
    /// terminal shows a lit block) and scans it.
    fn scan(text: &str) -> String {
        let lines: Vec<&str> = text.lines().collect();
        let width = lines.iter().map(|l| l.chars().count()).max().unwrap();
        let scale = 6usize;
        let (w, h) = (width * scale, lines.len() * 2 * scale);
        let mut img = image::GrayImage::from_pixel(w as u32, h as u32, image::Luma([0]));
        for (row, line) in lines.iter().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                // lit = shows as white on a dark terminal
                let (top, bottom) = match ch {
                    '█' => (true, true),
                    '▀' => (true, false),
                    '▄' => (false, true),
                    _ => (false, false),
                };
                for (half, lit) in [(0usize, top), (1, bottom)] {
                    if !lit {
                        continue;
                    }
                    for dy in 0..scale {
                        for dx in 0..scale {
                            img.put_pixel(
                                (col * scale + dx) as u32,
                                ((row * 2 + half) * scale + dy) as u32,
                                image::Luma([255]),
                            );
                        }
                    }
                }
            }
        }
        let mut prepared = rqrr::PreparedImage::prepare(img);
        let grids = prepared.detect_grids();
        assert_eq!(grids.len(), 1, "one QR code found");
        let (_, content) = grids[0].decode().expect("decodes");
        content
    }

    #[test]
    fn the_printed_qr_code_scans_back_to_the_address() {
        let url = "http://192.168.1.230:8080/?token=abc123";
        let text = qr_text(url).unwrap();
        assert!(text.lines().count() > 10);
        assert_eq!(scan(&text), url);
    }
}
