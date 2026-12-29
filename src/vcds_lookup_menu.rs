use crate::touareg_menu::{input, menu_heading};
use anyhow::Result;
use serde_json::{Value, json};
use std::path::PathBuf;

pub(crate) fn manual() -> Result<()> {
    menu_heading("Справочник блоков VAG");
    let Some(part) = input("Номер детали ПО блока (Enter — назад): ")?
    else {
        return Ok(());
    };
    let part = part.trim().to_ascii_uppercase().replace([' ', '-'], "");
    if part.is_empty() {
        return Ok(());
    }
    if !part.bytes().all(|b| b.is_ascii_alphanumeric()) {
        println!("Введите номер детали латинскими буквами и цифрами.");
        return Ok(());
    }
    let Some(sw) = input("Версия ПО (Enter — неизвестна): ")? else {
        return Ok(());
    };
    let row = json!({"fields":[{"request":"22F187","text":part},{"request":"22F189","text":sw}]});
    println!("Ручной поиск. Данные введены пользователем.");
    show(&row, false)
}

pub(crate) fn show(row: &Value, confirmed_session: bool) -> Result<()> {
    menu_heading("Справочник VCDS");
    let mut path = match std::env::var_os("VCDS_RESOURCE_INDEX") {
        Some(path) => PathBuf::from(path),
        None => std::env::current_exe()?.with_file_name("resource-index.sqlite"),
    };
    loop {
        println!("Индекс: {}", path.display());
        match crate::vcds_lookup::describe(&path, row, confirmed_session) {
            Ok(lines) => {
                for (index, page) in lines.chunks(32).enumerate() {
                    if index != 0 {
                        match input("Enter — ещё, 0 — закончить просмотр: ")?
                        {
                            Some(s) if s != "0" => {}
                            _ => break,
                        }
                    }
                    for line in page {
                        println!("{line}");
                    }
                }
            }
            Err(error) => println!("Не удалось открыть справочник. {error:#}"),
        }
        let Some(other) = input("Enter — назад, либо путь к другому индексу SQLite: ")?
        else {
            return Ok(());
        };
        if other.is_empty() {
            return Ok(());
        }
        path = PathBuf::from(other);
    }
}
