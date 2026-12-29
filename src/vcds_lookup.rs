use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

fn fields(row: &Value) -> impl Iterator<Item = &Value> {
    row["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["error"].is_null())
}

fn identity<'a>(row: &'a Value, request: &str) -> Option<&'a str> {
    let mut values = fields(row)
        .filter(|f| f["request"] == request)
        .filter_map(|f| f["text"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control));
    let first = values.next()?;
    values.all(|s| s == first).then_some(first)
}

fn compact(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, ' ' | '-'))
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn part_number(s: &str) -> Option<String> {
    let part = compact(s);
    ((9..=12).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then_some(part)
}

fn pattern_matches(raw: &str, part: &str) -> bool {
    let pattern = compact(raw);
    if pattern.len() > 12
        || !pattern
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'?' | b'*'))
        || pattern.bytes().filter(u8::is_ascii_alphanumeric).count() < 3
    {
        return false;
    }
    // VAG reserves three suffix positions. A '?' also matches an unused position.
    let part = format!("{part:<12}");
    let mut matches = [false; 13];
    matches[0] = true;
    for symbol in pattern.bytes() {
        let prev = matches;
        matches[0] = symbol == b'*' && prev[0];
        for (i, ch) in part.bytes().enumerate() {
            matches[i + 1] = if symbol == b'*' {
                prev[i + 1] || matches[i]
            } else {
                prev[i] && (symbol == b'?' || symbol == ch)
            };
        }
    }
    (part.trim_end().len()..=12).any(|i| matches[i])
}

fn append_records(db: &Connection, file_id: i64, lines: &mut Vec<String>) -> Result<()> {
    let mut stmt = db.prepare(
        "SELECT kind,record_key,coalesce(field,''),title,description,line
         FROM labels WHERE file_id=? ORDER BY line",
    )?;
    let mut rows = stmt.query([file_id])?;
    while let Some(row) = rows.next()? {
        let kind = match row.get::<_, String>(0)?.as_str() {
            "measurement" => "Измерения",
            "coding" => "Кодировка",
            "long_coding" => "Длинная кодировка (байт, бит)",
            "adaptation" => "Адаптация",
            "basic_setting" => "Базовые установки",
            _ => continue,
        };
        let key: String = row.get(1)?;
        let field: String = row.get(2)?;
        let caption = [row.get::<_, String>(3)?, row.get(4)?]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" — ");
        let line: i64 = row.get(5)?;
        lines.push(format!("  {kind} {key} {field} — {caption} (стр. {line})"));
    }
    Ok(())
}

fn append_catalog(
    db: &Connection,
    row: &Value,
    part: Option<&str>,
    lines: &mut Vec<String>,
) -> Result<()> {
    let asam = identity(row, "22F19E").map(str::to_ascii_uppercase);
    let mut files = BTreeMap::new();
    let mut hits: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut stmt = db.prepare("SELECT id,path,extension FROM files WHERE extension IN ('.lbl','.clb','.rod') ORDER BY path")?;
    let mut rows = stmt.query([])?;
    while let Some(item) = rows.next()? {
        let id: i64 = item.get(0)?;
        let path: String = item.get(1)?;
        let ext: String = item.get(2)?;
        let Some(stem) = Path::new(&path).file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let stem = stem.to_ascii_uppercase();
        let reason = if ext == ".rod" {
            asam.as_deref()
                .filter(|a| {
                    stem == **a
                        || stem
                            .strip_prefix(*a)
                            .is_some_and(|tail| tail.starts_with('_'))
                })
                .map(|_| "кандидат по имени ASAM")
        } else if let Some(part) = part {
            let name = compact(&stem);
            if name == part {
                Some("имя совпало с полным номером детали")
            } else if part.len() > 9 && name == part[..9] {
                Some("кандидат по семейству без суффикса")
            } else {
                None
            }
        } else {
            None
        };
        let key = path.to_ascii_lowercase();
        if let Some(reason) = reason {
            hits.entry(key.clone())
                .or_default()
                .insert(reason.to_owned());
        }
        files.insert(key, (id, path, ext));
    }
    if let Some(part) = part {
        let mut stmt = db.prepare(
            "SELECT f.path,r.line,r.target,r.pattern FROM redirects r JOIN files f ON f.id=r.file_id
             WHERE r.extra_arguments='[]' ORDER BY f.path,r.line",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(record) = rows.next()? {
            let pattern: String = record.get(3)?;
            if !pattern_matches(&pattern, part) {
                continue;
            }
            let source: String = record.get(0)?;
            let target: String = record.get(2)?;
            let line: i64 = record.get(1)?;
            let Some((dir, source_name)) = source.rsplit_once('/') else {
                continue;
            };
            let stem = source_name.split('.').next().unwrap_or("");
            if let Some((chassis, address)) = stem.split_once('-')
                && chassis.len() == 2
                && address.len() == 2
                && (row["address"]
                    .as_str()
                    .is_some_and(|a| !a.eq_ignore_ascii_case(address))
                    || row["chassis"]
                        .as_str()
                        .is_some_and(|c| !c.eq_ignore_ascii_case(chassis)))
            {
                continue;
            }
            if target.contains(['/', '\\']) {
                continue;
            }
            let local = format!("{dir}/{target}").to_ascii_lowercase();
            let root = format!("Labels/{target}").to_ascii_lowercase();
            let key = if files.contains_key(&local) {
                local
            } else {
                root
            };
            let reason = format!("кандидат REDIRECT {source}:{line} ({pattern})");
            if files.contains_key(&key) {
                hits.entry(key).or_default().insert(reason);
            } else {
                lines.push(format!("{reason} → {target} (цель отсутствует в индексе)"));
            }
        }
    }
    if hits.is_empty() {
        lines.push("В индексе не найден файл описания для этих идентификаторов.".into());
    }
    for (key, reasons) in hits {
        let (id, path, ext) = &files[&key];
        let reasons = reasons.into_iter().collect::<Vec<_>>().join(", ");
        if ext == ".lbl" {
            lines.push(format!("{path} — {reasons}"));
            append_records(db, *id, lines)?;
        } else {
            lines.push(format!("{path} — {reasons}. Доступно только имя файла."));
        }
    }
    Ok(())
}

fn append_responses(row: &Value, confirmed_session: bool, lines: &mut Vec<String>) {
    if !confirmed_session {
        lines.push("Чтение с автомобиля этой сессией не подтверждено.".into());
        return;
    }
    let mut responses = Vec::new();
    if matches!(
        row["status"].as_str(),
        Some("dtc_read" | "partial" | "exchange_error")
    ) {
        let kwp = row["route"]["protocol"] == "kwp2000-tp20";
        let climate = row["address"] == "08"
            && identity(row, "22F187") == Some("7P6907040BN")
            && identity(row, "22F189") == Some("1305")
            && identity(row, "22F19E") == Some("EV_AirCondiFront")
            && identity(row, "22F1A2") == Some("004001");
        for field in fields(row) {
            let (Some(req), Some(raw)) = (field["request"].as_str(), field["data_hex"].as_str())
            else {
                continue;
            };
            if raw.is_empty()
                || !raw.len().is_multiple_of(2)
                || !raw.bytes().all(|b| b.is_ascii_hexdigit())
            {
                continue;
            }
            if req == "220600" {
                let known = row["address"] == "52"
                    && identity(row, "22F187") == Some("4H0959792F")
                    && identity(row, "22F189") == Some("0166")
                    && raw.len() == 24;
                let label = if known {
                    "Текущая кодировка"
                } else {
                    "Ответ DID 0600 (назначение кодировки не проверено)"
                };
                responses.push(format!("{label} [{req}] = {raw}"));
            } else if kwp
                && req.len() == 4
                && let Some(s) = req.strip_prefix("21")
                && let Ok(group) = u8::from_str_radix(s, 16)
            {
                responses.push(format!("Измерения KWP, группа {group:03} [{req}] = {raw}"));
            } else if climate && matches!(req, "222754" | "222755") && raw.len() == 2 {
                let transition = if req == "222754" {
                    "3 → 2"
                } else {
                    "2 → 1"
                };
                responses.push(format!(
                    "Адаптация подогрева сидений {transition} [{req}] = {} мин ({raw})",
                    u8::from_str_radix(raw, 16).unwrap()
                ));
            } else if req.len() == 6
                && req.starts_with("22")
                && !req.starts_with("22F1")
                && req[2..].bytes().all(|b| b.is_ascii_hexdigit())
            {
                responses.push(format!("Ответ DID {} [{req}] = {raw}", &req[2..]));
            }
        }
    }
    if responses.is_empty() {
        lines.push("В сохранённой строке нет положительных ответов чтения каналов.".into());
    } else {
        lines.push("Положительные ответы из сохранённого скана".into());
        lines.extend(responses);
    }
}

pub(crate) fn describe(db: &Path, row: &Value, confirmed_session: bool) -> Result<Vec<String>> {
    let db = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let id: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    ensure!(id == 0x56434C49, "Файл не является индексом ресурсов VCDS");
    let (version, installer): (i64, String) =
        db.query_row("SELECT schema_version, installer FROM source", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    ensure!(
        version == 1,
        "Неизвестная версия индекса ресурсов VCDS: {version}"
    );
    let part = identity(row, "22F187").and_then(part_number);
    let software_part = identity(row, "22F188")
        .and_then(part_number)
        .filter(|n| Some(n) != part.as_ref());
    let mut lines = vec![
        format!("Издание справочника — {installer}"),
        format!("Номер детали — {}", part.as_deref().unwrap_or("не указан")),
        format!(
            "Версия ПО {} — {}",
            if confirmed_session {
                "из скана"
            } else {
                "для поиска"
            },
            identity(row, "22F189").unwrap_or("не указана")
        ),
    ];
    if let Some(number) = &software_part {
        lines.push(format!("Номер ПО из 22F188 — {number}"));
    }
    append_responses(row, confirmed_session, &mut lines);
    lines.push("Справочник VCDS. Совпадение ресурса не подтверждает применимость к версии ПО или доступность функций.".into());
    append_catalog(
        &db,
        row,
        part.as_deref().or(software_part.as_deref()),
        &mut lines,
    )?;
    if let (Some(_), Some(number)) = (&part, &software_part) {
        lines.push(format!(
            "Дополнительный поиск по номеру ПО {number} (22F188)"
        ));
        append_catalog(&db, row, Some(number), &mut lines)?;
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compares_entire_part_and_pads_short_suffixes() {
        assert_eq!(
            part_number(" 7p0-963-272 c ").as_deref(),
            Some("7P0963272C")
        );
        assert!(pattern_matches("7P0-963-272-???", "7P0963272C"));
        assert!(pattern_matches("7P0-963-272-*", "7P0963272CB"));
        assert!(!pattern_matches("7P0-963-272-C", "7P0963272CB"));
        assert!(!pattern_matches("7P0-963-273-???", "7P0963272C"));
        assert!(!pattern_matches("*", "7P0963272C"));
        assert!(part_number("7P0-963-272-*").is_none());
    }

    #[test]
    fn keeps_only_positive_saved_values_and_known_semantics() {
        let row = json!({"status":"exchange_error","route":{"protocol":"kwp2000-tp20"},
            "fields":[{"request":"210A","data_hex":"0203"},{"request":"210B","data_hex":"0"},
                {"request":"220600","data_hex":"ABCD"},{"request":"2122","error":"timeout","data_hex":"FF"},
                {"request":"222754","data_hex":"01"}],"failures":[{"request":"2111","error":"NRC"}]});
        let mut lines = vec![];
        append_responses(&row, true, &mut lines);
        let text = lines.join("\n");
        assert!(text.contains("группа 010 [210A] = 0203"));
        assert!(text.contains("Ответ DID 0600"));
        assert!(!text.contains("Текущая кодировка") && !text.contains("Адаптация"));
        assert!(!text.contains("210B") && !text.contains("2122") && !text.contains("2111"));
        lines.clear();
        append_responses(&row, false, &mut lines);
        assert!(!lines.join("\n").contains("0203"));
    }

    #[test]
    fn keeps_family_and_redirect_candidates_distinct_from_exact_names() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE files(id INTEGER,path TEXT,extension TEXT);
            CREATE TABLE redirects(file_id INTEGER,line INTEGER,target TEXT,pattern TEXT,extra_arguments TEXT);
            CREATE TABLE labels(file_id INTEGER,line INTEGER,kind TEXT,record_key TEXT,field TEXT,title TEXT,description TEXT);
            INSERT INTO files VALUES (1,'Labels/7P-18.lbl','.lbl'),(2,'Labels/7P0-963-272-C.lbl','.lbl'),
            (3,'Labels/RUS/7P0-963-272-C.clb','.clb'),(4,'Labels/7P0-963-272.clb','.clb'),
            (5,'Labels/target.clb','.clb'),(6,'Labels/wrong.clb','.clb'),(7,'Labels/7P-17.lbl','.lbl'),
            (8,'UDS_EV/EV_Example_VW52.rod','.rod'),(9,'UDS_EV/EV_ExamplePlus.rod','.rod');
            INSERT INTO labels VALUES(2,7,'measurement','001','1','Температура','');
            INSERT INTO redirects VALUES (1,1,'target.clb','7P0-963-272-???','[]'),
            (1,2,'wrong.clb','7P0-963-272-???','[\"HW\"]'),(7,3,'wrong.clb','7P0-963-272-???','[]');").unwrap();
        let row = json!({"address":"18","fields":[{"request":"22F19E","text":"EV_Example"}]});
        let mut lines = vec![];
        append_catalog(&db, &row, Some("7P0963272C"), &mut lines).unwrap();
        let text = lines.join("\n");
        assert!(text.contains("Измерения 001 1 — Температура"));
        assert!(text.contains("Labels/RUS/7P0-963-272-C.clb — имя совпало"));
        assert!(text.contains("Labels/7P0-963-272.clb — кандидат по семейству"));
        assert!(text.contains("Labels/target.clb — кандидат REDIRECT"));
        assert!(text.contains("EV_Example_VW52.rod") && !text.contains("EV_ExamplePlus"));
        assert!(!text.contains("wrong.clb"));
    }
}
