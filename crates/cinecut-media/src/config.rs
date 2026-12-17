//! Settings that are not given in the environment: `CINECUT_*` values from a config file, so
//! the MCP server and the CLI find the speech model and the footage folders the installer set
//! up without every caller passing them. The environment always wins.
//!
//! The file is `$CINECUT_CONFIG`, else `$XDG_CONFIG_HOME/cinecut/env`, else
//! `~/.config/cinecut/env`: `KEY=VALUE` lines, `#` comments, optional quotes around the value;
//! keys other than `CINECUT_*` are ignored.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::OnceLock;

/// Where the config file is looked for.
pub fn path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("CINECUT_CONFIG") {
        return Some(PathBuf::from(p));
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("cinecut").join("env"))
}

fn file() -> &'static BTreeMap<String, String> {
    static VALUES: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    VALUES.get_or_init(|| {
        path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|text| parse(&text))
            .unwrap_or_default()
    })
}

/// `KEY=VALUE` lines of a config file (`CINECUT_*` keys only).
pub fn parse(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = k.trim();
        if !k.starts_with("CINECUT_") {
            continue;
        }
        let v = v.trim();
        let v = v
            .strip_prefix('"')
            .and_then(|x| x.strip_suffix('"'))
            .or_else(|| v.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')))
            .unwrap_or(v);
        out.insert(k.to_string(), v.to_string());
    }
    out
}

/// A `CINECUT_*` setting: the environment, else the config file.
pub fn var_os(key: &str) -> Option<OsString> {
    std::env::var_os(key).or_else(|| file().get(key).map(OsString::from))
}

/// `var_os` as UTF-8.
pub fn var(key: &str) -> Option<String> {
    var_os(key).and_then(|v| v.into_string().ok())
}

/// The config file in use, if one was read (for `doctor`).
pub fn loaded() -> Option<PathBuf> {
    path().filter(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_lines_are_parsed() {
        let v = parse(
            "# written by install.sh\nCINECUT_WHISPER_MODEL=\"/m/ggml large.bin\"\nexport CINECUT_WHISPER_LANG=ru\nPATH=/evil\nCINECUT_READ_ROOTS='/a:/b'\n\nbroken line\n",
        );
        assert_eq!(v["CINECUT_WHISPER_MODEL"], "/m/ggml large.bin");
        assert_eq!(v["CINECUT_WHISPER_LANG"], "ru");
        assert_eq!(v["CINECUT_READ_ROOTS"], "/a:/b");
        assert!(!v.contains_key("PATH"));
        assert_eq!(v.len(), 3);
    }
}
