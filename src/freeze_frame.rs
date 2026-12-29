//! Fixed-size VW526 environmental records from the exact ECU families observed on the car.
use serde_json::{Value, json};

pub fn decode(asam: &str, version: &str, mut data: &[u8]) -> Vec<Value> {
    let engine = (asam, version) == ("EV_ECM30TDI0117P0907401G", "001004");
    let gateway = (asam, version) == ("EV_GatewVW526UDS", "001006");
    let climate = (asam, version) == ("EV_AirCondiFront", "004001");
    if !engine && !gateway && !climate {
        return Vec::new();
    }

    let mut records = Vec::new();
    while let Some((&number, rest)) = data.split_first() {
        let size = match number {
            1 => 2,
            2 => 10,
            0x70 if engine => 9,
            0x70 if gateway => 6,
            _ => break,
        };
        let Some(bytes) = rest.get(..size) else { break };
        let fields = match number {
            1 => json!({"priority":bytes[0],"occurrences":bytes[1]}),
            2 => {
                let km = u32::from_be_bytes([0, bytes[1], bytes[2], bytes[3]]);
                json!({"aging_counter":bytes[0],"mileage_km":km})
            }
            0x70 if engine => json!({
                "rpm":f64::from(u16::from_be_bytes([bytes[0],bytes[1]]))*0.25,
                "load_pct":f64::from(bytes[2])*100.0/255.0,
                "speed_km_h":bytes[3],
                "coolant_c":i16::from(bytes[4])-40,
                "intake_c":i16::from(bytes[5])-40,
                "barometer_mbar":u16::from(bytes[6])*10,
                "terminal_30_v":f64::from(u16::from_be_bytes([bytes[7],bytes[8]]))*0.001
            }),
            _ => json!({
                "terminal_30_v":f64::from(bytes[0])*0.1,
                "terminal_15_v":f64::from(bytes[1])*0.1,
                "gateway_temperature_c":i16::from(bytes[2])-80
            }),
        };
        records.push(json!({"record":format!("{number:02X}"),"fields":fields}));
        data = &rest[size..];
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn climate_common_records_stop_before_unknown_tail() {
        let data = [1, 6, 133, 2, 231, 0, 0x30, 0x39, 0, 0, 0, 0, 0, 0, 0x71];
        let records = decode("EV_AirCondiFront", "004001", &data);
        assert_eq!(
            records,
            vec![
                json!({"record":"01","fields":{"priority":6,"occurrences":133}}),
                json!({"record":"02","fields":{"aging_counter":231,"mileage_km":12345}}),
            ]
        );
        assert_eq!(decode("EV_AirCondiFront", "004001", &data[..13]).len(), 1);
        assert!(decode("EV_AirCondiFront", "004002", &data).is_empty());
        assert!(decode("EV_AirCondiFront", "004001", &[0x70; 10]).is_empty());
    }

    #[test]
    fn engine_extended_frame_decodes_fixed_records_before_dynamic_tail() {
        let raw = [
            1, 2, 1, 2, 255, 0, 0x30, 0x39, 0, 0, 0, 0, 0, 0, 0x70, 0x0c, 0x80, 0x33, 0, 0x51,
            0x3f, 0x64, 0x36, 0xb0, 0x71, 0x20,
        ];
        let frames = decode("EV_ECM30TDI0117P0907401G", "001004", &raw);
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[1]["fields"]["mileage_km"], 12345);
        assert_eq!(frames[2]["fields"]["rpm"], 800.0);
        assert_eq!(frames[2]["fields"]["terminal_30_v"], 14.0);
        assert_eq!(
            decode("EV_ECM30TDI0117P0907401G", "001004", &raw[..18]).len(),
            2
        );
        assert!(decode("EV_ECM30TDI0117P0907401G", "001008", &raw).is_empty());
    }
}
