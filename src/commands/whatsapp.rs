use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};

use crate::api::{self, Client};
use crate::cli::Ctx;
use crate::output;
use crate::prompt;
use crate::util::{jpath, jstr, parse_date};

#[derive(Args)]
#[command(
    long_about = "Send WhatsApp template messages and read messages, items \
(one per recipient), activities, inbound messages, recipients and templates. \
Messages, items and activities are kept for 7 days."
)]
pub struct Cmd {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// Send an approved template to up to 10 recipients
    #[command(
        long_about = "Send an approved WhatsApp template. --body-var, --header-var \
and --button-var fill numbered variables in order and apply to every recipient. For \
named variables or different values per recipient, pass --personalization-file with \
the API's personalization array."
    )]
    Send {
        /// sender: phone number, Meta phone number ID, username or sender ID (required)
        #[arg(long, default_value = "")]
        from: String,
        /// recipient phone numbers or BSUIDs, comma-separated, max 10 (required)
        #[arg(long, value_delimiter = ',')]
        to: Vec<String>,
        /// approved template ID (required)
        #[arg(long, default_value = "")]
        template_id: String,
        /// body variable value, repeat in order
        #[arg(long = "body-var")]
        body_vars: Vec<String>,
        /// header variable value, repeat in order
        #[arg(long = "header-var", conflicts_with = "header_media")]
        header_vars: Vec<String>,
        /// https link for a media header (image, video or document)
        #[arg(long)]
        header_media: Option<String>,
        /// file name shown for a document header
        #[arg(long, requires = "header_media")]
        header_filename: Option<String>,
        /// URL button variable value, repeat in order
        #[arg(long = "button-var")]
        button_vars: Vec<String>,
        /// JSON file with the personalization array; replaces the --*-var flags
        #[arg(long, conflicts_with_all = ["body_vars", "header_vars", "header_media", "button_vars"])]
        personalization_file: Option<String>,
    },
    /// Sent messages
    Message {
        #[command(subcommand)]
        command: MessageSub,
    },
    /// Per-recipient deliveries of sent messages
    Item {
        #[command(subcommand)]
        command: ItemSub,
    },
    /// Delivery events
    Activity {
        #[command(subcommand)]
        command: ActivitySub,
    },
    /// Messages received from customers
    Inbound {
        #[command(subcommand)]
        command: InboundSub,
    },
    /// Recipients and their status
    Recipient {
        #[command(subcommand)]
        command: RecipientSub,
    },
    /// Message templates
    Template {
        #[command(subcommand)]
        command: TemplateSub,
    },
}

/// Paging and date window shared by the lists.
#[derive(Args, Default)]
struct Window {
    /// maximum number of rows to return (0 = up to 10000)
    #[arg(long, default_value_t = 25)]
    limit: u64,
    /// start date as YYYY-MM-DD or unix timestamp
    #[arg(long, default_value = "")]
    date_from: String,
    /// end date as YYYY-MM-DD or unix timestamp
    #[arg(long, default_value = "")]
    date_to: String,
}

impl Window {
    fn push_query(&self, q: &mut Vec<(&'static str, String)>) -> Result<()> {
        if !self.date_from.is_empty() {
            q.push(("date_from", parse_date(&self.date_from)?.to_string()));
        }
        if !self.date_to.is_empty() {
            q.push(("date_to", parse_date(&self.date_to)?.to_string()));
        }
        Ok(())
    }
}

#[derive(Subcommand)]
enum MessageSub {
    /// List sent messages
    List {
        /// sender ID (whatsapp_account_id)
        #[arg(long, default_value = "")]
        sender: String,
        /// sender phone number
        #[arg(long, default_value = "")]
        from: String,
        /// template ID
        #[arg(long, default_value = "")]
        template_id: String,
        #[command(flatten)]
        window: Window,
    },
    /// Get a message with its items
    #[command(arg_required_else_help = true)]
    Get {
        /// message ID
        id: String,
    },
}

#[derive(Subcommand)]
enum ItemSub {
    /// List items, one per recipient of a message
    List {
        /// recipient phone number, username or BSUID
        #[arg(long, default_value = "")]
        recipient: String,
        /// message ID
        #[arg(long, default_value = "")]
        message_id: String,
        /// status, comma-separated (queued, sent, delivered, read, failed)
        #[arg(long, value_delimiter = ',')]
        status: Vec<String>,
        /// sender ID (whatsapp_account_id)
        #[arg(long, default_value = "")]
        sender: String,
        /// sender phone number
        #[arg(long, default_value = "")]
        from: String,
        /// template ID
        #[arg(long, default_value = "")]
        template_id: String,
        #[command(flatten)]
        window: Window,
    },
    /// Get an item with its recipient and activity
    #[command(arg_required_else_help = true)]
    Get {
        /// item ID
        id: String,
    },
}

#[derive(Subcommand)]
enum ActivitySub {
    /// List delivery events
    List {
        /// item ID
        #[arg(long, default_value = "")]
        item_id: String,
        /// message ID
        #[arg(long, default_value = "")]
        message_id: String,
        /// recipient phone number, username or BSUID
        #[arg(long, default_value = "")]
        recipient: String,
        /// event type, comma-separated (queued, sent, delivered, read, failed)
        #[arg(long = "type", value_delimiter = ',')]
        types: Vec<String>,
        #[command(flatten)]
        window: Window,
    },
}

#[derive(Subcommand)]
enum InboundSub {
    /// List received messages
    List {
        /// receiving sender ID (whatsapp_account_id)
        #[arg(long, default_value = "")]
        sender: String,
        /// customer phone number or BSUID
        #[arg(long, default_value = "")]
        from: String,
        /// message type, comma-separated (text, image, audio, video, document, sticker,
        /// location, contacts, interactive, button, order, reaction, system, unknown, unsupported)
        #[arg(long = "type", value_delimiter = ',')]
        types: Vec<String>,
        #[command(flatten)]
        window: Window,
    },
    /// Get a received message
    #[command(arg_required_else_help = true)]
    Get {
        /// inbound message ID
        id: String,
    },
}

#[derive(Subcommand)]
enum RecipientSub {
    /// List recipients
    List {
        /// status (active, invalid, suppressed, blocked)
        #[arg(long, default_value = "")]
        status: String,
        /// phone number
        #[arg(long, default_value = "")]
        phone_number: String,
        /// maximum number of rows to return (0 = up to 10000)
        #[arg(long, default_value_t = 25)]
        limit: u64,
    },
    /// Get a recipient with its latest deliveries
    #[command(arg_required_else_help = true)]
    Get {
        /// recipient ID
        id: String,
    },
}

#[derive(Subcommand)]
enum TemplateSub {
    /// List templates
    List {
        /// sender ID (whatsapp_account_id)
        #[arg(long, default_value = "")]
        sender: String,
        /// status, e.g. approved, pending, rejected
        #[arg(long, default_value = "")]
        status: String,
        /// category (UTILITY, AUTHENTICATION, MARKETING)
        #[arg(long, default_value = "")]
        category: String,
        /// language, e.g. en_US
        #[arg(long, default_value = "")]
        language: String,
        /// maximum number of rows to return (0 = up to 10000)
        #[arg(long, default_value_t = 25)]
        limit: u64,
    },
    /// Get a template with its components
    #[command(arg_required_else_help = true)]
    Get {
        /// template ID
        id: String,
    },
}

pub fn run(ctx: &Ctx, cmd: Cmd) -> Result<()> {
    let client = ctx.client()?;
    match cmd.command {
        Sub::Send {
            from,
            to,
            template_id,
            body_vars,
            header_vars,
            header_media,
            header_filename,
            button_vars,
            personalization_file,
        } => {
            let from = prompt::require_arg(&from, "from", "Sender")?;
            let template_id = prompt::require_arg(&template_id, "template-id", "Template ID")?;
            let to = prompt::require_slice_arg(&to, "to", "Recipients")?;
            let personalization = match personalization_file {
                Some(path) => {
                    let raw = std::fs::read_to_string(&path)
                        .with_context(|| format!("failed to read {path}"))?;
                    Some(serde_json::from_str(&raw).context("personalization file is not JSON")?)
                }
                None => None,
            };
            let vars = Vars {
                body: body_vars,
                header: header_vars,
                header_media,
                header_filename,
                buttons: button_vars,
            };
            let body = send_body(&from, &to, &template_id, &vars, personalization)?;
            send(ctx, &client, &body)
        }
        Sub::Message { command } => match command {
            MessageSub::List {
                sender,
                from,
                template_id,
                window,
            } => {
                let mut q = Vec::new();
                push_some(
                    &mut q,
                    [
                        ("whatsapp_account_id", &sender),
                        ("from", &from),
                        ("template_id", &template_id),
                    ],
                );
                window.push_query(&mut q)?;
                let items = fetch(&client, "/whatsapp/messages", &q, window.limit)?;
                table(ctx, &items, MESSAGE_COLS)
            }
            MessageSub::Get { id } => {
                let body = client.get(&format!("/whatsapp/messages/{id}"))?;
                show(ctx, &body, MESSAGE_FIELDS, Some(("items", ITEM_COLS)))
            }
        },
        Sub::Item { command } => match command {
            ItemSub::List {
                recipient,
                message_id,
                status,
                sender,
                from,
                template_id,
                window,
            } => {
                let mut q = Vec::new();
                push_some(
                    &mut q,
                    [
                        ("recipient", &recipient),
                        ("whatsapp_message_id", &message_id),
                        ("whatsapp_account_id", &sender),
                        ("from", &from),
                        ("template_id", &template_id),
                    ],
                );
                push_array(&mut q, "status[]", &status);
                window.push_query(&mut q)?;
                let items = fetch(&client, "/whatsapp/items", &q, window.limit)?;
                table(ctx, &items, ITEM_COLS)
            }
            ItemSub::Get { id } => {
                let body = client.get(&format!("/whatsapp/items/{id}"))?;
                show(ctx, &body, ITEM_FIELDS, Some(("activity", EVENT_COLS)))
            }
        },
        Sub::Activity {
            command:
                ActivitySub::List {
                    item_id,
                    message_id,
                    recipient,
                    types,
                    window,
                },
        } => {
            let mut q = Vec::new();
            push_some(
                &mut q,
                [
                    ("whatsapp_item_id", &item_id),
                    ("whatsapp_message_id", &message_id),
                    ("recipient", &recipient),
                ],
            );
            push_array(&mut q, "type[]", &types);
            window.push_query(&mut q)?;
            let items = fetch(&client, "/whatsapp/activities", &q, window.limit)?;
            table(ctx, &items, ACTIVITY_COLS)
        }
        Sub::Inbound { command } => match command {
            InboundSub::List {
                sender,
                from,
                types,
                window,
            } => {
                let mut q = Vec::new();
                push_some(&mut q, [("whatsapp_account_id", &sender), ("from", &from)]);
                push_array(&mut q, "type[]", &types);
                window.push_query(&mut q)?;
                let items = fetch(&client, "/whatsapp/inbound-messages", &q, window.limit)?;
                table(ctx, &items, INBOUND_COLS)
            }
            InboundSub::Get { id } => {
                let body = client.get(&format!("/whatsapp/inbound-messages/{id}"))?;
                show(ctx, &body, INBOUND_FIELDS, None)?;
                if !ctx.json {
                    let content = &body["data"]["meta"];
                    if !content.is_null() {
                        println!("\nContent:\n{}", serde_json::to_string_pretty(content)?);
                    }
                }
                Ok(())
            }
        },
        Sub::Recipient { command } => match command {
            RecipientSub::List {
                status,
                phone_number,
                limit,
            } => {
                let mut q = Vec::new();
                push_some(
                    &mut q,
                    [("status", &status), ("phone_number", &phone_number)],
                );
                let items = fetch(&client, "/whatsapp/recipients", &q, limit)?;
                table(ctx, &items, RECIPIENT_COLS)
            }
            RecipientSub::Get { id } => {
                let body = client.get(&format!("/whatsapp/recipients/{id}"))?;
                show(ctx, &body, RECIPIENT_FIELDS, Some(("items", ITEM_COLS)))
            }
        },
        Sub::Template { command } => match command {
            TemplateSub::List {
                sender,
                status,
                category,
                language,
                limit,
            } => {
                let mut q = Vec::new();
                push_some(
                    &mut q,
                    [
                        ("whatsapp_account_id", &sender),
                        ("status", &status),
                        ("category", &category),
                        ("language", &language),
                    ],
                );
                let items = fetch(&client, "/whatsapp/templates", &q, limit)?;
                table(ctx, &items, TEMPLATE_COLS)
            }
            TemplateSub::Get { id } => {
                let body = client.get(&format!("/whatsapp/templates/{id}"))?;
                show(
                    ctx,
                    &body,
                    TEMPLATE_FIELDS,
                    Some(("components.buttons", BUTTON_COLS)),
                )
            }
        },
    }
}

// Every WhatsApp list serves pages 1 to 100; 100 pages of 100 rows.
const MAX_ROWS: u64 = 10_000;

fn fetch(client: &Client, path: &str, query: &[(&str, String)], limit: u64) -> Result<Vec<Value>> {
    let limit = if limit == 0 || limit > MAX_ROWS {
        MAX_ROWS
    } else {
        limit
    };
    api::fetch_all_paged(client, path, query, limit)
}

fn push_some<const N: usize>(
    q: &mut Vec<(&'static str, String)>,
    pairs: [(&'static str, &String); N],
) {
    for (key, value) in pairs {
        if !value.is_empty() {
            q.push((key, value.clone()));
        }
    }
}

fn push_array(q: &mut Vec<(&'static str, String)>, key: &'static str, values: &[String]) {
    for v in values.iter().map(|v| v.trim()).filter(|v| !v.is_empty()) {
        q.push((key, v.to_string()));
    }
}

/// Template variables from the command line, the same for every recipient.
#[derive(Default)]
struct Vars {
    body: Vec<String>,
    header: Vec<String>,
    header_media: Option<String>,
    header_filename: Option<String>,
    buttons: Vec<String>,
}

impl Vars {
    fn data(&self) -> Option<Value> {
        let mut data = json!({});
        if let Some(link) = &self.header_media {
            let mut header = json!({ "link": link });
            if let Some(name) = &self.header_filename {
                header["filename"] = json!(name);
            }
            data["header"] = header;
        } else if !self.header.is_empty() {
            data["header"] = json!(self.header);
        }
        if !self.body.is_empty() {
            data["body"] = json!(self.body);
        }
        if !self.buttons.is_empty() {
            data["buttons"] = json!(self.buttons);
        }
        data.as_object()
            .is_some_and(|o| !o.is_empty())
            .then_some(data)
    }
}

fn send_body(
    from: &str,
    to: &[String],
    template_id: &str,
    vars: &Vars,
    personalization: Option<Value>,
) -> Result<Value> {
    let to: Vec<&str> = to
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .collect();
    if to.is_empty() {
        bail!("--to is required");
    }
    if to.len() > 10 {
        bail!("--to takes at most 10 recipients, got {}", to.len());
    }
    let mut body = json!({ "from": from, "to": to, "template_id": template_id });
    if let Some(p) = personalization {
        if !p.is_array() {
            bail!("the personalization file must hold a JSON array");
        }
        body["personalization"] = p;
    } else if let Some(data) = vars.data() {
        let per: Vec<Value> = to
            .iter()
            .map(|t| json!({ "to": t, "data": data }))
            .collect();
        body["personalization"] = json!(per);
    }
    Ok(body)
}

fn send(ctx: &Ctx, client: &Client, body: &Value) -> Result<()> {
    let resp = client.request_full("POST", "/whatsapp/send", &[], Some(body))?;
    let id = resp
        .header("x-message-id")
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| jpath(&resp.body, "data.id"));

    if ctx.json {
        return output::json(&json!({ "status": "queued", "message_id": id }));
    }
    output::success(&format!(
        "WhatsApp message queued. Message ID: {id}. Delivery per recipient: mailersend whatsapp item list --message-id {id}"
    ));
    Ok(())
}

/// A column is a header and a JSON path into the row.
type Cols = &'static [(&'static str, &'static str)];

const MESSAGE_COLS: Cols = &[
    ("ID", "id"),
    ("FROM", "from"),
    ("TO", "to"),
    ("TEMPLATE", "template_id"),
    ("CREATED AT", "created_at"),
];
const ITEM_COLS: Cols = &[
    ("ID", "id"),
    ("TO", "to"),
    ("STATUS", "status"),
    ("TEMPLATE", "template_name"),
    ("ERROR", "error_message"),
    ("CREATED AT", "created_at"),
];
const ACTIVITY_COLS: Cols = &[
    ("ID", "id"),
    ("ITEM", "whatsapp_item_id"),
    ("TO", "to"),
    ("TYPE", "type"),
    ("CREATED AT", "created_at"),
];
const EVENT_COLS: Cols = &[("TIME", "created_at"), ("EVENT", "type")];
const INBOUND_COLS: Cols = &[
    ("ID", "id"),
    ("FROM", "from"),
    ("TYPE", "type"),
    ("PREVIEW", "@preview"),
    ("RECEIVED AT", "received_at"),
];
const RECIPIENT_COLS: Cols = &[
    ("ID", "id"),
    ("PHONE", "phone_number"),
    ("USERNAME", "username"),
    ("STATUS", "status"),
    ("CREATED AT", "created_at"),
];
const TEMPLATE_COLS: Cols = &[
    ("ID", "id"),
    ("NAME", "name"),
    ("CATEGORY", "category"),
    ("LANGUAGE", "language"),
    ("STATUS", "status"),
    ("SENDER", "whatsapp_account_id"),
];
const BUTTON_COLS: Cols = &[("BUTTON", "type"), ("TEXT", "text"), ("URL", "url")];

const MESSAGE_FIELDS: Cols = &[
    ("ID", "id"),
    ("From", "from"),
    ("To", "to"),
    ("Sender ID", "whatsapp_account_id"),
    ("Template ID", "template_id"),
    ("Created At", "created_at"),
];
const ITEM_FIELDS: Cols = &[
    ("ID", "id"),
    ("Message ID", "whatsapp_message_id"),
    ("From", "from"),
    ("To", "to"),
    ("Status", "status"),
    ("Template", "template_name"),
    ("Error Code", "error_code"),
    ("Error", "error_message"),
    ("Recipient ID", "recipient.id"),
    ("Recipient Status", "recipient.status"),
    ("Created At", "created_at"),
];
const INBOUND_FIELDS: Cols = &[
    ("ID", "id"),
    ("From", "from"),
    ("To", "to"),
    ("Type", "type"),
    ("Sender ID", "whatsapp_account_id"),
    ("Reply To", "context.message_id"),
    ("Received At", "received_at"),
];
const RECIPIENT_FIELDS: Cols = &[
    ("ID", "id"),
    ("Phone", "phone_number"),
    ("Username", "username"),
    ("Status", "status"),
    ("Created At", "created_at"),
];
const TEMPLATE_FIELDS: Cols = &[
    ("ID", "id"),
    ("Name", "name"),
    ("Readable Name", "readable_name"),
    ("Category", "category"),
    ("Language", "language"),
    ("Status", "status"),
    ("Sender ID", "whatsapp_account_id"),
    ("Header", "components.header.text"),
    ("Header Format", "components.header.format"),
    ("Body", "components.body.text"),
    ("Updated At", "updated_at"),
];

/// Reads a column value. Arrays of strings are joined; `@preview` is the
/// text of an inbound message.
fn cell(row: &Value, path: &str) -> String {
    if path == "@preview" {
        return preview(row);
    }
    let mut cur = row;
    for part in path.split('.') {
        cur = &cur[part];
    }
    match cur {
        Value::Array(a) => a
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        _ => jpath(row, path),
    }
}

/// `meta` on an inbound message is its content, not pagination.
fn preview(row: &Value) -> String {
    let meta = &row["meta"];
    for key in [
        "body", "caption", "text", "title", "emoji", "name", "filename",
    ] {
        let v = jstr(meta, key);
        if !v.is_empty() {
            return output::truncate(&v, 40);
        }
    }
    String::new()
}

fn rows(items: &[Value], cols: Cols) -> Vec<Vec<String>> {
    items
        .iter()
        .map(|row| cols.iter().map(|(_, path)| cell(row, path)).collect())
        .collect()
}

fn table(ctx: &Ctx, items: &[Value], cols: Cols) -> Result<()> {
    if ctx.json {
        return output::json(&items);
    }
    let headers: Vec<&str> = cols.iter().map(|(h, _)| *h).collect();
    output::table(&headers, &rows(items, cols));
    Ok(())
}

/// Prints `data` as FIELD/VALUE rows, then an optional nested list as a table.
fn show(ctx: &Ctx, body: &Value, fields: Cols, nested: Option<(&str, Cols)>) -> Result<()> {
    if ctx.json {
        return output::json(body);
    }
    let d = &body["data"];
    let field_rows: Vec<Vec<String>> = fields
        .iter()
        .map(|(label, path)| vec![label.to_string(), cell(d, path)])
        .collect();
    output::table(&["FIELD", "VALUE"], &field_rows);

    if let Some((path, cols)) = nested {
        let mut cur = d;
        for part in path.split('.') {
            cur = &cur[part];
        }
        if let Some(list) = cur.as_array() {
            println!();
            let headers: Vec<&str> = cols.iter().map(|(h, _)| *h).collect();
            output::table(&headers, &rows(list, cols));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{empty_page, Mock};

    fn to(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn send_body_applies_vars_to_every_recipient() {
        let vars = Vars {
            body: to(&["John", "December 31, 2026"]),
            ..Vars::default()
        };
        let body = send_body(
            "15550001234",
            &to(&["+48600000001", "+48600000002"]),
            "tmpl-1",
            &vars,
            None,
        )
        .unwrap();
        assert_eq!(
            body,
            json!({
                "from": "15550001234",
                "to": ["+48600000001", "+48600000002"],
                "template_id": "tmpl-1",
                "personalization": [
                    {"to": "+48600000001", "data": {"body": ["John", "December 31, 2026"]}},
                    {"to": "+48600000002", "data": {"body": ["John", "December 31, 2026"]}}
                ]
            })
        );
    }

    #[test]
    fn send_body_media_header_and_no_vars() {
        let vars = Vars {
            header_media: Some("https://x.test/a.pdf".into()),
            header_filename: Some("invoice.pdf".into()),
            ..Vars::default()
        };
        let body = send_body("acmestore", &to(&["+1"]), "t", &vars, None).unwrap();
        assert_eq!(
            body["personalization"][0]["data"]["header"],
            json!({"link": "https://x.test/a.pdf", "filename": "invoice.pdf"})
        );

        let plain = send_body("acmestore", &to(&["+1"]), "t", &Vars::default(), None).unwrap();
        assert!(plain.get("personalization").is_none());
    }

    #[test]
    fn send_body_checks_recipient_count() {
        assert!(send_body("s", &[], "t", &Vars::default(), None).is_err());
        let eleven: Vec<String> = (0..11).map(|i| format!("+4860000000{i}")).collect();
        assert!(send_body("s", &eleven, "t", &Vars::default(), None).is_err());
    }

    #[test]
    fn send_body_uses_personalization_file_as_is() {
        let p = json!([{"to": "+1", "data": {"body": {"first_name": "John"}}}]);
        let body = send_body("s", &to(&["+1"]), "t", &Vars::default(), Some(p.clone())).unwrap();
        assert_eq!(body["personalization"], p);
        assert!(send_body("s", &to(&["+1"]), "t", &Vars::default(), Some(json!({}))).is_err());
    }

    #[test]
    fn item_list_sends_status_array_and_dates() {
        let mock = Mock::fixed(empty_page());
        let mut q = Vec::new();
        push_some(&mut q, [("whatsapp_message_id", &"msg-1".to_string())]);
        push_array(&mut q, "status[]", &to(&["delivered", "read"]));
        Window {
            date_from: "1767225600".into(),
            ..Window::default()
        }
        .push_query(&mut q)
        .unwrap();

        fetch(&mock.client, "/whatsapp/items", &q, 0).unwrap();

        let reqs = mock.finish();
        let r = &reqs[0];
        assert_eq!(r.path(), "/whatsapp/items");
        assert_eq!(r.query_values("status[]"), vec!["delivered", "read"]);
        assert_eq!(r.query_values("whatsapp_message_id"), vec!["msg-1"]);
        assert_eq!(r.query_values("date_from"), vec!["1767225600"]);
        assert!(r.query_values("date_to").is_empty());
    }

    #[test]
    fn cells_join_arrays_and_preview_inbound_content() {
        let msg = json!({"to": ["+1", "+2"]});
        assert_eq!(cell(&msg, "to"), "+1, +2");
        let inbound = json!({"type": "image", "meta": {"caption": "photo", "url": null}});
        assert_eq!(cell(&inbound, "@preview"), "photo");
        let item = json!({"recipient": {"status": "active"}});
        assert_eq!(cell(&item, "recipient.status"), "active");
    }
}
