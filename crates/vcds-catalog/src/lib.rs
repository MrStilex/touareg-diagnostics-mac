//! Read-only ASAM resolution and DTC lookup in the extracted research SQLite.
//! The Python tools are offline import/research tools, not runtime dependencies.
#![forbid(unsafe_code)]

mod label_graph;
mod labels;
mod measurements;
pub use label_graph::{LabelGraph, LabelGraphNode, LabelGraphProblem, LabelGraphStatus};
pub use labels::{
    LabelIdentity, LabelPlatforms, LabelRedirectReport, LabelRedirectRow, LabelRedirectStatus,
    PlatformDirective, PlatformDirectiveKind,
};
pub use measurements::{MeasurementCandidate, MeasurementReport};

use rusqlite::{Connection, OpenFlags, Transaction, params};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::Path,
    time::Duration,
};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    Sqlite(rusqlite::Error),
    InvalidInput(String),
    InvalidData(String),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(e) => e.fmt(f),
            Self::InvalidInput(s) | Self::InvalidData(s) => f.write_str(s),
        }
    }
}
impl std::error::Error for Error {}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}
fn text(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|e| Error::InvalidData(e.to_string()))
}
fn invalid(s: &str) -> Error {
    Error::InvalidData(s.to_owned())
}

#[derive(Debug, Clone)]
pub struct Request {
    pub source: String,
    pub asam: String,
    pub version: String,
    /// Explicit chassis code such as 4G; mapped through the same edition's Chassis.clb.
    pub chassis: Option<String>,
    /// Explicit platform such as AU57; mutually exclusive with chassis.
    pub platform: Option<String>,
    /// Explicit reserve platform (e.g. verified UV directive), tried only after primary passes.
    pub fallback_platform: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionStatus {
    DirectVersionPrefix,
    DirectFallback,
    RedirectStrict,
    RedirectFallback,
    ChassisMappingUnresolved,
    AmbiguousFileContent,
    RedirectResolutionRequired,
    NoDirectMatchOtherNativeFallbacksUnimplemented,
}
#[derive(Debug, Clone, Serialize)]
pub struct FileRef {
    pub stem: String,
    pub sha256: String,
    pub path: String,
}
#[derive(Debug, Serialize)]
pub struct Attempt {
    pub stem: String,
    pub strict: bool,
    pub found: bool,
}
#[derive(Debug, Serialize)]
pub struct ChassisWitness {
    pub sha256: String,
    pub line: usize,
    pub row: String,
    pub platform: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct Redirect {
    pub sha256: String,
    pub line: usize,
    pub lookup: String,
    pub target_fields: Vec<String>,
}
#[derive(Debug, Serialize)]
pub struct Include {
    pub row: usize,
    pub row_key: String,
    pub target: String,
}
#[derive(Debug, Serialize)]
pub struct SectionFailure {
    pub tag: String,
    pub error: String,
}
#[derive(Debug, Serialize)]
pub struct Dependency {
    pub file: FileRef,
    pub sections: BTreeMap<String, usize>,
    pub includes: Vec<Include>,
    pub decode_failures: Vec<SectionFailure>,
}
#[derive(Debug, Serialize)]
pub struct DependencyProblem {
    pub kind: String,
    pub stem: String,
}
#[derive(Debug, Serialize)]
pub struct Resolution {
    pub source: String,
    pub asam: String,
    pub reported_version: String,
    pub version_prefix_used: String,
    pub version_suffix_not_matched: String,
    pub exact_six_digit_version_verified: bool,
    pub status: ResolutionStatus,
    pub platform: String,
    pub fallback_platform: Option<String>,
    pub selected_on_fallback_platform: bool,
    pub chassis_witnesses: Vec<ChassisWitness>,
    pub attempts: Vec<Attempt>,
    pub selected: Option<FileRef>,
    pub conflicting_files: Vec<FileRef>,
    pub redirect_candidates: Vec<Redirect>,
    pub dependency_graph: Vec<Dependency>,
    pub dependency_problems: Vec<DependencyProblem>,
}
#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DtcStatus {
    RootUnresolved,
    GlobalRdAmbiguousOrMissing,
    NoLocalReference,
    MultipleDefinitions,
    SameEditionReferenceVerifiedVersionUnresolved,
}
#[derive(Debug, Serialize)]
pub struct DtcMatch {
    pub local_file: FileRef,
    pub local_line: usize,
    pub local_row: String,
    pub rd_sha256: String,
    pub rd_row_ordinal: i64,
    pub rd_fields: serde_json::Value,
    pub display_code: Option<String>,
    pub failure_type_byte: Option<u8>,
    pub oem_text: Option<String>,
    pub additional_text_key: Option<i64>,
    /// Raw dictionary row value; may include trailing dictionary metadata.
    pub additional_text_row_value: Option<String>,
    pub additional_dictionary_sha256: Option<String>,
    pub primary_dictionary_sha256: Option<String>,
    pub reference_check_byte_verified: bool,
}
#[derive(Debug, Serialize)]
pub struct DtcResult {
    pub raw_dtc: u32,
    pub raw_dtc_hex: String,
    pub status: DtcStatus,
    pub matches: Vec<DtcMatch>,
    pub problems: Vec<String>,
}
#[derive(Debug, Serialize)]
pub struct QueryReport {
    pub resolution: Resolution,
    pub dtc: Vec<DtcResult>,
}

pub struct Catalog {
    connection: Connection,
}
impl Catalog {
    /// Never creates or writes the database. A missing file is an error.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.pragma_update(None, "query_only", true)?;
        connection.busy_timeout(Duration::from_secs(2))?;
        Ok(Self { connection })
    }
    /// Inspect U/UV in one explicitly named CLB in the same catalog edition.
    /// Does not infer whether that label belongs to the ECU.
    pub fn label_platforms(&mut self, source: &str, path: &str) -> Result<LabelPlatforms> {
        let tx = self.connection.transaction()?;
        let report = labels::load(&tx, source, path)?;
        tx.commit()?;
        Ok(report)
    }
    /// Match REDIRECT rows inside a caller-selected label. Does not choose its directory or follow targets.
    pub fn label_redirects(
        &mut self,
        source: &str,
        path: &str,
        identity: &LabelIdentity,
    ) -> Result<LabelRedirectReport> {
        let tx = self.connection.transaction()?;
        let report = labels::redirects(&tx, source, path, identity)?;
        tx.commit()?;
        Ok(report)
    }
    /// Explore every candidate in explicit directories. Does not assume native directory/extension priority.
    pub fn trace_label_family(
        &mut self,
        source: &str,
        stem: &str,
        directories: &[String],
        identity: &LabelIdentity,
    ) -> Result<LabelGraph> {
        let tx = self.connection.transaction()?;
        let report = label_graph::trace(&tx, source, stem, directories, identity)?;
        tx.commit()?;
        Ok(report)
    }
    pub fn resolve(&mut self, request: &Request) -> Result<Resolution> {
        Ok(self.query(request, &[])?.resolution)
    }
    /// Raw codes are 24-bit UDS DTCs, without their status byte.
    /// All resolution and join reads share one SQLite snapshot.
    pub fn query(&mut self, request: &Request, raw_dtcs: &[u32]) -> Result<QueryReport> {
        validate_request(request)?;
        if raw_dtcs.iter().any(|&v| v > 0xff_ffff) {
            return Err(Error::InvalidInput("DTC must fit in 24 bits".into()));
        }
        let transaction = self.connection.transaction()?;
        let resolution = resolve(&transaction, request)?;
        let dtc = raw_dtcs
            .iter()
            .map(|&v| join_dtc(&transaction, &resolution, v))
            .collect::<Result<Vec<_>>>()?;
        transaction.commit()?;
        Ok(QueryReport { resolution, dtc })
    }
}

fn identifier(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
fn validate_request(r: &Request) -> Result<()> {
    if !identifier(&r.asam) || r.source.is_empty() {
        return Err(Error::InvalidInput("invalid ASAM or empty source".into()));
    }
    if r.chassis.is_some() && r.platform.is_some() {
        return Err(Error::InvalidInput(
            "supply chassis or platform, not both".into(),
        ));
    }
    if r.chassis
        .iter()
        .chain(r.platform.iter())
        .chain(r.fallback_platform.iter())
        .any(|s| !identifier(s))
    {
        return Err(Error::InvalidInput("invalid chassis/platform".into()));
    }
    version_candidates(&r.asam, &r.version, "", true)?;
    Ok(())
}

/// Audited VCDS 24 direct-file loop: first digit stays fixed, next two decrease.
/// E.g. 123456 -> 123..100, then unversioned; never 099.
pub fn version_candidates(
    asam: &str,
    version: &str,
    platform: &str,
    strict: bool,
) -> Result<Vec<String>> {
    if version.len() != 6 || !version.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::InvalidInput(
            "ASAM version must have six decimal digits".into(),
        ));
    }
    let minor: u8 = version[1..3]
        .parse()
        .map_err(|_| Error::InvalidInput("invalid version".into()))?;
    let suffix = if platform.is_empty() {
        String::new()
    } else {
        format!("_{platform}")
    };
    let lower = if strict { minor } else { 0 };
    let mut candidates = (lower..=minor)
        .rev()
        .map(|n| format!("{asam}_{}{n:02}{suffix}", &version[..1]))
        .collect::<Vec<_>>();
    if !strict {
        candidates.push(format!("{asam}{suffix}"));
    }
    Ok(candidates)
}

/// ReDir replaces the zero counter with the unversioned name, including strict mode.
fn redirect_keys(asam: &str, version: &str, platform: &str, strict: bool) -> Result<Vec<String>> {
    version_candidates(asam, version, platform, true)?;
    let minor: u8 = version[1..3]
        .parse()
        .map_err(|_| invalid("invalid version"))?;
    let suffix = if platform.is_empty() {
        String::new()
    } else {
        format!("_{platform}")
    };
    Ok(((if strict { minor } else { 0 })..=minor)
        .rev()
        .map(|n| {
            if n == 0 {
                format!("{asam}{suffix}")
            } else {
                format!("{asam}_{}{n:02}{suffix}", &version[..1])
            }
        })
        .collect())
}

// Native strstr tests: VW32 takes precedence if both substrings occur.
fn platform_variants(platform: &str) -> Vec<String> {
    let mut variants = if platform.is_empty() {
        vec![String::new()]
    } else {
        vec![platform.to_owned(), String::new()]
    };
    if platform.contains("VW32") {
        variants.push("VW36".into());
    } else if platform.contains("VW36") {
        variants.push("VW32".into());
    }
    variants
}

fn search_passes(platform: &str, fallback: Option<&str>) -> Vec<(bool, String, bool)> {
    let mut passes = vec![];
    for strict in [true, false] {
        passes.extend(
            platform_variants(platform)
                .into_iter()
                .map(|v| (strict, v, false)),
        );
    }
    if let Some(fallback) = fallback {
        for strict in [true, false] {
            passes.push((strict, fallback.to_owned(), true));
        }
    }
    passes
}

type Files = BTreeMap<String, Vec<FileRef>>;
fn unique_file(files: &Files, stem: &str) -> std::result::Result<Option<FileRef>, Vec<FileRef>> {
    let Some(hits) = files.get(&stem.to_ascii_uppercase()) else {
        return Ok(None);
    };
    if hits
        .iter()
        .map(|v| &v.sha256)
        .collect::<BTreeSet<_>>()
        .len()
        != 1
    {
        return Err(hits.clone());
    }
    Ok(hits.first().cloned())
}

fn resolve(db: &Transaction<'_>, r: &Request) -> Result<Resolution> {
    let mut files = Files::new();
    let mut hashes = BTreeSet::new();
    let mut stmt = db.prepare(
        "SELECT sha256,relative_path FROM files WHERE source_id=? ORDER BY relative_path",
    )?;
    for row in stmt.query_map([&r.source], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })? {
        let (sha256, path) = row?;
        hashes.insert(sha256.clone());
        let p = Path::new(&path);
        if p.extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("rod") || s.eq_ignore_ascii_case("odx"))
        {
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| invalid("invalid ROD path"))?
                .to_ascii_uppercase();
            files
                .entry(stem.clone())
                .or_default()
                .push(FileRef { stem, sha256, path });
        }
    }
    if hashes.is_empty() {
        return Err(Error::InvalidInput("unknown or empty source".into()));
    }
    let mut result = Resolution {
        source: r.source.clone(),
        asam: r.asam.clone(),
        reported_version: r.version.clone(),
        version_prefix_used: r.version[..3].into(),
        version_suffix_not_matched: r.version[3..].into(),
        exact_six_digit_version_verified: false,
        status: ResolutionStatus::NoDirectMatchOtherNativeFallbacksUnimplemented,
        platform: r.platform.clone().unwrap_or_default().to_ascii_uppercase(),
        fallback_platform: r.fallback_platform.clone().map(|v| v.to_ascii_uppercase()),
        selected_on_fallback_platform: false,
        chassis_witnesses: vec![],
        attempts: vec![],
        selected: None,
        conflicting_files: vec![],
        redirect_candidates: vec![],
        dependency_graph: vec![],
        dependency_problems: vec![],
    };
    if let Some(chassis) = &r.chassis {
        let mut stmt = db.prepare("SELECT source_sha256,decoded_text FROM decoded_clb_files WHERE lower(filename)='chassis.clb'")?;
        for row in stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })? {
            let (hash, blob) = row?;
            if !hashes.contains(&hash) {
                continue;
            }
            for (n, line) in text(&blob)?.lines().enumerate() {
                let fields = line.split(',').collect::<Vec<_>>();
                if fields.len() == 2 && fields[0].eq_ignore_ascii_case(chassis) {
                    result.chassis_witnesses.push(ChassisWitness {
                        sha256: hash.clone(),
                        line: n + 1,
                        row: line.into(),
                        platform: fields[1].into(),
                    });
                }
            }
        }
        let choices = result
            .chassis_witnesses
            .iter()
            .map(|w| w.platform.to_ascii_uppercase())
            .collect::<BTreeSet<_>>();
        if choices.len() != 1 {
            result.status = ResolutionStatus::ChassisMappingUnresolved;
            return Ok(result);
        }
        result.platform = choices
            .into_iter()
            .next()
            .ok_or_else(|| invalid("empty chassis mapping"))?;
    }
    let mut redirs = vec![];
    let mut stmt = db.prepare("SELECT source_sha256,decoded_rows FROM decoded_rod_sections WHERE tag='DIR' AND stem='REDIR'")?;
    for row in stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
    })? {
        let (hash, blob) = row?;
        if !hashes.contains(&hash) {
            continue;
        }
        for (n, line) in text(&blob)?.lines().enumerate() {
            let f = line.split(',').collect::<Vec<_>>();
            if f.len() < 3 {
                return Err(invalid("malformed ReDir row"));
            }
            redirs.push(Redirect {
                sha256: hash.clone(),
                line: n + 1,
                lookup: f[1].into(),
                target_fields: f[2..].iter().map(|s| (*s).into()).collect(),
            });
        }
    }
    'passes: for (strict, variant, reserve) in
        search_passes(&result.platform, result.fallback_platform.as_deref())
    {
        for stem in version_candidates(&r.asam, &r.version, &variant, strict)? {
            let selected = unique_file(&files, &stem);
            result.attempts.push(Attempt {
                stem: stem.clone(),
                strict,
                found: files.contains_key(&stem.to_ascii_uppercase()),
            });
            match selected {
                Err(hits) => {
                    result.status = ResolutionStatus::AmbiguousFileContent;
                    result.conflicting_files = hits;
                    return Ok(result);
                }
                Ok(Some(file)) => {
                    result.selected_on_fallback_platform = reserve;
                    result.selected = Some(file);
                    result.status = if strict {
                        ResolutionStatus::DirectVersionPrefix
                    } else {
                        ResolutionStatus::DirectFallback
                    };
                    break 'passes;
                }
                Ok(None) => {}
            }
        }
        for key in redirect_keys(&r.asam, &r.version, &variant, strict)? {
            let matches = redirs
                .iter()
                .filter(|v| v.lookup.eq_ignore_ascii_case(&key))
                .cloned()
                .collect::<Vec<_>>();
            if matches.is_empty() {
                continue;
            }
            result.redirect_candidates.extend(matches.clone());
            if matches.len() != 1 || matches[0].target_fields.len() != 1 {
                result.status = ResolutionStatus::RedirectResolutionRequired;
                return Ok(result);
            }
            let target = &matches[0].target_fields[0];
            result.attempts.push(Attempt {
                stem: target.clone(),
                strict,
                found: files.contains_key(&target.to_ascii_uppercase()),
            });
            match unique_file(&files, target) {
                Err(hits) => {
                    result.status = ResolutionStatus::AmbiguousFileContent;
                    result.conflicting_files = hits;
                    return Ok(result);
                }
                Ok(Some(file)) => {
                    result.selected_on_fallback_platform = reserve;
                    result.selected = Some(file);
                    result.status = if strict {
                        ResolutionStatus::RedirectStrict
                    } else {
                        ResolutionStatus::RedirectFallback
                    };
                    break 'passes;
                }
                Ok(None) => break, // A matched missing target does not resume lower redirect keys.
            }
        }
    }
    if let Some(file) = result.selected.clone() {
        visit(
            db,
            &files,
            &file.stem,
            &mut BTreeSet::new(),
            &mut BTreeSet::new(),
            &mut result,
            0,
        )?;
    }
    Ok(result)
}

fn visit(
    db: &Transaction<'_>,
    files: &Files,
    stem: &str,
    visiting: &mut BTreeSet<String>,
    visited: &mut BTreeSet<String>,
    result: &mut Resolution,
    depth: usize,
) -> Result<()> {
    let key = stem.to_ascii_uppercase();
    let problem = |result: &mut Resolution, kind: &str| {
        result.dependency_problems.push(DependencyProblem {
            kind: kind.into(),
            stem: key.clone(),
        })
    };
    if visiting.contains(&key) {
        problem(result, "include_cycle");
        return Ok(());
    }
    if visited.contains(&key) {
        return Ok(());
    }
    if depth >= 128 {
        problem(result, "include_depth_limit");
        return Ok(());
    }
    let file = match unique_file(files, &key) {
        Ok(Some(v)) => v,
        _ => {
            problem(result, "include_missing_or_ambiguous");
            return Ok(());
        }
    };
    visiting.insert(key.clone());
    let mut node = Dependency {
        file,
        sections: BTreeMap::new(),
        includes: vec![],
        decode_failures: vec![],
    };
    let mut stmt=db.prepare("SELECT tag,decoded_rows FROM decoded_rod_sections WHERE source_sha256=? AND upper(stem)=? ORDER BY ordinal")?;
    for row in stmt.query_map(params![node.file.sha256, key], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
    })? {
        let (tag, blob) = row?;
        let lines = text(&blob)?.lines().collect::<Vec<_>>();
        node.sections.insert(tag.clone(), lines.len());
        if tag == "INC" {
            for (n, line) in lines.iter().enumerate() {
                let (k, target) = line
                    .split_once(',')
                    .ok_or_else(|| invalid("malformed INC row"))?;
                node.includes.push(Include {
                    row: n + 1,
                    row_key: k.into(),
                    target: target.into(),
                });
            }
        }
    }
    let mut stmt = db.prepare(
        "SELECT tag,error FROM rod_decode_failures WHERE source_sha256=? AND upper(stem)=?",
    )?;
    node.decode_failures = stmt
        .query_map(params![node.file.sha256, key], |r| {
            Ok(SectionFailure {
                tag: r.get(0)?,
                error: r.get(1)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;
    if !node.decode_failures.is_empty() {
        problem(result, "undecoded_sections");
    }
    if node.sections.is_empty() {
        problem(result, "no_decoded_sections");
    }
    let targets = node
        .includes
        .iter()
        .map(|v| v.target.clone())
        .collect::<Vec<_>>();
    result.dependency_graph.push(node);
    for target in targets {
        visit(db, files, &target, visiting, visited, result, depth + 1)?;
    }
    visiting.remove(&key);
    visited.insert(key);
    Ok(())
}

fn check_byte(raw: u32) -> u8 {
    raw.to_string().bytes().fold(0u8, u8::wrapping_add)
}
struct Definition {
    ordinal: i64,
    display: Option<String>,
    failure: Option<i64>,
    oem: Option<String>,
    additional_key: Option<i64>,
    additional: Option<String>,
    additional_hash: Option<String>,
    primary_hash: Option<String>,
    fields: String,
}
fn join_dtc(db: &Transaction<'_>, resolution: &Resolution, raw: u32) -> Result<DtcResult> {
    let mut result = DtcResult {
        raw_dtc: raw,
        raw_dtc_hex: format!("{raw:06X}"),
        status: DtcStatus::RootUnresolved,
        matches: vec![],
        problems: vec![],
    };
    if resolution.selected.is_none() {
        return Ok(result);
    }
    let mut stmt=db.prepare("SELECT DISTINCT f.sha256 FROM files f JOIN decoded_rod_sections d ON d.source_sha256=f.sha256 WHERE f.source_id=? AND d.stem='RD' AND d.tag='DTC'")?;
    let globals = stmt
        .query_map([&resolution.source], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if globals.len() != 1 {
        result.status = DtcStatus::GlobalRdAmbiguousOrMissing;
        return Ok(result);
    }
    let gh = &globals[0];
    let mut stmt=db.prepare("SELECT row_ordinal,display_code,failure_type_byte,oem_text,additional_text_key,additional_text,additional_text_source_sha256,dictionary_source_sha256,fields_json FROM dtc_catalog_entries WHERE source_sha256=? AND raw_dtc=?")?;
    let wanted = stmt
        .query_map(params![gh, raw], |r| {
            Ok(Definition {
                ordinal: r.get(0)?,
                display: r.get(1)?,
                failure: r.get(2)?,
                oem: r.get(3)?,
                additional_key: r.get(4)?,
                additional: r.get(5)?,
                additional_hash: r.get(6)?,
                primary_hash: r.get(7)?,
                fields: r.get(8)?,
            })
        })?
        .map(|v| v.map(|d| (d.ordinal, d)))
        .collect::<std::result::Result<BTreeMap<_, _>, _>>()?;
    let mut definitions = BTreeSet::new();
    for node in &resolution.dependency_graph {
        let mut stmt=db.prepare("SELECT decoded_rows FROM decoded_rod_sections WHERE source_sha256=? AND upper(stem)=? AND tag='DTC'")?;
        for blob in stmt.query_map(params![node.file.sha256, node.file.stem], |r| {
            r.get::<_, Vec<u8>>(0)
        })? {
            let blob = blob?;
            for (n, line) in text(&blob)?.lines().enumerate() {
                let (key, value) = line
                    .split_once(',')
                    .ok_or_else(|| invalid("malformed local DTC row"))?;
                let index: i64 = key
                    .parse()
                    .map_err(|_| invalid("invalid local DTC index"))?;
                let Some(d) = wanted.get(&index) else {
                    continue;
                };
                if value.split(',').next() != Some(format!("{:02X}", check_byte(raw)).as_str()) {
                    result.problems.push(format!(
                        "{}:{} reference check byte mismatch",
                        node.file.stem,
                        n + 1
                    ));
                    continue;
                }
                let fields: serde_json::Value = serde_json::from_str(&d.fields)
                    .map_err(|e| Error::InvalidData(e.to_string()))?;
                definitions.insert(fields.to_string());
                let failure = d
                    .failure
                    .map(|v| u8::try_from(v).map_err(|_| invalid("invalid RD failure type")))
                    .transpose()?;
                result.matches.push(DtcMatch {
                    local_file: node.file.clone(),
                    local_line: n + 1,
                    local_row: line.into(),
                    rd_sha256: gh.clone(),
                    rd_row_ordinal: index,
                    rd_fields: fields,
                    display_code: d.display.clone(),
                    failure_type_byte: failure,
                    oem_text: d.oem.clone(),
                    additional_text_key: d.additional_key,
                    additional_text_row_value: d.additional.clone(),
                    additional_dictionary_sha256: d.additional_hash.clone(),
                    primary_dictionary_sha256: d.primary_hash.clone(),
                    reference_check_byte_verified: true,
                });
            }
        }
    }
    result.status = match definitions.len() {
        0 => DtcStatus::NoLocalReference,
        1 => DtcStatus::SameEditionReferenceVerifiedVersionUnresolved,
        _ => DtcStatus::MultipleDefinitions,
    };
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request() -> Request {
        Request {
            source: "edition-a".into(),
            asam: "EV_TEST".into(),
            version: "001025".into(),
            chassis: Some("4G".into()),
            platform: None,
            fallback_platform: None,
        }
    }
    fn fixture() -> Catalog {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE files(source_id TEXT,relative_path TEXT,sha256 TEXT);
            CREATE TABLE decoded_rod_sections(source_sha256 TEXT,stem TEXT,ordinal INTEGER,tag TEXT,decoded_rows BLOB);
            CREATE TABLE decoded_clb_files(source_sha256 TEXT,filename TEXT,decoded_text BLOB);
            CREATE TABLE rod_decode_failures(source_sha256 TEXT,stem TEXT,tag TEXT,error TEXT);
            CREATE TABLE dtc_catalog_entries(source_sha256 TEXT,row_ordinal INTEGER,raw_dtc INTEGER,display_code TEXT,failure_type_byte INTEGER,oem_text TEXT,additional_text_key INTEGER,additional_text TEXT,additional_text_source_sha256 TEXT,dictionary_source_sha256 TEXT,fields_json TEXT);
            INSERT INTO files VALUES('edition-a','UDS_EV/EV_TEST_001_AU57.rod','root'),('edition-a','UDS_EV/RD.rod','rd-a'),('edition-a','UDS_EV/Chassis.clb','chassis'),('edition-b','UDS_EV/RD.rod','rd-b');
            INSERT INTO dtc_catalog_entries VALUES('rd-a',1,5729,'U1003',0,'right edition',NULL,NULL,NULL,'dict-a','[5729,153251,0]'),('rd-b',1,5729,'P0000',0,'WRONG EDITION',NULL,NULL,NULL,'dict-b','[5729,100000,0]');").unwrap();
        for (h, s, t, b) in [
            (
                "root",
                "EV_TEST_001_AU57",
                "DTC",
                b"000001,D7\r\n".as_slice(),
            ),
            ("rd-a", "RD", "DTC", b"005729,153251,00\r\n".as_slice()),
            ("rd-b", "RD", "DTC", b"005729,100000,00\r\n".as_slice()),
        ] {
            db.execute(
                "INSERT INTO decoded_rod_sections VALUES(?,?,0,?,?)",
                params![h, s, t, b],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO decoded_clb_files VALUES('chassis','Chassis.clb',?)",
            [b"4G,AU57\r\n".as_slice()],
        )
        .unwrap();
        Catalog { connection: db }
    }
    #[test]
    fn measurements_use_same_source_checksum_and_keep_unverified_decoders_out() {
        let mut catalog = fixture();
        catalog.connection.execute_batch("INSERT INTO files VALUES('edition-a','RM.rod','rm'),('edition-a','TTText-RUS.rod','dictionary'),('edition-b','RM.rod','wrong-rm');").unwrap();
        let (russian, _, errors) =
            encoding_rs::WINDOWS_1251.encode("012345,Обороты, фильтр,0,0\r\n");
        assert!(!errors);
        for (h, stem, tag, blob) in [
            (
                "root",
                "EV_TEST_001_AU57",
                "MWB",
                b"000001,FF\r\n".as_slice(),
            ),
            ("rm", "RM", "MWB", b"012345,62476\r\n".as_slice()),
            ("wrong-rm", "RM", "MWB", b"012345,12345\r\n".as_slice()),
            ("dictionary", "TTTEXT-RUS", "TXT", russian.as_ref()),
        ] {
            catalog
                .connection
                .execute(
                    "INSERT INTO decoded_rod_sections VALUES(?,?,1,?,?)",
                    params![h, stem, tag, blob],
                )
                .unwrap();
        }
        let result = catalog.measurements(&request()).unwrap();
        assert!(result.problems.is_empty());
        assert_eq!(result.entries.len(), 1);
        assert_eq!(result.entries[0].did, 0xf40c);
        assert_eq!(result.entries[0].label.as_deref(), Some("Обороты, фильтр"));
        assert_eq!(result.entries[0].rm_sha256, "rm");
        assert!(!result.resolution.exact_six_digit_version_verified);
        catalog.connection.execute("UPDATE decoded_rod_sections SET decoded_rows=? WHERE source_sha256='root' AND tag='MWB'", [b"000001,00\r\n".as_slice()]).unwrap();
        let result = catalog.measurements(&request()).unwrap();
        assert!(result.entries.is_empty());
        assert!(result.problems[0].contains("checksum"));
    }

    #[test]
    fn version_loop_matches_40_native_vectors() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/native-version-selection.json"))
                .unwrap();
        let cases = fixture["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 40);
        for c in cases {
            let names = version_candidates(
                c["asam"].as_str().unwrap(),
                c["version"].as_str().unwrap(),
                c["chassis"].as_str().unwrap(),
                c["strict_version"].as_bool().unwrap(),
            )
            .unwrap();
            let available = c["available"].as_array().unwrap();
            let mut attempts = vec![];
            let mut selected = None;
            for name in names {
                let filename = format!("{name}.rod");
                let path = format!(".\\UDS_EV\\{filename}");
                attempts.push(path.clone());
                if available
                    .iter()
                    .any(|v| v.as_str().unwrap().eq_ignore_ascii_case(&filename))
                {
                    selected = Some(path);
                    break;
                }
            }
            assert_eq!(serde_json::to_value(attempts).unwrap(), c["attempts"]);
            assert_eq!(serde_json::to_value(selected).unwrap(), c["selected"]);
        }
    }
    #[test]
    fn redirect_loop_matches_32_native_vectors() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/native-redirect-selection.json"))
                .unwrap();
        let cases = fixture["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 32);
        for c in cases {
            let keys = redirect_keys(
                c["asam"].as_str().unwrap(),
                c["version"].as_str().unwrap(),
                c["platform"].as_str().unwrap(),
                c["strict"].as_bool().unwrap(),
            )
            .unwrap();
            let mut attempts = vec![];
            let mut selected = None;
            for key in keys {
                attempts.push(key.to_ascii_lowercase());
                if let Some(entry) = c["entries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|e| e[0].as_str().unwrap().eq_ignore_ascii_case(&key))
                {
                    selected = Some(entry[1].as_str().unwrap());
                    break;
                }
            }
            assert_eq!(
                serde_json::to_value(attempts).unwrap(),
                c["lookup_attempts"]
            );
            assert_eq!(serde_json::to_value(selected).unwrap(), c["selected"]);
        }
    }
    #[test]
    fn joins_only_same_edition_and_keeps_version_uncertainty() {
        let report = fixture().query(&request(), &[5729]).unwrap();
        assert_eq!(
            report.resolution.status,
            ResolutionStatus::DirectVersionPrefix
        );
        assert!(!report.resolution.exact_six_digit_version_verified);
        assert_eq!(
            report.dtc[0].status,
            DtcStatus::SameEditionReferenceVerifiedVersionUnresolved
        );
        assert_eq!(report.dtc[0].matches.len(), 1);
        assert_eq!(
            report.dtc[0].matches[0].oem_text.as_deref(),
            Some("right edition")
        );
        assert_eq!(report.dtc[0].matches[0].rd_sha256, "rd-a");
    }
    #[test]
    fn rejects_bad_reference_check_byte() {
        let mut catalog = fixture();
        catalog
            .connection
            .execute(
                "UPDATE decoded_rod_sections SET decoded_rows=? WHERE source_sha256='root'",
                [b"000001,00\r\n".as_slice()],
            )
            .unwrap();
        let report = catalog.query(&request(), &[5729]).unwrap();
        assert!(report.dtc[0].matches.is_empty());
        assert_eq!(report.dtc[0].problems.len(), 1);
    }
    #[test]
    fn reports_conflicting_file_content() {
        let mut catalog = fixture();
        catalog
            .connection
            .execute(
                "INSERT INTO files VALUES('edition-a','other/EV_TEST_001_AU57.rod','different')",
                [],
            )
            .unwrap();
        assert_eq!(
            catalog.resolve(&request()).unwrap().status,
            ResolutionStatus::AmbiguousFileContent
        );
    }
    #[test]
    fn includes_cycles_are_explicit() {
        let mut catalog = fixture();
        catalog
            .connection
            .execute(
                "INSERT INTO decoded_rod_sections VALUES('root','EV_TEST_001_AU57',1,'INC',?)",
                [b"000001,EV_TEST_001_AU57\r\n".as_slice()],
            )
            .unwrap();
        let result = catalog.resolve(&request()).unwrap();
        assert_eq!(result.dependency_problems[0].kind, "include_cycle");
        assert_eq!(result.dependency_graph.len(), 1);
    }
    #[test]
    fn does_not_bypass_redirect_precedence() {
        let mut catalog = fixture();
        catalog.connection.execute_batch("UPDATE files SET relative_path='UDS_EV/EV_TEST_AU57.rod' WHERE sha256='root'; INSERT INTO files VALUES('edition-a','UDS_EV/ReDir.rod','redir'),('edition-a','UDS_EV/EV_OTHER.rod','other');").unwrap();
        catalog
            .connection
            .execute(
                "INSERT INTO decoded_rod_sections VALUES('redir','REDIR',0,'DIR',?)",
                [b"000001,EV_TEST_001_AU57,EV_OTHER\r\n".as_slice()],
            )
            .unwrap();
        let result = catalog.resolve(&request()).unwrap();
        assert_eq!(result.status, ResolutionStatus::RedirectStrict);
        assert_eq!(result.selected.unwrap().stem, "EV_OTHER");
    }
    #[test]
    fn missing_redirect_target_continues_caller_without_chasing_redirects() {
        let mut catalog = fixture();
        catalog.connection.execute_batch("UPDATE files SET relative_path='UDS_EV/EV_TEST_AU57.rod' WHERE sha256='root'; INSERT INTO files VALUES('edition-a','UDS_EV/ReDir.rod','redir');").unwrap();
        catalog
            .connection
            .execute(
                "INSERT INTO decoded_rod_sections VALUES('redir','REDIR',0,'DIR',?)",
                [
                    b"000001,EV_TEST_001_AU57,EV_MISSING\r\n000002,EV_MISSING,EV_TEST_AU57\r\n"
                        .as_slice(),
                ],
            )
            .unwrap();
        let result = catalog.resolve(&request()).unwrap();
        assert_eq!(result.status, ResolutionStatus::DirectFallback);
        assert_eq!(result.selected.unwrap().sha256, "root");
        assert_eq!(result.redirect_candidates.len(), 1);
    }
    #[test]
    fn caller_order_matches_79_native_vectors() {
        use serde_json::json;
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/native-caller-order.json")).unwrap();
        let mut tested = 0;
        for c in fixture["cases"].as_array().unwrap() {
            tested += 1;
            let mut calls = vec![];
            let mut selected = false;
            let fallback = c["fallback"].as_str().unwrap().replace(" *", "");
            'passes: for (strict, variant, _) in search_passes(
                c["platform"].as_str().unwrap(),
                (!fallback.is_empty()).then_some(fallback.as_str()),
            ) {
                let stem = if variant.is_empty() {
                    "EV_TEST".into()
                } else {
                    format!("EV_TEST_{variant}")
                };
                calls.push(json!({"kind":"direct", "path":format!(".\\UDS_EV\\{stem}.rod"), "version_search":true, "strict":strict}));
                if c["succeed_at"].as_u64() == Some((calls.len() - 1) as u64) {
                    selected = true;
                    break 'passes;
                }
                calls.push(
                    json!({"kind":"redirect", "key":stem, "strict":strict, "enumerate":false}),
                );
                if c["redirect_at"].as_u64() == Some((calls.len() - 1) as u64) {
                    calls.push(json!({"kind":"direct", "path":".\\UDS_EV\\TARGET_LITERAL.rod", "version_search":false, "strict":false}));
                    if c["succeed_at"].as_u64() == Some((calls.len() - 1) as u64) {
                        selected = true;
                        break 'passes;
                    }
                }
            }
            assert_eq!(serde_json::to_value(calls).unwrap(), c["calls"]);
            assert_eq!(selected, c["selected"].as_bool().unwrap());
        }
        assert_eq!(tested, 79);
    }
    #[test]
    fn generic_strict_precedes_alias_and_alias_strict_precedes_primary_fallback() {
        let mut catalog = fixture();
        let mut req = request();
        req.chassis = None;
        req.platform = Some("VW32".into());
        catalog.connection.execute_batch("UPDATE files SET relative_path='UDS_EV/EV_TEST_001_VW36.rod' WHERE sha256='root'; INSERT INTO files VALUES('edition-a','UDS_EV/EV_TEST_VW32.rod','fallback');").unwrap();
        let result = catalog.resolve(&req).unwrap();
        assert_eq!(result.selected.unwrap().sha256, "root");
        assert_eq!(result.status, ResolutionStatus::DirectVersionPrefix);
        catalog
            .connection
            .execute(
                "INSERT INTO files VALUES('edition-a','UDS_EV/EV_TEST_001.rod','generic')",
                [],
            )
            .unwrap();
        assert_eq!(
            catalog.resolve(&req).unwrap().selected.unwrap().sha256,
            "generic"
        );
    }
    #[test]
    fn reserve_platform_runs_only_after_all_primary_passes() {
        let mut catalog = fixture();
        let mut req = request();
        req.fallback_platform = Some("AU64".into());
        catalog.connection.execute_batch("UPDATE files SET relative_path='UDS_EV/EV_TEST_AU57.rod' WHERE sha256='root'; INSERT INTO files VALUES('edition-a','UDS_EV/EV_TEST_001_AU64.rod','reserve');").unwrap();
        let r = catalog.resolve(&req).unwrap();
        assert_eq!(r.selected.unwrap().sha256, "root");
        assert!(!r.selected_on_fallback_platform);
        catalog
            .connection
            .execute("DELETE FROM files WHERE sha256='root'", [])
            .unwrap();
        let r = catalog.resolve(&req).unwrap();
        assert_eq!(r.selected.unwrap().sha256, "reserve");
        assert!(r.selected_on_fallback_platform);
        assert_eq!(r.status, ResolutionStatus::DirectVersionPrefix);
    }
    #[test]
    fn reserve_platform_does_not_trigger_alias_branch() {
        let mut catalog = fixture();
        let mut req = request();
        req.fallback_platform = Some("VW32".into());
        catalog
            .connection
            .execute(
                "UPDATE files SET relative_path='UDS_EV/EV_TEST_001_VW36.rod' WHERE sha256='root'",
                [],
            )
            .unwrap();
        assert!(catalog.resolve(&req).unwrap().selected.is_none());
    }
    #[test]
    fn label_lookup_is_same_source_and_rejects_conflicting_content() {
        let mut catalog = fixture();
        catalog.connection.execute_batch("INSERT INTO files VALUES('edition-a','Labels/test.clb','label-a'),('edition-b','Labels/test.clb','label-b');").unwrap();
        for (hash, bytes) in [
            ("label-a", b"UV,VW36\r\nUV,VW37\r\n".as_slice()),
            ("label-b", b"UV,AU64\r\n".as_slice()),
        ] {
            catalog
                .connection
                .execute(
                    "INSERT INTO decoded_clb_files VALUES(?,'test.clb',?)",
                    params![hash, bytes],
                )
                .unwrap();
        }
        let r = catalog
            .label_platforms("edition-a", "Labels/test.clb")
            .unwrap();
        assert_eq!(r.sha256, "label-a");
        assert_eq!(r.fallback.as_deref(), Some("VW37"));
        assert_eq!(r.directives.len(), 2);
        assert!(
            catalog
                .label_platforms("missing", "Labels/test.clb")
                .is_err()
        );
        catalog
            .connection
            .execute(
                "INSERT INTO files VALUES('edition-a','Labels/test.clb','label-b')",
                [],
            )
            .unwrap();
        assert!(matches!(
            catalog.label_platforms("edition-a", "Labels/test.clb"),
            Err(Error::InvalidData(_))
        ));
    }
    #[test]
    fn redirect_requires_earlier_hardware_identity_and_retains_first_match() {
        let mut catalog = fixture();
        catalog
            .connection
            .execute(
                "INSERT INTO files VALUES('edition-a','Labels/map.clb','mapping')",
                [],
            )
            .unwrap();
        catalog.connection.execute("INSERT INTO decoded_clb_files VALUES('mapping','map.clb',?)",[b"REDIRECT,HARD.CLB,4G0-907-468-???,HW\r\nREDIRECT,SOFT.CLB,4G0-907-468-???\r\n".as_slice()]).unwrap();
        let mut identity = LabelIdentity {
            software_part: "4G0907468G".into(),
            hardware_part: None,
            slave_part: None,
        };
        let r = catalog
            .label_redirects("edition-a", "Labels/map.clb", &identity)
            .unwrap();
        assert_eq!(r.status, LabelRedirectStatus::MissingIdentity);
        assert!(r.selected_target.is_none());
        identity.hardware_part = Some("4G0907468A".into());
        let r = catalog
            .label_redirects("edition-a", "Labels/map.clb", &identity)
            .unwrap();
        assert_eq!(r.selected_target.as_deref(), Some("HARD.CLB"));
        assert_eq!(r.selected_line, Some(1));
        identity.hardware_part = Some("4H0907468A".into());
        assert_eq!(
            catalog
                .label_redirects("edition-a", "Labels/map.clb", &identity)
                .unwrap()
                .selected_target
                .as_deref(),
            Some("SOFT.CLB")
        );
    }
    #[test]
    fn plaintext_labels_are_read_from_same_source_raw_objects() {
        let mut catalog = fixture();
        catalog.connection.execute_batch("CREATE TABLE objects(sha256 TEXT,raw BLOB); INSERT INTO files VALUES('edition-a','Labels/map.lbl','plain');").unwrap();
        catalog
            .connection
            .execute(
                "INSERT INTO objects VALUES('plain',?)",
                [
                    b"REDIRECT,BASE.CLB,4G0-907-311\r\nREDIRECT,ENGINE.CLB,4G0-907-311-G\r\n"
                        .as_slice(),
                ],
            )
            .unwrap();
        let identity = LabelIdentity {
            software_part: "4G0907311G".into(),
            hardware_part: None,
            slave_part: None,
        };
        let r = catalog
            .label_redirects("edition-a", "Labels/map.lbl", &identity)
            .unwrap();
        assert_eq!(r.selected_line, Some(2));
        assert_eq!(r.selected_target.as_deref(), Some("ENGINE.CLB"));
        assert!(
            catalog
                .label_redirects("edition-b", "Labels/map.lbl", &identity)
                .is_err()
        );
    }
    #[test]
    fn rejects_invalid_inputs_and_unknown_source() {
        let mut catalog = fixture();
        assert!(catalog.query(&request(), &[0x100_0000]).is_err());
        let mut bad = request();
        bad.version = "001é5".into();
        assert!(catalog.resolve(&bad).is_err());
        let mut bad = request();
        bad.source = "missing".into();
        assert!(catalog.resolve(&bad).is_err());
    }
    #[test]
    fn opening_missing_catalog_does_not_create_it() {
        let path = std::env::temp_dir().join(format!(
            "vcds-missing-{}-{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert!(Catalog::open(&path).is_err());
        assert!(!path.exists());
    }
    #[test]
    fn database_file_remains_read_only_even_if_query_only_is_disabled() {
        let path = std::env::temp_dir().join(format!(
            "vcds-readonly-{}-{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let setup = Connection::open(&path).unwrap();
        setup.execute("CREATE TABLE proof(value TEXT)", []).unwrap();
        drop(setup);
        let catalog = Catalog::open(&path).unwrap();
        catalog
            .connection
            .pragma_update(None, "query_only", false)
            .unwrap();
        let err = catalog
            .connection
            .execute("INSERT INTO proof VALUES('unexpected write')", [])
            .unwrap_err();
        assert_eq!(err.sqlite_error_code(), Some(rusqlite::ErrorCode::ReadOnly));
        drop(catalog);
        std::fs::remove_file(path).unwrap();
    }
}
