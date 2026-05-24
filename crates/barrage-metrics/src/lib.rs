//! barrage metrics: HDR histograms, lossless merge, terminal + JSON output.

pub mod aggregator;
pub mod encoding;
pub mod histogram;
pub mod output;

pub use aggregator::{AggregateSnapshot, merge};
pub use encoding::{ENCODING_TAG, EncodingError, decode, encode};
pub use histogram::{CoreMetrics, CoreSnapshot, PhaseScenarioKey, new_histogram};
pub use output::json::{
    CheckMeta, JSON_SCHEMA_VERSION, JsonReport, ReportInputs, ScenarioMeta,
    build as build_json_report,
};
pub use output::terminal::TerminalReporter;
