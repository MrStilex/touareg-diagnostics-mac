use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::usb::UsbSelector;

/// Исследовательская сборка Touareg 7P. Только офлайн и симулятор.
#[derive(Debug, Parser)]
#[command(
    version,
    about = "Touareg 7P — архив исходников. Доступны офлайн-анализ и симулятор.",
    after_help = "Архив исходников. Обмен с машиной отключён.
  vcds-cli diagnose --demo
  vcds-cli read-dtc --demo --ecu gateway
  vcds-cli auto-scan --demo --report scan.json
См. README.md для описания доступных режимов."
)]
pub struct Cli {
    /// Внешний тестовый адаптер в этой сборке отключён.
    #[arg(long, global = true, conflicts_with = "device")]
    #[arg(hide = true)]
    pub test_adapter: Option<std::net::SocketAddr>,

    #[command(subcommand)]
    pub command: Option<Command>,

    /// USB-проба: прочитать до трёх входящих пакетов FTDI; данные извлекаются из очереди.
    #[arg(long, conflicts_with_all = ["list_devices", "probe_ftdi"])]
    #[arg(hide = true)]
    pub probe_ftdi_bulk: bool,

    /// USB-проба: прочитать состояние FTDI и таймер задержки.
    #[arg(long, conflicts_with = "list_devices")]
    #[arg(hide = true)]
    pub probe_ftdi: bool,

    /// Показать USB-устройства и выйти; эквивалент команды list.
    #[arg(long)]
    pub list_devices: bool,

    /// Выбрать USB-адаптер по VID:PID и необязательному @BUS:ADDRESS.
    /// Например: 0403:fa24 или 0403:fa24@002:7.
    /// Без параметра поддерживаемый адаптер выбирается автоматически.
    #[arg(long, global = true, value_name = "VID:PID[@BUS:ADDRESS]")]
    #[arg(hide = true)]
    pub device: Option<UsbSelector>,
}

/// Commands retained for the archive. Hardware-only actions are hidden.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Интерактивное меню диагностики Touareg для Mac.
    #[cfg(target_os = "macos")]
    TouaregMenu,
    /// Показать список USB-устройств без открытия адаптера.
    List,
    /// Показать USB-дескрипторы адаптера (также действие без подкоманды).
    #[command(hide = true)]
    Inspect,
    /// Прочитать версию адаптера на скорости UART 115200.
    #[command(hide = true)]
    AdapterVersion {
        /// Предел ответа адаптера, мс (1–30000).
        #[arg(long, default_value_t = 750, value_parser = clap::value_parser!(u64).range(1..=30000))]
        timeout_ms: u64,
        /// Вывести подробности обмена в stderr.
        #[arg(long)]
        trace: bool,
    },
    /// Проверить связь с адаптером: прочитать версию и идентификатор.
    #[command(hide = true)]
    AdapterInfo(QueryOptions),
    /// Выполнить служебный запрос к адаптеру.
    #[command(hide = true)]
    Query {
        #[arg(value_enum)]
        kind: QueryKind,
        #[command(flatten)]
        options: QueryOptions,
    },
    /// С --demo: найти OBD-блоки и прочитать VIN, если он доступен.
    #[command(alias = "obd-info")]
    VehicleInfo(ObdOptions),
    /// С --demo: автоматически проверить подключение и прочитать идентификацию OBD-блоков.
    #[command(
        after_help = "Архив исходников. Связь с автомобилем отключена. Доступные примеры приведены в README.md."
    )]
    Diagnose(ObdOptions),
    /// Составить отчёт по профилю Touareg 7P.
    AutoScan {
        /// Сохранить отчёт JSON в новый файл.
        #[arg(long)]
        report: std::path::PathBuf,
        /// Диагностические адреса профиля через запятую (например 09,18,46).
        #[arg(long, value_delimiter = ',')]
        module: Vec<String>,
        /// Сохранить дополнительные записи UDS по ошибкам с признаками отказа.
        #[arg(long)]
        details: bool,
        /// Выполнить пробный опрос в симуляторе.
        #[arg(long, conflicts_with = "live")]
        demo: bool,
        /// В архивной сборке недоступно. Для имитации используйте --demo.
        #[arg(long)]
        #[arg(hide = true)]
        live: bool,
        /// Трассировка USB и команд адаптера в stderr.
        #[arg(long, hide = true, requires = "live")]
        trace: bool,
    },
    /// Непрерывно читать выбранные параметры; stdout — JSONL для jq/плоттера.
    #[command(
        after_help = "Архив исходников. Связь с автомобилем отключена. Доступные примеры приведены в README.md."
    )]
    #[command(hide = true)]
    Monitor(MonitorOptions),
    /// Показать каталог и поддержку OBD выбранного блока; stdout — JSONL.
    #[command(hide = true)]
    Sensors(SensorOptions),
    /// С --demo: прочитать VIN, номер детали и версии выбранного блока.
    #[command(
        after_help = "Архив исходников. Связь с автомобилем отключена. Доступные примеры приведены в README.md."
    )]
    EcuInfo {
        #[command(flatten)]
        options: EcuOptions,
        /// Параметры DID в hex через запятую: F190=VIN, F187=номер детали. По умолчанию F190,F187,F189,F191.
        #[arg(long, value_delimiter = ',', value_parser = parse_hex_u16)]
        did: Vec<u16>,
    },
    /// С --demo: прочитать коды ошибок и их состояния у выбранного блока.
    #[command(
        after_help = "Архив исходников. Связь с автомобилем отключена. Доступные примеры приведены в README.md."
    )]
    ReadDtc {
        #[command(flatten)]
        options: EcuOptions,
        /// Маска статусов в hex: ff=все флаги, af=сбой/история без одних лишь незавершённых тестов.
        #[arg(long, default_value = "ff", value_parser = parse_hex_u8)]
        status_mask: u8,
        /// Запросить только количество (19/01); поддерживается не всеми блоками.
        #[arg(long)]
        count_only: bool,
    },
    /// Очистить все ошибки одного явно выбранного блока и сохранить отчёт до/после.
    #[command(
        after_help = "Архив исходников. Связь с автомобилем отключена. Доступные примеры приведены в README.md."
    )]
    #[command(hide = true)]
    ClearDtc {
        #[command(flatten)]
        options: EcuOptions,
        /// Новый файл отчёта; по умолчанию target/reports/clear-dtc-TIMESTAMP.txt. Существующий файл не перезаписывается.
        #[arg(long)]
        report: Option<std::path::PathBuf>,
    },
    /// С --demo: прочитать дополнительные записи одной ошибки: снимок параметров или extended.
    DtcDetail {
        #[command(flatten)]
        options: EcuOptions,
        /// Код из read-dtc того же блока, до 6 hex-цифр (например, 001661).
        #[arg(long, value_parser = parse_dtc_code)]
        dtc: u32,
        /// snapshot — снимок параметров; extended — дополнительные записи.
        #[arg(long, value_enum)]
        kind: DetailKind,
        /// Номер записи в hex; ff=все записи. Для extended значение 00 запрещено.
        #[arg(long, default_value = "ff", value_parser = parse_hex_u8)]
        record: u8,
    },
    /// С --demo: прочитать идентификацию и сырые таблицы блоков из шлюза.
    GatewayList(EcuOptions),
    /// С --demo: подобрать текстовый REDIRECT-лейбл по номеру детали блока.
    LabelConnect {
        #[command(flatten)]
        options: EcuOptions,
        /// Путь к локальному текстовому файлу лейблов.
        #[arg(long)]
        file: std::path::PathBuf,
    },
    /// Офлайн: показать каталог известных команд протокола адаптера.
    Commands,
    /// Офлайн: собрать HC-запрос из hex-байтов, без отправки.
    Encode { hex: String },
    /// Офлайн: проверить HC-ответ и извлечь полезные байты.
    Decode { hex: String },
    /// Офлайн: упаковать CAN-кадр в команду адаптера B8.
    EncodeCan {
        /// CAN ID в hex, например 7e0.
        #[arg(long, value_parser = parse_hex_id)]
        id: u32,
        /// Использовать 29-битный CAN ID.
        #[arg(long)]
        extended: bool,
        /// Данные CAN: до восьми hex-байтов.
        #[arg(long, default_value = "")]
        data: String,
        /// Счётчик HC CAN, десятичное число 0–65535.
        #[arg(long)]
        counter: u16,
        /// Состояние CAN: ровно 16 байтов в hex.
        #[arg(long)]
        state: String,
    },
    /// Офлайн: разобрать ответ версии адаптера без статусных байтов FTDI.
    DecodeVersion {
        /// Hex-байты, например "4d 07 02 12 34 43 2d" (учебный ответ).
        hex: String,
    },
}

#[derive(Debug, Args)]
pub struct ObdOptions {
    /// Встроенный пример с вымышленными данными, без USB и сервера.
    #[arg(long)]
    pub demo: bool,
    /// Формат CAN: auto пробует 11-битный, затем 29-битный поиск.
    #[arg(
        long,
        help_heading = "Технические параметры",
        value_enum,
        default_value = "auto"
    )]
    pub can_format: ObdCanFormat,
    /// Фиксировать профиль 0 или 1; без параметра программа подбирает его сама.
    #[arg(long, help_heading = "Технические параметры", value_parser = clap::value_parser!(u8).range(0..=1))]
    pub can_timing_selector: Option<u8>,
    /// Окно сбора OBD-ответов, мс (1–5000).
    #[arg(long, help_heading = "Технические параметры", default_value_t = 1000, value_parser = clap::value_parser!(u64).range(1..=5000))]
    pub discovery_ms: u64,
    /// Предел одного запроса OBD, мс (1–60000).
    #[arg(long, help_heading = "Технические параметры", default_value_t = 3000, value_parser = clap::value_parser!(u64).range(1..=60000))]
    pub timeout_ms: u64,
    /// Подробный обмен в stderr; полезно для отладки.
    #[arg(long)]
    pub trace: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ObdCanFormat {
    Auto,
    Standard,
    Extended,
}

#[derive(Debug, Args)]
pub struct EcuOptions {
    #[command(flatten)]
    pub database: DatabaseOptions,
    /// Встроенный пример с вымышленным блоком, без USB и сервера.
    #[arg(long)]
    pub demo: bool,
    /// Блок: обычно engine; для gateway-list — gateway. Для clear-dtc выбор обязателен.
    #[arg(long, value_enum, conflicts_with_all = ["tx_id", "rx_id", "extended_id"])]
    pub ecu: Option<EcuTarget>,
    /// Ручной CAN ID запроса в hex; только вместе с --rx-id и вместо --ecu.
    #[arg(long, value_parser = parse_hex_id, requires = "rx_id")]
    pub tx_id: Option<u32>,
    /// Ручной CAN ID ответа в hex; только вместе с --tx-id.
    #[arg(long, value_parser = parse_hex_id, requires = "tx_id")]
    pub rx_id: Option<u32>,
    /// 29-битные CAN ID для ручной пары адресов.
    #[arg(long, requires = "tx_id")]
    pub extended_id: bool,
    /// Профиль CAN адаптера: 0 или 1; по умолчанию 0. Это не число бит/с.
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=1))]
    pub can_timing_selector: Option<u8>,
    /// Явно выбрать сессию: 1=обычная, 3=расширенная. Без флага сессия не меняется.
    #[arg(long, value_parser = parse_session)]
    pub session: Option<u8>,
    /// Предел каждого запроса UDS с учётом ожидания ECU, мс (1–60000).
    #[arg(long, default_value_t = 10000, value_parser = clap::value_parser!(u64).range(1..=60000))]
    pub timeout_ms: u64,
    /// Подробный обмен в stderr; полезно для отладки.
    #[arg(long)]
    pub trace: bool,
}

/// Common VAG UDS CAN route candidates, independently confirmed in our capture.
/// These do not apply to K-line/KWP/TP2.0; see research report 23.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum EcuTarget {
    /// Двигатель.
    Engine,
    /// Диагностический шлюз.
    Gateway,
    /// Коробка передач.
    Transmission,
    /// ABS.
    Abs,
    /// Приборная панель.
    Instruments,
    /// Климатическая установка.
    Climate,
    /// Стояночный тормоз.
    ParkingBrake,
    /// Подушки безопасности.
    Airbag,
}

impl EcuTarget {
    pub const fn route(self) -> (u32, u32) {
        match self {
            Self::Engine => (0x7e0, 0x7e8),
            Self::Gateway => (0x710, 0x77a),
            Self::Transmission => (0x7e1, 0x7e9),
            Self::Abs => (0x713, 0x77d),
            Self::Instruments => (0x714, 0x77e),
            Self::Climate => (0x746, 0x7b0),
            Self::ParkingBrake => (0x752, 0x7bc),
            Self::Airbag => (0x715, 0x77f),
        }
    }
}

fn parse_session(value: &str) -> Result<u8, String> {
    match value {
        "1" => Ok(1),
        "3" => Ok(3),
        _ => Err("session must be 1 (default) or 3 (extended diagnostic)".into()),
    }
}
fn parse_hex_u16(value: &str) -> Result<u16, String> {
    u16::try_from(parse_hex_id(value)?).map_err(|_| "expected a 16-bit hex value".into())
}
fn parse_hex_u8(value: &str) -> Result<u8, String> {
    u8::try_from(parse_hex_id(value)?).map_err(|_| "expected an 8-bit hex value".into())
}

#[derive(Debug, Args)]
pub struct QueryOptions {
    /// Скорость UART компьютер–адаптер: 9600, 19200 или 115200; не скорость CAN.
    #[arg(long, default_value_t = 115_200, value_parser = parse_baud)]
    pub baud: u32,
    /// Предел ответа адаптера, мс (1–30000).
    #[arg(long, default_value_t = 750, value_parser = clap::value_parser!(u64).range(1..=30000))]
    pub timeout_ms: u64,
    /// Подробный обмен в stderr; полезно для отладки.
    #[arg(long)]
    pub trace: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum QueryKind {
    Version,
    Identity,
    KlineTest,
    /// Вернуть адаптер в `KMode` после прерванного CAN-обмена.
    KMode,
    BootState,
    Counter,
    AlternateCounter,
}

fn parse_baud(value: &str) -> Result<u32, String> {
    match value {
        "9600" => Ok(9600),
        "19200" => Ok(19200),
        "115200" => Ok(115_200),
        _ => Err("expected 9600, 19200 or 115200".into()),
    }
}

fn parse_hex_id(value: &str) -> Result<u32, String> {
    u32::from_str_radix(value.strip_prefix("0x").unwrap_or(value), 16)
        .map_err(|_| "expected hexadecimal CAN ID".into())
}

pub fn parse_hex(value: &str) -> Result<Vec<u8>, String> {
    let compact: String = value.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if compact.is_empty() || !compact.len().is_multiple_of(2) || !compact.is_ascii() {
        return Err("expected complete hexadecimal bytes, e.g. '4d 07 02 12 34 43 2d'".into());
    }
    (0..compact.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&compact[i..i + 2], 16)
                .map_err(|_| format!("invalid hex byte: {}", &compact[i..i + 2]))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_input_is_strict_and_unicode_safe() {
        assert_eq!(
            parse_hex("4d 07\n02\t12 34 43 2d").unwrap(),
            [0x4d, 7, 2, 0x12, 0x34, 0x43, 0x2d]
        );
        for value in ["", "4", "GG", "😅", "0x4d"] {
            assert!(parse_hex(value).is_err());
        }
    }

    #[test]
    fn supports_device_selection_after_command_and_bounds_timeout() {
        let cli = Cli::try_parse_from([
            "vcds-cli",
            "adapter-version",
            "--device",
            "0403:fa24",
            "--trace",
        ])
        .unwrap();
        assert!(cli.device.is_some());
        assert!(matches!(
            cli.command,
            Some(Command::AdapterVersion {
                timeout_ms: 750,
                trace: true
            })
        ));
        for timeout in ["0", "30001"] {
            assert!(
                Cli::try_parse_from(["vcds-cli", "adapter-version", "--timeout-ms", timeout])
                    .is_err()
            );
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum DetailKind {
    Snapshot,
    Extended,
}
impl From<DetailKind> for vcds_cli::uds::DtcDetailKind {
    fn from(value: DetailKind) -> Self {
        match value {
            DetailKind::Snapshot => Self::Snapshot,
            DetailKind::Extended => Self::Extended,
        }
    }
}
fn parse_dtc_code(value: &str) -> Result<u32, String> {
    let code = parse_hex_id(value)?;
    if code > 0xff_ffff {
        return Err("DTC must fit in 24 bits".into());
    }
    Ok(code)
}

#[derive(Debug, Args)]
pub struct SensorOptions {
    /// При опросе UDS прочитать идентификацию блока даже без базы.
    #[arg(long)]
    pub read_identity: bool,
    #[command(flatten)]
    pub ecu: MonitorEcuOptions,
    /// Экспортированный UDS-каталог JSON с точной ASAM-идентификацией блока.
    #[arg(long)]
    pub catalog: Option<std::path::PathBuf>,
    /// Источники: auto объединяет OBD и каталог; uds работает без OBD discovery.
    #[arg(long, value_enum, default_value = "auto")]
    pub source: SensorSource,
    /// Окно поиска OBD-блоков, миллисекунды.
    #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u64).range(1..=5000))]
    pub discovery_ms: u64,
}
#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum SensorSource {
    Auto,
    Obd,
    Uds,
}
#[derive(Debug, Args)]
pub struct MonitorOptions {
    #[command(flatten)]
    pub sensors: SensorOptions,
    /// Имена через запятую: obd:rpm, uds:имя из JSON-каталога или uds:F40C (DID без базы).
    #[arg(long, value_delimiter = ',', required = true)]
    pub values: Vec<String>,
    /// Период цикла в миллисекундах; просроченные такты пропускаются.
    #[arg(long, default_value_t = 500, value_parser = clap::value_parser!(u64).range(1..=3600000))]
    pub interval_ms: u64,
    /// Завершиться после указанного числа циклов; без флага — до Ctrl-C.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub count: Option<u64>,
    /// Формат потока: сейчас поддерживается JSONL.
    #[arg(long, default_value = "jsonl", value_parser = ["jsonl"])]
    pub format: String,
}

/// Route options without demonstration or session-changing commands.
#[derive(Debug, Args)]
pub struct MonitorEcuOptions {
    #[command(flatten)]
    pub database: DatabaseOptions,
    /// Выбранный блок; по умолчанию двигатель.
    #[arg(long, value_enum, conflicts_with_all = ["tx_id", "rx_id", "extended_id"])]
    pub ecu: Option<EcuTarget>,
    /// Ручной CAN ID запроса в hex, вместе с --rx-id.
    #[arg(long, help_heading = "Технические параметры", value_parser = parse_hex_id, requires = "rx_id")]
    pub tx_id: Option<u32>,
    /// Ручной CAN ID ответа в hex, вместе с --tx-id.
    #[arg(long, help_heading = "Технические параметры", value_parser = parse_hex_id, requires = "tx_id")]
    pub rx_id: Option<u32>,
    /// 29-битная ручная пара адресов.
    #[arg(long, help_heading = "Технические параметры")]
    pub extended_id: bool,
    /// Профиль 0/1: для OBD подбирается автоматически, для чистого UDS по умолчанию 0.
    #[arg(long, help_heading = "Технические параметры", value_parser = clap::value_parser!(u8).range(0..=1))]
    pub can_timing_selector: Option<u8>,
    /// Предел одного запроса OBD/UDS с учётом pending, миллисекунды.
    #[arg(long, default_value_t = 3000, value_parser = clap::value_parser!(u64).range(1..=60000))]
    pub timeout_ms: u64,
    /// Подробный обмен CAN в stderr.
    #[arg(long)]
    pub trace: bool,
}
impl MonitorEcuOptions {
    pub fn diagnostics(&self) -> EcuOptions {
        EcuOptions {
            database: self.database.clone(),
            demo: false,
            ecu: self.ecu,
            tx_id: self.tx_id,
            rx_id: self.rx_id,
            extended_id: self.extended_id,
            can_timing_selector: self.can_timing_selector,
            session: None,
            timeout_ms: self.timeout_ms,
            trace: self.trace,
        }
    }
}

#[derive(Debug, Clone, Args, Default)]
pub struct DatabaseOptions {
    /// SQLite-каталог описаний. По умолчанию target/vcds-database/catalog.sqlite, если существует.
    #[arg(long, conflicts_with = "no_database")]
    pub database: Option<std::path::PathBuf>,
    /// Не использовать SQLite; показывать исходные коды без описаний базы.
    #[arg(long)]
    pub no_database: bool,
    /// Редакция базы (`source_id`). Без флага выбирается единственная редакция.
    #[arg(long)]
    pub database_source: Option<String>,
    /// Код шасси для выбора варианта ASAM, например 4G.
    #[arg(long)]
    pub database_chassis: Option<String>,
}
