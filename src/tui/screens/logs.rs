use crate::tui::{state::AppState, theme::Theme};
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

const MAX_LINES: usize = 200;

pub fn draw(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    let raw_lines = crate::logging::read_recent_log_lines(MAX_LINES);

    let popup_chunk = crate::tui::overlay::centered(
        area,
        area.width.saturating_sub(4),
        area.height.saturating_sub(4),
        60,
        100,
    );
    let inner_width = popup_chunk.width.saturating_sub(4) as usize;

    let lines: Vec<Line> = if raw_lines.is_empty() {
        vec![Line::from(vec![Span::styled(
            "  No log entries yet.",
            theme.text_dim,
        )])]
    } else {
        let visible_height = popup_chunk.height.saturating_sub(3) as usize;
        let start = raw_lines.len().saturating_sub(visible_height);
        raw_lines[start..]
            .iter()
            .map(|line| {
                let style = if line.contains("ERROR") {
                    theme.error
                } else if line.contains("WARN") {
                    theme.rating
                } else {
                    theme.text
                };
                Span::styled(crate::tui::text::truncate_width(line, inner_width), style).into()
            })
            .collect()
    };

    crate::tui::clear_area(frame, area, theme);

    let block = Block::default()
        .title(format!(" Log ({}) ", crate::logging::display_path()))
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
