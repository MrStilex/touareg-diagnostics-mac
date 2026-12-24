use crate::model::Measurement;
use std::io::{BufRead, Read};

pub enum Event {
    Record(Box<Measurement>),
    Invalid(String),
    End,
}
/// Bounded lines as well as a bounded GUI queue: a malformed pipe cannot grow RAM indefinitely.
pub fn read(mut input: impl BufRead, mut send: impl FnMut(Event) -> bool) {
    const LIMIT: u64 = 1_048_576;
    let mut number = 0_u64;
    loop {
        let mut bytes = Vec::new();
        let result = (&mut input).take(LIMIT + 1).read_until(b'\n', &mut bytes);
        number += 1;
        match result {
            Ok(0) => {
                send(Event::End);
                return;
            }
            Ok(_) if bytes.len() > usize::try_from(LIMIT).unwrap() => {
                send(Event::Invalid(format!(
                    "line {number}: exceeds 1 MiB; input stopped"
                )));
                send(Event::End);
                return;
            }
            Ok(_) => {
                if bytes.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                let event = match std::str::from_utf8(&bytes)
                    .map_err(anyhow::Error::from)
                    .and_then(Measurement::parse)
                {
                    Ok(row) => Event::Record(Box::new(row)),
                    Err(error) => Event::Invalid(format!("line {number}: {error}")),
                };
                if !send(event) {
                    return;
                }
            }
            Err(error) => {
                send(Event::Invalid(format!("input: {error}")));
                send(Event::End);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synthetic_stream_reaches_eof_without_invalid_rows() {
        let input = include_str!("../../docs/examples/monitor-v1.jsonl");
        let mut records = 0;
        let mut ends = 0;
        read(input.as_bytes(), |event| {
            match event {
                Event::Record(_) => records += 1,
                Event::End => ends += 1,
                Event::Invalid(error) => panic!("{error}"),
            }
            true
        });
        assert_eq!(records, 3);
        assert_eq!(ends, 1);
    }
    #[test]
    fn corrupt_lines_are_reported_and_a_final_line_without_newline_is_accepted() {
        let valid = include_str!("../../docs/examples/monitor-v1.jsonl")
            .lines()
            .next()
            .unwrap();
        let data = format!("bad json\n\n{valid}");
        let mut kinds = vec![];
        read(data.as_bytes(), |event| {
            kinds.push(match event {
                Event::Record(_) => "record",
                Event::Invalid(_) => "invalid",
                Event::End => "end",
            });
            true
        });
        assert_eq!(kinds, ["invalid", "record", "end"]);
    }
    #[test]
    fn oversized_line_stops_instead_of_accumulating_or_reinterpreting_suffix() {
        let data = vec![b'x'; 1_048_578];
        let mut kinds = vec![];
        read(data.as_slice(), |event| {
            kinds.push(match event {
                Event::Record(_) => "record",
                Event::Invalid(_) => "invalid",
                Event::End => "end",
            });
            true
        });
        assert_eq!(kinds, ["invalid", "end"]);
    }
}
