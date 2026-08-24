use crate::history::compute_watch_stats;
use crate::tui::{state::AppState, theme::Theme};
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

fn format_hours_minutes(total_seconds: u64) -> String {
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

pub fn draw(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    let stats = compute_watch_stats(&state.history.recent);

    let mut lines: Vec<Line> = vec![
        Line::from(vec![Span::styled(
            "  Watch Stats",
            theme.header.add_modifier(ratatui::style::Modifier::BOLD),
        )]),
        Line::from(vec![Span::styled(
            "  Based on your most recent tracked titles (up to 100).",
            theme.text_dim,
        )]),
        Line::from(vec![]),
        Line::from(vec![
            Span::styled("    Total watch time   ", theme.header),
            Span::styled(format_hours_minutes(stats.total_watch_seconds), theme.text),
        ]),
        Line::from(vec![
            Span::styled("    Completed          ", theme.header),
            Span::styled(stats.completed_count.to_string(), theme.text),
        ]),
        Line::from(vec![
            Span::styled("    In progress        ", theme.header),
            Span::styled(stats.in_progress_count.to_string(), theme.text),
        ]),
    ];

    if let Some((title, duration)) = &stats.longest_watch {
        lines.push(Line::from(vec![
            Span::styled("    Longest watch      ", theme.header),
            Span::styled(
                format!("{title} ({})", format_hours_minutes(*duration)),
                theme.text,
            ),
        ]));
    }

    if !stats.provider_counts.is_empty() {
        lines.push(Line::from(vec![]));
        lines.push(Line::from(vec![Span::styled(
            "  By Provider",
            theme.header.add_modifier(ratatui::style::Modifier::BOLD),
        )]));
        for (label, count) in &stats.provider_counts {
            lines.push(Line::from(vec![
                Span::styled(format!("    {label:<19}"), theme.header),
                Span::styled(count.to_string(), theme.text),
            ]));
        }
    }

    let content_width = lines.iter().map(Line::width).max().unwrap_or(42) as u16;
    let desired_width = content_width.saturating_add(4);
    let desired_height = lines.len() as u16 + 2;
    let popup_chunk = crate::tui::overlay::centered(area, desired_width, desired_height, 40, 100);

    crate::tui::clear_area(frame, area, theme);

    let block = Block::default()
        .title(" Stats ")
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
