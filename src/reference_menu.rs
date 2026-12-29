use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, IsTerminal};
use std::path::Path;

#[derive(Deserialize)]
struct Catalog {
    schema_version: u32,
    rules: Vec<Rule>,
}

#[derive(Deserialize)]
struct Rule {
    engine: String,
    platform: String,
    label: String,
    unit: String,
    kind: String,
    min: Option<f64>,
    max: Option<f64>,
    conditions: String,
    source: String,
    #[serde(default)]
    channels: Vec<String>,
}

fn catalog() -> Result<Vec<Rule>> {
    let catalog: Catalog =
        serde_json::from_str(include_str!("../data/diagnostic-references.json"))?;
    ensure!(
        catalog.schema_version == 1,
        "неизвестная версия справочника"
    );
    Ok(catalog
        .rules
        .into_iter()
        .filter(|r| r.platform == "7P")
        .collect())
}

fn verdict(rule: &Rule, value: f64, conditions_confirmed: bool, color: bool) -> &'static str {
    if !conditions_confirmed
        || !value.is_finite()
        || rule.kind == "observation"
        || (rule.min.is_none() && rule.max.is_none())
    {
        return "недостаточно данных для оценки";
    }
    if rule.min.is_some_and(|min| value < min) || rule.max.is_some_and(|max| value > max) {
        if color {
            "\x1b[31mвне допуска\x1b[0m"
        } else {
            "вне допуска"
        }
    } else {
        "в пределах допуска"
    }
}

pub fn menu() -> Result<()> {
    use crate::touareg_menu::{input, menu_heading};
    let rules = catalog()?;
    loop {
        menu_heading("Измерения и справочник Touareg 7P");
        match input(
            "1 — Открыть журнал JSONL по пути\n2 — Справочник и оценка ручного замера\n3 — Открыть запись измерений по VIN\n0 — Назад\nВыбор: ",
        )?
        .as_deref()
        {
            Some("1") => {
                if let Some(path) = input("Путь к журналу: ")? {
                    if let Err(error) = show_log(Path::new(path.trim_matches('"')), &rules) {
                        println!("Не удалось прочитать журнал. {error:#}");
                    }
                }
            }
            Some("3") => {
                match crate::touareg_menu::select_archived_report(true) {
                    Ok(Some(path)) => if let Err(error) = show_log(&path, &rules) { println!("Не удалось прочитать журнал. {error:#}"); },
                    Ok(None) => {},
                    Err(error) => println!("Не удалось выбрать журнал. {error:#}"),
                }
            }
            Some("2") => {
                let profiles: std::collections::BTreeSet<_> =
                    rules.iter().map(|r| r.engine.as_str()).collect();
                for (i, profile) in profiles.iter().enumerate() {
                    println!("{} — {profile}", i + 1);
                }
                let profile = input("Выберите код двигателя или систему, 0 — назад: ")?
                    .and_then(|s| s.parse::<usize>().ok())
                    .and_then(|i| i.checked_sub(1))
                    .and_then(|i| profiles.iter().nth(i).copied());
                let Some(profile) = profile else {
                    continue;
                };
                let rules: Vec<_> = rules.iter().filter(|r| r.engine == profile).collect();
                for (i, rule) in rules.iter().enumerate() {
                    println!("{} — {}", i + 1, rule.label);
                }
                let index = input("Номер проверки, 0 — назад: ")?
                    .and_then(|s| s.parse::<usize>().ok())
                    .and_then(|i| i.checked_sub(1));
                if let Some(rule) = index.and_then(|i| rules.get(i)) {
                    println!(
                        "{}\n{}\nИсточник — {}",
                        rule.label, rule.conditions, rule.source
                    );
                    if rule.min.is_some() || rule.max.is_some() {
                        println!(
                            "Пределы: {} {}",
                            [
                                rule.min.map(|v| format!("от {v}")),
                                rule.max.map(|v| format!("до {v}"))
                            ]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join(" "),
                            rule.unit
                        );
                        if input("Введите ДА, если профиль соответствует машине и условия замера соблюдены: ")?
                            .is_some_and(|s| s.to_lowercase() == "да")
                        {
                            let value = input(&format!("Измеренное значение ({}): ", rule.unit))?
                                .and_then(|s| s.replace(',', ".").parse::<f64>().ok());
                            if let Some(value) = value {
                                println!(
                                    "{}",
                                    verdict(
                                        rule,
                                        value,
                                        true,
                                        std::io::stdout().is_terminal()
                                            && std::env::var_os("NO_COLOR").is_none()
                                    )
                                );
                            } else {
                                println!("Нужно числовое значение.");
                            }
                        }
                    }
                }
            }
            Some("0") | None => return Ok(()),
            _ => {}
        }
    }
}

fn decoded_sample(row: &Value, channel: &str) -> Option<(f64, &'static str)> {
    if row["request"]["protocol"] != "uds" || row["request"]["did"] != channel {
        return None;
    }
    let raw = row["raw"]["response_hex"].as_str()?;
    let data = raw.strip_prefix(&format!("62{channel}"))?;
    decode_payload(channel, data)
}

pub(crate) fn decode_payload(channel: &str, data: &str) -> Option<(f64, &'static str)> {
    let (width, scale, offset, unit) = match channel {
        "F405" | "F40F" | "F446" | "F45C" => (2, 1.0, -40.0, "°C"),
        "F40C" => (4, 0.25, 0.0, "rpm"),
        "F442" => (4, 0.001, 0.0, "V"),
        "F423" => (4, 0.1, 0.0, "bar"),
        "F40B" | "F433" => (2, 1.0, 0.0, "kPa"),
        "F410" => (4, 0.01, 0.0, "g/s"),
        _ => return None,
    };
    if data.len() != width || !data.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some((
        f64::from(u16::from_str_radix(data, 16).ok()?) * scale + offset,
        unit,
    ))
}

#[derive(Default)]
struct ChannelSummary {
    records: usize,
    numeric: usize,
    bounds: Option<(f64, f64)>,
    unit: String,
    minimum_time: Option<String>,
    maximum_time: Option<String>,
}

pub(crate) fn show_saved_log(path: &Path) -> Result<()> {
    show_log(path, &catalog()?)
}

fn show_log(path: &Path, rules: &[Rule]) -> Result<()> {
    let records = BufReader::new(std::fs::File::open(path)?);
    let mut channels: BTreeMap<String, ChannelSummary> = BTreeMap::new();
    let mut confirmed_crca = true;
    for (index, line) in records.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let row: Value =
            serde_json::from_str(&line).with_context(|| format!("строка {}", index + 1))?;
        if row["type"] != "measurement" {
            continue;
        }
        let ecu = &row["ecu"];
        confirmed_crca &= row["origin"] == "vehicle"
            && ecu["id"] == "engine"
            && ecu["part_number"] == "7P0907401G"
            && ecu["software_version"] == "0002"
            && ecu["asam_id"] == "EV_ECM30TDI0117P0907401G"
            && ecu["asam_version"] == "001004";
        let name = row["parameter"]
            .as_str()
            .context("измерение без имени параметра")?;
        let entry = channels.entry(name.into()).or_default();
        entry.records += 1;
        let sample = if row["catalog"]["decoder_verified"] == true {
            row["value"]
                .as_f64()
                .zip(row["unit"].as_str())
                .filter(|(_, unit)| !unit.is_empty())
        } else {
            decoded_sample(&row, name)
        };
        if let Some((value, unit)) = sample {
            if entry.unit.is_empty() {
                entry.unit = unit.into();
            }
            ensure!(entry.unit == unit, "разные единицы для {name}");
            entry.numeric += 1;
            let timestamp = || row["timestamp"].as_str().map(str::to_owned);
            if entry.bounds.is_none_or(|(min, _)| value < min) {
                entry.minimum_time = timestamp();
            }
            if entry.bounds.is_none_or(|(_, max)| value > max) {
                entry.maximum_time = timestamp();
            }
            entry.bounds = Some(entry.bounds.map_or((value, value), |(min, max)| {
                (min.min(value), max.max(value))
            }));
        }
    }
    ensure!(!channels.is_empty(), "в журнале нет измерений");
    if confirmed_crca {
        println!("Профиль справочника: CRCA, ПО 0002.");
    } else {
        println!(
            "Профиль двигателя по журналу не подтверждён. Показаны измерения без условий CRCA."
        );
    }
    for (channel, summary) in channels {
        let ChannelSummary {
            records: count,
            numeric,
            bounds,
            unit,
            minimum_time,
            maximum_time,
        } = summary;
        if let Some((min, max)) = bounds {
            println!(
                "{channel}: {min:.2}…{max:.2} {unit}, числовых измерений {numeric} из {count}"
            );
            if let Some(time) = minimum_time {
                println!("  Первый минимум: {time}");
            }
            if let Some(time) = maximum_time {
                println!("  Первый максимум: {time}");
            }
        } else {
            println!("{channel}: записей {count}, нет подтверждённых числовых значений");
        }
        let did = match channel.as_str() {
            "rpm" => "F40C",
            "coolant-temp" => "F405",
            "intake-temp" => "F40F",
            "maf" => "F410",
            "voltage" => "F442",
            "rail-pressure" => "F423",
            _ => &channel,
        };
        if matches!(channel.as_str(), "F423" | "rail-pressure") {
            println!("  Измеренное давление топлива в рампе.");
        }
        for rule in rules
            .iter()
            .filter(|r| confirmed_crca && r.engine == "CRCA" && r.channels.iter().any(|c| c == did))
        {
            println!("  {} — {}", rule.label, rule.conditions);
        }
        println!("  Оценка по заводскому допуску: нет сопоставимого правила для этого журнала.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn threshold_requires_conditions_and_observations_are_not_colored() {
        let rules = catalog().unwrap();
        assert_eq!(rules.iter().filter(|r| r.engine == "CRCA").count(), 32);
        assert!(
            rules
                .iter()
                .any(|r| r.engine == "CJMA" && r.min == Some(0.8))
        );
        assert!(
            rules
                .iter()
                .filter(|r| r.engine == "0C8 (Audi Q7)")
                .all(|r| r.kind == "observation")
        );
        assert_eq!(
            verdict(&rules[0], 0.79, true, true),
            "\x1b[31mвне допуска\x1b[0m"
        );
        assert_eq!(verdict(&rules[0], 0.8, true, false), "в пределах допуска");
        assert_eq!(
            verdict(&rules[0], 0.79, false, true),
            "недостаточно данных для оценки"
        );
        assert_eq!(
            verdict(&rules[4], -5.0, true, true),
            "недостаточно данных для оценки"
        );
    }
}
