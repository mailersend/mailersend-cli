//! Reads and writes `KEY=value` lines in a dotenv file, so credentials go
//! straight to the customer's env file and never through the terminal.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};

/// Some Windows editors start a UTF-8 file with it.
const BOM: &str = "\u{feff}";

/// Makes sure `path` can be written before a credential is created, since
/// tokens and SMTP passwords are returned only once. Creates the file (mode
/// 0600 on unix) when it is missing and returns whether it did.
pub fn prepare(path: &Path) -> Result<bool> {
    let existed = path.exists();
    let mut opts = std::fs::OpenOptions::new();
    opts.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
        .with_context(|| format!("cannot write to {}", path.display()))?;
    Ok(!existed)
}

/// An env file that is ready to take a credential.
pub struct Target {
    path: PathBuf,
    created: bool,
}

impl Target {
    /// Checks the key names, that git doesn't track the file and that the
    /// file can be read and written, before the credential exists.
    pub fn prepare(path: &Path, keys: &[String]) -> Result<Target> {
        if let Some(bad) = keys.iter().find(|k| !valid_key(k)) {
            bail!("{bad:?} is not a valid env variable name");
        }
        // .gitignore doesn't stop git from committing a file it already tracks
        if git_tracked(path) == Some(true) {
            bail!(
                "{} is committed to git, so the credentials would end up in your git history. \
Stop tracking it with `git rm --cached {}` and add it to .gitignore, or save them to another file",
                path.display(),
                path.display()
            );
        }
        let created = prepare(path)?;
        if !created {
            read_text(path)?;
        }
        Ok(Target {
            path: path.to_path_buf(),
            created,
        })
    }

    /// Writes the credential, and warns when the file could end up in git.
    pub fn save(&self, pairs: &[(String, String)]) -> Result<()> {
        set(&self.path, pairs)?;
        if git_ignored(&self.path) == Some(false) {
            crate::output::warn(&format!(
                "{} is not ignored by git. Add it to .gitignore before you commit.",
                self.path.display()
            ));
        }
        Ok(())
    }

    /// Removes the file again if `prepare` created it and nothing was saved.
    pub fn abandon(self) {
        if self.created {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Sets each key in the file: an existing line for the key is replaced in
/// place, a missing key is appended, every other line stays as it is.
pub fn set(path: &Path, pairs: &[(String, String)]) -> Result<()> {
    for (key, _) in pairs {
        if !valid_key(key) {
            bail!("{key:?} is not a valid env variable name");
        }
    }
    prepare(path)?;
    let text = read_text(path)?;
    let (bom, content) = match text.strip_prefix(BOM) {
        Some(rest) => (BOM, rest),
        None => ("", text.as_str()),
    };
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    let mut written = vec![false; pairs.len()];
    let mut out = String::with_capacity(text.len() + 64);
    out.push_str(bom);
    for line in content.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let ending = &line[body.len()..];
        let found = split_line(body)
            .and_then(|(head, key, _)| Some((head, pairs.iter().position(|(k, _)| k == key)?)));
        match found {
            Some((head, i)) => {
                out.push_str(head);
                out.push_str(&quote(&pairs[i].1));
                out.push_str(ending);
                written[i] = true;
            }
            None => out.push_str(line),
        }
    }
    for (i, (key, value)) in pairs.iter().enumerate() {
        if written[i] {
            continue;
        }
        if out.len() > bom.len() && !out.ends_with('\n') {
            out.push_str(newline);
        }
        out.push_str(&format!("{key}={}{newline}", quote(value)));
    }

    std::fs::write(path, out).with_context(|| format!("cannot write to {}", path.display()))
}

/// Every `KEY=value` pair in the file, with quotes removed.
pub fn read(path: &Path) -> Result<BTreeMap<String, String>> {
    let content = read_text(path)?;
    Ok(content
        .trim_start_matches(BOM)
        .lines()
        .filter_map(split_line)
        .map(|(_, key, raw)| (key.to_string(), unquote(raw)))
        .collect())
}

/// Env variable names: letters, digits and underscores, not starting with a digit.
pub fn valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The file's text, or an error that says how to fix a file that isn't UTF-8.
fn read_text(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    String::from_utf8(bytes).map_err(|_| {
        anyhow!(
            "{} is not UTF-8 (Windows PowerShell saves files as UTF-16 by default). \
Save it as UTF-8 and run the command again",
            path.display()
        )
    })
}

/// `Some(false)` when the file is inside a git repository and not ignored,
/// `Some(true)` when it is ignored, `None` outside a repository or without git.
pub fn git_ignored(path: &Path) -> Option<bool> {
    git_check(path, &["check-ignore", "-q"])
}

/// `Some(true)` when git tracks the file, `Some(false)` when it doesn't,
/// `None` outside a repository or without git.
pub fn git_tracked(path: &Path) -> Option<bool> {
    git_check(path, &["ls-files", "--error-unmatch"])
}

/// Runs a git command that exits 0 for yes and 1 for no on the file.
fn git_check(path: &Path, args: &[&str]) -> Option<bool> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .arg("--")
        .arg(path.file_name()?)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()?;
    match status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// Splits `[export ]KEY=value` into (everything up to and including `=`, key,
/// raw value). Comments and lines without a valid key give `None`.
fn split_line(line: &str) -> Option<(&str, &str, &str)> {
    let trimmed = line.trim_start();
    let rest = trimmed
        .strip_prefix("export")
        .filter(|r| r.starts_with([' ', '\t']))
        .map(str::trim_start)
        .unwrap_or(trimmed);
    let (key, value) = rest.split_once('=')?;
    let key = key.trim_end();
    if !valid_key(key) {
        return None;
    }
    Some((&line[..line.len() - value.len()], key, value))
}

/// Bare when nothing in the value needs quoting, single quotes when it can be
/// taken literally, double quotes with escapes otherwise.
fn quote(value: &str) -> String {
    let bare = |c: char| c.is_ascii_alphanumeric() || "_.@:/+-".contains(c);
    if !value.is_empty() && value.chars().all(bare) {
        return value.to_string();
    }
    if !value.contains(['\'', '\n', '\r']) {
        return format!("'{value}'");
    }
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '\\' | '"' | '$' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn unquote(raw: &str) -> String {
    let v = raw.trim();
    if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        return v[1..v.len() - 1].to_string();
    }
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let mut out = String::new();
        let mut chars = v[1..v.len() - 1].chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(e @ ('\\' | '"' | '$')) => out.push(e),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        }
        return out;
    }
    // A bare value ends at an inline comment.
    v.split(" #").next().unwrap_or(v).trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ms-cli-env-{}-{name}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn pairs(p: &[(&str, &str)]) -> Vec<(String, String)> {
        p.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn set_appends_a_missing_key_and_keeps_other_lines() {
        let f = tmp_dir("append").join(".env");
        std::fs::write(&f, "# app\nAPP_NAME=Shop\n\nDB_HOST=localhost").unwrap();

        set(&f, &pairs(&[("MAILERSEND_API_KEY", "mlsn.abc123")])).unwrap();

        assert_eq!(
            std::fs::read_to_string(&f).unwrap(),
            "# app\nAPP_NAME=Shop\n\nDB_HOST=localhost\nMAILERSEND_API_KEY=mlsn.abc123\n"
        );
    }

    #[test]
    fn set_replaces_an_existing_key_in_place() {
        let f = tmp_dir("replace").join(".env");
        std::fs::write(
            &f,
            "A=1\nexport MAILERSEND_API_KEY=\"old\"\r\nMAILERSEND_API_KEY_BACKUP=keep\nB=2\n",
        )
        .unwrap();

        set(&f, &pairs(&[("MAILERSEND_API_KEY", "mlsn.new")])).unwrap();

        assert_eq!(
            std::fs::read_to_string(&f).unwrap(),
            "A=1\nexport MAILERSEND_API_KEY=mlsn.new\r\nMAILERSEND_API_KEY_BACKUP=keep\nB=2\n"
        );
    }

    #[test]
    fn set_quotes_values_a_shell_would_split_and_read_gets_them_back() {
        let f = tmp_dir("quote").join(".env");
        let values = [
            ("PLAIN", "MS_8PerdM@example.com"),
            ("SPACED", "two words #not a comment"),
            ("TRICKY", "it's $HOME \"quoted\" \\ back"),
        ];

        set(&f, &pairs(&values)).unwrap();

        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.contains("PLAIN=MS_8PerdM@example.com\n"), "{text}");
        assert!(
            text.contains("SPACED='two words #not a comment'\n"),
            "{text}"
        );
        let got = read(&f).unwrap();
        for (k, v) in values {
            assert_eq!(got[k], v, "{k}");
        }
    }

    #[test]
    fn read_skips_comments_and_takes_export_lines() {
        let f = tmp_dir("read").join(".env");
        std::fs::write(&f, "# c\n\nexport A = 1\nB=\"x y\"\nnot a pair\n").unwrap();

        let got = read(&f).unwrap();

        assert_eq!(got.len(), 2);
        assert_eq!(got["A"], "1");
        assert_eq!(got["B"], "x y");
    }

    #[test]
    fn prepare_creates_a_private_file_once() {
        let f = tmp_dir("prepare").join(".env");

        assert!(prepare(&f).unwrap(), "created");
        assert!(!prepare(&f).unwrap(), "already there");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&f).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn prepare_fails_when_the_folder_is_missing() {
        let f = tmp_dir("nofolder").join("missing").join(".env");

        let err = prepare(&f).unwrap_err();

        assert!(err.to_string().contains("cannot write"), "{err}");
    }

    #[test]
    fn valid_key_takes_env_names_only() {
        assert!(valid_key("MAILERSEND_API_KEY"));
        assert!(valid_key("_x1"));
        assert!(!valid_key(""));
        assert!(!valid_key("1ABC"));
        assert!(!valid_key("A B"));
        assert!(!valid_key("A=B"));
    }

    #[test]
    fn git_ignored_tells_tracked_from_ignored_files() {
        let dir = tmp_dir("git");
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        if !git(&["init", "-q"]) {
            return; // no git on this machine
        }
        std::fs::write(dir.join(".gitignore"), ".env\n").unwrap();
        std::fs::write(dir.join(".env"), "").unwrap();
        std::fs::write(dir.join("config.env"), "").unwrap();

        assert_eq!(git_ignored(&dir.join(".env")), Some(true));
        assert_eq!(git_ignored(&dir.join("config.env")), Some(false));
    }

    #[test]
    fn set_keeps_a_byte_order_mark_and_the_crlf_line_endings() {
        let f = tmp_dir("bom").join(".env");
        std::fs::write(&f, "\u{feff}MAILERSEND_API_KEY=old\r\nPORT=3000").unwrap();

        set(
            &f,
            &pairs(&[("MAILERSEND_API_KEY", "mlsn.new"), ("MAIL_HOST", "smtp")]),
        )
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(&f).unwrap(),
            "\u{feff}MAILERSEND_API_KEY=mlsn.new\r\nPORT=3000\r\nMAIL_HOST=smtp\r\n"
        );
        assert_eq!(read(&f).unwrap()["MAILERSEND_API_KEY"], "mlsn.new");
    }

    #[test]
    fn set_writes_after_a_file_with_only_a_byte_order_mark() {
        let f = tmp_dir("bom-only").join(".env");
        std::fs::write(&f, "\u{feff}").unwrap();

        set(&f, &pairs(&[("K", "v")])).unwrap();

        assert_eq!(std::fs::read_to_string(&f).unwrap(), "\u{feff}K=v\n");
    }

    #[test]
    fn target_refuses_a_file_that_is_not_utf8_before_the_credential_exists() {
        let f = tmp_dir("utf16").join(".env");
        // "PORT=3000\r\n" as Windows PowerShell 5.1 writes it: UTF-16 LE with a byte-order mark
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("PORT=3000\r\n".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        std::fs::write(&f, &utf16).unwrap();

        let err = Target::prepare(&f, &["MAILERSEND_API_KEY".to_string()])
            .err()
            .expect("error");

        assert!(err.to_string().contains("is not UTF-8"), "{err}");
        assert_eq!(std::fs::read(&f).unwrap(), utf16);
    }

    #[test]
    fn target_refuses_a_file_git_tracks_even_when_gitignore_lists_it() {
        let dir = tmp_dir("git-tracked");
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        if !git(&["init", "-q"]) {
            return; // no git on this machine
        }
        std::fs::write(dir.join(".gitignore"), ".env\nlocal.env\n").unwrap();
        std::fs::write(dir.join(".env"), "PORT=3000\n").unwrap();
        assert!(git(&["add", "-f", ".env"]));

        let err = Target::prepare(&dir.join(".env"), &["K".to_string()])
            .err()
            .expect("error");

        assert!(err.to_string().contains("is committed to git"), "{err}");
        assert!(err.to_string().contains("git rm --cached"), "{err}");
        assert_eq!(git_tracked(&dir.join(".env")), Some(true));
        assert_eq!(git_tracked(&dir.join("local.env")), Some(false));
        assert!(Target::prepare(&dir.join("local.env"), &["K".to_string()]).is_ok());
    }

    #[test]
    fn target_refuses_bad_key_names_before_touching_the_file() {
        let f = tmp_dir("target-key").join(".env");

        let err = Target::prepare(&f, &["MAIL PASSWORD".to_string()])
            .err()
            .expect("error");

        assert!(err.to_string().contains("MAIL PASSWORD"), "{err}");
        assert!(!f.exists());
    }

    #[test]
    fn abandoned_target_removes_only_a_file_it_created() {
        let dir = tmp_dir("target-abandon");
        let fresh = dir.join("fresh.env");
        let existing = dir.join("existing.env");
        std::fs::write(&existing, "A=1\n").unwrap();

        Target::prepare(&fresh, &["K".to_string()])
            .unwrap()
            .abandon();
        Target::prepare(&existing, &["K".to_string()])
            .unwrap()
            .abandon();

        assert!(!fresh.exists());
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "A=1\n");
    }
}
