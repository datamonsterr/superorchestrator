//! Catalog, choices, deciders, account selection and failover.
#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod cache;
pub mod catalog;
pub mod clef;
mod decider;
pub mod eligible;
pub mod error;
pub mod eval;
pub mod heuristic;
mod http;
pub mod insights;
pub mod jev;
pub mod levels;
pub mod route;
pub mod select;

pub use cache::DecisionCache;
pub use catalog::{Catalog, Cost, Tier};
pub use eligible::{AccountState, Candidate, PoolState, Snapshot};
pub use error::{Result, RouterError};
pub use route::{
    DeciderMode, RouteCtx, RouteInputs, RouteOutcome, config_fingerprint, route_detailed,
    route_with, route_with_decider,
};

pub mod suggest;
