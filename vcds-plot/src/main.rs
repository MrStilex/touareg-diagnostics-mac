mod gui;
mod input;
mod model;
use anyhow::{Result, ensure};
use clap::Parser;
use std::{
    io::{self, BufReader},
    path::PathBuf,
    sync::mpsc,
};

#[derive(Parser)]
#[command(
    version,
    about = "Графики измерений vcds-cli: JSONL → окно liveplot/egui",
    after_help = "ПРИМЕРЫ:\n  vcds-cli monitor --values rpm,coolant-temp | vcds-plot --window 60\n  vcds-plot session.jsonl --values rpm\n  vcds-plot session.jsonl --check\n\nПо умолчанию читает stdin. USB не открывает. Ошибки/raw — разрывы, не нули."
)]
struct Options {
    /// Файл JSONL; без аргумента — stdin.
    input: Option<PathBuf>,
    /// Ширина окна в секундах времени измерений.
    #[arg(long, default_value_t = 60.)]
    window: f64,
    /// Выбрать имена через запятую; разрешён префикс `obd:` или `uds:`.
    #[arg(long, value_delimiter = ',')]
    values: Vec<String>,
    /// Максимум точек на один ряд, дополнительно к временному окну.
    #[arg(long,default_value_t=10000,value_parser=clap::value_parser!(u32).range(100..=200000))]
    max_points: u32,
    /// Проверить поток и вывести сводку JSON без графического окна.
    #[arg(long)]
    check: bool,
}
fn consume(model: &mut model::Model, event: input::Event) -> bool {
    match event {
        input::Event::Record(row) => {
            if let Err(error) = model.accept(&row) {
                model.invalid(error.to_string());
            }
        }
        input::Event::Invalid(error) => model.invalid(error),
        input::Event::End => return false,
    }
    true
}
fn main() -> Result<()> {
    let options = Options::parse();
    ensure!(
        options.window.is_finite() && options.window > 0. && options.window <= 86400.,
        "--window must be between 0 and 86400 seconds"
    );
    let reader: Box<dyn io::BufRead + Send> = if let Some(path) = options.input {
        Box::new(BufReader::new(std::fs::File::open(path)?))
    } else {
        Box::new(BufReader::new(io::stdin()))
    };
    let mut model = model::Model::new(
        options.window,
        usize::try_from(options.max_points)?,
        options.values,
    );
    if options.check {
        input::read(reader, |event| consume(&mut model, event));
        println!("{}", model.summary());
        ensure!(model.invalid == 0, "input contains invalid records");
        return Ok(());
    }
    let (tx, rx) = mpsc::sync_channel(1024);
    std::thread::spawn(move || input::read(reader, |event| tx.send(event).is_ok()));
    gui::run(model, rx).map_err(|e| anyhow::anyhow!("graphical viewer: {e}"))
}
