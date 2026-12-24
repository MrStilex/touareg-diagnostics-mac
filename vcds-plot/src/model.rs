use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

pub const SEGMENTS: u64 = 32;
#[derive(Debug, Deserialize)]
pub struct Measurement {
    schema_version: u32,
    #[serde(rename = "type")]
    kind: String,
    pub session_id: String,
    sequence: u64,
    request_monotonic_ms: f64,
    pub parameter: String,
    label: Option<String>,
    pub unit: Option<String>,
    status: String,
    value: Value,
    ecu: Value,
    route: Value,
    request: Value,
    catalog: Value,
    origin: String,
    error: Option<Value>,
}
impl Measurement {
    pub fn parse(line: &str) -> Result<Self> {
        let record: Self = serde_json::from_str(line)?;
        ensure!(
            record.schema_version == 1 && record.kind == "measurement",
            "expected measurement schema v1"
        );
        ensure!(
            !record.session_id.is_empty() && !record.parameter.is_empty(),
            "empty session/parameter"
        );
        ensure!(
            record.request_monotonic_ms.is_finite() && record.request_monotonic_ms >= 0.,
            "invalid monotonic time"
        );
        ensure!(
            matches!(record.status.as_str(), "ok" | "raw" | "error"),
            "invalid status"
        );
        ensure!(
            matches!(record.origin.as_str(), "vehicle" | "fixture" | "synthetic"),
            "invalid origin"
        );
        ensure!(
            record.ecu["id"].as_str().is_some()
                && record.catalog["entry_id"].as_str().is_some()
                && record.catalog["revision"].as_str().is_some(),
            "missing ECU/catalog identity"
        );
        ensure!(
            record.route.is_object()
                && matches!(record.request["protocol"].as_str(), Some("obd" | "uds")),
            "missing route/protocol"
        );
        if record.status == "ok" {
            ensure!(
                !record.value.is_null() && record.error.is_none(),
                "invalid successful value"
            );
        } else {
            ensure!(
                record.value.is_null(),
                "failed/raw measurement must have null value"
            );
        }
        if record.status == "error" {
            ensure!(record.error.is_some(), "error details missing");
        }
        Ok(record)
    }
    fn key(&self) -> String {
        // Same label/name does not make two ECU routes or catalog revisions interchangeable.
        json!([
            self.session_id,
            self.ecu,
            self.route,
            self.request,
            self.catalog,
            self.parameter,
            self.unit,
            self.origin
        ])
        .to_string()
    }
}
#[derive(Clone, Debug)]
pub struct Point {
    pub x: f64,
    pub y: f64,
    pub segment: u64,
}
pub struct Series {
    pub panel: String,
    pub title: String,
    pub points: VecDeque<Point>,
    segment: u64,
    broken: bool,
}
#[derive(Default)]
struct Session {
    sequence: Option<u64>,
    time: f64,
}
pub struct Model {
    pub series: BTreeMap<String, Series>,
    sessions: BTreeMap<String, Session>,
    pub warnings: VecDeque<String>,
    pub rows: u64,
    pub numeric: u64,
    pub gaps: u64,
    pub invalid: u64,
    pub pruned: u64,
    pub window: f64,
    pub max_points: usize,
    filter: Vec<String>,
}
impl Model {
    pub fn new(window: f64, max_points: usize, filter: Vec<String>) -> Self {
        Self {
            series: BTreeMap::new(),
            sessions: BTreeMap::new(),
            warnings: VecDeque::new(),
            rows: 0,
            numeric: 0,
            gaps: 0,
            invalid: 0,
            pruned: 0,
            window,
            max_points,
            filter,
        }
    }
    pub fn warn(&mut self, message: String) {
        self.warnings.push_back(message);
        while self.warnings.len() > 12 {
            self.warnings.pop_front();
        }
    }
    pub fn invalid(&mut self, message: String) {
        self.invalid += 1;
        for series in self.series.values_mut() {
            series.broken = true;
        }
        self.warn(message);
    }
    pub fn accept(&mut self, record: &Measurement) -> Result<()> {
        self.rows += 1;
        let x = record.request_monotonic_ms / 1000.;
        ensure!(
            self.sessions.contains_key(&record.session_id) || self.sessions.len() < 16,
            "session limit (16) exceeded"
        );
        let session = self.sessions.entry(record.session_id.clone()).or_default();
        if let Some(previous) = session.sequence {
            ensure!(
                record.sequence > previous && x >= session.time,
                "sequence/time moved backwards in session {}",
                record.session_id
            );
            if record.sequence != previous + 1 {
                for series in self.series.values_mut() {
                    series.broken = true;
                }
                self.gaps += 1;
            }
        }
        session.sequence = Some(record.sequence);
        session.time = x;
        let name = format!(
            "{}:{}",
            record.request["protocol"].as_str().unwrap(),
            record.parameter
        );
        self.prune(&record.session_id, x);
        if !self.filter.is_empty()
            && !self
                .filter
                .iter()
                .any(|v| v == &record.parameter || v == &name)
        {
            return Ok(());
        }
        let key = record.key();
        ensure!(
            self.series.contains_key(&key) || self.series.len() < 64,
            "series limit (64) exceeded; select fewer --values"
        );
        let panel = json!([record.session_id, record.unit]).to_string();
        let title = format!(
            "{} · {} · {} [{}]",
            record.ecu["id"].as_str().unwrap(),
            record.label.as_deref().unwrap_or(&record.parameter),
            name,
            record.origin
        );
        let series = self.series.entry(key).or_insert_with(|| Series {
            panel,
            title,
            points: VecDeque::new(),
            segment: 0,
            broken: false,
        });
        if record.status == "ok"
            && let Some(y) = record.value.as_f64().filter(|v| v.is_finite())
        {
            if series.broken {
                series.segment += 1;
                series.broken = false;
            }
            series.points.push_back(Point {
                x,
                y,
                segment: series.segment,
            });
            while series.points.len() > self.max_points
                || series
                    .points
                    .front()
                    .is_some_and(|p| p.segment + SEGMENTS <= series.segment)
            {
                series.points.pop_front();
                self.pruned += 1;
            }
            self.numeric += 1;
        } else {
            series.broken = true;
            self.gaps += 1;
            self.warn(format!(
                "{name}: {}{}",
                record.status,
                record
                    .error
                    .as_ref()
                    .map_or_else(String::new, |e| format!(" — {e}"))
            ));
        }
        Ok(())
    }
    fn prune(&mut self, session: &str, now: f64) {
        for series in self.series.values_mut() {
            // Panel is a JSON pair: session identity and unit.
            let panel: Value = serde_json::from_str(&series.panel).expect("internal panel key");
            if panel[0].as_str() != Some(session) {
                continue;
            }
            while series
                .points
                .front()
                .is_some_and(|p| p.x < now - self.window)
            {
                series.points.pop_front();
                self.pruned += 1;
            }
        }
    }
    pub fn summary(&self) -> Value {
        json!({"rows":self.rows,"numeric":self.numeric,"gaps":self.gaps,"invalid":self.invalid,"series":self.series.len(),"retained_points":self.series.values().map(|s|s.points.len()).sum::<usize>(),"pruned":self.pruned,"window_seconds":self.window,"warnings":self.warnings})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(sequence: u64, t: f64) -> Value {
        let mut v: Value = serde_json::from_str(
            include_str!("../../docs/examples/monitor-v1.jsonl")
                .lines()
                .next()
                .unwrap(),
        )
        .unwrap();
        v["sequence"] = json!(sequence);
        v["request_monotonic_ms"] = json!(t * 1000.);
        v
    }
    fn add(model: &mut Model, v: &Value) {
        model
            .accept(&Measurement::parse(&v.to_string()).unwrap())
            .unwrap();
    }
    #[test]
    fn gaps_and_window_use_measurement_time_not_arrival() {
        let mut model = Model::new(60., 100, vec![]);
        add(&mut model, &sample(0, 0.));
        add(&mut model, &sample(1, 10.));
        let mut bad = sample(2, 15.);
        bad["status"] = json!("error");
        bad["value"] = Value::Null;
        bad["error"] = json!({"kind":"timeout","message":"test"});
        add(&mut model, &bad);
        add(&mut model, &sample(3, 20.));
        let points = &model.series.values().next().unwrap().points;
        assert_eq!(
            points.iter().map(|p| p.segment).collect::<Vec<_>>(),
            [0, 0, 1]
        );
        add(&mut model, &sample(4, 75.));
        assert_eq!(model.series.values().next().unwrap().points.len(), 2);
        assert_eq!(model.gaps, 1);
    }
    #[test]
    fn source_route_catalog_and_session_remain_distinct() {
        let mut model = Model::new(60., 100, vec![]);
        add(&mut model, &sample(0, 0.));
        let mut other = sample(1, 1.);
        other["catalog"]["revision"] = json!("other");
        add(&mut model, &other);
        let mut session = sample(0, 0.);
        session["session_id"] = json!("new-session");
        add(&mut model, &session);
        assert_eq!(model.series.len(), 3);
        assert!(
            model
                .accept(&Measurement::parse(&sample(0, 0.).to_string()).unwrap())
                .is_err()
        );
    }
    #[test]
    fn null_unknown_versions_and_unbounded_history_are_rejected_or_limited() {
        let mut model = Model::new(60., 3, vec![]);
        for i in 0..10 {
            add(&mut model, &sample(i, f64::from(u32::try_from(i).unwrap())));
        }
        assert_eq!(model.series.values().next().unwrap().points.len(), 3);
        let mut invalid = sample(10, 10.);
        invalid["schema_version"] = json!(2);
        assert!(Measurement::parse(&invalid.to_string()).is_err());
        invalid["schema_version"] = json!(1);
        invalid["value"] = Value::Null;
        assert!(Measurement::parse(&invalid.to_string()).is_err());
    }
}
