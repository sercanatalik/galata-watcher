//! galata-watcher: what to alert on for the accounts galata-markets serves
//! the watcher, decided without a scheduler or a messenger, so all of it is
//! tested here. [`client`] is the only part that asks anything of a network.

pub mod alert;
pub mod algobook;
pub mod algoupdate;
pub mod bookview;
pub mod check;
pub mod client;
pub mod config;
pub mod daypnl;
pub mod digest;
pub mod files;
pub mod host;
pub mod nearliq;
pub mod options;
pub mod pnl;
pub mod risk;
pub mod levels;
pub mod limits;
pub mod markets;
pub mod moves;
pub mod names;
pub mod services;
pub mod source;
pub mod message;
pub mod state;
pub mod stream;
pub mod watched;
