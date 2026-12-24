use lazy_static::lazy_static;
use regex::Regex;
use std::borrow::Cow;

use crate::ansi;
use crate::config::Config;
use crate::delta::{State, StateMachine};
use crate::features;
use crate::utils;

impl StateMachine<'_> {
    #[inline]
    fn test_diff_stat_line(&self) -> bool {
        (self.state == State::CommitMeta || self.state == State::Unknown)
            && self.line.starts_with(' ')
    }

    pub fn handle_diff_stat_line(&mut self) -> std::io::Result<bool> {
        if !self.test_diff_stat_line() {
            return Ok(false);
        }
        let mut handled_line = false;
        if self.config.relative_paths && self.config.cwd_relative_to_repo_root.is_some() {
            if let Some(replacement_line) =
                relativize_path_in_diff_stat_line(&self.raw_line, self.config)
            {
                self.painter.emit()?;
                writeln!(self.painter.writer, "{replacement_line}")?;
                handled_line = true
            }
        }
        Ok(handled_line)
    }
}

// A regex to capture the path, and the content from the pipe onwards, in lines
// like these:
// " src/delta.rs  | 14 ++++++++++----"
// " src/config.rs |  2 ++"
lazy_static! {
    static ref DIFF_STAT_LINE_REGEX: Regex =
        Regex::new(r" ([^\| ][^\|]+[^\| ]) +(\| +[0-9]+ .+)").unwrap();
}

pub fn relativize_path_in_diff_stat_line(line: &str, config: &Config) -> Option<String> {
    let caps = DIFF_STAT_LINE_REGEX.captures(line)?;
    let paths = caps.get(1).unwrap().as_str();
    let suffix = caps.get(2).unwrap().as_str();
    let (formatted_paths, width) = match split_renamed_paths(paths) {
        Some((old, new)) => {
            // The old path no longer exists, so only the new one is a link.
            let (old, _) = relativize_and_quote(old, config);
            let (new, new_path) = relativize_and_quote(new, config);
            let width = ansi::measure_text_width(&format!("{old} => {new}"));
            let new = hyperlink_path(&new, &new_path, config);
            (format!("{old} => {new}"), width)
        }
        None => {
            let (text, path) = relativize_and_quote(paths, config);
            let width = ansi::measure_text_width(&text);
            (hyperlink_path(&text, &path, config).into_owned(), width)
        }
    };
    let pad_width = config.diff_stat_align_width.saturating_sub(width).max(1);
    let padding = " ".repeat(pad_width);
    Some(format!(" {formatted_paths}{padding}{suffix}"))
}

/// Split "old => new". Git shows a rename in this way if the two paths have no directory in common.
/// Otherwise it writes "common/{old => new}/common", which is relativized like a single path.
fn split_renamed_paths(paths: &str) -> Option<(&str, &str)> {
    lazy_static! {
        static ref COMMON_DIRECTORY_REGEX: Regex =
            Regex::new(r"^(?:.*/)?\{.* => .*\}(?:/.*)?$").unwrap();
    }
    if COMMON_DIRECTORY_REGEX.is_match(paths) {
        None
    } else {
        paths.split_once(" => ")
    }
}

/// Relativize a path that git may have quoted, because it contains e.g. non-ASCII characters.
/// Return the path as it should be shown, with any quotes, and without quotes.
fn relativize_and_quote(path: &str, config: &Config) -> (String, String) {
    let unquoted = path.strip_prefix('"').and_then(|p| p.strip_suffix('"'));
    let mut relative_path = unquoted.unwrap_or(path).to_string();
    utils::path::relativize_path_maybe(&mut relative_path, config);
    let text = if unquoted.is_some() {
        format!("\"{relative_path}\"")
    } else {
        relative_path.clone()
    };
    (text, relative_path)
}

fn hyperlink_path<'a>(text: &'a str, relative_path: &str, config: &Config) -> Cow<'a, str> {
    match (
        config.hyperlinks,
        utils::path::absolute_path(relative_path, config),
    ) {
        (true, Some(absolute_path)) => {
            features::hyperlinks::format_osc8_file_hyperlink(absolute_path, None, text, config)
        }
        _ => Cow::from(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::integration_test_utils::make_config_from_args;

    #[test]
    fn test_diff_stat_line_regex_1() {
        let caps = DIFF_STAT_LINE_REGEX.captures(" src/delta.rs  | 14 ++++++++++----");
        assert!(caps.is_some());
        let caps = caps.unwrap();
        assert_eq!(caps.get(1).unwrap().as_str(), "src/delta.rs");
        assert_eq!(caps.get(2).unwrap().as_str(), "| 14 ++++++++++----");
    }

    #[test]
    fn test_diff_stat_line_regex_2() {
        let caps = DIFF_STAT_LINE_REGEX.captures(" src/config.rs |  2 ++");
        assert!(caps.is_some());
        let caps = caps.unwrap();
        assert_eq!(caps.get(1).unwrap().as_str(), "src/config.rs");
        assert_eq!(caps.get(2).unwrap().as_str(), "|  2 ++");
    }

    #[test]
    fn test_relative_path() {
        for (path, cwd_relative_to_repo_root, expected) in &[
            ("file.rs", "", "file.rs"),
            ("file.rs", "a/", "../file.rs"),
            ("a/file.rs", "a/", "file.rs"),
            ("a/b/file.rs", "a", "b/file.rs"),
            ("c/d/file.rs", "a/b/", "../../c/d/file.rs"),
        ] {
            assert_eq!(
                pathdiff::diff_paths(path, cwd_relative_to_repo_root),
                Some(expected.into())
            )
        }
    }

    fn relativize_in_src(line: &str, args: &[&str]) -> String {
        let mut config = make_config_from_args(&[&["--relative-paths"], args].concat());
        config.cwd_relative_to_repo_root = Some("src/".into());
        config.cwd_of_user_shell_process = utils::path::cwd_of_user_shell_process(
            config.cwd_of_delta_process.as_ref(),
            config.cwd_relative_to_repo_root.as_deref(),
        );
        relativize_path_in_diff_stat_line(line, &config).unwrap()
    }

    #[test]
    fn test_relativize_renamed_paths() {
        for (paths, expected) in [
            ("a.rs => lib/a.rs", "../a.rs => ../lib/a.rs"),
            ("a.rs => src/b.rs", "../a.rs => b.rs"),
            ("src/{a.rs => b.rs}", "{a.rs => b.rs}"),
            ("src/{x => }/a.rs", "{x => }/a.rs"),
            ("{src => lib}/a.rs", "../{src => lib}/a.rs"),
            ("{a}.rs => src/{b}.rs", "../{a}.rs => {b}.rs"),
            (
                r#""\303\251.rs" => src/e.rs"#,
                r#""../\303\251.rs" => e.rs"#,
            ),
        ] {
            assert_eq!(
                relativize_in_src(&format!(" {paths} | 2 +-"), &[]),
                format!(" {expected:<48}| 2 +-")
            );
        }
    }

    #[test]
    fn test_relativize_quoted_path() {
        assert_eq!(
            relativize_in_src(r#" "src/\303\251.rs" | 2 +-"#, &[]),
            format!(" {:<48}| 2 +-", r#""\303\251.rs""#)
        );
    }

    #[test]
    fn test_relativized_paths_are_aligned() {
        assert_eq!(
            relativize_in_src(" src/漢字.rs | 2 +-", &[]),
            format!(" 漢字.rs{}| 2 +-", " ".repeat(48 - 7))
        );
        let long = "a".repeat(48);
        assert_eq!(
            relativize_in_src(&format!(" src/{long} | 2 +-"), &[]),
            format!(" {long} | 2 +-")
        );
    }

    #[test]
    #[cfg(not(target_os = "windows"))]
    fn test_only_new_path_of_rename_is_hyperlinked() {
        let args = &["--hyperlinks", "--hyperlinks-file-link-format", "{path}"];
        let line = relativize_in_src(" a.rs => src/b.rs | 2 +-", args);
        let link = "\u{1b}]8;;/fake/delta/cwd/src/b.rs\u{1b}\\b.rs\u{1b}]8;;\u{1b}\\";
        assert!(
            line.starts_with(&format!(" ../a.rs => {link} ")),
            "{:?}",
            line
        );
    }
}
