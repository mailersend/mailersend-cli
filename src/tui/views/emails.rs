//! Email log: the emails a domain sent in the last 7 days, one row per
//! recipient, from `GET /emails`. Enter shows content and the event timeline.

use anyhow::Result;
use chrono::{Duration, Utc};
use crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use serde_json::Value;

use super::{fmt_datetime, KeyResult};
use crate::api::{self, Client};
use crate::tui::components::detail::{DetailPanel, DetailRow};
use crate::tui::components::table::{Cell, Column, Table};
use crate::tui::theme;
use crate::util::jstr;

pub const EMPTY: &str = "No emails in the last 7 days.";
pub const EMPTY_NO_DOMAINS: &str = "No domains found. Add a domain first.";

/// One page of the newest emails; /emails shares a 10 requests per minute
/// limit with /activity.
const ROWS: u64 = 100;
const DAYS: i64 = 7;

pub fn columns() -> Vec<Column> {
    vec![
        Column {
            title: "TIME",
            width: 19,
        },
        Column {
            title: "STATUS",
            width: 24,
        },
        Column {
            title: "TO",
            width: 28,
        },
        Column {
            title: "SUBJECT",
            width: 30,
        },
    ]
}

pub fn fetch(client: &Client, domain_id: &str) -> Result<Vec<Value>> {
    let now = Utc::now();
    api::fetch_all_paged(
        client,
        "/emails",
        &[
            ("domain_id", domain_id.to_string()),
            (
                "date_from",
                (now - Duration::days(DAYS)).timestamp().to_string(),
            ),
            ("date_to", now.timestamp().to_string()),
        ],
        ROWS,
    )
}

pub fn fetch_detail(client: &Client, email_id: &str) -> Result<Value> {
    Ok(client.get(&format!("/email/{email_id}"))?["data"].clone())
}

/// Status, with the suppression reason for rejected emails.
fn status(e: &Value) -> String {
    let status = jstr(e, "status");
    let reason = jstr(e, "suppression_reason");
    if reason.is_empty() {
        status
    } else {
        format!("{status} ({reason})")
    }
}

fn join(v: &Value) -> String {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

pub struct View {
    pub table: Table,
    detail: DetailPanel,
    pub items: Vec<Value>,
    pub domains: Vec<Value>,
    pub active_domain_idx: usize,
    pub loading: bool,
    pub loading_domains: bool,
    pub loading_detail: bool,
    showing_detail: bool,
}

impl View {
    pub fn new() -> Self {
        let mut table = Table::new(columns(), EMPTY);
        table.set_loading(true);
        Self {
            table,
            detail: DetailPanel::new(),
            items: Vec::new(),
            domains: Vec::new(),
            active_domain_idx: 0,
            loading: true,
            loading_domains: true,
            loading_detail: false,
            showing_detail: false,
        }
    }

    pub fn set_domains(&mut self, domains: Vec<Value>) {
        self.loading_domains = false;
        self.domains = domains;
        self.active_domain_idx = 0;
    }

    pub fn no_domains(&mut self) {
        self.loading = false;
        self.loading_domains = false;
        self.table.set_loading(false);
        self.table.set_empty_msg(EMPTY_NO_DOMAINS);
    }

    pub fn domain_id(&self) -> Option<String> {
        self.domains
            .get(self.active_domain_idx)
            .map(|d| jstr(d, "id"))
    }

    pub fn set_loaded(&mut self, items: Vec<Value>) {
        let rows = items
            .iter()
            .map(|e| {
                vec![
                    Cell::plain(fmt_datetime(&jstr(e, "created_at"))),
                    Cell::plain(status(e)),
                    Cell::plain(jstr(e, "to")),
                    Cell::plain(jstr(e, "subject")),
                ]
            })
            .collect();
        self.items = items;
        self.table.set_rows(rows);
        self.table.set_loading(false);
        self.loading = false;
    }

    pub fn handle_key(&mut self, code: KeyCode) -> KeyResult {
        if self.showing_detail {
            if matches!(code, KeyCode::Esc | KeyCode::Backspace | KeyCode::Char('q')) {
                self.showing_detail = false;
            }
            return KeyResult::None;
        }
        match code {
            KeyCode::Char('j') | KeyCode::Down => self.table.move_down(),
            KeyCode::Char('k') | KeyCode::Up => self.table.move_up(),
            KeyCode::Char('g') => self.table.goto_top(),
            KeyCode::Char('G') => self.table.goto_bottom(),
            KeyCode::Char('h') | KeyCode::Left | KeyCode::Char('l') | KeyCode::Right
                if !self.domains.is_empty() =>
            {
                let forward = matches!(code, KeyCode::Char('l') | KeyCode::Right);
                self.active_domain_idx =
                    super::step(self.domains.len(), self.active_domain_idx, forward);
                self.loading = true;
                self.table.set_loading(true);
                return KeyResult::Fetch;
            }
            KeyCode::Enter => {
                let Some(item) = self.items.get(self.table.cursor()) else {
                    return KeyResult::None;
                };
                let id = jstr(item, "id");
                self.showing_detail = true;
                self.loading_detail = true;
                self.detail.set_title("Email");
                self.detail.set_rows(vec![
                    DetailRow::new("To", jstr(item, "to")),
                    DetailRow::new("Subject", jstr(item, "subject")),
                    DetailRow::new("", "Loading content and activity..."),
                ]);
                return KeyResult::FetchDetail(id);
            }
            KeyCode::Char('r') => {
                self.loading = true;
                self.table.set_loading(true);
                return KeyResult::Fetch;
            }
            _ => {}
        }
        KeyResult::None
    }

    pub fn set_detail(&mut self, d: Value) {
        self.loading_detail = false;
        self.detail.set_title("Email");
        self.detail.set_rows(detail_rows(&d));
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, focused: bool) {
        if self.showing_detail {
            frame.render_widget(Paragraph::new(self.detail.lines()), area);
            return;
        }

        let chrome_height = if self.domains.is_empty() && !self.loading_domains {
            0
        } else {
            4
        };
        let [chrome, table_area] =
            Layout::vertical([Constraint::Length(chrome_height), Constraint::Min(0)]).areas(area);

        if !self.domains.is_empty() {
            let (tabs, width) = super::domain_tabs(&self.domains, self.active_domain_idx);
            let lines = vec![
                tabs,
                Line::styled("─".repeat(width), Style::new().fg(theme::MUTED)),
                Line::styled(
                    format!(
                        "← → to switch domains | {} emails (last {DAYS} days, newest {ROWS})",
                        self.items.len()
                    ),
                    Style::new().fg(theme::MUTED),
                ),
                Line::raw(""),
            ];
            frame.render_widget(Paragraph::new(lines), chrome);
        } else if self.loading_domains {
            frame.render_widget(
                Paragraph::new(Line::styled(
                    "Loading domains...",
                    Style::new().fg(theme::MUTED),
                )),
                chrome,
            );
        }

        self.table.set_focused(focused);
        self.table
            .set_size(table_area.width as usize, table_area.height as usize);
        frame.render_widget(Paragraph::new(self.table.lines()), table_area);
    }
}

fn detail_rows(d: &Value) -> Vec<DetailRow> {
    let mut rows = vec![
        DetailRow::new("ID", jstr(d, "id")),
        DetailRow::new("From", jstr(d, "from")),
        DetailRow::new("To", jstr(d, "to")),
        DetailRow::new("Subject", jstr(d, "subject")),
        DetailRow::new("Status", status(d)),
        DetailRow::new("Interaction", join(&d["interaction"])),
        DetailRow::new("Tags", join(&d["tags"])),
        DetailRow::new("Message ID", jstr(d, "message_id")),
        DetailRow::new("Sent", fmt_datetime(&jstr(d, "created_at"))),
        DetailRow::new("", ""),
    ];
    for ev in d["activity"].as_array().into_iter().flatten() {
        let mut kind = jstr(ev, "type");
        let reason = jstr(ev, "suppression_reason");
        if !reason.is_empty() {
            kind = format!("{kind} ({reason})");
        }
        rows.push(DetailRow::new(fmt_datetime(&jstr(ev, "created_at")), kind));
    }
    rows.push(DetailRow::new("", ""));
    let text = jstr(d, "text");
    let content = if !text.is_empty() {
        text
    } else if !jstr(d, "html").is_empty() {
        "HTML only, see mailersend email get".to_string()
    } else {
        "Not stored (content tracking is off)".to_string()
    };
    for (i, line) in content.lines().take(20).enumerate() {
        rows.push(DetailRow::new(if i == 0 { "Content" } else { "" }, line));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{empty_page, Mock};
    use serde_json::json;

    #[test]
    fn fetch_sends_domain_and_a_7_day_window() {
        let mock = Mock::fixed(empty_page());

        fetch(&mock.client, "dom-1").unwrap();

        let reqs = mock.finish();
        let r = &reqs[0];
        assert_eq!(r.path(), "/emails");
        assert_eq!(r.query_values("domain_id"), vec!["dom-1"]);
        let from: i64 = r.query_values("date_from")[0].parse().unwrap();
        let to: i64 = r.query_values("date_to")[0].parse().unwrap();
        assert_eq!(to - from, DAYS * 86_400);
        assert_eq!(r.query_values("limit"), vec!["100"]);
    }

    #[test]
    fn detail_lists_activity_and_content() {
        let rows = detail_rows(&json!({
            "id": "e1", "to": "a@x.com", "status": "rejected", "suppression_reason": "hard_bounced",
            "text": "Hello\nWorld", "html": null,
            "activity": [{"type": "suppressed", "created_at": "2026-12-01T10:00:00Z", "suppression_reason": "hard_bounced"}]
        }));
        let values: Vec<&str> = rows.iter().map(|r| r.value.as_str()).collect();
        assert!(values.contains(&"rejected (hard_bounced)"));
        assert!(values.contains(&"suppressed (hard_bounced)"));
        assert!(values.contains(&"Hello"));
        assert!(values.contains(&"World"));
    }

    #[test]
    fn arrows_switch_domain_and_refetch() {
        let mut v = View::new();
        v.set_domains(vec![json!({"id": "a"}), json!({"id": "b"})]);
        assert!(matches!(v.handle_key(KeyCode::Left), KeyResult::Fetch));
        assert_eq!(v.domain_id().as_deref(), Some("b"));
        assert!(matches!(v.handle_key(KeyCode::Right), KeyResult::Fetch));
        assert_eq!(v.domain_id().as_deref(), Some("a"));
    }

    #[test]
    fn starts_in_loading_state() {
        let v = View::new();
        assert!(v.loading);
        assert!(v
            .table
            .lines()
            .iter()
            .all(|l| !l.to_string().contains(EMPTY)));
    }
}
