use moviebox_tui::{service::MovieBoxService, web};
use std::{net::SocketAddr, sync::Arc};

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
        .or_else(|| {
            args.iter()
                .find_map(|a| a.strip_prefix(&format!("{name}=")).map(str::to_string))
        })
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("moviebox-web {}", env!("CARGO_PKG_VERSION"));
        println!("Serves MovieBox-Tui in a browser.\n");
        println!(
            "Usage: moviebox-web [--port 8080] [--host 0.0.0.0] [--token SECRET] [--name moviebox] [--no-mdns]\n"
        );
        println!(
            "  --name    the name other devices can use: http://NAME.local:PORT (default moviebox)"
        );
        println!("  --no-mdns don't announce that name on the network");
        println!("  --token   require this secret (or set MOVIEBOX_WEB_TOKEN); the first");
        println!("            visit to /?token=SECRET stores a cookie.");
        return Ok(());
    }
    let _ = rustls::crypto::ring::default_provider().install_default();
    moviebox_tui::logging::init();

    let port: u16 = arg_value(&args, "--port")
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);
    let host = arg_value(&args, "--host").unwrap_or_else(|| "0.0.0.0".into());
    let token = arg_value(&args, "--token").or_else(|| std::env::var("MOVIEBOX_WEB_TOKEN").ok());
    let addr: SocketAddr = format!("{host}:{port}").parse().map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("bad address: {e}"),
        )
    })?;

    // Conversions left behind by an earlier run.
    let _ = std::fs::remove_dir_all(web::transcode::root_dir());
    let state = Arc::new(web::WebState::new(
        MovieBoxService::new_resuming_session(),
        token.clone(),
    ));
    let suffix = token
        .filter(|t| !t.is_empty())
        .map(|t| format!("/?token={t}"))
        .unwrap_or_default();
    println!("MovieBox web is running.");
    println!("  This computer:  http://localhost:{port}{suffix}");
    let addrs = web::lan_addresses();
    if let Some((name, ip)) = addrs.first() {
        println!("  On your network (iPad, phone): http://{ip}:{port}{suffix}   [{name}]");
        for (name, ip) in addrs.iter().skip(1) {
            println!("      also: http://{ip}:{port}{suffix}   [{name}]");
        }
        println!(
            "  Use the address for your home network (usually 192.168.x.x). 10.x addresses are often a VPN."
        );
    }

    // A name that keeps working when the IP changes.
    let _announcement = if args.iter().any(|a| a == "--no-mdns") {
        None
    } else {
        let name = arg_value(&args, "--name").unwrap_or_else(|| "moviebox".into());
        match web::discovery::advertise(
            &name,
            &web::discovery::addresses_to_advertise(&addrs),
            port,
        ) {
            Ok(ad) => {
                println!(
                    "  Easy name (bookmark this): http://{}:{port}{suffix}",
                    ad.host
                );
                Some(ad)
            }
            Err(e) => {
                println!("  (Couldn't announce a .local name: {e}. Use the address above.)");
                None
            }
        }
    };

    // Scan with the iPad camera to open it.
    if let Some((_, ip)) = addrs.first() {
        if let Some(qr) = web::discovery::qr_text(&format!("http://{ip}:{port}{suffix}")) {
            println!("\nScan to open on your iPad:\n{qr}");
        }
    }
    println!("Log file: {}", moviebox_tui::logging::display_path());
    println!("Press Ctrl+C to stop.");
    web::serve_until_ctrl_c(addr, state).await
}
