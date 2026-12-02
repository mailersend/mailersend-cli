pub mod activity;
pub mod analytics;
pub mod domains;
pub mod emails;
pub mod messages;
pub mod suppressions;
pub mod templates;

use chrono::DateTime;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;

use crate::tui::theme;
use crate::util::jstr;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ViewType {
    Domains,
    Activity,
    Analytics,
    Messages,
    Suppressions,
    Templates,
    Emails,
}

impl ViewType {
    pub const ALL: [ViewType; 7] = [
        ViewType::Domains,
        ViewType::Activity,
        ViewType::Analytics,
        ViewType::Messages,
        ViewType::Suppressions,
        ViewType::Templates,
        ViewType::Emails,
    ];

    pub fn index(self) -> usize {
        match self {
            ViewType::Domains => 0,
            ViewType::Activity => 1,
            ViewType::Analytics => 2,
            ViewType::Messages => 3,
            ViewType::Suppressions => 4,
            ViewType::Templates => 5,
            ViewType::Emails => 6,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ViewType::Domains => "Domains",
            ViewType::Activity => "Activity",
            ViewType::Analytics => "Analytics",
            ViewType::Messages => "Messages",
            ViewType::Suppressions => "Suppressions",
            ViewType::Templates => "Templates",
            ViewType::Emails => "Email Log",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            ViewType::Domains => "◉",
            ViewType::Activity => "◈",
            ViewType::Analytics => "◆",
            ViewType::Messages => "◇",
            ViewType::Suppressions => "◌",
            ViewType::Templates => "▣",
            ViewType::Emails => "✉",
        }
    }
}

/// The domain tab strip shared by views that need a domain. Returns the
/// line and its width.
pub fn domain_tabs(domains: &[Value], active: usize) -> (Line<'static>, usize) {
    let mut tabs: Vec<Span<'static>> = Vec::new();
    let mut width = 0usize;
    for (i, d) in domains.iter().enumerate() {
        let mut name = jstr(d, "name");
        if name.chars().count() > 20 {
            name = format!("{}...", name.chars().take(17).collect::<String>());
        }
        let label = format!("  {name}  ");
        width += label.chars().count();
        let style = if i == active {
            Style::new()
                .fg(theme::PRIMARY)
                .bg(theme::BG_SELECTED)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new()
        };
        tabs.push(Span::styled(label, style));
    }
    (Line::from(tabs), width)
}

/// Index of the previous or next domain, wrapping around.
pub fn step(len: usize, idx: usize, forward: bool) -> usize {
    match (len, forward) {
        (0, _) => 0,
        (_, true) => (idx + 1) % len,
        (_, false) if idx == 0 => len - 1,
        (_, false) => idx - 1,
    }
}
pub fn fmt_date(value: &str) -> String {
    DateTime::parse_from_rfc3339(value)
        .map(|date| date.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|_| value.to_string())
}

pub fn fmt_datetime(value: &str) -> String {
    DateTime::parse_from_rfc3339(value)
        .map(|date| date.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|_| value.to_string())
}

pub enum KeyResult {
    None,
    Fetch,
    FetchDetail(String),
}
