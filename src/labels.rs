//! Exact part-number routing from text label files. Files never define live requests.
use anyhow::{Result, ensure};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct Redirect {
    pub line: usize,
    pub part: String,
    pub target: String,
}
#[derive(Debug)]
pub struct TextLabels {
    pub source: PathBuf,
    pub redirects: Vec<Redirect>,
    pub unsupported_lines: usize,
}
impl TextLabels {
    pub fn load(path: &Path) -> Result<Self> {
        ensure!(
            std::fs::metadata(path)?.len() <= 2 * 1024 * 1024,
            "text label exceeds 2 MiB"
        );
        Self::parse(path, &std::fs::read(path)?)
    }
    /// REDIRECT tokens are ASCII even in legacy locale-encoded files.
    /// Comments are not decoded or used as authoritative ECU metadata.
    pub fn parse(path: &Path, bytes: &[u8]) -> Result<Self> {
        let mut redirects = Vec::new();
        let mut unsupported_lines = 0;
        for (index, line) in bytes.split(|b| *b == b'\n').enumerate() {
            let line = line.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(line);
            let body = line.split(|b| *b == b';').next().unwrap_or_default();
            if body.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let Ok(text) = std::str::from_utf8(body) else {
                unsupported_lines += 1;
                continue;
            };
            let parts: Vec<_> = text.trim().split(',').map(str::trim).collect();
            if parts.len() != 3 || !parts[0].eq_ignore_ascii_case("REDIRECT") {
                unsupported_lines += 1;
                continue;
            }
            let Ok(part) = normalized_part(parts[2]) else {
                unsupported_lines += 1;
                continue;
            };
            ensure!(
                !parts[1].is_empty(),
                "empty label target on line {}",
                index + 1
            );
            redirects.push(Redirect {
                line: index + 1,
                part,
                target: parts[1].to_owned(),
            });
        }
        ensure!(
            !redirects.is_empty(),
            "no supported exact REDIRECT rules in text labels"
        );
        Ok(Self {
            source: path.to_owned(),
            redirects,
            unsupported_lines,
        })
    }
    pub fn matching(&self, part: &str) -> Result<Vec<&Redirect>> {
        let part = normalized_part(part)?;
        Ok(self
            .redirects
            .iter()
            .filter(|rule| rule.part == part)
            .collect())
    }
}

pub fn normalized_part(value: &str) -> Result<String> {
    ensure!(value.is_ascii(), "part number must be ASCII");
    let normalized: String = value
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    ensure!(
        !normalized.is_empty() && normalized.bytes().all(|b| b.is_ascii_alphanumeric()),
        "unsupported part-number pattern"
    );
    Ok(normalized)
}
