//! Candidate names only: no OEM measurement formulas have been verified.
use super::*;

#[derive(Debug, Serialize)]
pub struct MeasurementCandidate {
    pub did: u16,
    pub label: Option<String>,
    pub entry_id: String,
    pub local_file: FileRef,
    pub local_line: usize,
    pub rm_sha256: String,
    pub rm_line: usize,
    pub dictionary_sha256: Option<String>,
}
#[derive(Debug, Serialize)]
pub struct MeasurementReport {
    pub resolution: Resolution,
    pub entries: Vec<MeasurementCandidate>,
    pub problems: Vec<String>,
}

// Never join a global dictionary from another edition or pick conflicting content.
fn section(
    db: &Transaction<'_>,
    source: &str,
    stem: &str,
    tag: &str,
) -> Result<Option<(String, Vec<u8>)>> {
    let mut stmt = db.prepare("SELECT DISTINCT d.source_sha256,d.decoded_rows FROM decoded_rod_sections d JOIN files f ON f.sha256=d.source_sha256 WHERE f.source_id=? AND upper(d.stem)=? AND d.tag=?")?;
    let rows = stmt
        .query_map(params![source, stem, tag], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<Vec<(String, Vec<u8>)>, _>>()?;
    Ok(if rows.len() == 1 {
        rows.into_iter().next()
    } else {
        None
    })
}

impl Catalog {
    pub fn sources(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .connection
            .prepare("SELECT DISTINCT source_id FROM files ORDER BY source_id")?;
        Ok(stmt
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?)
    }

    /// Resolve MWB -> same-edition RM -> Russian dictionary, retaining raw DID identity.
    /// A returned name is a catalog candidate, not verified ECU applicability or a decoder.
    pub fn measurements(&mut self, request: &Request) -> Result<MeasurementReport> {
        validate_request(request)?;
        let tx = self.connection.transaction()?;
        let resolution = resolve(&tx, request)?;
        let mut report = MeasurementReport {
            resolution,
            entries: vec![],
            problems: vec![],
        };
        if report.resolution.selected.is_none() || !report.resolution.dependency_problems.is_empty()
        {
            return Ok(report);
        }
        let Some((rm_hash, rm)) = section(&tx, &request.source, "RM", "MWB")? else {
            report
                .problems
                .push("same-source RM missing or ambiguous".into());
            return Ok(report);
        };
        let rm: Vec<_> = text(&rm)?.lines().collect();
        let dictionary = section(&tx, &request.source, "TTTEXT-RUS", "TXT")?;
        let mut labels: BTreeMap<u32, Option<String>> = BTreeMap::new();
        if let Some((_, bytes)) = &dictionary {
            let (decoded, _, errors) = encoding_rs::WINDOWS_1251.decode(bytes);
            if !errors {
                for row in decoded.lines() {
                    let Some((key, rest)) = row.split_once(',') else {
                        continue;
                    };
                    let Ok(key) = key.parse::<u32>() else {
                        continue;
                    };
                    // The final two columns are metadata, not part of the caption.
                    let Some((caption, _)) =
                        rest.rsplit_once(',').and_then(|(s, _)| s.rsplit_once(','))
                    else {
                        continue;
                    };
                    let label = (!caption.is_empty()).then(|| caption.to_owned());
                    labels
                        .entry(key)
                        .and_modify(|old| {
                            if *old != label {
                                *old = None;
                            }
                        })
                        .or_insert(label);
                }
            }
        }
        for node in &report.resolution.dependency_graph {
            let mut stmt = tx.prepare("SELECT decoded_rows FROM decoded_rod_sections WHERE source_sha256=? AND upper(stem)=? AND tag='MWB'")?;
            for blob in stmt.query_map(params![node.file.sha256, node.file.stem], |r| {
                r.get::<_, Vec<u8>>(0)
            })? {
                let blob = blob?;
                for (line, local) in text(&blob)?.lines().enumerate() {
                    let fields: Vec<_> = local.split(',').collect();
                    let index = fields.first().and_then(|s| s.parse::<usize>().ok());
                    if matches!(index, Some(999997..=999999)) {
                        continue;
                    }
                    let global = index.and_then(|i| i.checked_sub(1)).and_then(|i| rm.get(i));
                    let parsed = global.and_then(|s| {
                        let mut f = s.split(',');
                        Some((
                            f.next()?.parse::<u32>().ok()?,
                            f.next()?.parse::<u16>().ok()?,
                        ))
                    });
                    let Some((key, did)) = parsed else {
                        report.problems.push(format!(
                            "{}:{} invalid RM reference",
                            node.file.stem,
                            line + 1
                        ));
                        continue;
                    };
                    if fields.get(1).copied() != Some(format!("{:02X}", check_byte(key)).as_str()) {
                        report.problems.push(format!(
                            "{}:{} RM checksum mismatch",
                            node.file.stem,
                            line + 1
                        ));
                        continue;
                    }
                    report.entries.push(MeasurementCandidate {
                        did,
                        label: labels.get(&key).cloned().flatten(),
                        entry_id: format!(
                            "{}:{}:MWB:{}",
                            request.source,
                            node.file.sha256,
                            line + 1
                        ),
                        local_file: node.file.clone(),
                        local_line: line + 1,
                        rm_sha256: rm_hash.clone(),
                        rm_line: index.unwrap(),
                        dictionary_sha256: dictionary.as_ref().map(|(hash, _)| hash.clone()),
                    });
                }
            }
        }
        tx.commit()?;
        Ok(report)
    }
}
