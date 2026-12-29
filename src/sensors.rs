//! Named measurement catalog. OEM candidates remain raw until their decoder is verified.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::Path};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Decoder {
    pub bytes: usize,
    pub signed: bool,
    pub scale: f64,
    pub offset: f64,
    pub unit: String,
}
impl Decoder {
    pub fn validate(&self) -> Result<()> {
        ensure!((1..=4).contains(&self.bytes), "decoder length must be 1..4");
        ensure!(
            self.scale.is_finite() && self.offset.is_finite(),
            "non-finite decoder"
        );
        Ok(())
    }
    pub fn decode(&self, data: &[u8]) -> Result<f64> {
        self.validate()?;
        ensure!(
            data.len() == self.bytes,
            "expected {} data bytes, got {}",
            self.bytes,
            data.len()
        );
        let unsigned = data.iter().fold(0_u32, |n, b| (n << 8) | u32::from(*b));
        let number = if self.signed && data[0] & 0x80 != 0 {
            f64::from(unsigned) - 2_f64.powi(i32::try_from(self.bytes * 8)?)
        } else {
            f64::from(unsigned)
        };
        let value = number * self.scale + self.offset;
        ensure!(value.is_finite(), "decoded value is not finite");
        Ok(value)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "protocol", rename_all = "lowercase", deny_unknown_fields)]
pub enum Query {
    Obd { pid: u8 },
    Uds { did: u16 },
}
impl Query {
    pub fn bytes(&self) -> Vec<u8> {
        match self {
            Self::Obd { pid } => vec![1, *pid],
            Self::Uds { did } => {
                let [a, b] = did.to_be_bytes();
                vec![0x22, a, b]
            }
        }
    }
    pub fn metadata(&self) -> serde_json::Value {
        match self {
            Self::Obd { pid } => {
                serde_json::json!({"protocol":"obd","service":"01","pid":format!("{pid:02X}")})
            }
            Self::Uds { did } => {
                serde_json::json!({"protocol":"uds","service":"22","did":format!("{did:04X}")})
            }
        }
    }
    pub const fn source(&self) -> &'static str {
        match self {
            Self::Obd { .. } => "obd",
            Self::Uds { .. } => "uds",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Sensor {
    pub parameter: String,
    pub label: String,
    pub entry_id: String,
    pub query: Query,
    pub decoder: Option<Decoder>,
    /// The importing party must have verified the exact variant and decoder.
    pub decoder_verified: bool,
    #[serde(default)]
    pub provenance: serde_json::Value,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub revision: String,
    pub asam_id: String,
    pub asam_version: String,
    pub sensors: Vec<Sensor>,
}
impl Catalog {
    pub fn load(path: &Path) -> Result<Self> {
        let catalog: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        ensure!(
            !catalog.revision.is_empty()
                && !catalog.asam_id.is_empty()
                && !catalog.asam_version.is_empty(),
            "catalog requires revision and exact ASAM identity/version"
        );
        let mut names = BTreeSet::new();
        let mut ids = BTreeSet::new();
        for sensor in &catalog.sensors {
            ensure!(
                !sensor.parameter.is_empty()
                    && !sensor.parameter.contains([',', ':'])
                    && !sensor.entry_id.is_empty(),
                "invalid parameter/entry name"
            );
            ensure!(
                names.insert(&sensor.parameter) && ids.insert(&sensor.entry_id),
                "duplicate catalog parameter/entry"
            );
            ensure!(
                matches!(sensor.query, Query::Uds { .. }),
                "external catalog must contain UDS entries"
            );
            ensure!(
                sensor.decoder.is_some() == sensor.decoder_verified,
                "unverified decoders must be omitted, not used speculatively"
            );
            if let Some(decoder) = &sensor.decoder {
                decoder.validate()?;
            }
        }
        Ok(catalog)
    }
}

pub const OBD_REVISION: &str = "obd-mode01-v1";
pub fn obd_catalog() -> Vec<Sensor> {
    [
        ("rpm", "Обороты двигателя", 0x0c, 2, 0.25, 0., "rpm"),
        (
            "coolant-temp",
            "Температура охлаждающей жидкости",
            0x05,
            1,
            1.,
            -40.,
            "°C",
        ),
        ("speed", "Скорость автомобиля", 0x0d, 1, 1., 0., "km/h"),
        (
            "intake-temp",
            "Температура воздуха на впуске",
            0x0f,
            1,
            1.,
            -40.,
            "°C",
        ),
        ("maf", "Массовый расход воздуха", 0x10, 2, 0.01, 0., "g/s"),
        (
            "rail-pressure",
            "Давление в топливной рампе",
            0x23,
            2,
            0.1,
            0.,
            "bar",
        ),
        (
            "oil-temp",
            "Температура масла двигателя",
            0x5c,
            1,
            1.,
            -40.,
            "°C",
        ),
        (
            "ambient-temp",
            "Температура наружного воздуха",
            0x46,
            1,
            1.,
            -40.,
            "°C",
        ),
        (
            "manifold-pressure",
            "Абсолютное давление во впуске",
            0x0b,
            1,
            1.,
            0.,
            "kPa",
        ),
        (
            "barometric-pressure",
            "Атмосферное давление",
            0x33,
            1,
            1.,
            0.,
            "kPa",
        ),
        ("voltage", "Напряжение блока", 0x42, 2, 0.001, 0., "V"),
    ]
    .into_iter()
    .map(|(name, label, pid, bytes, scale, offset, unit)| Sensor {
        parameter: name.into(),
        label: label.into(),
        entry_id: format!("obd.mode01.{name}"),
        query: Query::Obd { pid },
        decoder: Some(Decoder {
            bytes,
            signed: false,
            scale,
            offset,
            unit: unit.into(),
        }),
        decoder_verified: true,
        provenance: serde_json::Value::Null,
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[allow(clippy::float_cmp)] // These fixed vectors have exact expected results.
    fn standard_vectors_and_exact_lengths() {
        let sensors = obd_catalog();
        assert_eq!(
            sensors[0]
                .decoder
                .as_ref()
                .unwrap()
                .decode(&[0x0c, 0xb0])
                .unwrap(),
            812.
        );
        assert_eq!(
            sensors[1].decoder.as_ref().unwrap().decode(&[127]).unwrap(),
            87.
        );
        assert!(sensors[0].decoder.as_ref().unwrap().decode(&[12]).is_err());
        let signed = Decoder {
            bytes: 2,
            signed: true,
            scale: 0.1,
            offset: 0.,
            unit: "x".into(),
        };
        assert_eq!(signed.decode(&[0xff, 0x9c]).unwrap(), -10.);
    }
}
