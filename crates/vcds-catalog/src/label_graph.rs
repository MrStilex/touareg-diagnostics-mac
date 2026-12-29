//! Conservative exploration of label candidates, without inventing native search priority.
use crate::{
    Error, FileRef, LabelIdentity, LabelPlatforms, LabelRedirectReport, LabelRedirectStatus,
    Result, labels,
};
use rusqlite::Transaction;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LabelGraphStatus {
    NoRootCandidate,
    Incomplete,
    DifferentTerminalContents,
    SameTerminalContent,
}
#[derive(Debug, Serialize)]
pub struct LabelGraphProblem {
    pub path: String,
    pub kind: String,
    pub detail: String,
}
#[derive(Debug, Serialize)]
pub struct LabelGraphNode {
    pub file: FileRef,
    pub redirects: Option<LabelRedirectReport>,
    pub platforms: Option<LabelPlatforms>,
    pub target_candidates: Vec<usize>,
}
#[derive(Debug, Serialize)]
pub struct LabelGraph {
    pub source: String,
    pub initial_stem: String,
    /// Exact parent directories, not recursive roots and not a priority list.
    pub directories: Vec<String>,
    pub status: LabelGraphStatus,
    pub roots: Vec<usize>,
    pub nodes: Vec<LabelGraphNode>,
    pub terminal_files: Vec<FileRef>,
    pub problems: Vec<LabelGraphProblem>,
    pub native_directory_priority_verified: bool,
    pub initial_label_selection_verified: bool,
    /// Recursive edges are research exploration, not proof of native nested-redirect behavior.
    pub native_recursive_redirect_behavior_verified: bool,
}

fn component(v: &str) -> bool {
    !v.is_empty()
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
fn directory(v: &str) -> bool {
    !v.is_empty()
        && v.split('/').all(|v| {
            !v.is_empty()
                && v != "."
                && v != ".."
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        })
}
fn label_stem(v: &str) -> Option<String> {
    let (stem, ext) = v.rsplit_once('.')?;
    ((ext.eq_ignore_ascii_case("clb") || ext.eq_ignore_ascii_case("lbl")) && component(stem))
        .then(|| stem.to_ascii_uppercase())
}

struct Walker<'a, 'db> {
    db: &'a Transaction<'db>,
    identity: &'a LabelIdentity,
    files: BTreeMap<String, Vec<FileRef>>,
    indices: BTreeMap<String, usize>,
    active: BTreeSet<String>,
    graph: LabelGraph,
}
impl Walker<'_, '_> {
    fn problem(&mut self, path: &str, kind: &str, detail: impl Into<String>) {
        self.graph.problems.push(LabelGraphProblem {
            path: path.into(),
            kind: kind.into(),
            detail: detail.into(),
        });
    }
    fn candidates(&mut self, stem: &str, parent: &str, depth: usize) -> Result<Vec<usize>> {
        let Some(files) = self.files.get(&stem.to_ascii_uppercase()).cloned() else {
            self.problem(parent, "target_missing", stem);
            return Ok(vec![]);
        };
        let mut found = vec![];
        for file in files {
            if let Some(n) = self.visit(file, depth)?
                && !found.contains(&n)
            {
                found.push(n);
            }
        }
        Ok(found)
    }
    fn visit(&mut self, file: FileRef, depth: usize) -> Result<Option<usize>> {
        let path = file.path.clone();
        let key = path.to_ascii_uppercase();
        if self.active.contains(&key) {
            self.problem(&path, "redirect_cycle", "candidate is an ancestor");
            return Ok(self.indices.get(&key).copied());
        }
        if let Some(n) = self.indices.get(&key) {
            return Ok(Some(*n));
        }
        if depth >= 32 || self.graph.nodes.len() >= 256 {
            self.problem(&path, "exploration_limit", "depth 32 / nodes 256");
            return Ok(None);
        }
        let n = self.graph.nodes.len();
        self.indices.insert(key.clone(), n);
        self.active.insert(key.clone());
        self.graph.nodes.push(LabelGraphNode {
            file,
            redirects: None,
            platforms: None,
            target_candidates: vec![],
        });
        let report = labels::redirects(self.db, &self.graph.source, &path, self.identity);
        match report {
            Err(Error::Sqlite(e)) => return Err(Error::Sqlite(e)),
            Err(e) => self.problem(&path, "document_unavailable_or_unsupported", e.to_string()),
            Ok(report) => {
                if !report.unparsed_redirect_lines.is_empty() {
                    self.problem(
                        &path,
                        "unparsed_redirect_rows",
                        format!("lines {:?}", report.unparsed_redirect_lines),
                    );
                } else if report.rows.is_empty() {
                    match labels::load(self.db, &self.graph.source, &path) {
                        Err(Error::Sqlite(e)) => return Err(Error::Sqlite(e)),
                        Err(e) => self.problem(&path, "platform_parse_error", e.to_string()),
                        Ok(platforms) => {
                            self.graph.nodes[n].platforms = Some(platforms);
                            self.graph
                                .terminal_files
                                .push(self.graph.nodes[n].file.clone());
                        }
                    }
                } else {
                    match report.status {
                        LabelRedirectStatus::MissingIdentity => self.problem(
                            &path,
                            "missing_identity",
                            "an earlier redirect requires hardware/slave identity",
                        ),
                        LabelRedirectStatus::NoMatch => self.problem(
                            &path,
                            "no_matching_redirect",
                            "no full-part redirect matched",
                        ),
                        LabelRedirectStatus::Matched => {
                            let target = report.selected_target.as_deref().unwrap_or("");
                            if let Some(stem) = label_stem(target) {
                                // Both supported suffixes are candidates: native extension priority remains unverified.
                                self.graph.nodes[n].target_candidates =
                                    self.candidates(&stem, &path, depth + 1)?;
                            } else {
                                self.problem(&path, "unsupported_redirect_target", target);
                            }
                        }
                    }
                }
                self.graph.nodes[n].redirects = Some(report);
            }
        }
        self.active.remove(&key);
        Ok(Some(n))
    }
}

pub(crate) fn trace(
    db: &Transaction<'_>,
    source: &str,
    stem: &str,
    directories: &[String],
    identity: &LabelIdentity,
) -> Result<LabelGraph> {
    if source.is_empty()
        || !component(stem)
        || directories.is_empty()
        || !directories.iter().all(|v| directory(v))
    {
        return Err(Error::InvalidInput("supply source, a label stem without extension, and explicit relative parent directories".into()));
    }
    labels::validate_identity(identity)?;
    let dirs = directories
        .iter()
        .map(|v| v.to_ascii_uppercase())
        .collect::<BTreeSet<_>>();
    let mut files: BTreeMap<String, Vec<FileRef>> = BTreeMap::new();
    let mut stmt=db.prepare("SELECT DISTINCT relative_path,sha256 FROM files WHERE source_id=? ORDER BY relative_path,sha256")?;
    for row in stmt.query_map([source], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let (path, sha256) = row?;
        let Some((parent, name)) = path.rsplit_once('/') else {
            continue;
        };
        if !dirs.contains(&parent.to_ascii_uppercase()) {
            continue;
        }
        let Some(stem) = label_stem(name) else {
            continue;
        };
        files
            .entry(stem.clone())
            .or_default()
            .push(FileRef { stem, sha256, path });
    }
    let graph = LabelGraph {
        source: source.into(),
        initial_stem: stem.into(),
        directories: directories.to_vec(),
        status: LabelGraphStatus::NoRootCandidate,
        roots: vec![],
        nodes: vec![],
        terminal_files: vec![],
        problems: vec![],
        native_directory_priority_verified: false,
        initial_label_selection_verified: false,
        native_recursive_redirect_behavior_verified: false,
    };
    let mut walker = Walker {
        db,
        identity,
        files,
        indices: BTreeMap::new(),
        active: BTreeSet::new(),
        graph,
    };
    if !walker.files.contains_key(&stem.to_ascii_uppercase()) {
        return Ok(walker.graph);
    }
    walker.graph.roots = walker.candidates(stem, "", 0)?;
    let hashes = walker
        .graph
        .terminal_files
        .iter()
        .map(|f| &f.sha256)
        .collect::<BTreeSet<_>>();
    walker.graph.status = if !walker.graph.problems.is_empty() || hashes.is_empty() {
        LabelGraphStatus::Incomplete
    } else if hashes.len() == 1 {
        LabelGraphStatus::SameTerminalContent
    } else {
        LabelGraphStatus::DifferentTerminalContents
    };
    Ok(walker.graph)
}
