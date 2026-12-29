//! Recovered HC adapter protocol, with strict framing and bounded transactions.
//!
//! Public build: offline analysis and simulated controllers only.
//! Fallible APIs return contextual `anyhow` errors for invalid fields, protocol
//! failures or transport errors. No operation retries a state-changing command.
#![allow(clippy::missing_errors_doc, clippy::must_use_candidate)]

pub mod auto_diag;
pub mod can;
pub mod client;
pub mod commands;
pub mod gateway;
pub mod hc;
pub mod isotp;
pub mod kline;
pub mod kwp;
pub mod labels;
pub mod obd;
pub mod protocol;
pub mod sensors;
pub mod simulator;
pub mod tp20;
pub mod uart;
pub mod uds;

pub mod freeze_frame;
