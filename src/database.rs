//! Optional read-only catalog enrichment. Database failures never replace raw results.
use crate::cli::DatabaseOptions;
use anyhow::Result;
use std::collections::BTreeMap;
use vcds_catalog::{Catalog, DtcStatus, Request};
use vcds_cli::uds::{MessageLink, NegativeResponse, UdsClient};

pub struct Database {
    pub catalog: Catalog,
    source: String,
    chassis: Option<String>,
}
impl Database {
    pub fn open(options: &DatabaseOptions) -> Option<Self> {
        if options.no_database {
            return None;
        }
        let default = std::path::Path::new("target/vcds-database/catalog.sqlite");
        let path = options.database.as_deref().unwrap_or(default);
        if options.database.is_none() && !path.exists() {
            return None;
        }
        let result = (|| -> Result<Self> {
            let catalog = Catalog::open(path)?;
            let sources = catalog.sources()?;
            let source = if let Some(source) = &options.database_source {
                anyhow::ensure!(sources.contains(source), "неизвестная редакция {source}");
                source.clone()
            } else {
                anyhow::ensure!(
                    sources.len() == 1,
                    "в базе несколько редакций или нет данных; укажите --database-source"
                );
                sources[0].clone()
            };
            Ok(Self {
                catalog,
                source,
                chassis: options.database_chassis.clone(),
            })
        })();
        match result {
            Ok(db) => Some(db),
            Err(error) => {
                unavailable(&error);
                None
            }
        }
    }
    pub fn request(&self, asam: &str, version: &str) -> Request {
        Request {
            source: self.source.clone(),
            asam: asam.into(),
            version: version.into(),
            chassis: self.chassis.clone(),
            platform: None,
            fallback_platform: None,
        }
    }
    pub fn dtcs(&mut self, request: &Request, codes: &[u32]) -> BTreeMap<u32, String> {
        let mut labels = BTreeMap::new();
        match self.catalog.query(request, codes) {
            Ok(report) if report.resolution.dependency_problems.is_empty() => {
                for dtc in report.dtc {
                    if dtc.status != DtcStatus::SameEditionReferenceVerifiedVersionUnresolved
                        || !dtc.problems.is_empty()
                    {
                        continue;
                    }
                    let definitions: std::collections::BTreeSet<_> = dtc
                        .matches
                        .iter()
                        .map(|entry| (&entry.display_code, &entry.oem_text))
                        .collect();
                    if definitions.len() != 1 {
                        continue;
                    }
                    if let Some(entry) = dtc.matches.first()
                        && let Some(text) = entry.oem_text.as_ref().filter(|s| !s.trim().is_empty())
                    {
                        let code = entry.display_code.as_deref().unwrap_or("");
                        labels.insert(
                            dtc.raw_dtc,
                            format!(
                                "{code} {text} [каталог: {}; вариант ECU не подтверждён]",
                                request.source
                            ),
                        );
                    }
                }
            }
            Ok(_) => {}
            Err(error) => unavailable(&error),
        }
        labels
    }
}
pub fn unavailable(error: &impl std::fmt::Display) {
    eprintln!("База описаний недоступна: {error}; используются исходные коды.");
}

/// Negative ECU responses mean no catalog identity; transport failures still stop I/O.
pub fn identity<L: MessageLink>(client: &mut UdsClient<L>) -> Result<Option<(String, String)>> {
    let mut values = Vec::new();
    for did in [0xf19e, 0xf1a2] {
        match client.read_did(did) {
            Ok(bytes) => match vcds_cli::gateway::identification_text(&bytes) {
                Some(value) => values.push(value.to_owned()),
                None => return Ok(None),
            },
            Err(error) if error.downcast_ref::<NegativeResponse>().is_some() => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    Ok(Some((values.remove(0), values.remove(0))))
}

pub fn describe<L: MessageLink>(
    client: &mut UdsClient<L>,
    options: &DatabaseOptions,
    codes: &[u32],
) -> Result<BTreeMap<u32, String>> {
    let Some(mut db) = Database::open(options) else {
        return Ok(BTreeMap::new());
    };
    if codes.is_empty() {
        return Ok(BTreeMap::new());
    }
    let Some((asam, version)) = identity(client)? else {
        return Ok(BTreeMap::new());
    };
    let request = db.request(&asam, &version);
    Ok(db.dtcs(&request, codes))
}
