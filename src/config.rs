//! The machine's settings: how many jobs may share each resource at once.
//!
//! They live in `config.toml` in the lock folder:
//!
//! ```toml
//! [limits]
//! machine = 2
//! ```
//!
//! Only this small part of TOML is read: comments, section headers, and `name = number`.

use crate::lock::normalize_name;
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub const FILE: &str = "config.toml";

/// For each limited resource, how many may share it at once.
pub type Limits = BTreeMap<String, u32>;

pub fn path(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

/// Reads the limits. A missing file means no limits; a file that cannot be understood is an
/// error, so that a limit is never silently dropped.
pub fn load(dir: &Path) -> Result<Limits, String> {
    let path = path(dir);
    match fs::read_to_string(&path) {
        Ok(text) => parse(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Limits::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub fn parse(text: &str) -> Result<Limits, String> {
    let mut limits = Limits::new();
    let mut section = String::new();
    for (index, raw) in text.lines().enumerate() {
        let at = index + 1;
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.trim().to_string();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!(
                "line {at}: expected 'name = number', found '{line}'"
            ));
        };
        match section.as_str() {
            "limits" => {
                let name = normalize_name(key.trim().trim_matches('"'))
                    .map_err(|e| format!("line {at}: {e}"))?;
                let limit = value
                    .trim()
                    .parse::<u32>()
                    .ok()
                    .filter(|n| *n >= 1)
                    .ok_or_else(|| {
                        format!(
                            "line {at}: the limit for '{name}' must be a whole number of 1 or \
                             more, found '{}'",
                            value.trim()
                        )
                    })?;
                if limits.insert(name.clone(), limit).is_some() {
                    return Err(format!("line {at}: '{name}' is given a limit twice"));
                }
            }
            "" => {
                return Err(format!(
                    "line {at}: '{line}' is outside a section; limits go under [limits]"
                ));
            }
            // A section this version does not know is left alone.
            _ => {}
        }
    }
    Ok(limits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_read() {
        let limits = parse(
            "# how many may share\n\n[limits]\nmachine = 2   # two heavy jobs\n\"GPU-0\"=1\n\n\
             [later]\nanything = goes\n",
        )
        .unwrap();
        assert_eq!(limits.get("machine"), Some(&2));
        assert_eq!(limits.get("gpu-0"), Some(&1));
        assert_eq!(limits.len(), 2);
        assert!(parse("").unwrap().is_empty());
    }

    #[test]
    fn what_cannot_be_understood_is_refused_with_its_line() {
        let cases = [
            ("machine = 2\n", "line 1"),
            ("[limits]\nmachine = 0\n", "line 2"),
            ("[limits]\nmachine = many\n", "line 2"),
            ("[limits]\nmachine = -1\n", "line 2"),
            ("[limits]\nmachine\n", "line 2"),
            ("[limits]\nbad name = 2\n", "line 2"),
            ("[limits]\na = 1\nA = 2\n", "line 3"),
        ];
        for (text, line) in cases {
            let error = parse(text).unwrap_err();
            assert!(error.contains(line), "{text:?} gave: {error}");
        }
    }

    #[test]
    fn a_missing_file_means_no_limits() {
        let dir = std::env::temp_dir().join(format!("syslockrun-cfg-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        assert!(load(&dir).unwrap().is_empty());
        fs::create_dir_all(&dir).unwrap();
        fs::write(path(&dir), "[limits]\nmachine = 3\n").unwrap();
        assert_eq!(load(&dir).unwrap().get("machine"), Some(&3));
        fs::write(path(&dir), "[limits]\nmachine = 0\n").unwrap();
        assert!(load(&dir).unwrap_err().contains("config.toml"));
        fs::remove_dir_all(dir).ok();
    }
}
