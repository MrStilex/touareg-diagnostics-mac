use crate::{
    consume,
    input::Event,
    model::{Model, SEGMENTS},
};
use eframe::egui;
use liveplot::{LivePlotPanel, PlotPoint, PlotSink, Trace, channel_plot};
use std::{
    collections::BTreeMap,
    sync::mpsc::{Receiver, TryRecvError},
    time::Duration,
};

struct Panel {
    plot: LivePlotPanel,
    sink: PlotSink,
    traces: BTreeMap<(String, u64), Trace>,
    series_ids: BTreeMap<String, usize>,
}
impl Panel {
    fn new(model: &Model) -> Self {
        let (sink, rx) = channel_plot();
        let mut plot = LivePlotPanel::new(rx);
        plot.traces_data.max_points = model.max_points;
        for scope in plot.liveplot_panel.get_data_mut() {
            scope.time_window = model.window;
            scope.y_axis.auto_fit = true;
            // Input is monotonic seconds, not Unix timestamps or arrival time.
            scope.x_axis.axis_type = liveplot::data::scope::AxisType::Value(
                liveplot::data::scope::ValueFormat::default(),
            );
            scope.x_axis.name = Some("Seconds from session start".into());
            scope.x_axis.set_unit(Some("s".into()));
            scope.x_axis.show_label = true;
        }
        Self {
            plot,
            sink,
            traces: BTreeMap::new(),
            series_ids: BTreeMap::new(),
        }
    }
    fn sync(&mut self, panel: &str, model: &Model) {
        let mut active = BTreeMap::<(String, u64), Vec<PlotPoint>>::new();
        for (key, series) in &model.series {
            if series.panel != panel {
                continue;
            }
            let next_id = self.series_ids.len() + 1;
            let series_id = *self.series_ids.entry(key.clone()).or_insert(next_id);
            for point in &series.points {
                let slot = (key.clone(), point.segment % SEGMENTS);
                self.traces.entry(slot.clone()).or_insert_with(|| {
                    // Fixed slots bound library trace IDs, even across indefinitely many gaps.
                    self.sink.create_trace(
                        format!("{} · {} · part {}", series.title, series_id, slot.1 + 1),
                        None,
                    )
                });
                active.entry(slot).or_default().push(PlotPoint {
                    x: point.x,
                    y: point.y,
                });
            }
        }
        for (key, trace) in &self.traces {
            let _ = self
                .sink
                .set_data(trace, active.remove(key).unwrap_or_default());
        }
        // Consume even if a scrolled-off panel is not painted this frame.
        let new_traces = self.plot.traces_data.update();
        if let Some(scope) = self.plot.liveplot_panel.get_data_mut().first_mut() {
            scope.trace_order.extend(new_traces);
        }
        let identity: serde_json::Value = serde_json::from_str(panel).expect("internal panel key");
        for scope in self.plot.liveplot_panel.get_data_mut() {
            scope
                .y_axis
                .set_unit(identity[1].as_str().map(str::to_owned));
        }
        self.plot.liveplot_panel.update_data(&self.plot.traces_data);
    }
}
struct App {
    model: Model,
    receiver: Receiver<Event>,
    panels: BTreeMap<String, Panel>,
    ended: bool,
    paused: bool,
    dirty: bool,
}
impl App {
    fn ingest(&mut self) {
        for _ in 0..512 {
            match self.receiver.try_recv() {
                Ok(event) => {
                    self.dirty = true;
                    if !consume(&mut self.model, event) {
                        self.ended = true;
                        break;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.ended = true;
                    break;
                }
            }
        }
        if self.dirty && !self.paused {
            for series in self.model.series.values() {
                self.panels
                    .entry(series.panel.clone())
                    .or_insert_with(|| Panel::new(&self.model));
            }
            for (key, panel) in &mut self.panels {
                panel.sync(key, &self.model);
            }
            self.dirty = false;
        }
    }
    fn display(&mut self, ui: &mut egui::Ui) {
        ui.heading("VCDS · параметры автомобиля");
        ui.horizontal(|ui| {
            if ui
                .button(if self.paused {
                    "Продолжить"
                } else {
                    "Пауза графика"
                })
                .clicked()
            {
                self.paused = !self.paused;
                self.dirty = true;
            }
            ui.label(if self.ended {
                "Поток завершён — история доступна"
            } else {
                "Читаем JSONL"
            });
            ui.label(format!(
                "Окно: {} с · точек: {} · разрывов: {} · некорректных строк: {}",
                self.model.window, self.model.numeric, self.model.gaps, self.model.invalid
            ));
        });
        ui.small("Время измерений, не время получения. Разные единицы и сессии — отдельные панели. Пауза не останавливает сбор.");
        if !self.model.warnings.is_empty() {
            egui::CollapsingHeader::new("Ошибки / raw / нечисловые значения")
                .default_open(false)
                .show(ui, |ui| {
                    for warning in &self.model.warnings {
                        ui.colored_label(egui::Color32::from_rgb(255, 180, 90), warning);
                    }
                });
        }
        if self.panels.is_empty() {
            ui.label("Ожидаем измерения. Подайте JSONL через pipe или укажите файл.");
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            for (key, panel) in &mut self.panels {
                let identity: serde_json::Value =
                    serde_json::from_str(key).expect("internal panel key");
                ui.push_id(key, |ui| {
                    ui.separator();
                    ui.label(format!(
                        "{} · сессия {}",
                        identity[1].as_str().unwrap_or("без единицы"),
                        identity[0].as_str().unwrap()
                    ));
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), 350.),
                        egui::Sense::hover(),
                    );
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    panel.plot.update_embedded(&mut child);
                });
            }
        });
    }
}
impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.ingest();
        egui::CentralPanel::default().show(ui, |ui| self.display(ui));
        ui.request_repaint_after(Duration::from_millis(50));
    }
}
pub fn run(model: Model, receiver: Receiver<Event>) -> eframe::Result<()> {
    eframe::run_native(
        "VCDS Plot",
        eframe::NativeOptions {
            renderer: eframe::Renderer::Glow,
            viewport: egui::ViewportBuilder::default().with_inner_size([1150., 800.]),
            ..Default::default()
        },
        Box::new(move |cc| {
            let mut fonts = egui::FontDefinitions::default();
            egui_phosphor_icons::add_fonts(&mut fonts);
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .push("phosphor-icons".into());
            cc.egui_ctx.set_fonts(fonts);
            Ok(Box::new(App {
                model,
                receiver,
                panels: BTreeMap::new(),
                ended: false,
                paused: false,
                dirty: false,
            }))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn liveplot_panels_render_without_display_server() {
        let mut model = Model::new(60., 1000, vec![]);
        for line in include_str!("../../docs/examples/monitor-v1.jsonl").lines() {
            model
                .accept(&crate::model::Measurement::parse(line).unwrap())
                .unwrap();
        }
        let (_tx, receiver) = std::sync::mpsc::channel();
        let mut app = App {
            model,
            receiver,
            panels: BTreeMap::new(),
            ended: true,
            paused: false,
            dirty: true,
        };
        app.ingest();
        assert!(!app.panels.is_empty());
        assert!(app.panels.values_mut().any(|panel| {
            panel
                .plot
                .liveplot_panel
                .get_data_mut()
                .iter()
                .any(|scope| !scope.trace_order.is_empty())
        }));
        for panel in app.panels.values_mut() {
            for scope in panel.plot.liveplot_panel.get_data_mut() {
                if !scope.trace_order.is_empty() {
                    assert!(
                        scope.y_axis.bounds.0 <= 812. && scope.y_axis.bounds.1 >= 812.,
                        "data must be visible without manual Fit Y"
                    );
                }
            }
        }
        let ctx = egui::Context::default();
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1150., 800.),
                )),
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| app.display(ui));
            },
        );
        assert!(!output.shapes.is_empty());
        output.drop_without_applying_deltas();
    }
}
