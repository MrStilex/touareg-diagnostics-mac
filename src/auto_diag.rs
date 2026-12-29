//! Confirm a diagnostic backend from OBD-derived candidates; never ask users for a protocol.
use crate::{
    isotp::{CanLink, InitialResponseTimeout, IsoTp},
    kwp,
    obd::Route,
    protocol::{self, Candidate},
    tp20,
    uds::{MessageLink, NegativeResponse, Timing, UdsClient},
};
use anyhow::{Context, Result};
use std::time::Duration;

#[derive(Debug)]
pub enum Identification {
    IsoTpReadDid {
        value: Vec<u8>,
    },
    IsoTpUnavailable {
        nrc: u8,
    },
    KwpTp20 {
        response: Vec<u8>,
        tx_id: u32,
        rx_id: u32,
    },
    KwpUnavailable {
        nrc: u8,
    },
    Unconfirmed,
}
struct Observed<L> {
    inner: L,
    replies: usize,
}
impl<L: MessageLink> MessageLink for Observed<L> {
    fn send_message(&mut self, payload: &[u8], timeout: Duration) -> Result<()> {
        self.inner.send_message(payload, timeout)
    }
    fn receive_message(&mut self, initial: Duration, timeout: Duration) -> Result<Vec<u8>> {
        let reply = self.inner.receive_message(initial, timeout)?;
        self.replies += 1;
        Ok(reply)
    }
}

pub fn identify<L: CanLink>(
    link: &mut L,
    route: Route,
    timeout: Duration,
) -> Result<Identification> {
    for &candidate in protocol::candidates(protocol::can_transport(route)) {
        match candidate {
            Candidate::UdsIsoTp => {
                let transport = Observed {
                    inner: IsoTp::new(&mut *link, route.config())?,
                    replies: 0,
                };
                let mut client = UdsClient::new(
                    transport,
                    Timing {
                        total: timeout,
                        p2: timeout,
                        p2_star: timeout,
                        max_pending: 64,
                    },
                )?;
                let result = client.read_did(0xf187);
                let replies = client.into_inner().replies;
                match result {
                    Ok(value) => return Ok(Identification::IsoTpReadDid { value }),
                    Err(error) if error.downcast_ref::<NegativeResponse>().is_some() => {
                        return Ok(Identification::IsoTpUnavailable {
                            nrc: error
                                .downcast_ref::<NegativeResponse>()
                                .context("missing negative response")?
                                .code,
                        });
                    }
                    Err(error)
                        if replies == 0
                            && error.downcast_ref::<InitialResponseTimeout>().is_some() => {}
                    Err(error) => return Err(error),
                }
            }
            Candidate::KwpTp20 => {
                let Some(address) = protocol::logical_address(route) else {
                    continue;
                };
                let channel = match tp20::Channel::open(&mut *link, address, timeout) {
                    Ok(channel) => channel,
                    Err(error) if error.downcast_ref::<tp20::NoChannelResponse>().is_some() => {
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                let (tx_id, rx_id) = channel.ids();
                let mut client = kwp::Client::new(channel, timeout)?;
                let result = (|| {
                    client.start_session(0x89)?;
                    let identification = client.identification(0x9b);
                    if identification.is_ok()
                        || identification
                            .as_ref()
                            .is_err_and(|e| e.downcast_ref::<kwp::NegativeResponse>().is_some())
                    {
                        client.stop_session()?;
                    }
                    identification
                })();
                let mut channel = client.into_inner();
                match result {
                    Ok(response) => {
                        channel.close(timeout)?;
                        return Ok(Identification::KwpTp20 {
                            response,
                            tx_id,
                            rx_id,
                        });
                    }
                    Err(error) if error.downcast_ref::<kwp::NegativeResponse>().is_some() => {
                        let nrc = error
                            .downcast_ref::<kwp::NegativeResponse>()
                            .context("missing negative response")?
                            .code;
                        channel.close(timeout)?;
                        return Ok(Identification::KwpUnavailable { nrc });
                    }
                    Err(error) => return Err(error),
                }
            }
            Candidate::KwpKline | Candidate::Kwp1281 => {
                anyhow::bail!("CAN mapping returned a K-line backend")
            }
        }
    }
    Ok(Identification::Unconfirmed)
}
