use crate::autoscan::is_touareg;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

static WAITING_FOR_LIVE_SCAN: AtomicBool = AtomicBool::new(false);

const ADAPTER: &str = "0403:fa24";

pub(crate) fn menu_heading(title: &str) {
    println!("\n{title}\nАвтор: Анвар · Телеграм: @melt28\n");
}

pub fn run() -> Result<()> {
    ctrlc::set_handler(|| {
        if !WAITING_FOR_LIVE_SCAN.load(Ordering::SeqCst) {
            std::process::exit(130);
        }
        eprintln!("Остановка после текущего блока…");
    })?;
    loop {
        menu_heading("Диагностика Touareg — архив исходников, только офлайн");
        let Some(choice) = choose(
            "1 — Показать ограничения подключения\n2 — Выход\n3 — Измерения и справочник\n4 — Открыть сохранённый Auto-Scan\n5 — Справочник блока VAG по номеру детали\nВыбор: ",
        )?
        else {
            break;
        };
        match choice.as_str() {
            "1" => println!(
                "В этой сборке нет соединения с машиной. Откройте сохранённый отчёт в пункте 4."
            ),
            "2" => break,
            "3" => crate::reference_menu::menu()?,
            "4" => {
                if let Err(error) = archived_menu() {
                    println!("Не удалось открыть отчёт. {error:#}");
                }
            }
            "5" => crate::vcds_lookup_menu::manual()?,
            _ => println!("Введите номер пункта от 1 до 5."),
        }
    }
    Ok(())
}

fn choose(prompt: &str) -> Result<Option<String>> {
    Ok(input(prompt)?.map(|s| s.to_ascii_uppercase()))
}

pub(crate) fn input(prompt: &str) -> Result<Option<String>> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut line = String::new();
    Ok((io::stdin().read_line(&mut line)? != 0).then(|| line.trim().to_owned()))
}

fn cli(args: &[&str]) -> Result<(bool, String, String)> {
    let output = Command::new(std::env::current_exe()?).args(args).output()?;
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

fn probe_adapter_version(
    mut run: impl FnMut(&[&str]) -> Result<(bool, String, String)>,
) -> Result<(bool, String, String)> {
    let version = ["adapter-version", "--device", ADAPTER];
    let first = run(&version)?;
    if first.0 || !first.2.contains("adapter rejected command: [ff, 20]") {
        return Ok(first);
    }
    println!("HEX-USB ответил FF 20. Возвращаем адаптер в KMode и проверяем версию.");
    let reset = run(&["query", "k-mode", "--device", ADAPTER])?;
    if !reset.0 {
        return Ok((
            false,
            String::new(),
            format!("HEX-USB: FF 20. Возврат в KMode не удался. {}", reset.2),
        ));
    }
    run(&version)
}

fn detect_hex_usb(
    mut list: impl FnMut() -> Result<(bool, String, String)>,
    wait: impl FnOnce(),
) -> Result<usize> {
    let mut count = || -> Result<usize> {
        let (ok, devices, err) = list()?;
        ensure!(ok, "Не удалось проверить список USB. {err}");
        Ok(devices
            .lines()
            .filter(|line| line.starts_with("[supported] 0403:fa24 "))
            .count())
    };
    let found = count()?;
    if found != 0 {
        return Ok(found);
    }
    println!("HEX-USB пока не появился в списке USB. Повторная проверка через 4 секунды.");
    wait();
    count()
}

// Reference implementation retained for study, disconnected from the public menu.
#[allow(dead_code)]
fn original_connected_menu() -> Result<()> {
    match detect_hex_usb(
        || cli(&["list"]),
        || std::thread::sleep(std::time::Duration::from_secs(4)),
    )? {
        0 => {
            println!("HEX-USB отсутствует в обоих списках USB.");
            return Ok(());
        }
        1 => println!("Mac видит HEX-USB."),
        _ => {
            println!("Найдено несколько HEX-USB. Оставьте подключённым один.");
            return Ok(());
        }
    }

    let (ok, _, err) = probe_adapter_version(cli)?;
    if !ok {
        if err.contains("failed to create IOKit PlugInInterface") && err.contains("0xe00002be") {
            println!(
                "Mac обнаружил HEX-USB, но процесс не смог открыть устройство через IOKit (0xe00002be). Если запускали из песочницы, проверьте доступ процесса к USB или откройте Запуск.command напрямую на Mac."
            );
        } else if err.contains("HC response timed out") {
            println!("Адаптер не отвечает на запрос версии.");
        } else {
            println!("Не удалось получить доступ к адаптеру или прочитать его версию.");
        }
        println!("{err}");
        return Ok(());
    }

    println!("Адаптер отвечает. Проверяем ответ машины…");
    let (ok, info, err) = cli(&["vehicle-info", "--device", ADAPTER])?;
    if !ok {
        println!(
            "{}\n{err}",
            if info.contains("OBD responder(s)") {
                "Машина ответила на OBD-опрос. Следующий диагностический запрос завершился ошибкой."
            } else {
                "Проверка машины прервалась из-за ошибки обмена."
            }
        );
        return Ok(());
    }
    if info.contains("Автомобиль не ответил на CAN-опрос") {
        println!("Машина не отвечает на OBD-опрос. Проверьте подключение к OBD и зажигание.");
        return Ok(());
    }

    let vin = match session_vin(&info) {
        Ok(vin) => vin,
        Err(reason) => {
            println!("{reason}");
            return Ok(());
        }
    };

    println!("Определён Touareg 7P, VIN {vin}. Читаем список шлюза…");
    let home = std::env::var_os("HOME").context("не найден домашний каталог")?;
    let session = create_report_dir(Path::new(&home), vin)?;
    println!("Отчёты этого сеанса: {}", session.display());
    let gateway = scan(&session.join("gateway.json"), Some("19"), true, false)?;
    let Some(slots) = gateway["gateway_inventory"]
        .as_array()
        .filter(|_| gateway["gateway_inventory_decoded"] == true)
    else {
        println!("Шлюз не предоставил распознаваемый список VW526. Меню блоков недоступно.");
        return Ok(());
    };
    println!("\nПервичная проверка конфигурации");
    let missing = configured_without_presence(slots);
    if missing.is_empty() {
        println!("Шлюз видит все блоки, отмеченные в его конфигурации.");
    } else {
        println!(
            "Настроены в шлюзе, но сейчас им не видны: {}.",
            missing.join(", ")
        );
    }
    let profile = scan(&session.join("profile.json"), None, false, false)?;
    let profile = profile["modules"]
        .as_array()
        .context("нет профиля Auto-Scan")?;
    let mut active = Vec::new();
    for slot in slots {
        let address = slot["address"].as_str().context("адрес в списке шлюза")?;
        let route = profile.iter().find(|row| row["address"] == address);
        let name = route.map_or("Блок без маршрута в программе", title);
        if slot["present"] != true {
            println!("{address} — {name} (настроен, шлюз не видит)");
        } else if route.is_some_and(|row| compatible(slot, row)) {
            active.push((address, name));
        } else if address == "04" {
            println!(
                "04 — датчик угла руля присутствует в списке шлюза. Отдельный адрес для прямого чтения в профиле отсутствует."
            );
        } else {
            println!("{address} — {name} (присутствует, опрос пока недоступен)");
        }
    }

    println!("Читаем состояния известных скрытых функций…");
    let sweep = match read_needle_sweep(active.iter().any(|(addr, _)| *addr == "17")) {
        Ok(state) => state,
        Err(error) => {
            println!("Не удалось прочитать тест стрелок. {error:#}");
            None
        }
    };
    let mirror = if active.iter().any(|(addr, _)| *addr == "52") {
        match scan(&session.join("mirror.json"), Some("52"), true, true) {
            Ok(report) => mirror_coding(&report),
            Err(error) => {
                println!("Блок 52: {error:#}");
                None
            }
        }
    } else {
        None
    };
    let (washer, home_lights) = if active.iter().any(|(addr, _)| *addr == "09") {
        match module_scan(&session.join("washer.json"), "09") {
            Ok(report) => {
                let rows = report["modules"].as_array();
                (
                    rows.and_then(|rows| rows.iter().find_map(washer_byte)),
                    rows.and_then(|rows| rows.iter().find_map(home_lighting)),
                )
            }
            Err(error) => {
                println!("Блок 09: {error:#}");
                (None, None)
            }
        }
    } else {
        (None, None)
    };
    if let Err(error) = record_snapshot(
        vin,
        slots,
        sweep,
        mirror.as_deref(),
        washer.map(|byte| byte & 1 != 0),
    ) {
        println!("Не удалось сохранить или сравнить снимок. {error:#}");
    }

    let steering_column = active.iter().any(|(addr, _)| *addr == "16");
    let steering_afs = active.iter().any(|(addr, _)| *addr == "55");
    let steering_available = slots
        .iter()
        .any(|slot| slot["address"] == "04" && slot["present"] == true)
        && !active.iter().any(|(addr, _)| *addr == "04")
        && (steering_column || steering_afs);
    let mut index = 0;
    let mut remaining: Vec<String> = Vec::new();
    loop {
        menu_heading("Установленные блоки с доступным маршрутом");
        if !active.is_empty() {
            println!("A — Подробный Auto-Scan всех доступных блоков");
        }
        if !remaining.is_empty() {
            println!("R — Продолжить прерванный опрос: {}", remaining.join(", "));
        }
        println!("F — Скрытые функции");
        if steering_available {
            let sources = match (steering_column, steering_afs) {
                (true, true) => "16 и 55",
                (true, false) => "16",
                _ => "55",
            };
            println!("04 — Угол руля по данным блоков: {sources}");
        }
        for (address, name) in &active {
            println!("{address} — {name}");
        }
        let Some(address) = choose("Введите адрес блока, A, F или 0 для возврата: ")?
        else {
            break;
        };
        if address == "0" {
            break;
        }
        if (address == "A" && !active.is_empty()) || (address == "R" && !remaining.is_empty()) {
            index += 1;
            let retry = address == "R";
            if retry {
                let (ok, _, err) = probe_adapter_version(cli)?;
                if !ok {
                    println!("Проверка адаптера: {err}");
                    continue;
                }
                let (ok, info, err) = cli(&["vehicle-info", "--device", ADAPTER])?;
                if !ok || session_vin(&info) != Ok(vin) {
                    println!("Не удалось подтвердить прежний VIN. {err}");
                    continue;
                }
            }
            let addresses = if retry {
                remaining.join(",")
            } else {
                active
                    .iter()
                    .map(|(addr, _)| *addr)
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let path = session.join(format!("auto-scan-{index}.json"));
            println!("Опрашиваем блоки {addresses}.");
            let outcome = scan(&path, Some(&addresses), true, true).or_else(|error| {
                let report = std::fs::read(&path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                    .filter(|r| {
                        r["mode"] == "live"
                            && (r["scan_interrupted"] == true || r["scan_error"].is_string())
                    });
                match report {
                    Some(report) => {
                        println!("Опрос прерван. {error:#}");
                        Ok(report)
                    }
                    None => Err(error),
                }
            });
            match outcome {
                Ok(report) => {
                    remaining = unfinished_addresses(&report);
                    if let Err(error) = record_coding_scan(vin, &report) {
                        println!("История кодировок: {error:#}");
                    }
                    for row in report["modules"].as_array().into_iter().flatten() {
                        println!(
                            "{} — {}: {}",
                            row["address"].as_str().unwrap_or("?"),
                            title(row),
                            row["status"].as_str().unwrap_or("?")
                        );
                    }
                }
                Err(error) => println!("Опрос прерван. {error:#}"),
            }
            if path.is_file() {
                println!("Файл отчёта: {}", path.display());
            }
            continue;
        }
        if address == "04" && steering_available {
            index += 1;
            menu_heading("04 — Угол руля");
            if steering_column {
                let report = session.join(format!("module-16-{index}.json"));
                match module_scan(&report, "16") {
                    Ok(result) => {
                        let row = &result["modules"][0];
                        if let Some(raw) = steering_group(row) {
                            if let Some(field) = identified_g85(row) {
                                println!(
                                    "G85, группа 033, поле 3: {field} (тип и два байта значения)."
                                );
                            }
                            println!("Исходные данные группы 033: {raw}");
                        } else {
                            println!("Группа 033 в этом сеансе не прочитана.");
                        }
                    }
                    Err(error) => println!("Блок 16: {error:#}"),
                }
            }
            if steering_afs {
                let path = session.join(format!("module-55-{index}.json"));
                match module_scan(&path, "55") {
                    Ok(report) => {
                        if let Some(angle) = steering_angle_from_afs(&report) {
                            println!("Угол руля по блоку 55: {angle:.1}° (отдельный замер).");
                        } else {
                            println!("Угол в градусах от блока 55 не подтверждён.");
                        }
                    }
                    Err(error) => println!("Блок 55: {error:#}"),
                }
            }
            choose("Enter — Назад: ")?;
        } else if address == "F" {
            hidden_menu(vin, sweep, mirror.as_deref(), washer, home_lights.as_ref())?;
        } else if active.iter().any(|(addr, _)| *addr == address) {
            index += 1;
            if let Err(error) = module_menu(
                &session.join(format!("module-{address}-{index}.json")),
                &address,
            ) {
                println!("{error:#}");
            }
        } else {
            println!("Выберите адрес из списка.");
        }
    }
    Ok(())
}

fn steering_group(row: &Value) -> Option<&str> {
    if row["address"] != "16" {
        return None;
    }
    row["fields"]
        .as_array()?
        .iter()
        .find(|f| f["request"] == "2121")?["data_hex"]
        .as_str()
}

fn identified_g85(row: &Value) -> Option<&str> {
    let fields = row["fields"].as_array()?;
    for (request, value) in [("22F187", "4H0953568H"), ("22F189", "0005")] {
        if !fields
            .iter()
            .any(|f| f["request"] == request && f["text"] == value)
        {
            return None;
        }
    }
    g85_raw_field(steering_group(row)?).filter(|field| field.starts_with("51"))
}

fn g85_raw_field(group: &str) -> Option<&str> {
    (group.len() == 24 && group.bytes().all(|b| b.is_ascii_hexdigit())).then(|| &group[12..18])
}

fn configured_without_presence(slots: &[Value]) -> Vec<&str> {
    slots
        .iter()
        .filter(|slot| slot["configured"] == true && slot["present"] == false)
        .filter_map(|slot| slot["address"].as_str())
        .collect()
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Snapshot {
    time_utc: String,
    blocks: std::collections::BTreeMap<String, BlockState>,
    needle_sweep: Option<bool>,
    mirror_coding: Option<String>,
    headlight_washers: Option<bool>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct BlockState {
    configured: bool,
    present: bool,
    protocol_code: u8,
}

fn record_snapshot(
    vin: &str,
    slots: &[Value],
    sweep: Option<bool>,
    mirror: Option<&str>,
    headlight_washers: Option<bool>,
) -> Result<()> {
    use std::{fs, os::unix::fs::DirBuilderExt};
    use time::{OffsetDateTime, format_description::well_known::Rfc3339};

    ensure!(is_touareg(vin), "неподтверждённый VIN");
    let root = std::env::var_os("HOME").context("не найден домашний каталог")?;
    let dir = Path::new(&root)
        .join("Library/Application Support/Touareg Diagnostics/Snapshots")
        .join(vin);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let now = OffsetDateTime::now_utc();
    let mut blocks = std::collections::BTreeMap::new();
    for slot in slots {
        let address = slot["address"].as_str().context("адрес блока")?;
        let state = serde_json::from_value(slot.clone()).context("состояние блока шлюза")?;
        ensure!(
            blocks.insert(address.to_owned(), state).is_none(),
            "повтор адреса {address}"
        );
    }
    ensure!(!blocks.is_empty(), "пустой список шлюза");
    let current = Snapshot {
        time_utc: now.format(&Rfc3339)?,
        blocks,
        needle_sweep: sweep,
        mirror_coding: mirror.map(str::to_owned),
        headlight_washers,
    };

    let previous = fs::read_dir(&dir)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?
        .into_iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .max();
    if let Some(previous) = previous {
        let previous: Snapshot = serde_json::from_slice(&fs::read(previous)?)?;
        println!("\nИзменения с прошлого снимка ({}):", previous.time_utc);
        let changes = snapshot_changes(&previous, &current);
        if changes.is_empty() {
            println!("Изменений в сопоставимых данных нет.");
        }
        for change in changes {
            println!("{change}");
        }
    } else {
        println!("Первый снимок для этого VIN.");
    }
    println!("17 — тест стрелок: {}.", sweep_status(sweep));
    println!(
        "09 — омыватели фар по кодировке: {}.",
        headlight_washers.map_or("не прочитано", flag_status)
    );
    println!(
        "Охват снимка: данные шлюза, тест стрелок, настройки зеркала и омыватели фар. SCR/AdBlue не проверялась."
    );

    let filename = format!("{}-{}", now.unix_timestamp_nanos(), std::process::id());
    let pending = dir.join(format!("{filename}.tmp"));
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&pending)?;
    serde_json::to_writer_pretty(&mut file, &current)?;
    file.sync_all()?;
    fs::rename(pending, dir.join(format!("{filename}.json")))?;
    Ok(())
}

fn record_coding_scan(vin: &str, report: &Value) -> Result<()> {
    ensure!(is_touareg(vin), "неподтверждённый VIN");
    let root = std::env::var_os("HOME").context("не найден домашний каталог")?;
    let dir = Path::new(&root)
        .join("Library/Application Support/Touareg Diagnostics/Snapshots")
        .join(vin)
        .join("Coding");
    save_coding_scan(&dir, vin, report)
}

fn coding_byte_changes(old: &str, new: &str) -> Vec<String> {
    if [old, new]
        .iter()
        .any(|s| s.len() % 2 != 0 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return vec!["Побайтовое сравнение недоступно: неверный формат кодировки.".into()];
    }
    if old.len() != new.len() {
        return vec![format!(
            "Длина кодировки: {} → {} байт.",
            old.len() / 2,
            new.len() / 2
        )];
    }
    let mut changes = Vec::new();
    for offset in (0..old.len()).step_by(2) {
        let a = u8::from_str_radix(&old[offset..offset + 2], 16).unwrap();
        let b = u8::from_str_radix(&new[offset..offset + 2], 16).unwrap();
        if a != b {
            let bits = (0..8)
                .filter(|bit| (a ^ b) & (1 << bit) != 0)
                .map(|bit| format!("{bit}: {} → {}", (a >> bit) & 1, (b >> bit) & 1))
                .collect::<Vec<_>>()
                .join(", ");
            changes.push(format!(
                "Байт {}: {a:02X} → {b:02X} (биты {bits}).",
                offset / 2
            ));
        }
    }
    changes
}

const HOME_LIGHT_FLAGS: &[(u8, &str)] = &[
    (2, "Coming Home"),
    (4, "Leaving Home"),
    (8, "Регулировка в меню CAR"),
];

fn named_coding_changes(
    addr: &str,
    part: &str,
    software: &str,
    old: &str,
    new: &str,
) -> Vec<String> {
    let (length, offset, flags): (usize, usize, &[(u8, &str)]) = match (addr, part, software) {
        ("09", "4H0907063CC", "0130") => (30, 6, HOME_LIGHT_FLAGS),
        ("09", "4H0907063BC", "0100") => (30, 18, &[(1, "Омыватели фар")]),
        ("52", "4H0959792F", "0166") => (
            12,
            4,
            &[
                (4, "Наклон правого зеркала"),
                (8, "Память положения зеркала"),
            ],
        ),
        _ => return vec![],
    };
    let byte = |s: &str| {
        if s.len() != 2 * length || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u8::from_str_radix(&s[2 * offset..2 * offset + 2], 16).ok()
    };
    let (Some(a), Some(b)) = (byte(old), byte(new)) else {
        return vec![];
    };
    flags
        .iter()
        .filter(|(mask, _)| (a ^ b) & mask != 0)
        .map(|(mask, label)| {
            format!(
                "{label}: {} → {}",
                flag_status(a & mask != 0),
                flag_status(b & mask != 0)
            )
        })
        .collect()
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CodingReading {
    // The first three fields also decode the positional format from older scans.
    part: String,
    software: String,
    coding: String,
    #[serde(default)]
    asam: Option<String>,
    #[serde(default)]
    asam_version: Option<String>,
}

impl CodingReading {
    fn sweep(&self, addr: &str) -> Option<bool> {
        if addr != "17"
            || self.part != "7P6920880P"
            || self.software != "0239"
            || self.asam.as_deref() != Some("EV_KombiUDSRBVW526")
            || self.asam_version.as_deref() != Some("001013")
            || self.coding.len() != 22
            || !self.coding.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        Some(u8::from_str_radix(&self.coding[2..4], 16).ok()? & 1 != 0)
    }
}

type CodingMap = std::collections::BTreeMap<String, CodingReading>;

fn load_coding_snapshot(path: &Path, vin: &str) -> Result<CodingMap> {
    let data: Value = serde_json::from_slice(&std::fs::read(path)?)?;
    decode_coding_snapshot(data, path, vin)
}

fn decode_coding_snapshot(mut data: Value, path: &Path, vin: &str) -> Result<CodingMap> {
    if data.get("vin").is_some()
        || data.get("blocks").is_some()
        || data.get("schema_version").is_some()
    {
        ensure!(
            data["schema_version"] == 1,
            "Неизвестная версия снимка кодировок."
        );
        ensure!(
            data["vin"].as_str() == Some(vin),
            "VIN внутри снимка отличается от VIN автомобиля."
        );
        Ok(serde_json::from_value(data["blocks"].take())?)
    } else {
        let home = std::env::var_os("HOME")
            .context("Нет домашней папки для проверки VIN старого снимка.")?;
        let dir = Path::new(&home)
            .join("Library/Application Support/Touareg Diagnostics/Snapshots")
            .join(vin)
            .join("Coding");
        ensure!(
            path.canonicalize()?.parent() == Some(dir.canonicalize()?.as_path()),
            "Старый снимок без VIN должен находиться в папке Coding соответствующего автомобиля."
        );
        println!("Старый снимок {}: VIN определён по папке.", path.display());
        Ok(serde_json::from_value(data)?)
    }
}

fn show_coding_changes(old: &CodingMap, current: &CodingMap) {
    let mut identical = 0;
    for (addr, next) in current {
        match old.get(addr) {
            Some(prev)
                if prev.part != next.part
                    || prev.software != next.software
                    || prev
                        .asam
                        .as_ref()
                        .zip(next.asam.as_ref())
                        .is_some_and(|(a, b)| a != b)
                    || prev
                        .asam_version
                        .as_ref()
                        .zip(next.asam_version.as_ref())
                        .is_some_and(|(a, b)| a != b) =>
            {
                println!("{addr} — изменилась идентификация блока или версия ПО.")
            }
            Some(prev) if prev.coding != next.coding => {
                let (part, version, prior, raw) =
                    (&next.part, &next.software, &prev.coding, &next.coding);
                if let (Some(a), Some(b)) = (prev.sweep(addr), next.sweep(addr))
                    && a != b
                {
                    println!(
                        "{addr} — тест стрелок: {} → {}",
                        flag_status(a),
                        flag_status(b)
                    );
                }
                println!("{addr} — кодировка {prior} → {raw}");
                for change in named_coding_changes(addr, part, version, prior, raw)
                    .into_iter()
                    .chain(coding_byte_changes(prior, raw))
                {
                    println!("  {change}");
                }
            }
            None => println!("{addr} — кодировка впервые доступна в этой паре снимков."),
            _ => identical += 1,
        }
    }
    for addr in old.keys().filter(|a| !current.contains_key(*a)) {
        println!("{addr} — в этом опросе нет сопоставимой кодировки.");
    }
    println!("Блоков с совпадающей кодировкой и сопоставимой идентификацией: {identical}.");
}

fn save_coding_scan(dir: &Path, vin: &str, report: &Value) -> Result<()> {
    use std::{
        collections::BTreeMap,
        fs,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    };
    ensure!(is_touareg(vin), "Неверный VIN сеанса.");
    if let Some(reported) = report.get("vehicle_vin").filter(|v| !v.is_null()) {
        ensure!(
            reported.as_str() == Some(vin),
            "VIN отчёта отличается от VIN сеанса."
        );
    }
    let mut current = BTreeMap::new();
    for row in report["modules"].as_array().context("нет списка блоков")? {
        let Some(address) = row["address"].as_str() else {
            continue;
        };
        let Some(fields) = row["fields"].as_array() else {
            continue;
        };
        let field = |request, key: &str| {
            fields
                .iter()
                .find(|f| f["request"] == request)?
                .get(key)?
                .as_str()
        };
        if let (Some(part), Some(software), Some(raw)) = (
            field("22F187", "text"),
            field("22F189", "text"),
            field("220600", "data_hex"),
        ) && !part.is_empty()
            && !software.is_empty()
            && !raw.is_empty()
            && raw.len() % 2 == 0
            && raw.bytes().all(|b| b.is_ascii_hexdigit())
        {
            current.insert(
                address.to_owned(),
                CodingReading {
                    part: part.to_owned(),
                    software: software.to_owned(),
                    coding: raw.to_ascii_uppercase(),
                    asam: field("22F19E", "text").map(str::to_owned),
                    asam_version: field("22F1A2", "text").map(str::to_owned),
                },
            );
        }
    }
    ensure!(
        !current.is_empty(),
        "в отчёте нет кодировок с идентификацией"
    );
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let mut history = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    history.retain(|p| p.extension().is_some_and(|e| e == "json"));
    history.sort_unstable();
    if let Some(path) = history.pop() {
        let mut old: BTreeMap<String, CodingReading> = load_coding_snapshot(&path, vin)?;
        for path in history.iter().rev() {
            if current.keys().all(|addr| old.contains_key(addr)) {
                break;
            }
            let older: BTreeMap<String, CodingReading> = load_coding_snapshot(path, vin)?;
            for (addr, reading) in older {
                if current.contains_key(&addr) && !old.contains_key(&addr) {
                    println!(
                        "{addr} — сравнение с последним успешным чтением из {}.",
                        path.display()
                    );
                    old.insert(addr, reading);
                }
            }
        }
        show_coding_changes(&old, &current);
    }
    let stem = format!(
        "{}-{}",
        time::OffsetDateTime::now_utc().unix_timestamp_nanos(),
        std::process::id()
    );
    let tmp = dir.join(format!("{stem}.tmp"));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    serde_json::to_writer_pretty(
        &mut file,
        &json!({"schema_version":1,"vin":vin,"blocks":current}),
    )?;
    file.sync_all()?;
    fs::rename(tmp, dir.join(format!("{stem}.json")))?;
    println!(
        "Сохранены кодировки {} блоков в истории VIN.",
        current.len()
    );
    Ok(())
}

fn snapshot_changes(old: &Snapshot, new: &Snapshot) -> Vec<String> {
    let addresses: std::collections::BTreeSet<_> =
        old.blocks.keys().chain(new.blocks.keys()).collect();
    let mut changes = Vec::new();
    for address in addresses {
        match (old.blocks.get(address), new.blocks.get(address)) {
            (None, Some(_)) => changes.push(format!("{address} — появился в списке шлюза.")),
            (Some(_), None) => changes.push(format!("{address} — исчез из списка шлюза.")),
            (Some(old), Some(new)) => {
                if old.configured != new.configured {
                    let change = if new.configured {
                        "добавлен в конфигурацию"
                    } else {
                        "убран из конфигурации"
                    };
                    changes.push(format!("{address} — {change} шлюза."));
                }
                if old.present != new.present {
                    let change = if new.present {
                        "шлюз снова видит блок"
                    } else {
                        "шлюз перестал видеть блок"
                    };
                    changes.push(format!("{address} — {change}."));
                }
                if old.protocol_code != new.protocol_code {
                    changes.push(format!(
                        "{address} — код протокола {} → {}.",
                        old.protocol_code, new.protocol_code
                    ));
                }
            }
            (None, None) => {}
        }
    }
    match (old.headlight_washers, new.headlight_washers) {
        (Some(a), Some(b)) if a != b => changes.push(format!(
            "09 — омыватели фар: {} → {}",
            flag_status(a),
            flag_status(b)
        )),
        (None, Some(_)) => changes.push("09 — состояние омывателей фар теперь прочитано.".into()),
        (Some(_), None) => {
            changes.push("09 — состояние омывателей фар сейчас не прочитано.".into())
        }
        _ => {}
    }
    match (old.needle_sweep, new.needle_sweep) {
        (Some(old), Some(new)) if old != new => changes.push(format!(
            "17 — тест стрелок: {} → {}.",
            sweep_status(Some(old)),
            sweep_status(Some(new))
        )),
        (Some(_), None) => {
            changes.push("17 — состояние теста стрелок сейчас не прочитано.".to_owned())
        }
        (None, Some(_)) => {
            changes.push("17 — состояние теста стрелок теперь прочитано.".to_owned())
        }
        _ => {}
    }
    match (
        mirror_byte(old.mirror_coding.as_deref()),
        mirror_byte(new.mirror_coding.as_deref()),
    ) {
        (Some(old), Some(new)) => {
            for (bit, label) in [(0x04, "наклон зеркала"), (0x08, "память положения зеркала")]
            {
                if old & bit != new & bit {
                    changes.push(format!(
                        "52 — {label}: {} → {}",
                        flag_status(old & bit != 0),
                        flag_status(new & bit != 0)
                    ));
                }
            }
        }
        (Some(_), None) => changes.push("52 — кодировка зеркала сейчас не прочитана.".into()),
        (None, Some(_)) => changes.push("52 — кодировка зеркала теперь прочитана.".into()),
        _ => {}
    }
    changes
}

fn sweep_status(state: Option<bool>) -> &'static str {
    match state {
        Some(true) => "включён",
        Some(false) => "выключен",
        None => "не прочитано",
    }
}

fn read_needle_sweep(instruments_present: bool) -> Result<Option<bool>> {
    if !instruments_present {
        return Ok(None);
    }
    let (ok, output, _) = cli(&[
        "ecu-info",
        "--device",
        ADAPTER,
        "--ecu",
        "instruments",
        "--did",
        "f187,f189,f19e,f1a2,0600",
        "--timeout-ms",
        "2000",
    ])?;
    Ok(needle_sweep(&output, ok))
}

fn mirror_coding(report: &Value) -> Option<String> {
    let row = report["modules"]
        .as_array()?
        .iter()
        .find(|row| row["address"] == "52")?;
    mirror_row_coding(row).map(str::to_owned)
}

fn mirror_row_coding(row: &Value) -> Option<&str> {
    verified_coding(row, "52", "4H0959792F", "0166", 12)
}

fn verified_coding<'a>(
    row: &'a Value,
    address: &str,
    part: &str,
    software: &str,
    bytes: usize,
) -> Option<&'a str> {
    if row["address"] != address {
        return None;
    }
    let fields = row["fields"].as_array()?;
    let field = |request| fields.iter().find(|f| f["request"] == request);
    if field("22F187")?["text"] != part || field("22F189")?["text"] != software {
        return None;
    }
    let raw = field("220600")?["data_hex"].as_str()?;
    (raw.len() == bytes * 2 && raw.bytes().all(|b| b.is_ascii_hexdigit())).then_some(raw)
}

fn mirror_byte(raw: Option<&str>) -> Option<u8> {
    let raw = raw?;
    if raw.len() != 24 || !raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u8::from_str_radix(&raw[8..10], 16).ok()
}

fn flag_status(enabled: bool) -> &'static str {
    if enabled { "вкл." } else { "выкл." }
}

fn washer_byte(row: &Value) -> Option<u8> {
    let raw = verified_coding(row, "09", "4H0907063BC", "0100", 30)?;
    u8::from_str_radix(&raw[36..38], 16).ok()
}

fn home_lighting(row: &Value) -> Option<Value> {
    let raw = verified_coding(row, "09", "4H0907063CC", "0130", 30)?;
    let byte = u8::from_str_radix(&raw[12..14], 16).ok()?;
    let mut settings = json!({"Байт 6 (hex)": &raw[12..14]});
    for &(mask, label) in HOME_LIGHT_FLAGS {
        settings[label] = json!(flag_status(byte & mask != 0));
    }
    Some(settings)
}

fn hidden_function_lines(
    sweep: Option<bool>,
    mirror: Option<u8>,
    washer: Option<u8>,
    home_lights: Option<&Value>,
) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(byte) = washer {
        lines.push(format!(
            "09 — омыватели фар по кодировке: {}",
            flag_status(byte & 1 != 0)
        ));
    }
    if let Some(settings) = home_lights {
        for &(_, label) in HOME_LIGHT_FLAGS {
            if let Some(status) = settings[label].as_str() {
                lines.push(format!("09 — {label}: {status}"));
            }
        }
    }
    if let Some(enabled) = sweep {
        lines.push(format!("17 — тест стрелок: {}", flag_status(enabled)));
    }
    if let Some(byte) = mirror {
        lines.push(format!(
            "52 — наклон правого зеркала: {} Память положения: {}",
            flag_status(byte & 4 != 0),
            flag_status(byte & 8 != 0)
        ));
        if byte & 4 == 0 {
            lines.push("1 — Подготовить активацию наклона и сохранить резервную копию".into());
        }
    }
    if lines.is_empty() {
        lines.push("В этом сеансе ни одна настройка скрытых функций не прочитана.".into());
    }
    lines
}

fn hidden_menu(
    vin: &str,
    sweep: Option<bool>,
    mirror: Option<&str>,
    washer: Option<u8>,
    home_lights: Option<&Value>,
) -> Result<()> {
    menu_heading("Скрытые функции");
    for line in hidden_function_lines(sweep, mirror_byte(mirror), washer, home_lights) {
        println!("{line}");
    }
    while let Some(choice) = choose("0 — Назад: ")? {
        match choice.as_str() {
            "0" => break,
            "1" => match mirror {
                Some(raw) if mirror_byte(Some(raw)).is_some_and(|byte| byte & 4 != 0) => {
                    println!("Наклон уже включён в прочитанной кодировке.");
                }
                Some(raw) => {
                    if let Err(error) = prepare_mirror_activation(vin, raw) {
                        println!("Не удалось подготовить активацию. {error:#}");
                    }
                }
                None => println!("Для подготовки нужна прочитанная кодировка блока 52."),
            },
            _ => {}
        }
    }
    Ok(())
}

fn prepare_mirror_activation(vin: &str, raw: &str) -> Result<()> {
    let root = std::env::var_os("HOME").context("не найден домашний каталог")?;
    let (ok, info, error) = cli(&["vehicle-info", "--device", ADAPTER])?;
    ensure!(ok, "Не удалось повторно прочитать VIN: {error}");
    ensure!(
        session_vin(&info) == Ok(vin),
        "VIN при повторном чтении отличается или недоступен."
    );
    let dir = create_report_dir(Path::new(&root), vin)?;
    let report = scan(&dir.join("mirror.json"), Some("52"), true, true)?;
    let fresh = checked_mirror_preview(raw, &report)?;
    save_mirror_preview(Path::new(&root), vin, &fresh)
}

fn checked_mirror_preview(original: &str, report: &Value) -> Result<String> {
    ensure!(
        report["mode"] == "live"
            && report["scan_error"].is_null()
            && report["scan_interrupted"] != true,
        "Повторный опрос блока 52 не завершился."
    );
    let fresh =
        mirror_coding(report).context("Не удалось подтвердить номер, ПО и кодировку блока 52.")?;
    ensure!(
        fresh.eq_ignore_ascii_case(original),
        "Кодировка изменилась после подключения. Откройте новый сеанс, чтобы увидеть актуальное состояние."
    );
    Ok(fresh)
}

fn save_mirror_preview(root: &Path, vin: &str, raw: &str) -> Result<()> {
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    };
    ensure!(is_touareg(vin), "неподтверждённый VIN");
    let byte = mirror_byte(Some(raw)).context("неизвестный формат кодировки")?;
    ensure!(byte & 4 == 0, "наклон уже включён");
    let proposed = format!("{}{:02X}{}", &raw[..8], byte | 4, &raw[10..]);
    let dir = root
        .join("Library/Application Support/Touareg Diagnostics/Backups")
        .join(vin);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let stem = format!(
        "52-{}-{}",
        time::OffsetDateTime::now_utc().unix_timestamp_nanos(),
        std::process::id()
    );
    let path = dir.join(format!("{stem}.json"));
    let pending = dir.join(format!("{stem}.tmp"));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&pending)?;
    let result = (|| -> Result<()> {
        serde_json::to_writer_pretty(
            &mut file,
            &json!({
                "vin": vin, "address": "52", "part_number": "4H0959792F", "software": "0166",
                "original": raw, "proposed": proposed
            }),
        )?;
        file.sync_all()?;
        // Publish the complete backup without replacing an earlier copy.
        fs::hard_link(&pending, &path)?;
        Ok(())
    })();
    let cleanup = fs::remove_file(&pending);
    result?;
    cleanup?;
    println!("Резервная копия: {}", path.display());
    println!("Предпросмотр 52: {raw} → {proposed}. Меняется только флаг наклона.");
    println!("Запись ожидает подтверждения диагностического протокола на блоке 52.");
    Ok(())
}

fn needle_sweep(output: &str, successful: bool) -> Option<bool> {
    if !successful {
        return None;
    }
    let bytes = |did: &str| {
        let line = output.lines().find(|line| line.starts_with(did))?;
        let (_, value) = line.split_once(": [")?;
        value
            .strip_suffix(']')?
            .split(", ")
            .map(|pair| u8::from_str_radix(pair, 16).ok())
            .collect::<Option<Vec<u8>>>()
    };
    for (did, expected) in [
        ("F187 ", "7P6920880P"),
        ("F189 ", "0239"),
        ("F19E ", "EV_KombiUDSRBVW526"),
        ("F1A2 ", "001013"),
    ] {
        if vcds_cli::gateway::identification_text(&bytes(did)?) != Some(expected) {
            return None;
        }
    }
    let coding: [u8; 11] = bytes("0600 ")?.try_into().ok()?;
    Some(coding[1] & 1 != 0)
}

fn module_scan(path: &Path, address: &str) -> Result<Value> {
    match scan(path, Some(address), true, true) {
        Ok(report) => Ok(report),
        Err(error) => {
            if let Some(report) = std::fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .filter(|report| partial_module(report, address).is_some())
            {
                println!("Опрос прервался. Показываем ответы, полученные до сбоя.\n{error:#}");
                return Ok(report);
            }
            Err(error)
        }
    }
}

fn unfinished_addresses(report: &Value) -> Vec<String> {
    report["modules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| {
            matches!(
                row["status"].as_str(),
                Some(
                    "exchange_error"
                        | "skipped_after_error"
                        | "skipped_after_interrupt"
                        | "not_attempted"
                )
            )
        })
        .filter_map(|row| row["address"].as_str().map(str::to_owned))
        .collect()
}

fn partial_module<'a>(report: &'a Value, address: &str) -> Option<&'a Value> {
    let [row] = report["modules"].as_array()?.as_slice() else {
        return None;
    };
    (report["mode"] == "live"
        && report["scan_error"].is_string()
        && row["address"] == address
        && (!actions(row).is_empty() || !gateway_actions(report, row).is_empty()))
    .then_some(row)
}

fn gateway_actions(report: &Value, row: &Value) -> Vec<(&'static str, Value)> {
    let mut entries = Vec::new();
    if row["address"] != "19" {
        return entries;
    }
    if report["gateway_inventory_decoded"] == true
        && let Some(slots) = report["gateway_inventory"].as_array()
    {
        let inventory: Vec<_> = slots
            .iter()
            .map(|slot| {
                json!({
                    "адрес": slot["address"],
                    "настроен": slot["configured"],
                    "виден шлюзу": slot["present"],
                    "код протокола": slot["protocol_code"]
                })
            })
            .collect();
        entries.push(("Блоки по данным шлюза", json!(inventory)));
    }
    let raw: Vec<_> = row["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|field| {
            matches!(
                field["request"].as_str(),
                Some("222A26" | "2204A3" | "222A28" | "222A2A" | "222A29" | "222A2D")
            )
        })
        .collect();
    if !raw.is_empty() {
        entries.push(("Исходные таблицы шлюза", json!(raw)));
    }
    entries
}

fn read_checkpoint(bytes: &[u8]) -> Result<Value> {
    let mut modules = Vec::new();
    let mut incomplete = false;
    for (index, line) in bytes.split_inclusive(|b| *b == b'\n').enumerate() {
        let row: Value = match serde_json::from_slice(line) {
            Ok(row) => row,
            Err(error) if error.is_eof() && !line.ends_with(b"\n") => {
                incomplete = true;
                break;
            }
            Err(error) => {
                return Err(
                    anyhow::Error::from(error).context(format!("строка JSONL {}", index + 1))
                );
            }
        };
        ensure!(
            row["address"]
                .as_str()
                .is_some_and(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                && row["status"].is_string(),
            "строка {} не содержит запись блока Auto-Scan",
            index + 1
        );
        modules.push(row);
    }
    ensure!(
        !modules.is_empty(),
        "в журнале нет сохранённых записей блоков"
    );
    let inventory = crate::autoscan::gateway_inventory(&modules);
    Ok(
        json!({"mode":"Промежуточный журнал", "modules":modules, "incomplete_last_row":incomplete,
        "gateway_inventory_decoded":inventory.is_some(), "gateway_inventory":inventory}),
    )
}

fn cluster_mileage(row: &Value) -> Option<(u32, &str)> {
    let fields = row["fields"].as_array()?;
    if row["address"] != "17" || !crate::autoscan::matches_cluster(fields) {
        return None;
    }
    let raw = fields.iter().find(|f| f["request"] == "222203")?["data_hex"].as_str()?;
    if raw.len() != 6 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some((u32::from_str_radix(raw, 16).ok()?, raw))
}

fn select_vin_directory(section: &str) -> Result<Option<std::path::PathBuf>> {
    let root = Path::new(&std::env::var_os("HOME").context("не найден домашний каталог")?)
        .join("Library/Application Support/Touareg Diagnostics")
        .join(section);
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            println!("Сохранённых сеансов по VIN пока нет.");
            return Ok(None);
        }
        Err(err) => return Err(err.into()),
    };
    let mut vins = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir() && is_touareg(&name) {
            vins.push(name);
        }
    }
    vins.sort();
    if vins.is_empty() {
        println!("Сохранённых сеансов по VIN пока нет.");
        return Ok(None);
    }
    for (i, vin) in vins.iter().enumerate() {
        println!("{} — {vin}", i + 1);
    }
    let Some(number) = input("Номер автомобиля (Enter — назад): ")? else {
        return Ok(None);
    };
    if number.is_empty() {
        return Ok(None);
    }
    let vin = number
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_sub(1))
        .and_then(|i| vins.get(i))
        .context("неверный номер автомобиля")?;
    Ok(Some(root.join(vin)))
}

fn compare_saved_codings() -> Result<()> {
    let Some(vin_dir) = select_vin_directory("Snapshots")? else {
        return Ok(());
    };
    let dir = vin_dir.join("Coding");
    let mut paths = Vec::new();
    if dir.is_dir() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_file() && path.extension().is_some_and(|e| e == "json") {
                paths.push(path);
            }
        }
    }
    if paths.len() < 2 {
        println!("Для сравнения нужны два снимка кодировок этого VIN.");
        return Ok(());
    }
    paths.sort();
    for (i, path) in paths.iter().enumerate() {
        let stamp = path
            .file_stem()
            .and_then(|v| v.to_str())
            .and_then(|v| v.split('-').next())
            .and_then(|v| v.parse::<i128>().ok())
            .and_then(|v| time::OffsetDateTime::from_unix_timestamp_nanos(v).ok())
            .and_then(|v| {
                v.format(&time::format_description::well_known::Rfc3339)
                    .ok()
            });
        println!(
            "{} — {}",
            i + 1,
            stamp.unwrap_or_else(|| path.display().to_string())
        );
    }
    let pick = |prompt: &str| -> Result<Option<usize>> {
        let Some(s) = input(prompt)? else {
            return Ok(None);
        };
        if s.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            s.parse::<usize>()
                .ok()
                .and_then(|v| v.checked_sub(1))
                .filter(|v| *v < paths.len())
                .context("неверный номер снимка")?,
        ))
    };
    let Some(a) = pick("Первый снимок (Enter — назад): ")? else {
        return Ok(());
    };
    let Some(b) = pick("Второй снимок (Enter — назад): ")? else {
        return Ok(());
    };
    ensure!(a != b, "выберите два разных снимка");
    let vin = vin_dir
        .file_name()
        .and_then(|v| v.to_str())
        .context("Нет VIN папки")?;
    let load = |i: usize| load_coding_snapshot(&paths[i], vin);
    show_coding_changes(&load(a.min(b))?, &load(a.max(b))?);
    Ok(())
}

pub(crate) fn select_archived_report(measurements: bool) -> Result<Option<std::path::PathBuf>> {
    let Some(base) = select_vin_directory("Reports")? else {
        return Ok(None);
    };
    let mut paths = Vec::new();
    for session in std::fs::read_dir(&base)? {
        let session = session?;
        if !session.file_type()?.is_dir() {
            continue;
        }
        let dir = if measurements {
            session.path().join("Measurements")
        } else {
            session.path()
        };
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if measurements && error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_file()
                && path.extension().is_some_and(|e| {
                    e == "jsonl"
                        || (!measurements && (e == "json" || e.eq_ignore_ascii_case("txt")))
                })
                && entry.metadata()?.len() > 0
            {
                paths.push(path);
            }
        }
    }
    paths.sort_by(|a, b| {
        b.parent()
            .cmp(&a.parent())
            .then_with(|| a.file_name().cmp(&b.file_name()))
    });
    if paths.is_empty() {
        println!(
            "{}",
            if measurements {
                "Для этого VIN журналов измерений нет."
            } else {
                "Для этого VIN отчётов нет."
            }
        );
        return Ok(None);
    }
    for (i, path) in paths.iter().enumerate() {
        println!("{} — {}", i + 1, path.strip_prefix(&base)?.display());
    }
    let Some(number) = input("Номер отчёта (Enter — назад): ")? else {
        return Ok(None);
    };
    if number.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        number
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| paths.get(i))
            .context("неверный номер отчёта")?
            .clone(),
    ))
}

fn text_scan_address(line: &str) -> Option<&str> {
    let tail = line
        .strip_prefix("Адрес ")
        .or_else(|| line.strip_prefix("Address "))?;
    let (address, _) = tail.split_once(':')?;
    (address.len() == 2 && address.bytes().all(|b| b.is_ascii_hexdigit())).then_some(address)
}

fn text_scan_vin<'a>(header: &[&'a str]) -> Result<&'a str> {
    let mut vins = header
        .iter()
        .filter_map(|line| line.trim().strip_prefix("VIN:"))
        .filter_map(|tail| tail.split_whitespace().next());
    let vin = vins.next().context("В заголовке отчёта отсутствует VIN.")?;
    ensure!(
        is_touareg(vin) && vins.all(|v| v == vin),
        "VIN отчёта не подтверждён."
    );
    Ok(vin)
}

fn archive_text_scan(vin: &str, bytes: &[u8]) -> Result<std::path::PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let home = std::env::var_os("HOME").context("не найден домашний каталог")?;
    let dir = Path::new(&home)
        .join("Library/Application Support/Touareg Diagnostics/Reports")
        .join(vin)
        .join("TXT");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    for index in 1_u64.. {
        let path = dir.join(format!("Auto-Scan-{index:04}.txt"));
        match temp.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                if std::fs::read(&path)? == bytes {
                    return Ok(path);
                }
                temp = error.file;
            }
            Err(error) => return Err(error.error.into()),
        }
    }
    anyhow::bail!("Исчерпаны номера отчётов")
}

fn compare_text_scan(lines: &[&str], sections: &[(usize, &str)]) -> Result<()> {
    let vin = text_scan_vin(&lines[..sections[0].0])?;
    let mut old = CodingMap::new();
    for (i, &(start, address)) in sections.iter().enumerate() {
        let end = sections.get(i + 1).map_or(lines.len(), |s| s.0);
        let main: Vec<_> = lines[start + 1..end]
            .iter()
            .map(|l| l.trim())
            .take_while(|l| {
                !l.is_empty() && !l.starts_with("Подсистема") && !l.starts_with("Subsystem")
            })
            .collect();
        let field = |prefixes: &[&str]| {
            main.iter().find_map(|l| {
                prefixes
                    .iter()
                    .find_map(|prefix| l.strip_prefix(prefix).map(str::trim))
            })
        };
        let Some(coding) = field(&["Кодировка:", "Coding:"]) else {
            continue;
        };
        if coding.is_empty()
            || coding.len() % 2 != 0
            || !coding.bytes().all(|b| b.is_ascii_hexdigit())
        {
            continue;
        }
        let Some(parts) = field(&["Номер детали ПО:", "Part No SW:"]) else {
            continue;
        };
        let part = parts
            .split("АО:")
            .next()
            .unwrap_or("")
            .split("HW:")
            .next()
            .unwrap_or("")
            .split_whitespace()
            .collect::<String>();
        let Some(software) =
            field(&["Компонент:", "Component:"]).and_then(|c| c.split_whitespace().last())
        else {
            continue;
        };
        if part.is_empty() || software.len() != 4 || !software.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let mut dataset = field(&["Метка файла ASAM/ODX:", "ASAM Dataset:"])
            .unwrap_or("")
            .split_whitespace();
        ensure!(
            old.insert(
                address.to_ascii_uppercase(),
                CodingReading {
                    part,
                    software: software.into(),
                    coding: coding.to_ascii_uppercase(),
                    asam: dataset.next().map(str::to_owned),
                    asam_version: dataset.next().map(str::to_owned)
                }
            )
            .is_none(),
            "Адрес {address} повторяется в отчёте."
        );
    }
    ensure!(
        !old.is_empty(),
        "В TXT нет сопоставимых кодировок основных блоков."
    );
    let root = std::env::var_os("HOME").context("не найден домашний каталог")?;
    let dir = Path::new(&root)
        .join("Library/Application Support/Touareg Diagnostics/Snapshots")
        .join(vin)
        .join("Coding");
    let mut paths = Vec::new();
    if dir.is_dir() {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_file() && entry.path().extension().is_some_and(|e| e == "json")
            {
                paths.push(entry.path());
            }
        }
    }
    let path = paths
        .into_iter()
        .max()
        .context("Для этого VIN нет сохранённых снимков кодировок.")?;
    let current = load_coding_snapshot(&path, vin)?;
    println!(
        "VIN {vin}. Из TXT извлечено кодировок: {}. Сравнение TXT → снимок {}",
        old.len(),
        path.display()
    );
    show_coding_changes(&old, &current);
    Ok(())
}

fn view_text_scan(bytes: &[u8]) -> Result<()> {
    let decoded = match std::str::from_utf8(bytes) {
        Ok(text) => std::borrow::Cow::Borrowed(text),
        Err(_) => {
            encoding_rs::WINDOWS_1251
                .decode_without_bom_handling(bytes)
                .0
        }
    };
    let text: String = decoded
        .trim_start_matches('\u{feff}')
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    let lines: Vec<_> = text.lines().collect();
    let sections: Vec<_> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| text_scan_address(line).map(|address| (i, address)))
        .collect();
    let first = sections
        .first()
        .context("В TXT не найдены разделы «Адрес 01:» или «Address 01:».")?
        .0;
    println!("{}", lines[..first].join("\n"));
    loop {
        for &(start, _) in &sections {
            println!("{}", lines[start]);
        }
        let Some(selection) = input(
            "Адрес блока, I — сохранить TXT в архив, C — сравнить с последним снимком VIN (Enter или 0 — назад): ",
        )?
        else {
            break;
        };
        if selection.is_empty() || selection == "0" {
            break;
        }
        if selection.eq_ignore_ascii_case("i") {
            match text_scan_vin(&lines[..first]).and_then(|vin| archive_text_scan(vin, bytes)) {
                Ok(path) => println!("Файл в архиве: {}", path.display()),
                Err(error) => println!("Сохранение недоступно. {error:#}"),
            }
            continue;
        }
        if selection.eq_ignore_ascii_case("c") {
            if let Err(error) = compare_text_scan(&lines, &sections) {
                println!("Сравнение недоступно. {error:#}");
            }
            continue;
        }
        let mut found = false;
        for (i, &(start, address)) in sections.iter().enumerate() {
            if address.eq_ignore_ascii_case(&selection) {
                found = true;
                let end = sections.get(i + 1).map_or(lines.len(), |next| next.0);
                println!("{}", lines[start..end].join("\n"));
            }
        }
        if !found {
            println!("Такого адреса в отчёте нет.");
        }
    }
    Ok(())
}

fn compare_fault_reports() -> Result<()> {
    use std::collections::{BTreeMap, BTreeSet};
    let Some(base) = select_vin_directory("Reports")? else {
        return Ok(());
    };
    let vin = base
        .file_name()
        .and_then(|v| v.to_str())
        .context("Нет VIN")?;
    let mut paths = Vec::new();
    for session in std::fs::read_dir(&base)? {
        let session = session?;
        if !session.file_type()?.is_dir() {
            continue;
        }
        for item in std::fs::read_dir(session.path())? {
            let item = item?;
            let path = item.path();
            if item.file_type()?.is_file()
                && path
                    .file_name()
                    .and_then(|v| v.to_str())
                    .is_some_and(|s| s.starts_with("auto-scan-") && s.ends_with(".json"))
            {
                paths.push(path);
            }
        }
    }
    paths.sort();
    if paths.len() < 2 {
        println!("Для сравнения нужны два Auto-Scan по этому VIN.");
        return Ok(());
    }
    for (i, p) in paths.iter().enumerate() {
        println!("{} — {}", i + 1, p.strip_prefix(&base)?.display());
    }
    let mut reports = Vec::new();
    let mut picked = None;
    for prompt in [
        "Исходный отчёт (Enter — назад): ",
        "Отчёт для сравнения (Enter — назад): ",
    ] {
        let Some(n) = input(prompt)?.filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        let index = n
            .parse::<usize>()?
            .checked_sub(1)
            .context("Неверный номер")?;
        ensure!(picked != Some(index), "Выберите разные отчёты");
        picked = Some(index);
        let path = paths.get(index).context("Неверный номер")?;
        let report: Value = serde_json::from_slice(&std::fs::read(path)?)?;
        ensure!(report["mode"] == "live", "Требуется отчёт с машины");
        if report["vehicle_vin"].is_null() {
            println!(
                "У {} VIN определён по папке.",
                path.strip_prefix(&base)?.display()
            );
        } else {
            ensure!(
                report["vehicle_vin"] == vin,
                "VIN отчёта отличается от выбранной машины"
            );
        }
        reports.push(report);
    }
    let modules = |report: &Value| -> Result<BTreeMap<String, Value>> {
        let mut map = BTreeMap::new();
        for row in report["modules"].as_array().context("Нет списка блоков")? {
            let addr = row["address"].as_str().context("Нет адреса блока")?;
            ensure!(
                map.insert(addr.to_owned(), row.clone()).is_none(),
                "Адрес {addr} повторяется"
            );
        }
        Ok(map)
    };
    let a = modules(&reports[0])?;
    let b = modules(&reports[1])?;
    for addr in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
        let (Some(x), Some(y)) = (a.get(addr), b.get(addr)) else {
            println!("{addr} — блок есть только в одном отчёте.");
            continue;
        };
        let identity = |row: &Value, did: &str| {
            row["fields"]
                .as_array()?
                .iter()
                .find(|f| f["request"] == did)?["text"]
                .as_str()
                .map(str::to_owned)
        };
        if ["22F187", "22F189", "22F19E", "22F1A2"].iter().any(|did| {
            identity(x, did)
                .zip(identity(y, did))
                .is_some_and(|(l, r)| l != r)
        }) {
            println!("{addr} — различается идентификация или версия блока.");
            continue;
        }
        let records = |row: &Value| -> Option<BTreeMap<String, String>> {
            if row["status"] != "dtc_read" {
                return None;
            }
            row["dtc"]["records"]
                .as_array()?
                .iter()
                .map(|r| Some((r["code"].as_str()?.into(), r["status"].as_str()?.into())))
                .collect()
        };
        let (Some(old), Some(new)) = (records(x), records(y)) else {
            println!("{addr} — нет двух успешных чтений памяти ошибок.");
            continue;
        };
        if x["dtc"]["request"].is_null()
            || x["dtc"]["request"] != y["dtc"]["request"]
            || x["route"]["protocol"] != y["route"]["protocol"]
            || x["dtc"]["status_availability"] != y["dtc"]["status_availability"]
        {
            println!("{addr} — условия чтения памяти различаются.");
            continue;
        }
        if old == new {
            println!("{addr} — список и статусы совпали ({}).", new.len());
            continue;
        }
        for code in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
            match (old.get(code), new.get(code)) {
                (Some(l), Some(r)) if l != r => println!("{addr} / {code} — статус {l} → {r}"),
                (None, Some(r)) => println!("{addr} / {code} — появился в ответе, статус {r}"),
                (Some(l), None) => {
                    println!("{addr} / {code} — отсутствует в новом ответе, прежний статус {l}")
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn compare_mirror_backup() -> Result<()> {
    let Some(backup_path) = input("Путь к резервной копии активации 52 (Enter — назад): ")?
    else {
        return Ok(());
    };
    if backup_path.is_empty() {
        return Ok(());
    }
    let backup: Value = serde_json::from_slice(&std::fs::read(backup_path)?)?;
    let vin = backup["vin"]
        .as_str()
        .filter(|v| is_touareg(v))
        .context("В копии нет VIN Touareg 7P.")?;
    ensure!(
        backup["address"] == "52"
            && backup["part_number"] == "4H0959792F"
            && backup["software"] == "0166",
        "Копия другой версии блока."
    );
    let original = backup["original"]
        .as_str()
        .context("Нет исходной кодировки.")?;
    let proposed = backup["proposed"]
        .as_str()
        .context("Нет предложенной кодировки.")?;
    let byte = mirror_byte(Some(original)).context("Неверная исходная кодировка.")?;
    let expected = format!("{}{:02X}{}", &original[..8], byte | 4, &original[10..]);
    ensure!(
        byte & 4 == 0 && expected.eq_ignore_ascii_case(proposed),
        "Копия не соответствует активации наклона."
    );
    let Some(path) = input("Путь к JSON-снимку из Snapshots/<VIN>/Coding (Enter — назад): ")?
    else {
        return Ok(());
    };
    if path.is_empty() {
        return Ok(());
    }
    let readings = load_coding_snapshot(Path::new(&path), vin)?;
    let reading = readings
        .get("52")
        .context("В снимке отсутствует полная запись блока 52.")?;
    ensure!(
        reading.part == "4H0959792F"
            && reading.software == "0166"
            && mirror_byte(Some(&reading.coding)).is_some(),
        "Версия блока или формат кодировки отличаются."
    );
    println!(
        "{}",
        if reading.coding.eq_ignore_ascii_case(proposed) {
            "Кодировка в снимке совпадает с предложенной."
        } else if reading.coding.eq_ignore_ascii_case(original) {
            "В снимке исходная кодировка."
        } else {
            "В снимке другая кодировка."
        }
    );
    for line in coding_byte_changes(original, &reading.coding) {
        println!("{line}");
    }
    Ok(())
}

fn archived_menu() -> Result<()> {
    menu_heading("Сохранённый Auto-Scan");
    let Some(path) = input(
        "V — отчёты по VIN, C — сравнить кодировки, D — сравнить память ошибок, M — сверить копию зеркала со снимком, либо введите путь к TXT/JSON/JSONL (Enter — назад): ",
    )?
    else {
        return Ok(());
    };
    if path.eq_ignore_ascii_case("m") {
        return compare_mirror_backup();
    }
    if path.eq_ignore_ascii_case("d") {
        return compare_fault_reports();
    }
    if path.eq_ignore_ascii_case("c") {
        return compare_saved_codings();
    }
    let path = if path.eq_ignore_ascii_case("v") {
        let Some(selected) = select_archived_report(false)? else {
            return Ok(());
        };
        selected
    } else if path.is_empty() {
        return Ok(());
    } else {
        std::path::PathBuf::from(path)
    };
    let bytes = std::fs::read(&path)?;
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
    {
        return view_text_scan(&bytes);
    }
    let mut report: Value = if Path::new(&path)
        .extension()
        .is_some_and(|ext| ext == "jsonl")
    {
        read_checkpoint(&bytes)?
    } else {
        serde_json::from_slice(&bytes)?
    };
    if (report["mode"] == "live" || report["mode"] == "Промежуточный журнал")
        && let Some(rows) = report["modules"].as_array_mut()
    {
        for row in rows {
            crate::autoscan::annotate_uds_faults(row);
        }
    }
    if report["incomplete_last_row"] == true {
        println!("Последняя запись оборвалась. Доступны предшествующие записи.");
    }
    let modules = report["modules"]
        .as_array()
        .context("в файле нет списка блоков Auto-Scan")?;
    println!(
        "Режим отчёта: {}. Время: {}",
        report["mode"].as_str().unwrap_or("?"),
        report["started_utc"].as_str().unwrap_or("?")
    );
    if report["mode"] == "live"
        && matches!(
            report["profile"].as_str(),
            Some(crate::autoscan::PLATFORM_PROFILE | "Touareg 7P-VW52 (7P6), CRCA")
        )
        && report["scan_error"].is_null()
        && report["scan_interrupted"] == false
        && crate::autoscan::covered_profile(modules)
    {
        println!("Опрос завершён по всем {} адресам профиля.", modules.len());
        let silent: Vec<_> = modules
            .iter()
            .filter(|row| row["status"] == "no_reply")
            .filter_map(|row| row["address"].as_str())
            .collect();
        if !silent.is_empty() {
            println!("Без ответа при прямом опросе: {}.", silent.join(", "));
        }
    }
    if report["gateway_inventory_decoded"] == true
        && let Some(slots) = report["gateway_inventory"].as_array()
    {
        let missing = configured_without_presence(slots);
        let unscanned: Vec<_> = slots
            .iter()
            .filter(|s| s["present"] == true)
            .filter_map(|s| s["address"].as_str())
            .filter(|addr| !modules.iter().any(|m| m["address"] == *addr))
            .collect();
        if !missing.is_empty() {
            println!("Настроены, но не видны шлюзу: {}.", missing.join(", "));
        }
        if !unscanned.is_empty() {
            println!(
                "Видны шлюзу, без отдельной записи опроса: {}.",
                unscanned.join(", ")
            );
        }
    }
    for row in modules {
        for record in row["dtc"]["records"].as_array().into_iter().flatten() {
            if record["label"]["exact_version_match"] != true {
                continue;
            }
            if let Some(state) = record["component_protection"].as_object() {
                let failed = state.get("test_failed_at_read").and_then(Value::as_bool);
                let test = match failed {
                    Some(true) => "признак сбоя выставлен",
                    Some(false) => "признак сбоя не выставлен",
                    None => "признак сбоя неизвестен",
                };
                println!(
                    "Защита компонентов — блок {}, код {}, статус {}: {test}.",
                    row["address"].as_str().unwrap_or("?"),
                    record["label"]["code"].as_str().unwrap_or("?"),
                    record["status"].as_str().unwrap_or("?")
                );
            }
        }
    }
    if let Some((km, _)) = modules.iter().find_map(cluster_mileage) {
        println!("Пробег по приборной панели в этом отчёте: {km} км.");
    }
    if report["scan_interrupted"] == true {
        let skipped: Vec<_> = modules
            .iter()
            .filter(|row| row["status"] == "skipped_after_interrupt")
            .filter_map(|row| row["address"].as_str())
            .collect();
        println!(
            "Опрос остановлен по Ctrl+C. Пропущено блоков: {} ({}).",
            skipped.len(),
            skipped.join(", ")
        );
    }
    if let Some(error) = report["scan_error"].as_str() {
        println!("Опрос был прерван: {error}");
    }
    let steering = modules.iter().find_map(identified_g85);
    let angle = steering_angle_from_afs(&report);
    let steering_view = !modules.iter().any(|row| row["address"] == "04")
        && (steering.is_some() || angle.is_some());
    loop {
        for row in modules {
            println!(
                "{} — {} ({})",
                row["address"].as_str().unwrap_or("?"),
                title(row),
                row["status"].as_str().unwrap_or("?")
            );
        }
        if steering_view {
            println!("04 — Угол руля по сохранённым данным других блоков");
        }
        let Some(address) = choose("Адрес блока или 0 для возврата: ")?
        else {
            break;
        };
        if address == "0" {
            break;
        }
        if address == "04" && steering_view {
            if let Some(field) = steering {
                println!("Блок 16, группа 033, поле 3 G85: {field} (исходные байты).");
            }
            if let Some(value) = angle {
                println!("Блок 55, отдельный замер угла руля: {value:.1}°.");
            }
            continue;
        }
        if let Some(row) = modules.iter().find(|r| r["address"] == address.as_str()) {
            show_module(&report, row, &address, None)?;
        } else {
            println!("Такого адреса в отчёте нет.");
        }
    }
    Ok(())
}

fn module_menu(report: &Path, address: &str) -> Result<()> {
    let result = module_scan(report, address)?;
    let row = result["modules"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["address"] == address))
        .context("в отчёте отсутствует выбранный блок")?;
    show_module(&result, row, address, report.parent())
}

fn record_engine_start(session: &Path) -> Result<()> {
    use std::{io::BufRead, os::unix::fs::OpenOptionsExt, process::Stdio};
    let dir = session.join("Measurements");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!(
        "crca-start-{}.jsonl",
        time::OffsetDateTime::now_utc().unix_timestamp_nanos()
    ));
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)?;
    println!("Журнал: {}", path.display());
    let mut child = Command::new(std::env::current_exe()?)
        .args([
            "monitor",
            "--ecu",
            "engine",
            "--source",
            "uds",
            "--no-database",
            "--read-identity",
            "--values",
            "uds:F40C,uds:F442,uds:F405,uds:F423",
            "--interval-ms",
            "200",
            "--timeout-ms",
            "350",
            "--count",
            "175",
        ])
        .stdout(Stdio::piped())
        .spawn()?;
    let result = (|| -> Result<usize> {
        let mut count = 0;
        let mut ready = false;
        for line in io::BufReader::new(child.stdout.take().context("нет потока измерений")?).lines()
        {
            let line = line?;
            writeln!(file, "{line}")?;
            let row: Value = serde_json::from_str(&line)?;
            if row["type"] != "measurement" {
                continue;
            }
            count += 1;
            if !ready
                && row["parameter"] == "F40C"
                && let Some(data) = row["raw"]["response_hex"]
                    .as_str()
                    .and_then(|v| v.strip_prefix("62F40C"))
                && let Some((rpm, _)) = crate::reference_menu::decode_payload("F40C", data)
            {
                ready = true;
                if rpm == 0.0 {
                    println!("Обороты 0. Запись идёт, можно заводить.");
                } else {
                    println!("Запись идёт. Обороты двигателя: {rpm}.");
                }
            }
        }
        file.sync_all()?;
        Ok(count)
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let count = result?;
    ensure!(
        status.success() && count == 700,
        "Неполная запись: {count} из 700, статус {status}. Журнал сохранён."
    );
    println!("Записано {count} измерений.");
    crate::reference_menu::show_saved_log(&path)
}

fn show_module(result: &Value, row: &Value, address: &str, session: Option<&Path>) -> Result<()> {
    menu_heading(&format!("{address} — {}", title(row)));
    if let (Some(start), Some(end)) = (
        row["probe_started_utc"].as_str(),
        row["probe_finished_utc"].as_str(),
    ) {
        println!("Интервал опроса блока (UTC): {start} — {end}");
    }
    if let Some((total, incomplete, failed, confirmed)) = uds_status_counts(row) {
        println!(
            "Память UDS: записей {total}. Только незавершённые проверки: {incomplete}. При чтении выставлен признак сбоя: {failed}. Подтверждённые: {confirmed}.",
            failed = failed.map_or_else(|| "нет данных".to_owned(), |v| v.to_string()),
            confirmed = confirmed.map_or_else(|| "нет данных".to_owned(), |v| v.to_string())
        );
    }
    let dtc = &row["dtc"];
    let check = &dtc["count_check"];
    if let (Some(count), Some(records)) = (check["count"].as_u64(), dtc["records"].as_array()) {
        let verdict = if check["status_availability"] != dtc["status_availability"] {
            "маски поддерживаемых статусов различаются"
        } else if count == records.len() as u64 {
            "количество совпало"
        } else {
            "количество различается"
        };
        println!(
            "Счётчик ЭБУ: {count}, записей в списке: {} — {verdict}.",
            records.len()
        );
    }
    if check.is_null()
        && let Some(failure) = row["failures"]
            .as_array()
            .and_then(|items| items.iter().find(|f| f["request"] == "1901FF"))
    {
        println!(
            "Счётчик ЭБУ недоступен. {}",
            failure["error"].as_str().unwrap_or("Причина не указана.")
        );
    }
    let mut actions = actions(row);
    actions.extend(gateway_actions(result, row));
    if let Some(failures) = row["failures"].as_array().filter(|items| !items.is_empty()) {
        actions.push(("Ошибки при выполнении запросов", json!(failures)));
    }
    if row["status"] == "no_reply" {
        println!("Блок {address} не ответил в этом сеансе.");
    }
    let crca = session.is_some() && crate::autoscan::is_verified_crca(row);

    loop {
        println!("V — Справочник VCDS и ответы блока");
        if crca {
            println!("M — Измерения и справочник\nR — Записать пуск двигателя (около 35 с)");
        }
        for (index, (name, _)) in actions.iter().enumerate() {
            println!("{} — {name}", index + 1);
        }
        let Some(choice) = choose("0 — Назад. Выбор: ")? else {
            return Ok(());
        };
        if choice == "0" {
            return Ok(());
        }
        if choice == "V" {
            crate::vcds_lookup_menu::show(
                row,
                result["mode"] == "live" || result["mode"] == "Промежуточный журнал",
            )?;
            continue;
        }
        if crca
            && choice == "R"
            && let Some(dir) = session
        {
            if let Err(error) = record_engine_start(dir) {
                println!("Запись пуска: {error:#}");
            }
            continue;
        }
        if crca && choice == "M" {
            crate::reference_menu::menu()?;
            continue;
        }
        match choice
            .parse::<usize>()
            .ok()
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| actions.get(i))
        {
            Some((name, value)) => println!("\n{name}\n{}", serde_json::to_string_pretty(value)?),
            None => println!("Выберите пункт из списка."),
        }
    }
}

fn epb_air_gaps(row: &Value) -> Vec<Value> {
    let Some(fields) = row["fields"].as_array() else {
        return Vec::new();
    };
    let matches = |request, text| {
        fields
            .iter()
            .any(|f| f["request"] == request && f["text"] == text)
    };
    if row["address"] != "53" || !matches("22F19E", "EV_ParkbA7") || !matches("22F1A2", "000006") {
        return Vec::new();
    }
    fields.iter().filter_map(|field| {
        let label = match field["request"].as_str()? {
            "220005" => "Текущий зазор",
            "220EEF" => "Зазор до калибровки",
            _ => return None,
        };
        let raw = field["data_hex"].as_str()?;
        if raw.len() != 8 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
        let side = |hex| u16::from_str_radix(hex, 16).ok().map(|n| f64::from(n as i16) / 1000.0);
        let mut reading = json!({"label":label,"unit":"мм","left":side(&raw[..4])?,"right":side(&raw[4..])?,"raw":raw});
        if field["request"] == "220EEF" && raw == "00000000" {
            reading["Примечание"] = json!("Блок вернул нули для зазоров до калибровки. Причина неизвестна. Текущий зазор читается отдельно по 0005.");
        }
        Some(reading)
    }).collect()
}

fn heater_group_values(row: &Value) -> Vec<Value> {
    let Some(fields) = row["fields"].as_array() else {
        return Vec::new();
    };
    let matches = |request, text| {
        fields
            .iter()
            .any(|f| f["request"] == request && f["text"] == text)
    };
    if row["address"] != "18" || !matches("22F187", "7P0963272C") || !matches("22F189", "0241") {
        return Vec::new();
    }
    fields
        .iter()
        .filter_map(|field| {
            let request = field["request"].as_str()?.strip_prefix("21")?;
            let group = u8::from_str_radix(request, 16).ok()?;
            if !(1..=8).contains(&group) {
                return None;
            }
            let raw = field["data_hex"].as_str()?;
            if raw.len() != 24 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let mut values = Vec::new();
            for (index, offset) in (0..24).step_by(6).enumerate() {
                let triple = &raw[offset..offset + 6];
                let ty = u8::from_str_radix(&triple[..2], 16).ok()?;
                let a = f64::from(u8::from_str_radix(&triple[2..4], 16).ok()?);
                let b = f64::from(u8::from_str_radix(&triple[4..], 16).ok()?);
                let decoded = match ty {
                    0x06 => json!({"value": a*b/1000.0, "unit":"В"}),
                    0x4b => json!({"value": u16::from_str_radix(&triple[2..], 16).ok()?}),
                    0x1a if b != 255.0 => json!({"value": b-a, "unit":"°C"}),
                    0x17 => json!({"value": a*b/256.0, "unit":"%"}),
                    0x10 | 0x25 => json!({"bits": &triple[2..]}),
                    _ => Value::Null,
                };
                values.push(
                    json!({"field":index+1,"type":&triple[..2],"raw":triple,"generic_kwp":decoded}),
                );
            }
            Some(json!({"group":format!("{group:03}"),"fields":values}))
        })
        .collect()
}

fn pasm_catalog_values(row: &Value) -> Vec<Value> {
    let Some(fields) = row["fields"].as_array() else {
        return Vec::new();
    };
    let identity = [
        ("22F187", "7P0907553K"),
        ("22F189", "1110"),
        ("22F19E", "EV_PASMConti"),
        ("22F1A2", "001004"),
    ];
    if row["address"] != "34"
        || !identity.iter().all(|(request, text)| {
            fields
                .iter()
                .any(|field| field["request"] == *request && field["text"] == *text)
        })
    {
        return Vec::new();
    }
    fields.iter().filter_map(|field| {
        let request = field["request"].as_str()?;
        let raw = field["data_hex"].as_str()?;
        let expected = match request {
            "220000" => 14,
            "220001" | "220004" => 17,
            "220005" => 9,
            "220009" => 18,
            _ => return None,
        };
        if raw.len() != expected * 2 || !raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let bytes = (0..raw.len()).step_by(2)
            .map(|i| u8::from_str_radix(&raw[i..i+2],16))
            .collect::<Result<Vec<_>, _>>().ok()?;
        let values = match request {
            "220000" => json!({
                "Напряжения 1, 2, 3 (В)": bytes[..3].iter().map(|b| f64::from(*b)/10.0).collect::<Vec<_>>(),
                "offset_from_adapted_height_mm": bytes[3..7].iter().map(|b| *b as i8).collect::<Vec<_>>(),
                "offset_from_control_position_mm": bytes[7..11].iter().map(|b| *b as i8).collect::<Vec<_>>(),
                "order": ["передняя левая", "передняя правая", "задняя левая", "задняя правая"]
            }),
            "220001" => json!({
                "Заданный уровень (код)": bytes[0], "Текущий уровень (код)": bytes[1]
            }),
            "220004" => json!({
                "Питание исполнительных устройств (код)": bytes[0], "Реле компрессора (код)": bytes[1]
            }),
            "220005" => json!({
                "pressure_bar": f64::from(bytes[0])/10.0,
                "Количество воздуха (бар·л)": f64::from(u16::from_be_bytes([bytes[3], bytes[4]]))/10.0,
                "temperature_1_c": i16::from(bytes[1])-50,
                "temperature_2_c": i16::from(bytes[2])-50
            }),
            "220009" => {
                let pressure = |i| f64::from(u16::from_be_bytes([bytes[i], bytes[i+1]]))/100.0;
                json!({
                    "recorded_pressures_bar": {"front_left":pressure(0), "front_right":pressure(2),
                        "rear_left":pressure(4), "rear_right":pressure(6), "reservoir":pressure(8)},
                    "recorded_at": {"year":u16::from_be_bytes([bytes[10],bytes[11]]),
                        "month":bytes[12],"day":bytes[13],"hour":bytes[14],"minute":bytes[15]}
                })
            }
            _ => return None,
        };
        Some(json!({"request":request,"raw":raw,"values":values}))
    }).collect()
}

fn climate_adaptation(field: &Value) -> Option<Value> {
    let transition = match field["request"].as_str()? {
        "222754" => "3 → 2",
        "222755" => "2 → 1",
        _ => return None,
    };
    let raw = field["data_hex"].as_str()?;
    let minutes = (raw.len() == 2)
        .then(|| u8::from_str_radix(raw, 16).ok())
        .flatten();
    Some(
        json!({"seat_heating_transition":transition,"minutes":minutes,"raw":raw,"request":field["request"]}),
    )
}

fn transmission_measurement(field: &Value) -> Option<Value> {
    let (label, unit, factor, offset) = match field["request"].as_str()? {
        "222104" => ("Температура ATF", "°C", 1, -40),
        "227073" => ("Обороты турбины гидротрансформатора", "об/мин", 30, 0),
        _ => return None,
    };
    let raw = field["data_hex"].as_str()?;
    let value = (raw.len() == 2)
        .then(|| u8::from_str_radix(raw, 16).ok())
        .flatten()
        .map(|byte| i32::from(byte) * factor + offset);
    Some(json!({"label":label,"unit":unit,"value":value,"raw":raw,"request":field["request"]}))
}

fn steering_angle_from_afs(report: &Value) -> Option<f64> {
    let row = report["modules"]
        .as_array()?
        .iter()
        .find(|row| row["address"] == "55")?;
    let fields = row["fields"].as_array()?;
    if !crate::autoscan::matches_afs(fields) {
        return None;
    }
    let field = fields.iter().find(|field| field["request"] == "220307")?;
    afs_measurement(field)?["value"].as_f64()
}

fn afs_measurement(field: &Value) -> Option<Value> {
    let raw = field["data_hex"].as_str()?;
    if !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let (label, value, unit) = match (field["request"].as_str()?, raw.len()) {
        ("220307", 4) => (
            "Угол руля по данным корректора",
            f64::from(u16::from_str_radix(raw, 16).ok()? as i16) / 10.0,
            "°",
        ),
        (request @ ("22030D" | "22030E"), 2) => (
            if request == "22030D" {
                "Положение привода левой фары"
            } else {
                "Положение привода правой фары"
            },
            f64::from(u8::from_str_radix(raw, 16).ok()?) * 0.4,
            "%",
        ),
        _ => return None,
    };
    Some(json!({"label":label,"value":value,"unit":unit,"raw":raw}))
}

fn tpms_sensor(field: &Value) -> Option<Value> {
    let wheel = match field["request"].as_str()? {
        "220307" => "Переднее левое",
        "220308" => "Переднее правое",
        "220309" => "Заднее левое",
        "22030A" => "Заднее правое",
        _ => return None,
    };
    let raw = field["data_hex"].as_str()?;
    if !matches!(raw.len(), 18 | 34) || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |index: usize| u8::from_str_radix(&raw[index * 2..index * 2 + 2], 16).ok();
    // Preserve unverified FF sentinel values in the raw payload only.
    let pressure = |b: u8| (b != 255).then_some(f64::from(b) / 10.0);
    let temp = byte(7)?;
    let mut reading = json!({"канал": field["request"], "колесо по данным блока": wheel, "ID датчика": &raw[..8],
        "последнее относительное давление, бар": pressure(byte(6)?),
        "последняя температура, °C": (temp != 255).then_some(i16::from(temp)-40),
        "заданное давление, бар": pressure(byte(8)?), "raw":raw});
    if byte(6)? == 255 && temp == 255 {
        reading["Показания"] = json!("Нет числовых данных давления и температуры в ответе блока.");
    }
    Some(reading)
}

fn parking_measurement(field: &Value) -> Option<Value> {
    let request = field["request"].as_str()?;
    let raw = field["data_hex"].as_str()?;
    let code = (raw.len() == 2 && raw.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u8::from_str_radix(raw, 16).ok())
        .flatten();
    let (label, value) = match request {
        "22254E" => (
            "Состояние парктроника",
            match code {
                Some(0) => Some("Выключен"),
                Some(1) => Some("Включена задняя передача"),
                Some(2) => Some("Включён вручную"),
                Some(3) => Some("Включён автоматически"),
                Some(7) => Some("Ошибка"),
                _ => None,
            },
        ),
        "22254F" => (
            "Причина отключения",
            match code {
                Some(0) => Some("Нет условия отключения"),
                Some(1) => Some("Выключена задняя передача"),
                Some(2) => Some("Скорость автомобиля"),
                Some(3) => Some("Нажата кнопка парктроника"),
                Some(4) => Some("Нажата кнопка парковочного ассистента"),
                Some(5) => Some("Выключено зажигание (клемма 15)"),
                Some(7) => Some("Ошибка"),
                _ => None,
            },
        ),
        _ => return None,
    };
    Some(json!({"label":label,"value":value,"raw":raw,"request":request}))
}

fn uds_status_counts(row: &Value) -> Option<(usize, usize, Option<usize>, Option<usize>)> {
    if row["route"]["protocol"] != "uds-isotp" {
        return None;
    }
    let dtc = &row["dtc"];
    let mask = u8::try_from(dtc["status_availability"].as_u64()?).ok()?;
    let records = dtc["records"].as_array()?;
    let mut incomplete = 0;
    let mut failed = 0;
    let mut confirmed = 0;
    for record in records {
        let status = u8::from_str_radix(record["status"].as_str()?, 16).ok()? & mask;
        if status != 0 && status & !0x50 == 0 {
            incomplete += 1;
        }
        failed += usize::from(status & 1 != 0);
        confirmed += usize::from(status & 8 != 0);
    }
    Some((
        records.len(),
        incomplete,
        (mask & 1 != 0).then_some(failed),
        (mask & 8 != 0).then_some(confirmed),
    ))
}

fn fault_memory_view(row: &Value) -> Value {
    let mut memory = row["dtc"].clone();
    if row["route"]["protocol"] != "kwp2000-tp20" {
        return memory;
    }
    let fields = row["fields"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let seat = row["address"] == "36"
        && [("22F187", "4H0959760E"), ("22F189", "0153")]
            .iter()
            .all(|(req, text)| {
                fields
                    .iter()
                    .any(|f| f["request"] == *req && f["text"] == *text)
            });
    for record in memory["records"].as_array_mut().into_iter().flatten() {
        let Some(code) = record["code"]
            .as_str()
            .filter(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|s| u16::from_str_radix(s, 16).ok())
        else {
            continue;
        };
        record["Номер VAG"] = json!(format!("{code:05}"));
        if seat {
            let description = match code {
                3329 => "Подогрев основной поверхности сиденья",
                3340 => "Вентилятор подушки сиденья",
                3342 => "Питание вентиляторов сиденья",
                _ => continue,
            };
            record["Описание"] = json!(description);
            let detail = match (code, record["status"].as_str()) {
                (3329, Some("6A")) => "010 — обрыв или короткое замыкание на плюс",
                (3340, Some("69")) => "009 — обрыв или короткое замыкание на массу",
                (3342, Some("6C")) => "012 — электрическая неисправность в цепи",
                _ => continue,
            };
            record["Уточнение по отчёту vdApp"] = json!(detail);
        }
    }
    memory
}

fn actions(row: &Value) -> Vec<(&'static str, Value)> {
    let fields = row["fields"].as_array().into_iter().flatten();
    let mut identity = Vec::new();
    let mut engine = Vec::new();
    let mut measurements = Vec::new();
    let mut coding = Vec::new();
    let mut adaptations = Vec::new();
    let mut transmission = Vec::new();
    let mut parking = Vec::new();
    let mut airbag_counters = Vec::new();
    let matching_airbag = row["address"] == "15"
        && row["fields"]
            .as_array()
            .is_some_and(|fields| crate::autoscan::matches_airbag(fields));
    let mut mileage = None;
    let mut afs = Vec::new();
    let matching_afs = row["address"] == "55"
        && row["fields"]
            .as_array()
            .is_some_and(|fields| crate::autoscan::matches_afs(fields));
    let mut tires = Vec::new();
    let matching_tpms = row["address"] == "65"
        && row["fields"]
            .as_array()
            .is_some_and(|fields| crate::autoscan::matches_tpms(fields));
    let identity_fields = row["fields"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let matching_climate =
        row["address"] == "08" && crate::autoscan::matches_climate(identity_fields);
    let matching_transmission =
        row["address"] == "02" && crate::autoscan::matches_transmission(identity_fields);
    let matching_parking = row["address"] == "10"
        && row["fields"]
            .as_array()
            .is_some_and(|fields| crate::autoscan::matches_parking_aid(fields));
    for field in fields {
        if row["address"] == "01"
            && let Some(did) = field["request"].as_str().and_then(|r| r.strip_prefix("22"))
            && let Some(label) = match did {
                "F405" => Some("Температура охлаждающей жидкости"),
                "F40C" => Some("Обороты двигателя"),
                "F442" => Some("Напряжение блока"),
                "F423" => Some("Давление в топливной рампе"),
                _ => None,
            }
        {
            measurements.push(field);
            if let Some((value, unit)) = field["data_hex"]
                .as_str()
                .and_then(|raw| crate::reference_menu::decode_payload(did, raw))
            {
                engine.push(json!({"показатель":label,"значение":value,"единица":unit,"raw":field["data_hex"]}));
            }
            continue;
        }

        if row["address"] == "15"
            && let Some(did) = field["request"]
                .as_str()
                .and_then(|r| r.strip_prefix("22"))
                .filter(|r| r.len() == 4)
                .and_then(|r| u16::from_str_radix(r, 16).ok())
            && let Some(&(_, label)) = crate::autoscan::AIRBAG_COUNTERS
                .iter()
                .find(|(id, _)| *id == did)
        {
            measurements.push(field);
            let digits = if did == 0x03DE { 4 } else { 2 };
            if matching_airbag
                && let Some(raw) = field["data_hex"]
                    .as_str()
                    .filter(|s| s.len() == digits && s.bytes().all(|b| b.is_ascii_hexdigit()))
                && let Ok(count) = u16::from_str_radix(raw, 16)
            {
                airbag_counters.push(
                    json!({"счётчик":label,"значение":count,"raw":raw,"request":field["request"]}),
                );
            }
            continue;
        }

        if row["address"] == "17" && field["request"] == "222203" {
            measurements.push(field);
            if let Some((km, raw)) = cluster_mileage(row) {
                mileage = Some(json!({"пробег, км":km,"raw":raw}));
            }
            continue;
        }

        if row["address"] == "55"
            && matches!(
                field["request"].as_str(),
                Some("220307" | "22030D" | "22030E")
            )
        {
            measurements.push(field);
            if matching_afs && let Some(value) = afs_measurement(field) {
                afs.push(value);
            }
            continue;
        }

        if row["address"] == "65"
            && matches!(
                field["request"].as_str(),
                Some("220307" | "220308" | "220309" | "22030A")
            )
        {
            measurements.push(field);
            if matching_tpms && let Some(sensor) = tpms_sensor(field) {
                tires.push(sensor);
            }
            continue;
        }
        if row["address"] == "08"
            && let Some(adaptation) = climate_adaptation(field)
        {
            if matching_climate {
                adaptations.push(adaptation);
            } else {
                measurements.push(field);
            }
            continue;
        }
        if row["address"] == "02"
            && let Some(measurement) = transmission_measurement(field)
        {
            measurements.push(field);
            if matching_transmission {
                transmission.push(measurement);
            }
            continue;
        }
        if row["address"] == "10" && matches!(field["request"].as_str(), Some("22254E" | "22254F"))
        {
            measurements.push(field);
            if matching_parking && let Some(measurement) = parking_measurement(field) {
                parking.push(measurement);
            }
            continue;
        }
        match field["request"].as_str() {
            Some("222A26" | "2204A3" | "222A28" | "222A2A" | "222A29" | "222A2D") | None => {}
            Some("220600") => coding.push(field),
            Some("22F40C" | "22F405" | "22F442" | "22F423" | "220005" | "220EEF") => {
                measurements.push(field)
            }
            Some("220000" | "220001" | "220004" | "220009") if row["address"] == "34" => {
                measurements.push(field)
            }
            Some("220001" | "220608" | "22F104" | "22F105") if row["address"] == "53" => {
                measurements.push(field)
            }
            Some(request) if request.starts_with("21") => measurements.push(field),
            Some(_) => identity.push(field),
        }
    }
    let environment: Vec<_> = row["environment"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|record| record["raw_response_hex"].is_string())
        .collect();
    let mut actions = Vec::new();
    if !identity.is_empty() {
        actions.push(("Идентификация", json!(identity)));
    }
    if row["dtc"]["records"].is_array() {
        actions.push(("Память ошибок", fault_memory_view(row)));
    }
    if let Some(records) = row["dtc"]["records"].as_array() {
        let protection: Vec<_> = records.iter().filter_map(|record| {
            let state = record.get("component_protection")?.as_object()?;
            Some(json!({
                "Код": record["label"]["code"],
                "Значение кода": state.get("description"),
                "Блок сообщил о сбое при чтении": state.get("test_failed_at_read"),
                "Проверка после очистки не завершена": state.get("test_not_completed_since_clear"),
                "Статус (hex)": record["status"],
            }))
        }).collect();
        if !protection.is_empty() {
            actions.push(("Защита компонентов — записи блока", json!(protection)));
        }
    }
    if !environment.is_empty() {
        actions.push(("Данные на момент ошибки", json!(environment)));
    }
    if !coding.is_empty() {
        actions.push(("Кодировка", json!(coding)));
    }
    if row["address"] == "17"
        && crate::autoscan::matches_cluster(identity_fields)
        && let Some(raw) = verified_coding(row, "17", "7P6920880P", "0239", 11)
        && let Ok(byte) = u8::from_str_radix(&raw[2..4], 16)
    {
        actions.push((
            "Тест стрелок",
            json!({
                "Состояние по кодировке": flag_status(byte & 1 != 0),
                "Байт 1 (hex)": &raw[2..4],
                "Бит": 0,
            }),
        ));
    }
    if let Some(settings) = home_lighting(row) {
        actions.push(("Coming Home / Leaving Home", settings));
    }
    if let Some(byte) = washer_byte(row) {
        actions.push((
            "Омыватели фар",
            json!({
                "Состояние по кодировке": flag_status(byte & 1 != 0),
                "Байт 18 (hex)": format!("{byte:02X}"),
                "Бит": 0,
            }),
        ));
    }
    if let Some(raw) = mirror_row_coding(row)
        && let Some(byte) = mirror_byte(Some(raw))
    {
        actions.push((
            "Настройки правого зеркала",
            json!({
                "Наклон при заднем ходе": flag_status(byte & 0x04 != 0),
                "Память положения": flag_status(byte & 0x08 != 0),
                "Прочитанная кодировка": raw,
            }),
        ));
    }
    if !adaptations.is_empty() {
        actions.push(("Адаптации климата: чтение по VW526", json!(adaptations)));
    }
    if !transmission.is_empty() {
        actions.push(("АКП: измерения по VW526", json!(transmission)));
    }
    if !airbag_counters.is_empty() {
        actions.push((
            "Счётчики блока подушек безопасности",
            json!(airbag_counters),
        ));
    }
    if let Some(value) = mileage {
        actions.push(("Пробег на приборной панели", value));
    }
    if !afs.is_empty() {
        actions.push(("Корректор фар: измерения по VW526", json!(afs)));
    }
    if !tires.is_empty() {
        actions.push(("TPMS: последние данные датчиков по VW526", json!(tires)));
    }
    if !parking.is_empty() {
        actions.push(("Парктроник: измерения по VW526", json!(parking)));
    }
    let pasm = pasm_catalog_values(row);
    if !pasm.is_empty() {
        actions.push((
            "Пневма: расшифровка по ROD, без сверки с прибором",
            json!(pasm),
        ));
    }
    let heater = heater_group_values(row);
    if !heater.is_empty() {
        actions.push((
            "Отопитель: значения по типам KWP (назначение полей не подтверждено)",
            json!(heater),
        ));
    }
    let gaps = epb_air_gaps(row);
    if !gaps.is_empty() {
        actions.push(("Зазоры стояночного тормоза", json!(gaps)));
    }
    if !engine.is_empty() {
        actions.push(("Показания двигателя", json!(engine)));
    }
    if !measurements.is_empty() {
        actions.push(("Сырые измеряемые данные", json!(measurements)));
    }
    actions
}

fn title(row: &Value) -> &str {
    if row["address"] == "01" {
        "Двигатель"
    } else {
        row["name"].as_str().unwrap_or("Блок")
    }
}

fn compatible(slot: &Value, profile: &Value) -> bool {
    match profile["route"]["protocol"].as_str() {
        Some("uds-isotp") => slot["protocol_code"] == 1,
        Some("kwp2000-tp20") => slot["protocol_code"] == 2,
        _ => false,
    }
}

fn session_vin(info: &str) -> std::result::Result<&str, &'static str> {
    let mut vins = info
        .lines()
        .filter_map(|line| line.trim().strip_prefix("VIN: "));
    let first = vins
        .next()
        .ok_or("Машина ответила, но VIN не прочитан. Снимок по VIN недоступен.")?;
    if vins.any(|vin| vin != first) {
        return Err("Блоки сообщили разные VIN. Сохранение в историю автомобиля остановлено.");
    }
    if !is_touareg(first) {
        return Err(
            "Для этого VIN нет профиля живого опроса Touareg 7P. Справочник всех моделей доступен в главном меню, пункт 5.",
        );
    }
    Ok(first)
}

fn scan(report: &Path, addresses: Option<&str>, live: bool, details: bool) -> Result<Value> {
    let mut args = vec![
        "auto-scan",
        "--report",
        report.to_str().context("путь отчёта")?,
    ];
    if let Some(addresses) = addresses {
        args.extend(["--module", addresses]);
    }
    if live {
        args.extend(["--live", "--device", ADAPTER]);
    }
    if details {
        args.push("--details");
    }
    WAITING_FOR_LIVE_SCAN.store(live, Ordering::SeqCst);
    let status = run_scan_command(report, addresses, live, details, &args);
    WAITING_FOR_LIVE_SCAN.store(false, Ordering::SeqCst);
    status?;
    Ok(serde_json::from_slice(&std::fs::read(report)?)?)
}

fn run_scan_command(
    report: &Path,
    addresses: Option<&str>,
    live: bool,
    details: bool,
    args: &[&str],
) -> Result<()> {
    if live
        && details
        && addresses.is_some_and(|list| list.split(',').any(|address| address == "72"))
    {
        let path = report.with_extension("trace.log");
        let trace = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| format!("создание трассы {}", path.display()))?;
        println!("Трасса адаптера: {}", path.display());
        let status = Command::new(std::env::current_exe()?)
            .args(args)
            .arg("--trace")
            .stderr(trace)
            .status()?;
        ensure!(
            status.success(),
            "Опрос прерван. Ошибка и обмен с адаптером сохранены в {}",
            path.display()
        );
    } else {
        let (ok, _, err) = cli(args)?;
        ensure!(ok, "Опрос завершился ошибкой. {err}");
    }
    Ok(())
}

fn create_report_dir(home: &Path, vin: &str) -> Result<std::path::PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    ensure!(is_touareg(vin), "неподтверждённый VIN");
    let parent = home
        .join("Library/Application Support/Touareg Diagnostics/Reports")
        .join(vin);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&parent)?;
    let stamp = time::OffsetDateTime::now_utc().unix_timestamp_nanos();
    let dir = parent.join(format!("{stamp}-{}", std::process::id()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

#[cfg(test)]
#[path = "menu_tests.rs"]
mod tests;
