use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::io::{self, Write};
use std::path::PathBuf;

fn load(bytes: &[u8], journal: bool) -> Result<Value> {
    if !journal {
        return serde_json::from_slice(bytes).context("Не удалось прочитать отчёт JSON");
    }
    let mut modules = Vec::new();
    let mut incomplete = false;
    for (index, line) in bytes.split_inclusive(|b| *b == b'\n').enumerate() {
        match serde_json::from_slice::<Value>(line) {
            Ok(row) => modules.push(row),
            Err(error) if error.is_eof() && !line.ends_with(b"\n") => {
                incomplete = true;
                break;
            }
            Err(error) => return Err(error).with_context(|| format!("Строка {}", index + 1)),
        }
    }
    ensure!(!modules.is_empty(), "В журнале нет сохранённых блоков");
    Ok(json!({"mode":"Промежуточный журнал", "modules":modules, "incomplete_last_row":incomplete}))
}

fn describe(report: &Value, out: &mut impl Write) -> Result<()> {
    let rows = report["modules"]
        .as_array()
        .context("Нет списка блоков Auto-Scan")?;
    writeln!(
        out,
        "Режим: {}. Блоков в отчёте: {}.",
        report["mode"].as_str().unwrap_or("?"),
        rows.len()
    )?;
    if let Some(reason) = report["scan_error"].as_str() {
        writeln!(out, "Причина остановки: {}", reason.escape_default())?;
    }
    if report["scan_interrupted"] == true {
        writeln!(out, "Опрос остановлен пользователем.")?;
    }
    if report["incomplete_last_row"] == true {
        writeln!(out, "Последняя запись оборвалась.")?;
    }
    for row in rows {
        let address = row["address"].as_str().context("Нет адреса блока")?;
        ensure!(
            address.len() == 2 && address.bytes().all(|b| b.is_ascii_hexdigit()),
            "Некорректный адрес блока"
        );
        let status = row["status"].as_str().context("Нет статуса блока")?;
        writeln!(out, "{address} — {}", status.escape_default())?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let Some(path) = args.next() else {
        anyhow::bail!("Использование: touareg-report <отчёт.json или журнал.jsonl>");
    };
    ensure!(args.next().is_none(), "Укажите один файл");
    let path = PathBuf::from(path);
    let bytes = std::fs::read(&path).with_context(|| format!("Чтение {}", path.display()))?;
    let journal = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"));
    describe(&load(&bytes, journal)?, &mut io::stdout().lock())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incomplete_journal_preserves_previous_row() {
        let report = load(
            b"{\"address\":\"01\",\"status\":\"ok\"}\n{\"address\":",
            true,
        )
        .unwrap();
        assert_eq!(report["modules"].as_array().unwrap().len(), 1);
        assert_eq!(report["incomplete_last_row"], true);
        let mut output = Vec::new();
        describe(&report, &mut output).unwrap();
        assert!(String::from_utf8(output).unwrap().contains("01 — ok"));
    }

    #[test]
    fn rejects_measurement_stream_and_bad_json() {
        assert!(load(b"{broken}\n", true).is_err());
        let track = load(b"{\"parameter\":\"rpm\"}\n", true).unwrap();
        assert!(describe(&track, &mut Vec::new()).is_err());
    }
}
