use anyhow::Result;
use crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use serde_json::Value;

use super::{fmt_date, fmt_datetime, KeyResult};
use crate::api::{self, Client};
use crate::tui::components::detail::{DetailPanel, DetailRow};
use crate::tui::components::table::{Cell, Column, Table};
use crate::util::{jint, jpath, jstr};

pub const EMPTY: &str = "No templates found.";

pub fn columns() -> Vec<Column> {
    vec![
        Column {
            title: "NAME",
            width: 32,
        },
        Column {
            title: "TYPE",
            width: 8,
        },
        Column {
            title: "ID",
            width: 18,
        },
        Column {
            title: "CREATED",
            width: 10,
        },
    ]
}

pub fn fetch(client: &Client) -> Result<Vec<Value>> {
    api::fetch_all_paged(client, "/templates", &[], 0)
}

pub fn fetch_detail(client: &Client, template_id: &str) -> Result<Value> {
    Ok(client.get(&format!("/templates/{template_id}"))?["data"].clone())
}

pub struct View {
    pub table: Table,
    detail: DetailPanel,
    pub items: Vec<Value>,
    pub loading: bool,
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
            loading: true,
            loading_detail: false,
            showing_detail: false,
        }
    }

    pub fn set_loaded(&mut self, items: Vec<Value>) {
        let rows = items
            .iter()
            .map(|t| {
                vec![
                    Cell::plain(jstr(t, "name")),
                    Cell::plain(jstr(t, "type")),
                    Cell::plain(jstr(t, "id")),
                    Cell::plain(fmt_date(&jstr(t, "created_at"))),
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
            KeyCode::Enter => {
                let Some(item) = self.items.get(self.table.cursor()) else {
                    return KeyResult::None;
                };
                let id = jstr(item, "id");
                self.showing_detail = true;
                self.loading_detail = true;
                self.detail.set_title("Template");
                self.detail.set_rows(vec![
                    DetailRow::new("Name", jstr(item, "name")),
                    DetailRow::new("ID", id.clone()),
                    DetailRow::new("", "Loading details..."),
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
        self.detail.set_title("Template");
        self.detail.set_rows(detail_rows(&d));
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, focused: bool) {
        if self.showing_detail {
            frame.render_widget(Paragraph::new(self.detail.lines()), area);
            return;
        }
        self.table.set_focused(focused);
        self.table
            .set_size(area.width as usize, area.height as usize);
        frame.render_widget(Paragraph::new(self.table.lines()), area);
    }
}

fn detail_rows(d: &Value) -> Vec<DetailRow> {
    let s = &d["template_stats"];
    let rate = |key: &str| {
        let v = jstr(s, key);
        if v.is_empty() {
            String::new()
        } else {
            format!(" ({v}%)")
        }
    };
    let mut rows = vec![
        DetailRow::new("Name", jstr(d, "name")),
        DetailRow::new("ID", jstr(d, "id")),
        DetailRow::new("Type", jstr(d, "type")),
        DetailRow::new("Domain", jpath(d, "domain.name")),
        DetailRow::new("Created", fmt_datetime(&jstr(d, "created_at"))),
        DetailRow::new("", ""),
        DetailRow::new("Sent", jint(s, "total").to_string()),
        DetailRow::new(
            "Delivered",
            format!("{}{}", jint(s, "delivered"), rate("delivery_rate")),
        ),
        DetailRow::new(
            "Opened",
            format!("{}{}", jint(s, "opened"), rate("open_rate")),
        ),
        DetailRow::new(
            "Clicked",
            format!("{}{}", jint(s, "clicked"), rate("click_rate")),
        ),
        DetailRow::new("Rejected", jint(s, "rejected").to_string()),
        DetailRow::new("Last Sent", fmt_datetime(&jstr(s, "last_email_sent_at"))),
    ];
    let translations: Vec<String> = d["translations"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| format!("{} ({})", jstr(t, "language"), jstr(t, "status")))
        .collect();
    if !translations.is_empty() {
        rows.push(DetailRow::new("Translations", translations.join(", ")));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detail_shows_stats_with_rates() {
        let rows = detail_rows(&json!({
            "name": "Welcome", "id": "t1", "type": "html",
            "template_stats": {"total": 10, "delivered": 9, "delivery_rate": "90",
                               "opened": 3, "open_rate": "33"},
            "translations": [{"language": "es", "status": "published"}]
        }));
        let find = |label: &str| {
            rows.iter()
                .find(|r| r.label == label)
                .map(|r| r.value.clone())
        };
        assert_eq!(find("Delivered").as_deref(), Some("9 (90%)"));
        assert_eq!(find("Opened").as_deref(), Some("3 (33%)"));
        assert_eq!(find("Clicked").as_deref(), Some("0"));
        assert_eq!(find("Translations").as_deref(), Some("es (published)"));
    }

    #[test]
    fn loaded_rows_fill_the_table() {
        let mut v = View::new();
        v.set_loaded(vec![json!({"id": "t1", "name": "A", "type": "html"})]);
        assert!(!v.loading);
        assert_eq!(v.items.len(), 1);
        assert!(matches!(v.handle_key(KeyCode::Enter), KeyResult::FetchDetail(id) if id == "t1"));
    }
}
