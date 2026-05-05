//! barrage metrics: HDR histograms, lossless merge, terminal + JSON output.

pub mod aggregator;
pub mod encoding;
pub mod histogram;
pub mod output;

pub use aggregator::{merge, AggregateSnapshot};
pub use encoding::{decode, encode, EncodingError, ENCODING_TAG};
pub use histogram::{new_histogram, CoreMetrics, CoreSnapshot, PhaseScenarioKey};
pub use output::json::{
    build as build_json_report, CheckMeta, JsonReport, ReportInputs, ScenarioMeta,
    JSON_SCHEMA_VERSION,
};
pub use output::terminal::TerminalReporter;
