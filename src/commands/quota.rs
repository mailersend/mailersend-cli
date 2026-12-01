use anyhow::Result;
use clap::Args;

use crate::cli::Ctx;
use crate::output;
use crate::util::jint;

#[derive(Args)]
#[command(long_about = "Display your current API quota usage.")]
pub struct Cmd {}

pub fn run(ctx: &Ctx, _cmd: Cmd) -> Result<()> {
    let client = ctx.client()?;

    let body = client.get("/api-quota")?;

    if ctx.json {
        return output::json(&body);
    }

    output::table(&["FIELD", "VALUE"], &rows(&body));
    Ok(())
}

fn rows(body: &serde_json::Value) -> Vec<Vec<String>> {
    let quota = jint(body, "quota");
    let remaining = jint(body, "remaining");
    let mut rows = vec![
        vec!["Total".to_string(), quota.to_string()],
        vec!["Used".to_string(), (quota - remaining).to_string()],
        vec!["Remaining".to_string(), remaining.to_string()],
    ];
    let reset = crate::util::jstr(body, "reset");
    if !reset.is_empty() {
        rows.push(vec!["Resets At".to_string(), reset]);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Mock;
    use serde_json::json;

    #[test]
    fn quota_reads_api_quota_and_counts_used() {
        let mock =
            Mock::fixed(json!({"quota": 100, "remaining": 40, "reset": "2026-12-02T00:00:00Z"}));

        let body = mock.client.get("/api-quota").unwrap();

        let reqs = mock.finish();
        assert_eq!(
            (reqs[0].method.as_str(), reqs[0].path()),
            ("GET", "/api-quota")
        );
        assert_eq!(
            rows(&body),
            vec![
                vec!["Total".to_string(), "100".to_string()],
                vec!["Used".to_string(), "60".to_string()],
                vec!["Remaining".to_string(), "40".to_string()],
                vec!["Resets At".to_string(), "2026-12-02T00:00:00Z".to_string()],
            ]
        );
    }
}
