use vcds_cli::{
    can::{CanConfiguration, CanFrame},
    commands::{CATALOG, Reply, Request},
    hc::{decode_frame, encode_request},
    kline,
};

fn unhex(value: &str) -> Vec<u8> {
    (0..value.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&value[i..i + 2], 16).unwrap())
        .collect()
}
fn vector(name: &str) -> Vec<u8> {
    let line = include_str!("fixtures/cpu-wire.txt")
        .lines()
        .find(|line| line.starts_with(&format!("{name} ")))
        .unwrap();
    unhex(line.split_once(' ').unwrap().1)
}

#[test]
fn standard_and_extended_can_match_cpu_wire_but_fix_decoder_bit_loss() {
    for (name, id, extended, state) in [
        ("can-encode-std", 0x7e0, false, [0; 16]),
        (
            "can-encode-ext",
            0x18db_f110,
            true,
            std::array::from_fn(|i| u8::try_from(i).unwrap()),
        ),
    ] {
        let frame = CanFrame {
            id,
            extended,
            data: (1..=8).collect(),
        };
        let request = frame.request(0x1234, &state).unwrap();
        assert_eq!(request.frame().unwrap(), vector(name));
        let mut receive = request.payload().unwrap();
        receive[0] = 0xb7;
        assert_eq!(
            CanFrame::from_response(&receive, &state).unwrap(),
            (frame, 0x1234)
        );
    }
}

#[test]
fn rejects_invalid_can_ids_lengths_and_rtr() {
    for (id, extended, data) in [
        (0x800, false, vec![]),
        (0x2000_0000, true, vec![]),
        (0, false, vec![0; 9]),
    ] {
        assert!(
            CanFrame { id, extended, data }
                .request(0, &[0; 16])
                .is_err()
        );
    }
    for length in 0..17 {
        assert!(CanFrame::from_response(&vec![0; length], &[0; 16]).is_err());
    }
    for dlc in [9, 15, 0x40] {
        let mut payload = vec![0xb7];
        payload.extend_from_slice(&[0; 16]);
        payload[6] = dlc;
        assert!(CanFrame::from_response(&payload, &[0; 16]).is_err());
    }
}

#[test]
fn kline_initialization_and_raw_ecu_frames_match_cpu() {
    assert_eq!(
        Request::SlowInit {
            address: 3,
            timing: 25
        }
        .frame()
        .unwrap(),
        vector("slow-init-ok")
    );
    assert_eq!(
        Request::LineBaud(10400).frame().unwrap(),
        vector("turbo-ok")
    );
    assert_eq!(
        kline::kwp_request(0x33, 0xf1, &[0x22, 0xf1, 0x90]).unwrap(),
        vector("raw-kwp-encode")
    );
    assert_eq!(
        kline::iso9141_request(0xf1, &[1, 0x0c]).unwrap(),
        vector("raw-iso9141-encode")
    );
    assert_eq!(kline::kw71_block(1, &[9]).unwrap(), vector("raw-kwp71-ok"));
    for name in ["raw-kwp-encode", "raw-iso9141-encode"] {
        let mut bytes = vector(name);
        kline::verify_sum(&bytes).unwrap();
        bytes[2] ^= 1;
        assert!(kline::verify_sum(&bytes).is_err());
    }
}

#[test]
fn strict_parser_rejects_host_truncation_bug() {
    // The CPU accepted this truncated frame because its prefix XOR is zero.
    assert!(decode_frame(&[0x4d, 7, 2, 0x48]).is_err());
    assert!(
        Request::SlowInit {
            address: 3,
            timing: 25
        }
        .parse_response(&[0x84])
        .is_err()
    );
    assert_eq!(
        Request::SlowInit {
            address: 3,
            timing: 25
        }
        .parse_response(&[0x84, 0xa0, 0x28, 0, 0, 8, 8])
        .unwrap(),
        Reply::SlowInit {
            baud: 10400,
            keywords: [8, 8]
        }
    );
    for status in [0, 3, 4, 9] {
        assert!(
            Request::SlowInit {
                address: 3,
                timing: 25
            }
            .parse_response(&[0xff, status])
            .is_err()
        );
    }
}

#[test]
fn complete_command_catalog_has_checked_encoders() {
    let requests = [
        Request::EnterBootloader,
        Request::Version,
        Request::ChangeHostBaud115200,
        Request::Identity,
        Request::Reset,
        Request::Eligibility {
            subtype: 0,
            opaque: [0; 8],
        },
        Request::ReadConfiguration { page: 0 },
        Request::WriteConfiguration {
            page: 0,
            opaque: [0; 40],
        },
        Request::ReadBoot,
        Request::SetBoot(0),
        Request::Counter,
        Request::AlternateCounter,
        Request::SetCounter(0),
        Request::ProtectedCounter,
        Request::KLineTest,
        Request::SlowInit {
            address: 0x33,
            timing: 25,
        },
        Request::LineBaud(10400),
        Request::FastInit {
            first: 25,
            second: 25,
        },
        Request::Echo10400,
        Request::KMode,
        Request::CanReset,
        Request::CanBegin,
        Request::CanTiming { selector: 1 },
        Request::CanMask {
            bank: 0,
            bytes: [0xfe, 0, 0],
        },
        Request::CanFilter {
            filter: 0,
            bytes: [0xfc, 0, 0],
        },
        Request::CanBuffer { bank: 0, value: 4 },
        Request::CanState {
            iv: [0; 8],
            ciphertext: [0; 16],
        },
        Request::CanTransmit([0; 16]),
        Request::ReadText,
        Request::HostAck,
    ];
    let mut observed = Vec::new();
    for request in requests {
        let payload = request.payload().unwrap();
        let frame = request.frame().unwrap();
        assert_eq!(&frame[2..frame.len() - 1], payload);
        assert_eq!(frame.iter().fold(0_u8, |a, b| a ^ b), 0);
        observed.push(payload[0]);
    }
    observed.sort_unstable();
    observed.dedup();
    assert_eq!(
        observed,
        CATALOG.iter().map(|entry| entry.0).collect::<Vec<_>>()
    );
}

#[test]
fn invalid_fields_are_rejected_instead_of_truncated() {
    // CPU intentionally truncated mask/filter arguments to bytes; bank 0x12 is invalid hardware configuration.
    assert_eq!(
        encode_request(&[0xb3, 0x12, 0x34, 0x56, 0x78, 0]).unwrap(),
        vector("mask-ok")
    );
    assert_eq!(
        encode_request(&[0xb4, 0x12, 0x34, 0x56, 0x78, 0]).unwrap(),
        vector("filter-ok")
    );
    assert!(
        Request::CanMask {
            bank: 0x12,
            bytes: [0; 3]
        }
        .frame()
        .is_err()
    );
    assert!(
        Request::CanFilter {
            filter: 6,
            bytes: [0; 3]
        }
        .frame()
        .is_err()
    );
    assert!(Request::ReadConfiguration { page: 8 }.frame().is_err());
    assert!(
        Request::WriteConfiguration {
            page: 4,
            opaque: [0; 40]
        }
        .frame()
        .is_err()
    );
    assert!(encode_request(&[0; 81]).is_err());
    assert_eq!(encode_request(&[0; 80]).unwrap().len(), 83);
}

#[test]
fn can_configuration_matches_observed_setup_sequence() {
    let config = CanConfiguration {
        timing_selector: 1,
        masks: [[0xfe, 0, 0]; 2],
        filters: [[0xfc, 0, 0]; 6],
        buffers: [4, 0],
    };
    let payloads: Vec<_> = config
        .requests()
        .unwrap()
        .iter()
        .map(|request| request.payload().unwrap())
        .collect();
    assert_eq!(payloads.len(), 13);
    assert_eq!(
        &payloads[..3],
        [vec![0xb0], vec![0xb1], vec![0xb2, 1, 0xb8, 5]]
    );
    assert_eq!(&payloads[11..], [vec![0xb5, 0, 4], vec![0xb5, 1, 0]]);
}
