use crate::tui::{state::AppState, theme::Theme};
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

fn on_off(value: bool) -> &'static str {
    if value { "On" } else { "Off" }
}

fn row<'a>(theme: &Theme, label: &'static str, value: String) -> Line<'a> {
    Line::from(vec![
        Span::styled(format!("    {label:<28}"), theme.header),
        Span::styled(value, theme.text),
    ])
}

/// Read-only dashboard for settings that otherwise only exist as env vars
/// or scattered slash commands — a single place to see what's actually in
/// effect right now, since several of these (API keys, detected players)
/// have no other visibility in the app at all.
pub fn draw(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    let mut lines: Vec<Line> = vec![
        Line::from(vec![Span::styled(
            "  Toggles",
            theme.header.add_modifier(ratatui::style::Modifier::BOLD),
        )]),
        row(
            theme,
            "Auto-update on startup",
            on_off(state.auto_update).to_string(),
        ),
        row(
            theme,
            "Autoplay next episode",
            on_off(state.autoplay_next_episode).to_string(),
        ),
        row(
            theme,
            "Auto-retry failed source",
            on_off(state.auto_retry_failed_source).to_string(),
        ),
        row(
            theme,
            "Search all providers at once",
            on_off(state.unified_search_enabled).to_string(),
        ),
        Line::from(vec![]),
        Line::from(vec![Span::styled(
            "  Providers",
            theme.header.add_modifier(ratatui::style::Modifier::BOLD),
        )]),
        row(
            theme,
            "Active provider",
            state.active_provider.label().to_string(),
        ),
        row(
            theme,
            "BDIX providers enabled",
            on_off(state.bdix_enabled).to_string(),
        ),
        row(
            theme,
            "Addon mode enabled",
            on_off(state.addons_enabled).to_string(),
        ),
        Line::from(vec![]),
        Line::from(vec![Span::styled(
            "  Playback",
            theme.header.add_modifier(ratatui::style::Modifier::BOLD),
        )]),
        row(
            theme,
            "Detected players",
            if state.available_players.is_empty() {
                "None found".to_string()
            } else {
                state
                    .available_players
                    .iter()
                    .map(|p| p.label())
                    .collect::<Vec<_>>()
                    .join(", ")
            },
        ),
        row(
            theme,
            "Download folder",
            state
                .download_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "Default".to_string()),
        ),
        Line::from(vec![]),
        Line::from(vec![Span::styled(
            "  Integrations",
            theme.header.add_modifier(ratatui::style::Modifier::BOLD),
        )]),
        row(
            theme,
            "TMDb API key",
            if state.tmdb_available {
                "Configured".to_string()
            } else {
                "Not set".to_string()
            },
        ),
        row(
            theme,
            "OpenSubtitles API key",
            if state.opensubtitles_available {
                "Configured".to_string()
            } else {
                "Not set".to_string()
            },
        ),
    ];
    lines.push(Line::from(vec![]));
    lines.push(Line::from(vec![Span::styled(
        "  Use the /toggle-* commands to change toggles; see /help.",
        theme.text_dim,
    )]));

    let content_width = lines.iter().map(Line::width).max().unwrap_or(42) as u16;
    let desired_width = content_width.saturating_add(4);
    let desired_height = lines.len() as u16 + 2;
    let popup_chunk = crate::tui::overlay::centered(area, desired_width, desired_height, 46, 100);

    crate::tui::clear_area(frame, area, theme);

    let block = Block::default()
        .title(" Settings ")
        .title_alignment(Alignment::Center)
        .title_style(theme.title)
        .borders(Borders::ALL)
        .border_type(crate::tui::overlay::border_type(state.basic_terminal))
        .border_style(theme.border_focus);

    let p = Paragraph::new(lines)
        .block(block)
        .alignment(Alignment::Left);
    frame.render_widget(p, popup_chunk);
}
