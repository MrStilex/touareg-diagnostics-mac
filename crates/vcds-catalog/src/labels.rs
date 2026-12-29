//! U/UV state in an explicitly selected decoded CLB, not automatic label selection.
use crate::{Error, Result};
use rusqlite::{Transaction, params};
use serde::Serialize;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlatformDirectiveKind {
    Primary,
    Fallback,
}

#[derive(Debug, Serialize)]
pub struct PlatformDirective {
    pub line: usize,
    pub kind: PlatformDirectiveKind,
    pub raw_hex: String,
    /// No native display marker " *"; None means native ignored the short token.
    pub platform: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct LabelPlatforms {
    pub source: String,
    pub path: String,
    pub sha256: String,
    pub primary: Option<String>,
    pub fallback: Option<String>,
    pub directives: Vec<PlatformDirective>,
    /// This API inspects a caller-named label; it does not prove ECU applicability.
    pub ecu_applicability_verified: bool,
}

fn directive(raw: &[u8]) -> Result<Option<(PlatformDirectiveKind, Option<String>)>> {
    let (kind, rest) = if raw.get(..3).is_some_and(|v| v.eq_ignore_ascii_case(b"UV,")) {
        (PlatformDirectiveKind::Fallback, &raw[3..])
    } else if raw.get(..2).is_some_and(|v| v.eq_ignore_ascii_case(b"U,")) {
        (PlatformDirectiveKind::Primary, &raw[2..])
    } else {
        return Ok(None);
    };
    // Native stops at comma, semicolon, NUL or ASCII space and copies at most 14 bytes.
    let token = rest
        .iter()
        .copied()
        .take_while(|v| !matches!(v, b',' | b';' | 0 | b' '))
        .take(14)
        .collect::<Vec<_>>();
    if token.len() < 4 {
        return Ok(Some((kind, None)));
    }
    if !token.is_ascii() {
        return Err(Error::InvalidData(
            "non-ASCII label platform requires codepage-aware interpretation".into(),
        ));
    }
    let value = String::from_utf8(token).map_err(|e| Error::InvalidData(e.to_string()))?;
    Ok(Some((kind, Some(value))))
}

fn parse(source: &str, path: &str, hash: &str, bytes: &[u8]) -> Result<LabelPlatforms> {
    let mut result = LabelPlatforms {
        source: source.into(),
        path: path.into(),
        sha256: hash.into(),
        primary: None,
        fallback: None,
        directives: vec![],
        ecu_applicability_verified: false,
    };
    for (n, raw) in bytes.split(|b| *b == b'\n').enumerate() {
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        let Some((kind, value)) = directive(raw)? else {
            continue;
        };
        if let Some(value) = &value {
            match kind {
                PlatformDirectiveKind::Primary => result.primary = Some(value.clone()),
                PlatformDirectiveKind::Fallback => result.fallback = Some(value.clone()),
            }
        }
        result.directives.push(PlatformDirective {
            line: n + 1,
            kind,
            raw_hex: raw.iter().map(|v| format!("{v:02x}")).collect(),
            platform: value,
        });
    }
    Ok(result)
}

fn document(tx: &Transaction<'_>, source: &str, path: &str) -> Result<(String, Vec<u8>)> {
    let sql = if path.to_ascii_lowercase().ends_with(".clb") {
        "SELECT DISTINCT d.source_sha256,d.decoded_text FROM files f JOIN decoded_clb_files d ON d.source_sha256=f.sha256 WHERE f.source_id=? AND lower(f.relative_path)=lower(?)"
    } else if path.to_ascii_lowercase().ends_with(".lbl") {
        "SELECT DISTINCT o.sha256,o.raw FROM files f JOIN objects o ON o.sha256=f.sha256 WHERE f.source_id=? AND lower(f.relative_path)=lower(?)"
    } else {
        return Err(Error::InvalidInput(
            "label path must end in .lbl or .clb".into(),
        ));
    };
    let mut stmt = tx.prepare(sql)?;
    let mut hits = stmt
        .query_map(params![source, path], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    match hits.len() {
        1 => Ok(hits.remove(0)),
        0 => Err(Error::InvalidInput(
            "decoded label absent in requested source".into(),
        )),
        _ => Err(Error::InvalidData(
            "ambiguous decoded label content in requested source".into(),
        )),
    }
}

pub(crate) fn load(tx: &Transaction<'_>, source: &str, path: &str) -> Result<LabelPlatforms> {
    let (hash, bytes) = document(tx, source, path)?;
    parse(source, path, &hash, &bytes)
}

#[derive(Debug, Clone)]
pub struct LabelIdentity {
    /// Part number; compact, spaces or hyphens accepted. Nine characters plus up to three suffix characters.
    pub software_part: String,
    pub hardware_part: Option<String>,
    /// Explicit selected slave identity; no automatic slave-index inference.
    pub slave_part: Option<String>,
}
#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LabelRedirectStatus {
    Matched,
    NoMatch,
    MissingIdentity,
}
#[derive(Debug, Serialize)]
pub struct LabelRedirectRow {
    pub line: usize,
    pub raw_hex: String,
    pub target: String,
    pub pattern: String,
    pub identity_kind: String,
    pub matches: Option<bool>,
}
#[derive(Debug, Serialize)]
pub struct LabelRedirectReport {
    pub source: String,
    pub path: String,
    pub sha256: String,
    pub formatted_software_part: String,
    pub status: LabelRedirectStatus,
    pub selected_target: Option<String>,
    pub selected_line: Option<usize>,
    pub rows: Vec<LabelRedirectRow>,
    /// Recognized REDIRECT headers whose syntax was not evaluated. Never treat these as a terminal label.
    pub unparsed_redirect_lines: Vec<usize>,
    /// Explicit document only: initial label choice and target-directory priority are outside this API.
    pub initial_label_selection_verified: bool,
}
pub(crate) fn validate_identity(identity: &LabelIdentity) -> Result<()> {
    format_part(&identity.software_part)?;
    for part in identity
        .hardware_part
        .iter()
        .chain(identity.slave_part.iter())
    {
        format_part(part)?;
    }
    Ok(())
}
fn format_part(part: &str) -> Result<String> {
    let compact = part
        .bytes()
        .filter(|b| !matches!(b, b' ' | b'-'))
        .collect::<Vec<_>>();
    if !(9..=12).contains(&compact.len()) || !compact.iter().all(u8::is_ascii_alphanumeric) {
        return Err(Error::InvalidInput(
            "part number must contain 9..12 ASCII alphanumeric characters".into(),
        ));
    }
    let s = String::from_utf8(compact)
        .map_err(|e| Error::InvalidInput(e.to_string()))?
        .to_ascii_uppercase();
    Ok(format!(
        "{} {} {} {:3}",
        &s[..3],
        &s[3..6],
        &s[6..9],
        &s[9..]
    ))
}
fn part_pattern_matches(pattern: &[u8], formatted: &[u8]) -> bool {
    let mut pat = [b' '; 15];
    for (i, b) in pattern.iter().take(15).enumerate() {
        if matches!(b, b' ' | b';' | b',' | 0) {
            break;
        }
        pat[i] = if *b == b'-' {
            b' '
        } else {
            b.to_ascii_uppercase()
        };
    }
    let mut part = [b' '; 15];
    for (i, b) in formatted.iter().take(15).enumerate() {
        if *b == 0 {
            break;
        }
        part[i] = *b;
    }
    pat.iter().zip(part).all(|(p, v)| *p == b'?' || *p == v)
}

pub(crate) fn redirects(
    tx: &Transaction<'_>,
    source: &str,
    path: &str,
    identity: &LabelIdentity,
) -> Result<LabelRedirectReport> {
    let software = format_part(&identity.software_part)?;
    let hardware = identity
        .hardware_part
        .as_deref()
        .map(format_part)
        .transpose()?;
    let slave = identity
        .slave_part
        .as_deref()
        .map(format_part)
        .transpose()?;
    let (hash, bytes) = document(tx, source, path)?;
    let mut report = LabelRedirectReport {
        source: source.into(),
        path: path.into(),
        sha256: hash,
        formatted_software_part: software.clone(),
        status: LabelRedirectStatus::NoMatch,
        selected_target: None,
        selected_line: None,
        rows: vec![],
        unparsed_redirect_lines: vec![],
        initial_label_selection_verified: false,
    };
    for (n, raw) in bytes.split(|b| *b == b'\n').enumerate() {
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        let mut fields = raw.splitn(3, |b| *b == b',');
        if !fields
            .next()
            .is_some_and(|v| v.eq_ignore_ascii_case(b"REDIRECT"))
        {
            continue;
        }
        let (Some(target), Some(pattern)) = (fields.next(), fields.next()) else {
            report.unparsed_redirect_lines.push(n + 1);
            continue;
        };
        // Native target token accepts only ASCII alnum, '-' and '.', shorter than 32 bytes.
        if target.is_empty()
            || target.len() >= 32
            || !target
                .iter()
                .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'-' | b'.'))
        {
            report.unparsed_redirect_lines.push(n + 1);
            continue;
        }
        if pattern
            .iter()
            .take(15)
            .take_while(|v| !matches!(v, b' ' | b';' | b',' | 0))
            .any(|v| !v.is_ascii())
        {
            return Err(Error::InvalidData(
                "non-ASCII label pattern requires codepage-aware interpretation".into(),
            ));
        }
        let (kind, part) = if raw.windows(3).any(|v| v == b",HW") {
            ("hardware", hardware.as_deref())
        } else if raw.windows(3).any(|v| v == b",SL") {
            ("slave", slave.as_deref())
        } else {
            ("software", Some(software.as_str()))
        };
        let matches = part.map(|p| part_pattern_matches(pattern, p.as_bytes()));
        let target =
            String::from_utf8(target.to_vec()).map_err(|e| Error::InvalidData(e.to_string()))?;
        if report.status == LabelRedirectStatus::NoMatch {
            match matches {
                None => report.status = LabelRedirectStatus::MissingIdentity,
                Some(true) => {
                    report.status = LabelRedirectStatus::Matched;
                    report.selected_target = Some(target.clone());
                    report.selected_line = Some(n + 1);
                }
                Some(false) => {}
            }
        }
        report.rows.push(LabelRedirectRow {
            line: n + 1,
            raw_hex: raw.iter().map(|v| format!("{v:02x}")).collect(),
            target,
            pattern: String::from_utf8_lossy(pattern).into_owned(),
            identity_kind: kind.into(),
            matches,
        });
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pattern_matches_24_native_vectors() {
        let data: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/native-label-patterns.json")).unwrap();
        let cases = data["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 24);
        for c in cases {
            assert_eq!(
                part_pattern_matches(
                    c["pattern"].as_str().unwrap().as_bytes(),
                    c["formatted_part"].as_str().unwrap().as_bytes()
                ),
                c["matches"].as_bool().unwrap(),
                "{c}"
            );
        }
        assert_eq!(format_part("4G0907468G").unwrap(), "4G0 907 468 G  ");
        assert!(format_part("../../bad").is_err());
    }
    #[test]
    fn matches_14_native_sequences() {
        let data: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/native-label-platforms.json")).unwrap();
        let cases = data["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 14);
        for c in cases {
            let mut bytes = Vec::new();
            for (i, line) in c["lines"].as_array().unwrap().iter().enumerate() {
                bytes.extend_from_slice(line.as_str().unwrap().as_bytes());
                bytes.extend_from_slice(b"\r\n");
                let parsed = parse("source", "test.clb", "hash", &bytes).unwrap();
                assert_eq!(
                    parsed.primary.map(|v| format!("{v} *")).unwrap_or_default(),
                    c["states"][i]["primary"].as_str().unwrap()
                );
                assert_eq!(
                    parsed
                        .fallback
                        .map(|v| format!("{v} *"))
                        .unwrap_or_default(),
                    c["states"][i]["fallback"].as_str().unwrap()
                );
            }
        }
    }
    #[test]
    fn keeps_overwritten_witnesses_and_ignores_non_utf8_comments() {
        let r = parse("s", "p", "h", b";\xff comment\r\nUV,VW36\r\nUV,VW37\r\n").unwrap();
        assert_eq!(r.fallback.as_deref(), Some("VW37"));
        assert_eq!(r.directives.len(), 2);
        assert_eq!(r.directives[0].line, 2);
        assert!(!r.ecu_applicability_verified);
        assert!(parse("s", "p", "h", b"UV,AB\xffD").is_err());
    }
}
