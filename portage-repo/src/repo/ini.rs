//! INI parsing for `repos.conf`, `binrepos.conf` and `sets.conf`, in the grammar of Python's
//! `ConfigParser` that Portage reads them with: `[section]`, `key = value` or `key: value`, keys
//! lowercased, `#`/`;` comment lines, and more-indented lines continuing a value. Later files
//! override earlier keys. No `%(VAR)s` interpolation: no value em reads from them uses it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::repo::util;

/// Resolve `path` to the `.conf` files it contributes, in application order
///
/// A single file as itself, or (if a directory) every `*.conf` file
/// within, sorted by name (dotfiles and `~` backups skipped). Missing
/// paths are silently skipped (empty result) — callers treat an absent
/// config file/dir as "nothing configured here".
pub fn collect_conf_files(path: &Path) -> Result<Vec<PathBuf>> {
    let files = util::list_config_files(path, util::ConfigFilesMode::Flat)?;
    // A lone file (e.g. `repos.conf` without a `.conf` suffix) is kept as-is;
    // directory fragments must end in `.conf`.
    if files.len() == 1 && files[0] == path {
        return Ok(files);
    }
    Ok(files
        .into_iter()
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("conf"))
        .collect())
}

/// A line `ConfigParser` rejects; Portage then drops the whole configuration
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("line {line}: {message}")]
pub struct IniError {
    /// 1-based line number
    pub line: usize,
    /// What is wrong with it
    pub message: String,
}

impl IniError {
    /// This error as found in `path`
    pub fn in_file(self, path: &Path) -> crate::Error {
        crate::Error::InvalidConfig {
            path: path.to_path_buf(),
            line: self.line,
            message: self.message,
        }
    }
}

/// Parse one file's contents into `sections` (accumulated across files —
/// later files override earlier keys within the same section) and `order`
/// (first-seen section order, `[DEFAULT]` excluded — callers that need
/// `DEFAULT` read it from `sections` directly).
pub fn merge_sections(
    sections: &mut HashMap<String, HashMap<String, String>>,
    order: &mut Vec<String>,
    contents: &str,
) -> std::result::Result<(), IniError> {
    let err = |line: usize, message: String| IniError { line, message };
    let mut current: Option<String> = None;
    // The option the next more-indented line continues, the indent of its line, and blank lines since.
    let mut open: Option<(String, usize, usize)> = None;
    // Within one file a section or a key may appear once; across files they merge.
    let mut seen_sections = HashSet::new();
    let mut seen_keys = HashSet::new();
    for (i, raw) in contents.lines().enumerate() {
        let n = i + 1;
        let text = raw.trim();
        if text.starts_with('#') || text.starts_with(';') {
            continue;
        }
        if text.is_empty() {
            if let Some((_, _, blanks)) = &mut open {
                *blanks += 1;
            }
            continue;
        }
        let indent = raw.len() - raw.trim_start().len();
        if let (Some(section), Some((key, open_indent, blanks))) = (&current, &mut open)
            && indent > *open_indent
        {
            let value = sections
                .entry(section.clone())
                .or_default()
                .entry(key.clone())
                .or_default();
            value.push_str(&"\n".repeat(*blanks + 1));
            value.push_str(text);
            *blanks = 0;
            continue;
        }
        open = None;
        if let Some(rest) = text.strip_prefix('[')
            && let Some(end) = rest.rfind(']')
            && end > 0
        {
            let name = rest[..end].to_string();
            if name != "DEFAULT" && !seen_sections.insert(name.clone()) {
                return Err(err(n, format!("section [{name}] appears twice")));
            }
            if !sections.contains_key(&name) {
                if name != "DEFAULT" {
                    order.push(name.clone());
                }
                sections.insert(name.clone(), HashMap::new());
            }
            current = Some(name);
            continue;
        }
        let Some(section) = &current else {
            return Err(err(n, "a key before any [section]".to_string()));
        };
        let Some(at) = text.find(['=', ':']) else {
            return Err(err(n, format!("expected `key = value`, found `{text}`")));
        };
        let key = text[..at].trim_end().to_lowercase();
        if key.is_empty() {
            return Err(err(n, "a value without a key".to_string()));
        }
        if !seen_keys.insert((section.clone(), key.clone())) {
            return Err(err(n, format!("`{key}` appears twice in [{section}]")));
        }
        let value = text[at + 1..].trim().to_string();
        sections
            .entry(section.clone())
            .or_default()
            .insert(key.clone(), value);
        open = Some((key, indent, 0));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_sections_tracks_first_seen_order_and_overrides() {
        let mut sections = HashMap::new();
        let mut order = Vec::new();
        merge_sections(&mut sections, &mut order, "[a]\nx = 1\n[b]\ny = 2\n").unwrap();
        merge_sections(&mut sections, &mut order, "[a]\nx = 3\n").unwrap();
        assert_eq!(order, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(sections["a"]["x"], "3");
        assert_eq!(sections["b"]["y"], "2");
    }

    #[test]
    fn merge_sections_skips_comments_and_blank_lines() {
        let mut sections = HashMap::new();
        let mut order = Vec::new();
        merge_sections(
            &mut sections,
            &mut order,
            "# comment\n\n[a]\n; also a comment\nx = 1\n",
        )
        .unwrap();
        assert_eq!(sections["a"]["x"], "1");
    }

    fn parse(
        text: &str,
    ) -> std::result::Result<HashMap<String, HashMap<String, String>>, IniError> {
        let mut sections = HashMap::new();
        merge_sections(&mut sections, &mut Vec::new(), text).map(|()| sections)
    }

    #[test]
    fn colon_keys_case_and_continuation_lines_read_as_configparser_does() {
        let s =
            parse("[a]\nLocation: /x\nmasters = gentoo\n  # note\n\n  guru\nnext = 1\n").unwrap();
        assert_eq!(s["a"]["location"], "/x");
        assert_eq!(s["a"]["masters"], "gentoo\n\nguru");
        assert_eq!(s["a"]["next"], "1");
    }

    #[test]
    fn lines_configparser_rejects_are_errors_with_their_line() {
        let line = |text| parse(text).unwrap_err().line;
        assert_eq!(line("location = /x\n"), 1, "no section yet");
        assert_eq!(line("[a]\nx = 1\njunk\n"), 3, "no delimiter");
        assert_eq!(line("[a]\n= 1\n"), 2, "no key");
        assert_eq!(line("[a]\nx = 1\n[a]\n"), 3, "section twice in a file");
        assert_eq!(line("[a]\nx = 1\nX = 2\n"), 3, "key twice in a section");
        assert!(parse("[DEFAULT]\nx = 1\n[DEFAULT]\ny = 2\n").is_ok());
    }
}
